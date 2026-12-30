import { confirmDialog } from "../../../lib/confirmDialog";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import Icon from "../../common/Icon";
import {
  formatGb,
  isLowRam,
  percent,
  progressFromCurrent,
  progressText,
  type CurrentDownload,
  type DownloadProgress as Progress,
} from "./localModelFormat";
import { backendErrorMessage } from "../../../lib/organizeLocal";

type ModelStatus = {
  id: string;
  name: string;
  size: number;
  minRamGb: number;
  license: string;
  installed: boolean;
  partialBytes: number;
  recommended: boolean;
  ramOk: boolean;
  active: boolean;
};
type SystemInfo = { totalRamBytes: number; freeDiskBytes: number | null };
type DownloadDone = { id: string; ok: boolean; error?: string | null };

const border = { border: "1px solid var(--kf-border)" };
const btn = "flex items-center gap-1 px-3 py-1.5 rounded text-xs hover:opacity-80 disabled:opacity-40";
const btnStyle = { ...border, color: "var(--kf-text-secondary)", backgroundColor: "var(--kf-bg-secondary)" };

type Props = { onGoToMcp: () => void };

export default function LocalModelSection({ onGoToMcp }: Props) {
  const { t } = useTranslation();
  const [models, setModels] = useState<ModelStatus[] | null>(null);
  const [sys, setSys] = useState<SystemInfo | null>(null);
  const [progress, setProgress] = useState<Progress | null>(null);
  // ダウンロード要求から done イベントまで（進捗イベント前も含む）の対象 id
  const [busyId, setBusyId] = useState<string | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [generalError, setGeneralError] = useState<string | null>(null);
  const cancelledRef = useRef<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setModels(await invoke<ModelStatus[]>("llm_models"));
    } catch (e) {
      setGeneralError(String(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
    invoke<SystemInfo>("llm_system_info").then(setSys).catch(() => setSys(null));
    // 画面を開き直したときに、続いているダウンロードの進捗を出し直す（以後はイベントで更新される）。
    // 応答より先に終了イベントが来ていたら、その応答は古いので使わない。
    let disposed = false;
    let doneSeen = false;
    invoke<CurrentDownload | null>("llm_current_download")
      .then((cur) => {
        if (!cur || disposed || doneSeen) return;
        setBusyId((id) => id ?? cur.modelId);
        setProgress((p) => p ?? progressFromCurrent(cur));
      })
      .catch(() => {});

    const unlisteners: Array<() => void> = [];
    const register = (p: Promise<() => void>) => {
      p.then((un) => (disposed ? un() : unlisteners.push(un))).catch(() => {});
    };
    register(
      listen<Progress>("llm:download-progress", (ev) => {
        setBusyId(ev.payload.id);
        setProgress(ev.payload);
      }),
    );
    register(
      listen<DownloadDone>("llm:download-done", (ev) => {
        doneSeen = true;
        const { id, ok, error } = ev.payload;
        setProgress(null);
        setBusyId(null);
        const wasCancelled = cancelledRef.current === id;
        cancelledRef.current = null;
        setErrors((cur) => {
          const next = { ...cur };
          if (ok || wasCancelled) delete next[id];
          else next[id] = error ?? t("settings.llmDownloadFailed");
          return next;
        });
        void refresh();
        invoke<SystemInfo>("llm_system_info").then(setSys).catch(() => {});
      }),
    );
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, [refresh, t]);

  const download = async (id: string) => {
    const m = models?.find((x) => x.id === id);
    if (m && !m.ramOk && !(await confirmDialog({ message: t("settings.llmRamDownloadConfirm", { name: m.name, ram: m.minRamGb }) }))) return;
    setErrors((cur) => {
      const next = { ...cur };
      delete next[id];
      return next;
    });
    setGeneralError(null);
    cancelledRef.current = null;
    setBusyId(id);
    try {
      await invoke("llm_download", { id });
    } catch (e) {
      setBusyId(null);
      setErrors((cur) => ({ ...cur, [id]: String(e) }));
    }
  };

  const cancel = (id: string) => {
    cancelledRef.current = id;
    invoke("llm_cancel_download", { id }).catch((e) => setGeneralError(String(e)));
  };

  const remove = async (m: ModelStatus) => {
    if (!(await confirmDialog({ message: t("settings.llmDeleteConfirm", { name: m.name }), danger: true }))) return;
    try {
      await invoke("llm_delete_model", { id: m.id });
    } catch (e) {
      setErrors((cur) => ({ ...cur, [m.id]: backendErrorMessage(e, t) }));
    }
    void refresh();
  };

  const setActive = async (id: string) => {
    try {
      await invoke("llm_set_active", { id });
    } catch (e) {
      setErrors((cur) => ({ ...cur, [id]: String(e) }));
    }
    void refresh();
  };

  const low = sys ? isLowRam(sys.totalRamBytes) : false;

  return (
    <div>
      <div className="font-semibold mb-1" style={{ color: "var(--kf-text-primary)" }}>{t("settings.llmTitle")}</div>
      <p className="text-xs mb-2" style={{ color: "var(--kf-text-muted)" }}>{t("settings.llmDesc")}</p>
      {sys && (
        <p className="text-xs mb-2" style={{ color: "var(--kf-text-muted)" }}>
          {t("settings.llmSystemRam", { gb: formatGb(sys.totalRamBytes) })}
          {sys.freeDiskBytes !== null && ` / ${t("settings.llmSystemDisk", { gb: formatGb(sys.freeDiskBytes) })}`}
        </p>
      )}
      {low && (
        <div className="flex items-start gap-1.5 text-xs mb-2 rounded px-2 py-1.5" style={{ ...border, color: "var(--kf-text-secondary)" }}>
          <Icon name="info" size={14} style={{ color: "var(--kf-accent)" }} />
          <span>
            {t("settings.llmLowRamGuidance")}{" "}
            <button onClick={onGoToMcp} className="underline hover:opacity-80" style={{ color: "var(--kf-accent)" }}>
              {t("settings.llmGoToMcp")}
            </button>
          </span>
        </div>
      )}
      {generalError && <div className="text-xs mb-2" style={{ color: "var(--kf-error)" }}>{generalError}</div>}
      <ul className="flex flex-col gap-2" role="radiogroup" aria-label={t("settings.llmTitle")}>
        {models?.map((m) => {
          const downloading = busyId === m.id;
          const p = progress && progress.id === m.id ? progress : null;
          const otherBusy = busyId !== null && !downloading;
          const partial = !m.installed && m.partialBytes > 0;
          const state = m.active
            ? t("settings.llmStateActive")
            : m.installed
              ? t("settings.llmStateInstalled")
              : partial
                ? t("settings.llmStatePartial")
                : t("settings.llmStateNone");
          return (
            <li key={m.id} className="rounded px-3 py-2" style={{ ...border, backgroundColor: "var(--kf-bg-primary)" }}>
              <div className="flex items-center gap-2">
                <input
                  type="radio"
                  name="local-model-active"
                  checked={m.active}
                  disabled={!m.installed || m.active}
                  onChange={() => void setActive(m.id)}
                  aria-label={t("settings.llmUse", { name: m.name })}
                  title={m.installed ? t("settings.llmUse", { name: m.name }) : t("settings.llmUseDisabled")}
                />
                <span className="font-semibold text-sm" style={{ color: "var(--kf-text-primary)" }}>{m.name}</span>
                {m.recommended && (
                  <span className="flex items-center gap-0.5 text-xs px-1.5 rounded" style={{ color: "var(--kf-accent)", ...border }}>
                    <Icon name="star" size={12} />
                    {t("settings.llmRecommended")}
                  </span>
                )}
                <span className="flex items-center gap-0.5 text-xs ml-auto" style={{ color: m.installed ? "var(--kf-accent)" : "var(--kf-text-muted)" }}>
                  {m.installed && <Icon name="check_circle" size={14} />}
                  {state}
                </span>
              </div>
              <div className="text-xs mt-1" style={{ color: "var(--kf-text-muted)" }}>
                {t("settings.llmMeta", { size: formatGb(m.size), ram: m.minRamGb, license: m.license })}
              </div>
              {!m.ramOk && (
                <div className="flex items-center gap-1 text-xs mt-1" style={{ color: "var(--kf-error)" }}>
                  <Icon name="warning" size={14} />
                  {t("settings.llmRamShort", { ram: m.minRamGb })}
                </div>
              )}
              {downloading && (
                <div className="mt-2">
                  <div className="h-1.5 rounded overflow-hidden" style={{ backgroundColor: "var(--kf-bg-secondary)" }}>
                    <div
                      className="h-full"
                      style={{ width: `${p ? percent(p.downloaded, p.total) : 0}%`, backgroundColor: "var(--kf-accent)" }}
                      role="progressbar"
                      aria-valuenow={p ? percent(p.downloaded, p.total) : 0}
                      aria-valuemin={0}
                      aria-valuemax={100}
                    />
                  </div>
                  <div className="text-xs mt-1" style={{ color: "var(--kf-text-muted)" }}>
                    {progressText(p, t)}
                  </div>
                </div>
              )}
              {partial && !downloading && (
                <div className="text-xs mt-1" style={{ color: "var(--kf-text-muted)" }}>
                  {t("settings.llmPartial", { done: formatGb(m.partialBytes), total: formatGb(m.size) })}
                </div>
              )}
              {errors[m.id] && (
                <div className="text-xs mt-1 break-words" style={{ color: "var(--kf-error)" }} role="alert">{errors[m.id]}</div>
              )}
              <div className="flex gap-2 mt-2">
                {downloading ? (
                  <button onClick={() => cancel(m.id)} className={btn} style={btnStyle}>
                    <Icon name="close" size={14} />
                    {t("settings.llmCancel")}
                  </button>
                ) : (
                  !m.installed && (
                    <button onClick={() => void download(m.id)} disabled={otherBusy} className={btn} style={btnStyle}>
                      <Icon name="download" size={14} />
                      {partial ? t("settings.llmResume") : t("settings.llmDownload")}
                    </button>
                  )
                )}
                {(m.installed || partial) && !downloading && (
                  <button onClick={() => void remove(m)} className={btn} style={{ ...btnStyle, color: "var(--kf-error)" }}>
                    <Icon name="delete" size={14} />
                    {t("settings.llmDelete")}
                  </button>
                )}
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
