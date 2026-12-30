import { useTranslation } from "react-i18next";
import Icon from "./Icon";

export type ConfirmOptions = {
  message: string;
  title?: string;
  confirmLabel?: string;
  /** 元に戻しにくい操作。キャンセルに初期フォーカスを置く。 */
  danger?: boolean;
};

/** confirmDialog() が表示する本体。キー操作とフォーカスは呼び出し側が扱う。 */
export default function ConfirmDialog({
  message, title, confirmLabel, danger, onResult,
}: ConfirmOptions & { onResult: (ok: boolean) => void }) {
  const { t } = useTranslation();
  const heading = title ?? t("confirmDialog.title");
  const plain = { border: "1px solid var(--kf-border)", color: "var(--kf-text-primary)" };

  return (
    <div
      className="kf-backdrop fixed inset-0 flex items-center justify-center"
      // ほかのモーダルより手前に出す
      style={{ zIndex: 100000 }}
      onClick={(e) => { if (e.target === e.currentTarget) onResult(false); }}
    >
      <div
        role="alertdialog"
        aria-modal="true"
        aria-label={heading}
        className="flex flex-col gap-3 rounded-lg shadow-xl p-4 text-xs w-[420px] max-w-[90vw] max-h-[80vh]"
        style={{ backgroundColor: "var(--kf-bg-primary)", border: "1px solid var(--kf-border)", color: "var(--kf-text-primary)" }}
      >
        <div className="flex items-center gap-2 font-semibold">
          <Icon
            name={danger ? "warning" : "help"}
            size={14}
            style={{ color: danger ? "var(--kf-warning)" : "var(--kf-accent)" }}
          />
          <span>{heading}</span>
        </div>
        <p className="overflow-y-auto min-h-0 whitespace-pre-wrap break-all">{message}</p>
        <div className="flex justify-end gap-2">
          <button data-confirm-cancel onClick={() => onResult(false)} className="rounded px-3 py-1 hover:opacity-80" style={plain}>
            {t("common.cancel")}
          </button>
          <button
            data-confirm-ok
            onClick={() => onResult(true)}
            className="rounded px-3 py-1 hover:opacity-80"
            style={danger ? { backgroundColor: "#dc2626", color: "#fff" } : { backgroundColor: "var(--kf-accent)", color: "#fff" }}
          >
            {confirmLabel ?? t("common.ok")}
          </button>
        </div>
      </div>
    </div>
  );
}
