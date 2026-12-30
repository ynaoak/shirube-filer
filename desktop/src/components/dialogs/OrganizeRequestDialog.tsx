import { confirmDialog } from "../../lib/confirmDialog";
import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import { useModal } from "../../hooks/useModal";
import Icon from "../common/Icon";
import type { OrganizePlan, ValidatedPlan } from "../../lib/organize";
import {
  ORGANIZE_PROGRESS_EVENT,
  addRequestHistory,
  doneReasonNoteKey,
  isCancelledError,
  isNoModelError,
  isSameFolder,
  llmErrorMessage,
  loadRequestHistory,
  lowRamActiveModel,
  progressMessage,
  saveRequestHistory,
  type LocalRunResult,
  type ModelRamStatus,
  type OrganizeProgress,
} from "../../lib/organizeLocal";

type Props = {
  /** 整理するフォルダ（ローカルの絶対パス） */
  folder: string;
  onClose: () => void;
  /** 整理案ができた。note は途中で終えたときの注記。 */
  onPlan: (plan: OrganizePlan, note?: string) => void;
  /** 設定の AI タブを開く */
  onOpenAiSettings: () => void;
};

/** 進捗の表示に残す行数 */
const LOG_MAX = 100;

/**
 * 「AI で整理…」の依頼ダイアログ。依頼文を受けてローカル LLM に整理案を作らせ、
 * できた案を onPlan で渡す（プレビューは呼び出し側が開く）。
 */
