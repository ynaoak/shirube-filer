import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useTranslation } from "react-i18next";
import { useModal } from "../../hooks/useModal";
import { useFollowPathChange } from "../../hooks/useFollowPathChange";
import { notifyPathsForgotten } from "../../lib/appEvents";
import { useTags } from "../../store/tagStore";
import { useColorLabels } from "../../store/colorLabelStore";
import Icon from "../common/Icon";
import { showToast } from "../../lib/toast";
import { isMacPlatform } from "../../store/keybindingStore";
import {
  blockedTrashKeys,
  exclusionKey,
  executePlan,
  groupByFolder,
  isOld,
  selectOps,
  type OrganizePlan,
  type PlanOp,
  type ValidatedPlan,
} from "../../lib/organize";
import type { FileOp } from "../../store/undoStore";
import { llmErrorMessage } from "../../lib/organizeLocal";

type Props = {
  plan: OrganizePlan;
  /** 閉じるだけ（inbox に残して後で再表示）。inbox 由来でない案では省略し、閉じると onDiscard になる。 */
  onLater?: (id: string) => void;
  /** 案を捨てて閉じる（inbox 由来なら inbox からも消す） */
  onDiscard: (id: string) => void;
  /** 実行の直前に inbox から消す（ダイアログは閉じない）。inbox 由来でない案では省略する。 */
  onConsume?: (id: string) => Promise<void>;
  onPushUndo: (op: FileOp) => void;
  /** 案に添える注記（ローカル AI が途中で終えたときなど） */
  note?: string;
  /** 検証に使うコマンド。inbox（MCP）の案は許可フォルダを確かめる `organize_validate`（既定）。
   *  ローカル AI の案は `organize_validate_local`（呼び出し側が明示する。plan.source からは決めない）。 */
  validateCommand?: "organize_validate" | "organize_validate_local";
};

type Move = Extract<PlanOp, { kind: "move" }>;

const moveKey = (m: Move) => exclusionKey(m)!;

type Kind = PlanOp["kind"];
type Section = { kind: Exclude<Kind, "mkdir" | "move">; icon: string; danger?: boolean };
const SECTIONS: Section[] = [
  { kind: "copy", icon: "content_copy" },
  { kind: "tag", icon: "sell" },
  { kind: "label", icon: "palette" },
  { kind: "compress", icon: "archive" },
  { kind: "extract", icon: "unarchive" },
  { kind: "trash", icon: "delete", danger: true },
];

/** 行の左側（対象）と右側（結果）の表示。 */
function describeOp(op: PlanOp, t: (k: string, o?: Record<string, unknown>) => string): { main: string; sub?: string; color?: string | null } {
  switch (op.kind) {
    case "mkdir":
      return { main: baseName(op.path) };
    case "move":
    case "copy":
      return { main: baseName(op.from), sub: baseName(op.to) };
    case "tag": {
      const parts = [...op.add.map((x) => `+${x}`), ...op.remove.map((x) => `-${x}`)];
      return { main: baseName(op.path), sub: parts.join(" ") };
    }
    case "label":
      return { main: baseName(op.path), sub: op.color === null ? t("organize.labelClear") : op.color, color: op.color };
    case "compress":
      return {
        main: op.sources.length === 1 ? baseName(op.sources[0]) : t("organize.compressSources", { count: op.sources.length }),
        sub: baseName(op.to),
      };
    case "extract":
      return { main: baseName(op.archive), sub: baseName(op.toDir) };
    case "trash":
      return { main: baseName(op.path) };
  }
}

function opPath(op: PlanOp): string {
  switch (op.kind) {
    case "mkdir":
    case "tag":
    case "label":
    case "trash":
      return op.path;
    case "move":
    case "copy":
      return op.from;
    case "compress":
      return op.to;
    case "extract":
      return op.archive;
  }
}

function baseName(p: string): string {
  return p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? p;
}

