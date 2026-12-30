import { confirmDialog } from "../../../lib/confirmDialog";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { downloadDir } from "@tauri-apps/api/path";
import { open } from "@tauri-apps/plugin-dialog";
import Icon from "../../common/Icon";
import LocalModelSection from "./LocalModelSection";

type AiSettings = { mcpEnabled: boolean; allowedFolders: string[]; mcpAllowContent: boolean };

const border = { border: "1px solid var(--kf-border)" };

export default function AiSettingsTab() {
  const { t } = useTranslation();
  const [settings, setSettings] = useState<AiSettings | null>(null);
  const [downloads, setDownloads] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [saving, setSaving] = useState(false);
  // 保存待ちの間に別の変更が来ても、最新の設定を土台にする
  const mcpRef = useRef<HTMLDivElement>(null);
  const latestRef = useRef<AiSettings | null>(null);
  const savingRef = useRef(false);

  useEffect(() => {
    invoke<AiSettings>("load_ai_settings")
      .then((s) => {
        latestRef.current = s;
        setSettings(s);
      })
      .catch((e) => setError(String(e)));
    downloadDir().then(setDownloads).catch(() => setDownloads(null));
  }, []);

  /** 最新の設定に `change` を当てて保存する。保存中は受け付けない。 */
  const update = async (change: (cur: AiSettings) => AiSettings) => {
    const cur = latestRef.current;
    if (!cur || savingRef.current) return;
    const next = change(cur);
    savingRef.current = true;
    setSaving(true);
    setError(null);
    try {
      await invoke("save_ai_settings", { settings: next });
      latestRef.current = next;
      setSettings(next);
    } catch (e) {
      setError(String(e));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };

  if (!settings) {
    return <div className="flex-1 p-6 text-xs" style={{ color: "var(--kf-text-muted)" }}>{error ?? ""}</div>;
  }

  const toggleEnabled = async () => {
    const enable = !settings.mcpEnabled;
    if (enable && !(await confirmDialog({ message: t("settings.aiEnableConfirm") }))) return;
    void update((cur) => ({ ...cur, mcpEnabled: enable }));
  };

  const toggleAllowContent = async () => {
    const allow = !settings.mcpAllowContent;
    if (allow && !(await confirmDialog({ message: t("settings.aiContentConfirm") }))) return;
    void update((cur) => ({ ...cur, mcpAllowContent: allow }));
  };

  const addFolder = (path: string) => {
    void update((cur) =>
      cur.allowedFolders.includes(path) ? cur : { ...cur, allowedFolders: [...cur.allowedFolders, path] },
    );
  };

  const pickFolder = async () => {
    try {
      const selected = await open({ directory: true, multiple: false });
      if (typeof selected === "string") addFolder(selected);
    } catch (e) {
      setError(String(e));
    }
  };

  const copySnippet = async () => {
    try {
      const snippet = await invoke<string>("organize_mcp_config_snippet");
      await navigator.clipboard.writeText(snippet);
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    } catch (e) {
      setError(String(e));
    }
  };

  const suggestDownloads =
    downloads !== null && settings.allowedFolders.length === 0;

  return (
    <div className="flex-1 overflow-y-auto p-6 flex flex-col gap-6">
      {error && <div className="text-xs" style={{ color: "var(--kf-error)" }}>{error}</div>}

      <LocalModelSection onGoToMcp={() => mcpRef.current?.scrollIntoView({ behavior: "smooth", block: "start" })} />

      {/* MCP スイッチ */}
      <div ref={mcpRef}>
        <label className="flex items-center gap-2 cursor-pointer">
          <input type="checkbox" checked={settings.mcpEnabled} onChange={toggleEnabled} disabled={saving} />
          <span className="font-semibold" style={{ color: "var(--kf-text-primary)" }}>{t("settings.aiMcpEnable")}</span>
        </label>
        <p className="text-xs mt-1" style={{ color: "var(--kf-text-muted)" }}>{t("settings.aiMcpEnableDesc")}</p>
        <label className={`flex items-center gap-2 mt-3 ${settings.mcpEnabled ? "cursor-pointer" : "opacity-50"}`}>
          <input
            type="checkbox"
            checked={settings.mcpAllowContent}
            onChange={toggleAllowContent}
            disabled={saving || !settings.mcpEnabled}
          />
          <span className="font-semibold" style={{ color: "var(--kf-text-primary)" }}>{t("settings.aiAllowContent")}</span>
        </label>
        <p className="text-xs mt-1" style={{ color: "var(--kf-text-muted)" }}>{t("settings.aiAllowContentDesc")}</p>
        <p className="text-xs mt-1" style={{ color: "var(--kf-text-muted)" }}>{t("settings.aiReconnectNote")}</p>
      </div>

      {/* 許可フォルダ */}
      <div>
        <div className="font-semibold mb-1" style={{ color: "var(--kf-text-primary)" }}>{t("settings.aiAllowedFolders")}</div>
        <p className="text-xs mb-2" style={{ color: "var(--kf-text-muted)" }}>{t("settings.aiAllowedFoldersDesc")}</p>
        {settings.mcpEnabled && settings.allowedFolders.length === 0 && (
          <p className="text-xs mb-2" style={{ color: "var(--kf-error)" }}>{t("settings.aiNoAllowedFolders")}</p>
        )}
        <ul className="flex flex-col gap-1 mb-2">
          {settings.allowedFolders.map((f) => (
            <li key={f} className="flex items-center gap-1.5 rounded px-2 py-1" style={{ ...border, backgroundColor: "var(--kf-bg-primary)" }}>
              <span className="flex-1 min-w-0 truncate text-xs font-mono" style={{ color: "var(--kf-text-primary)" }} title={f}>{f}</span>
              <button
                onClick={() => void update((cur) => ({ ...cur, allowedFolders: cur.allowedFolders.filter((x) => x !== f) }))}
                disabled={saving}
                className="flex items-center hover:opacity-80 disabled:opacity-40"
                style={{ color: "var(--kf-error)" }}
                title={t("settings.aiRemoveFolder")}
                aria-label={t("settings.aiRemoveFolder")}
              >
                <Icon name="delete" size={14} />
              </button>
            </li>
          ))}
        </ul>
        <div className="flex flex-wrap items-center gap-2">
          <button
            onClick={() => void pickFolder()}
            disabled={saving}
            className="flex items-center gap-1 px-3 py-1.5 rounded text-xs hover:opacity-80 disabled:opacity-40"
            style={{ ...border, color: "var(--kf-text-secondary)", backgroundColor: "var(--kf-bg-secondary)" }}
          >
            <Icon name="create_new_folder" size={14} />
            {t("settings.aiAddFolder")}
          </button>
          {suggestDownloads && (
            <button
              onClick={() => addFolder(downloads!)}
              disabled={saving}
              className="flex items-center gap-1 px-3 py-1.5 rounded text-xs hover:opacity-80 disabled:opacity-40"
              style={{ ...border, color: "var(--kf-accent)", backgroundColor: "var(--kf-bg-secondary)" }}
              title={downloads!}
            >
              <Icon name="download" size={14} />
              {t("settings.aiAddDownloads")}
            </button>
          )}
        </div>
      </div>

      {/* 接続設定 */}
      <div>
        <div className="font-semibold mb-1" style={{ color: "var(--kf-text-primary)" }}>{t("settings.aiConnect")}</div>
        <button
          onClick={() => void copySnippet()}
          className="flex items-center gap-1 px-3 py-1.5 rounded text-xs hover:opacity-80"
          style={{ ...border, color: "var(--kf-text-secondary)", backgroundColor: "var(--kf-bg-secondary)" }}
        >
          <Icon name={copied ? "check" : "content_copy"} size={14} />
          {copied ? t("settings.aiCopied") : t("settings.aiCopyConfig")}
        </button>
        <ul className="text-xs mt-3 flex flex-col gap-1 list-disc pl-5" style={{ color: "var(--kf-text-muted)" }}>
          <li>{t("settings.aiHintClaudeDesktop")}</li>
          <li>{t("settings.aiHintClaudeCode")}</li>
          <li>{t("settings.aiHintChatGpt")}</li>
          <li>{t("settings.aiHintBrowser")}</li>
        </ul>
      </div>
    </div>
  );
}
