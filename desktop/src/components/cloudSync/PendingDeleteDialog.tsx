import { useTranslation } from "react-i18next";
import { useModal } from "../../hooks/useModal";
import Icon from "../common/Icon";

type Props = {
  name: string;
  paths: string[];
  /** 「クラウドに残す」を選ぶと次回の同期でダウンロードされるか。 */
  redownloads: boolean;
  /** 実行中の操作。終わるまで閉じさせない（止まったと思われないように）。 */
  busy: "delete" | "keep" | null;
  onDelete: () => void;
  onKeep: () => void;
  onLater: () => void;
};

const buttonStyle = { border: "1px solid var(--kf-border)", color: "var(--kf-text-primary)" };

/** ローカルで削除したファイルを、クラウドからも削除するかの確認。 */
export default function PendingDeleteDialog({ name, paths, redownloads, busy, onDelete, onKeep, onLater }: Props) {
  const { t } = useTranslation();
  const dialogRef = useModal<HTMLDivElement>({ onClose: busy ? undefined : onLater });

  return (
    <div className="kf-backdrop fixed inset-0 z-50 flex items-center justify-center">
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={t("cloudSync.pendingTitle")}
        tabIndex={-1}
        className="flex flex-col gap-2 rounded-lg shadow-xl p-4 text-xs w-[480px] max-w-[90vw] max-h-[80vh]"
        style={{ backgroundColor: "var(--kf-bg-primary)", border: "1px solid var(--kf-border)", color: "var(--kf-text-primary)" }}
      >
        <div className="flex items-center gap-2 font-semibold">
          <Icon name="warning" size={14} style={{ color: "var(--kf-warning)" }} />
          <span className="flex-1 truncate">{t("cloudSync.pendingTitle")} - {name}</span>
        </div>
        <p>{t("cloudSync.pendingBody")}</p>
        <ul className="overflow-y-auto min-h-0 rounded px-2 py-1" style={{ border: "1px solid var(--kf-border-soft)" }}>
          {paths.map((p) => <li key={p} className="break-all">{p}</li>)}
        </ul>
        <p style={{ color: "var(--kf-text-muted)" }}>
          {t(redownloads ? "cloudSync.pendingKeepDownload" : "cloudSync.pendingKeepStay")}
        </p>
        {/* 「あとで決める」を先頭に置き、初期フォーカスにする（Enter で削除されないように） */}
        <div className="flex justify-end gap-2">
          <button onClick={onLater} disabled={!!busy} className="rounded px-3 py-1 hover:opacity-80 disabled:opacity-40" style={buttonStyle}>
            {t("cloudSync.pendingLater")}
          </button>
          <button onClick={onKeep} disabled={!!busy} className="rounded px-3 py-1 hover:opacity-80 disabled:opacity-40" style={buttonStyle}>
            {t("cloudSync.pendingKeep")}
          </button>
          <button
            onClick={onDelete}
            disabled={!!busy}
            className="rounded px-3 py-1 hover:opacity-80 disabled:opacity-40"
            style={{ backgroundColor: "#dc2626", color: "#fff" }}
          >
            {t(busy === "delete" ? "cloudSync.pendingDeleting" : "cloudSync.pendingDelete")}
          </button>
        </div>
      </div>
    </div>
  );
}