export default function OrganizePreviewDialog({ plan, onLater, onDiscard, onConsume, onPushUndo, note, validateCommand = "organize_validate" }: Props) {
  const { t } = useTranslation();
  const followPathChange = useFollowPathChange();
  const { getTags, setFileTags } = useTags();
  const { getColorLabel, setColorLabel } = useColorLabels();
  const runningRef = useRef(false);
  /** 実行を始めた（inbox から消した）か */
  const consumedRef = useRef(false);
  // 実行中は閉じない。実行後は案が inbox に無いので「破棄」と同じ扱いで閉じる。
  // inbox 由来でない案（onLater なし）は残す先が無いので、閉じる＝破棄。
  const closeLater = () => {
    if (runningRef.current) return;
    if (consumedRef.current || !onLater) onDiscard(plan.id);
    else onLater(plan.id);
  };
  const discard = () => {
    if (runningRef.current) return;
    onDiscard(plan.id);
  };
  const dialogRef = useModal<HTMLDivElement>({ onClose: closeLater });
  const [validated, setValidated] = useState<ValidatedPlan | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [excluded, setExcluded] = useState<Set<string>>(new Set());
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
  const [running, setRunning] = useState(false);
  const [failures, setFailures] = useState<{ op: PlanOp; error: string }[]>([]);

  useEffect(() => {
    let alive = true;
    invoke(validateCommand, { plan })
      .then((v) => alive && setValidated(v as ValidatedPlan))
      .catch((e) => {
        if (!alive) return;
        // organize_validate_local は llm.error.* のキーを返す
        setLoadError(typeof e === "string" && e.startsWith("llm.error.") ? llmErrorMessage(e, t) : String(e));
      });
    return () => {
      alive = false;
    };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [plan, validateCommand]);

  const groups = useMemo(
    () => (validated ? groupByFolder(plan.root, validated.ok) : []),
    [validated, plan.root],
  );
  const selected = useMemo(
    () => (validated ? selectOps(validated.ok, excluded) : []),
    [validated, excluded],
  );
  /** 除外したコピー・圧縮・展開の入力を消すため、実行しないゴミ箱行き */
  const blockedTrash = useMemo(
    () => (validated ? blockedTrashKeys(validated.ok, excluded) : new Set<string>()),
    [validated, excluded],
  );
  const selectedCount = selected.filter((op) => op.kind !== "mkdir").length;
  const sectionOps = useMemo(
    () => SECTIONS.map((sec) => ({ sec, ops: (validated?.ok ?? []).filter((o) => o.kind === sec.kind) })).filter((x) => x.ops.length > 0),
    [validated],
  );
  const mac = isMacPlatform();
  const showWarning = !!validated && (validated.stale || isOld(plan, Math.floor(Date.now() / 1000)));

  const toggleKey = (key: string) =>
    setExcluded((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });

  const toggleFolder = (moves: Move[]) =>
    setExcluded((prev) => {
      const next = new Set(prev);
      const allExcluded = moves.every((m) => next.has(moveKey(m)));
      for (const m of moves) {
        if (allExcluded) next.delete(moveKey(m));
        else next.add(moveKey(m));
      }
      return next;
    });

  const toggleCollapse = (folder: string) =>
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(folder)) next.delete(folder);
      else next.add(folder);
      return next;
    });

  const execute = async () => {
    if (runningRef.current || !validated || selectedCount === 0) return;
    runningRef.current = true;
    setRunning(true);
    setFailures([]);
    let done = false;
    try {
      if (!consumedRef.current) {
        await onConsume?.(plan.id);
        consumedRef.current = true;
      }
      const { steps, failed } = await executePlan(selected, {
        invoke,
        followPathChange,
        getTags,
        setFileTags,
        getColorLabel: (path) => getColorLabel(path) ?? null,
        setColorLabel,
      });
      // ゴミ箱行きはタグ・ラベルを残す（forgetPathMetadata を通らない）ので、検索結果へは別に知らせる
      notifyPathsForgotten(steps.flatMap((s) => (s.kind === "trash" ? [s.path] : [])));
      if (steps.length > 0) {
        onPushUndo({ type: "batch", label: t("organize.undoLabel"), steps });
      }
      const doneCount = steps.filter((s) => s.kind !== "mkdir").length;
      if (doneCount > 0) showToast(t("organize.done", { count: doneCount }), "success");
      if (failed.length === 0) done = true;
      else setFailures(failed);
    } finally {
      runningRef.current = false;
      setRunning(false);
    }
    if (done) onDiscard(plan.id);
  };

  const source = plan.source;
  const sourceLabel =
    source.kind === "mcp"
      ? t("organize.fromClient", { client: source.client })
      : t("organize.fromLocal", { model: source.model });
  const rejectedAll = validated?.rejected ?? [];

  return (
    <div
      className="kf-anim-fade fixed inset-0 z-50 flex items-center justify-center"
      style={{ backgroundColor: "rgba(0,0,0,0.55)" }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={t("organize.title")}
        className="kf-anim-scale flex flex-col rounded-lg shadow-xl text-xs overflow-hidden"
        style={{
          width: 640,
          maxHeight: "85vh",
          backgroundColor: "var(--kf-bg-primary)",
          border: "1px solid var(--kf-border)",
          color: "var(--kf-text-primary)",
        }}
      >
        <div
          className="flex items-center gap-2 px-4 py-2.5 border-b shrink-0 font-semibold"
          style={{ backgroundColor: "var(--kf-bg-secondary)", borderColor: "var(--kf-border)" }}
        >
          <Icon name="smart_toy" size={15} style={{ color: "var(--kf-accent)" }} />
          <span className="flex-1">{sourceLabel}</span>
          <button
            aria-label={onLater ? t("organize.later") : t("common.close")}
            title={onLater ? t("organize.later") : t("common.close")}
            onClick={closeLater}
            disabled={running}
            className="opacity-50 hover:opacity-100 flex items-center"
          >
            <Icon name="close" size={14} />
          </button>
        </div>

        <div className="px-4 py-3 border-b shrink-0 space-y-1" style={{ borderColor: "var(--kf-border)" }}>
          <div className="whitespace-pre-wrap break-words">{plan.request}</div>
          <div style={{ color: "var(--kf-text-muted)" }}>
            {t("organize.createdAt", { time: new Date(plan.createdAt * 1000).toLocaleString() })}
          </div>
          <div className="font-mono truncate" style={{ color: "var(--kf-text-muted)" }} title={plan.root}>
            {t("organize.root", { path: plan.root })}
          </div>
        </div>

        {note && (
          <div
            className="flex items-center gap-2 px-4 py-2 border-b shrink-0"
            style={{ borderColor: "var(--kf-border)", color: "var(--kf-warning)", backgroundColor: "rgba(245,158,11,0.1)" }}
          >
            <Icon name="info" size={14} />
            <span>{note}</span>
          </div>
        )}

        {showWarning && (
          <div
            className="flex items-center gap-2 px-4 py-2 border-b shrink-0"
            style={{ borderColor: "var(--kf-border)", color: "var(--kf-warning)", backgroundColor: "rgba(245,158,11,0.1)" }}
          >
            <Icon name="warning" size={14} />
            <span>{validated?.stale ? t("organize.warnStale") : t("organize.warnOld")}</span>
          </div>
        )}

        <div className="flex-1 overflow-y-auto">
          {loadError && (
            <div className="px-4 py-3" style={{ color: "var(--kf-error)" }}>
              {t("organize.validateFailed", { error: loadError })}
            </div>
          )}
          {!validated && !loadError && (
            <div className="px-4 py-3" style={{ color: "var(--kf-text-muted)" }}>{t("organize.validating")}</div>
          )}
          {groups.map(({ folder, moves }) => {
            const open = !collapsed.has(folder);
            const excludedCount = moves.filter((m) => excluded.has(moveKey(m))).length;
            return (
              <div key={folder}>
                <div
                  className="flex items-center gap-2 px-3 py-1 sticky top-0 border-b"
                  style={{ backgroundColor: "var(--kf-bg-secondary)", borderColor: "var(--kf-border)" }}
                >
                  <input
                    type="checkbox"
                    aria-label={t("organize.toggleFolder")}
                    checked={excludedCount === 0}
                    ref={(el) => { if (el) el.indeterminate = excludedCount > 0 && excludedCount < moves.length; }}
                    onChange={() => toggleFolder(moves)}
                  />
                  <button className="flex items-center gap-1 flex-1 text-left" onClick={() => toggleCollapse(folder)}>
                    <Icon name={open ? "expand_more" : "chevron_right"} size={14} />
                    <Icon name="folder" size={13} style={{ color: "var(--kf-accent)" }} />
                    <span className="font-semibold truncate">{folder === "" ? t("organize.rootFolder") : folder}</span>
                  </button>
                  <span style={{ color: "var(--kf-text-muted)" }}>{t("organize.fileCount", { count: moves.length })}</span>
                </div>
                {open && moves.map((m) => (
                  <label
                    key={m.from}
                    className="flex items-center gap-2 px-3 py-0.5 border-b cursor-pointer"
                    style={{ borderColor: "var(--kf-border-soft)", opacity: excluded.has(moveKey(m)) ? 0.5 : 1 }}
                  >
                    <input type="checkbox" checked={!excluded.has(moveKey(m))} onChange={() => toggleKey(moveKey(m))} />
                    <span className="truncate font-mono" style={{ color: "var(--kf-text-muted)" }} title={m.from}>
                      {baseName(m.from)}
                    </span>
                    <Icon name="arrow_forward" size={12} />
                    <span className="truncate font-mono" style={{ color: "var(--kf-accent)" }} title={m.to}>
                      {baseName(m.to)}
                    </span>
                  </label>
                ))}
              </div>
            );
          })}
          {sectionOps.map(({ sec, ops }) => {
            const danger = !!sec.danger;
            const color = danger ? "var(--kf-error)" : "var(--kf-text-muted)";
            return (
              <div key={sec.kind} data-testid={`organize-section-${sec.kind}`}>
                <div
                  className="flex items-center gap-2 px-3 py-1 border-b font-semibold"
                  style={{
                    backgroundColor: danger ? "rgba(239,68,68,0.1)" : "var(--kf-bg-secondary)",
                    borderColor: "var(--kf-border)",
                    color: danger ? "var(--kf-error)" : undefined,
                  }}
                >
                  <Icon name={sec.icon} size={14} style={{ color: danger ? "var(--kf-error)" : "var(--kf-accent)" }} />
                  <span className="flex-1">{t(`organize.section.${sec.kind}`, { count: ops.length })}</span>
                </div>
                {danger && mac && (
                  <div className="px-3 py-1 border-b" style={{ borderColor: "var(--kf-border-soft)", color }}>
                    {t("organize.trashMacNote")}
                  </div>
                )}
                {ops.map((op) => {
                  const key = exclusionKey(op) ?? opPath(op);
                  const blocked = blockedTrash.has(key);
                  const off = blocked || excluded.has(key);
                  const d = describeOp(op, t);
                  return (
                    <label
                      key={key}
                      className={`flex items-center gap-2 px-3 py-0.5 border-b ${blocked ? "" : "cursor-pointer"}`}
                      style={{ borderColor: "var(--kf-border-soft)", opacity: off ? 0.5 : 1 }}
                    >
                      <input type="checkbox" checked={!off} disabled={blocked} onChange={() => toggleKey(key)} />
                      <span
                        className="truncate font-mono"
                        style={{ color: danger ? "var(--kf-error)" : "var(--kf-text-muted)" }}
                        title={opPath(op)}
                      >
                        {d.main}
                      </span>
                      {d.sub !== undefined && <Icon name="arrow_forward" size={12} />}
                      {op.kind === "label" && d.color && (
                        <span
                          aria-hidden
                          className="shrink-0 rounded-full"
                          style={{ width: 10, height: 10, backgroundColor: d.color, border: "1px solid var(--kf-border)" }}
                        />
                      )}
                      {d.sub !== undefined && (
                        <span className="truncate font-mono" style={{ color: "var(--kf-accent)" }}>{d.sub}</span>
                      )}
                      {blocked && (
                        <span className="ml-auto shrink-0" style={{ color: "var(--kf-text-muted)" }}>
                          {t("organize.trashBlocked")}
                        </span>
                      )}
                    </label>
                  );
                })}
              </div>
            );
          })}
          {rejectedAll.length > 0 && (
            <div>
              <div
                className="px-3 py-1 border-b"
                style={{ backgroundColor: "var(--kf-bg-secondary)", borderColor: "var(--kf-border)", color: "var(--kf-text-muted)" }}
              >
                {t("organize.rejectedHeader", { count: rejectedAll.length })}
              </div>
              {rejectedAll.map(({ op, reason }, i) => {
                const d = describeOp(op, t);
                return (
                  <div
                    key={`${op.kind}:${opPath(op)}:${i}`}
                    className="flex items-center gap-2 px-3 py-0.5 border-b"
                    style={{ borderColor: "var(--kf-border-soft)", color: "var(--kf-text-muted)", opacity: 0.7 }}
                  >
                    <input type="checkbox" disabled checked={false} readOnly />
                    <span className="truncate font-mono" title={opPath(op)}>{d.main}</span>
                    {d.sub !== undefined && <Icon name="arrow_forward" size={12} />}
                    {d.sub !== undefined && <span className="truncate font-mono">{d.sub}</span>}
                    <span className="ml-auto shrink-0">{t(`organize.reject.${reason}`)}</span>
                  </div>
                );
              })}
            </div>
          )}
        </div>

        {failures.length > 0 && (
          <div className="px-4 py-2 border-t shrink-0" style={{ borderColor: "var(--kf-border)", color: "var(--kf-error)" }}>
            <div>{t("organize.failed", { count: failures.length, error: failures[0].error })}</div>
          </div>
        )}

        <div
          className="flex items-center justify-between px-4 py-2 border-t shrink-0"
          style={{ borderColor: "var(--kf-border)", backgroundColor: "var(--kf-bg-secondary)" }}
        >
          <span style={{ color: "var(--kf-text-muted)" }}>
            {running ? t("organize.running") : t("organize.selectedCount", { count: selectedCount })}
          </span>
          <div className="flex gap-2">
            <button onClick={discard} disabled={running} className="kf-btn kf-btn-secondary">
              {failures.length > 0 ? t("common.close") : t("organize.discard")}
            </button>
            <button
              onClick={execute}
              disabled={!validated || selectedCount === 0 || running}
              className="kf-btn kf-btn-primary"
            >
              <Icon name="auto_fix_high" size={13} />
              {t("organize.run")}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