export default function OrganizeRequestDialog({ folder, onClose, onPlan, onOpenAiSettings }: Props) {
  const { t } = useTranslation();
  const [request, setRequest] = useState("");
  const [history, setHistory] = useState<string[]>(() => loadRequestHistory());
  const [running, setRunning] = useState(false);
  // 中止を押してから実行が終わるまで（推論の切りのよいところで止まるまで少しかかる）
  const [stopping, setStopping] = useState(false);
  const [log, setLog] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [noModel, setNoModel] = useState(false);
  const runningRef = useRef(false);
  const aliveRef = useRef(true);
  const logRef = useRef<HTMLDivElement>(null);

  // 実行中に閉じたら（アンマウントでも）中断させる。結果は捨てる。
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (runningRef.current) void invoke("organize_local_cancel").catch(() => {});
    };
  }, []);

  useEffect(() => {
    const el = logRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [log]);

  const close = () => onClose();
  const dialogRef = useModal<HTMLDivElement>({ onClose: close });

  const cancel = () => {
    if (!runningRef.current) return;
    setStopping(true);
    void invoke("organize_local_cancel").catch(() => {});
  };

  const run = async () => {
    if (runningRef.current) return;
    const typed = request.trim();
    const req = typed || t("organizeRequest.defaultRequest");
    // 使用中のモデルにメモリが足りなければ、続けるか確かめる（とても遅い・止まることがある）
    // 確認の間に二重に始まらないよう、ここから実行中として扱う
    runningRef.current = true;
    let proceed = true;
    try {
      const low = lowRamActiveModel(await invoke<ModelRamStatus[]>("llm_models"));
      if (low) proceed = await confirmDialog({ message: t("organizeRequest.lowRamConfirm", { name: low.name, ram: low.minRamGb }) });
    } catch {
      // 判定できなくても実行はできる（モデル未設定などは実行時のエラーで伝える）
    }
    if (!proceed || !aliveRef.current) {
      runningRef.current = false;
      return;
    }
    if (typed) {
      const next = addRequestHistory(history, typed);
      setHistory(next);
      saveRequestHistory(next);
    }
    runningRef.current = true;
    setRunning(true);
    setStopping(false);
    setError(null);
    setNoModel(false);
    setLog([]);
    const unlisten = await listen<OrganizeProgress>(ORGANIZE_PROGRESS_EVENT, (e) => {
      if (!aliveRef.current) return;
      const line = progressMessage(e.payload, t);
      setLog((prev) => [...prev, line].slice(-LOG_MAX));
    }).catch(() => null);
    if (!aliveRef.current) {
      // 購読の準備中に閉じられた。まだ始めていないので何もしない。
      unlisten?.();
      runningRef.current = false;
      return;
    }
    try {
      const { validated, doneReason } = await invoke<LocalRunResult<ValidatedPlan>>("organize_local_run", {
        folder,
        request: req,
      });
      if (!aliveRef.current) return;
      // 頼んだフォルダ以外の案は開かない（取り違え防止）
      if (!isSameFolder(validated.plan.root, folder)) {
        setError(t("organizeRequest.rootMismatch", { root: validated.plan.root }));
        return;
      }
      const noteKey = doneReasonNoteKey(doneReason);
      const note = noteKey ? t(noteKey) : undefined;
      if (validated.ok.length === 0 && validated.rejected.length === 0) {
        setError(note ? `${t("organizeRequest.emptyPlan")} ${note}` : t("organizeRequest.emptyPlan"));
        return;
      }
      onPlan(validated.plan, note);
    } catch (e) {
      if (!aliveRef.current || isCancelledError(e)) return;
      if (isNoModelError(e)) setNoModel(true);
      else setError(llmErrorMessage(e, t));
    } finally {
      unlisten?.();
      runningRef.current = false;
      if (aliveRef.current) {
        setRunning(false);
        setStopping(false);
      }
    }
  };

  const onKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void run();
    }
  };

  return (
    <div
      className="kf-anim-fade fixed inset-0 z-50 flex items-center justify-center"
      style={{ backgroundColor: "rgba(0,0,0,0.55)" }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={t("organizeRequest.title")}
        className="kf-anim-scale flex flex-col rounded-lg shadow-xl text-xs overflow-hidden"
        style={{
          width: 520,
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
          <Icon name="auto_awesome" size={15} style={{ color: "var(--kf-accent)" }} />
          <span className="flex-1">{t("organizeRequest.title")}</span>
          <button
            aria-label={t("common.close")}
            title={t("common.close")}
            onClick={close}
            className="opacity-50 hover:opacity-100 flex items-center"
          >
            <Icon name="close" size={14} />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto px-4 py-3 space-y-3">
          <div className="font-mono truncate" style={{ color: "var(--kf-text-muted)" }} title={folder}>
            {t("organize.root", { path: folder })}
          </div>

          <label className="block space-y-1">
            <span>{t("organizeRequest.requestLabel")}</span>
            <textarea
              value={request}
              onChange={(e) => setRequest(e.target.value)}
              onKeyDown={onKeyDown}
              disabled={running}
              rows={3}
              placeholder={t("organizeRequest.defaultRequest")}
              className="w-full rounded px-2 py-1.5 resize-none outline-none"
              style={{
                backgroundColor: "var(--kf-bg-secondary)",
                border: "1px solid var(--kf-border)",
                color: "var(--kf-text-primary)",
              }}
            />
          </label>

          {history.length > 0 && !running && (
            <div className="space-y-1">
              <div style={{ color: "var(--kf-text-muted)" }}>{t("organizeRequest.history")}</div>
              <div className="flex flex-col">
                {history.map((h) => (
                  <button
                    key={h}
                    onClick={() => setRequest(h)}
                    title={h}
                    className="flex items-center gap-1.5 px-2 py-1 rounded text-left hover:bg-[var(--kf-bg-secondary)]"
                  >
                    <Icon name="history" size={13} style={{ color: "var(--kf-text-muted)" }} />
                    <span className="truncate">{h}</span>
                  </button>
                ))}
              </div>
            </div>
          )}

          {noModel && (
            <div
              className="flex items-start gap-2 rounded px-3 py-2"
              style={{ backgroundColor: "rgba(245,158,11,0.1)", color: "var(--kf-warning)" }}
            >
              <Icon name="smart_toy" size={15} />
              <div className="flex-1 space-y-2">
                <div>{t("organizeRequest.noModel")}</div>
                <button
                  className="kf-btn kf-btn-secondary"
                  onClick={() => {
                    onOpenAiSettings();
                    onClose();
                  }}
                >
                  <Icon name="settings" size={13} />
                  {t("organizeRequest.openAiSettings")}
                </button>
              </div>
            </div>
          )}

          {error && (
            <div className="rounded px-3 py-2 whitespace-pre-wrap break-words" style={{ color: "var(--kf-error)", backgroundColor: "rgba(239,68,68,0.1)" }}>
              {error}
            </div>
          )}

          {(running || log.length > 0) && (
            <div className="space-y-1">
              <div className="flex items-center gap-1.5" style={{ color: "var(--kf-text-muted)" }}>
                {running && <Icon name="progress_activity" size={13} className="animate-spin" />}
                <span>
                  {stopping
                    ? t("organizeRequest.stopping")
                    : running
                      ? t("organizeRequest.running")
                      : t("organizeRequest.progressHeader")}
                </span>
              </div>
              <div
                ref={logRef}
                aria-live="polite"
                className="rounded px-2 py-1 font-mono overflow-y-auto"
                style={{ maxHeight: 160, backgroundColor: "var(--kf-bg-secondary)", border: "1px solid var(--kf-border)" }}
              >
                {log.length === 0 && <div style={{ color: "var(--kf-text-muted)" }}>{t("organizeRequest.starting")}</div>}
                {log.map((line, i) => (
                  <div key={i} className="truncate" title={line}>{line}</div>
                ))}
              </div>
            </div>
          )}
        </div>

        <div
          className="flex items-center justify-between gap-2 px-4 py-2 border-t shrink-0"
          style={{ borderColor: "var(--kf-border)", backgroundColor: "var(--kf-bg-secondary)" }}
        >
          <span style={{ color: "var(--kf-text-muted)" }}>{t("organizeRequest.localNote")}</span>
          <div className="flex gap-2 shrink-0">
            {running ? (
              <button onClick={cancel} disabled={stopping} className="kf-btn kf-btn-secondary">
                <Icon name="stop" size={13} />
                {t("organizeRequest.cancel")}
              </button>
            ) : (
              <button onClick={close} className="kf-btn kf-btn-secondary">
                {t("common.cancel")}
              </button>
            )}
            <button onClick={() => void run()} disabled={running} className="kf-btn kf-btn-primary">
              <Icon name="auto_awesome" size={13} />
              {t("organizeRequest.run")}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
