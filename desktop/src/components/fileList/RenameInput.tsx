import { useTranslation } from "react-i18next";
import Icon from "../common/Icon";

type Props = {
  value: string;
  onChange: (value: string) => void;
  /** viaKeyboard: Enter なら true、フォーカスが外れた確定なら false。 */
  onCommit: (viaKeyboard: boolean) => void;
  onCancel: () => void;
  isSelected: boolean;
  showCancel?: boolean;
  /** 周りの名前表示に合わせた文字サイズ。 */
  textClassName?: string;
  className?: string;
  style?: React.CSSProperties;
};

const stop = (e: React.SyntheticEvent) => e.stopPropagation();

/**
 * 一覧内でのリネーム入力欄。詳細表示の行とタイル表示で同じ操作感にするため共有する。
 *
 * クリックや右クリックは外へ伝えない。タイルの「開く」「コンテキストメニュー」が
 * 文字の選択操作に反応してしまうため。
 */
export default function RenameInput({ value, onChange, onCommit, onCancel, isSelected, showCancel = true, textClassName = "text-xs", className, style }: Props) {
  const { t } = useTranslation();
  return (
    <div
      className={className}
      style={style}
      onClick={stop}
      onDoubleClick={stop}
      onMouseDown={stop}
      onContextMenu={stop}
    >
      <input
        className={`${textClassName} bg-transparent border-b outline-none flex-1 min-w-0 w-full select-text`}
        style={{
          color: isSelected ? "var(--kf-sel-fg)" : "var(--kf-text-primary)",
          borderColor: "var(--kf-accent)",
          textAlign: "inherit",
        }}
        value={value}
        autoFocus
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          // IME の変換確定・取り消しの Enter / Escape はリネームの操作にしない。
          // WebKit は確定の keydown で isComposing が false になるため keyCode も見る。
          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
          if (e.key === "Enter") onCommit(true);
          if (e.key === "Escape") {
            e.preventDefault();
            onCancel();
          }
        }}
        onBlur={() => onCommit(false)}
      />
      {showCancel && (
        <button
          title={t("fileList.cancelEscape")}
          className="shrink-0 opacity-50 hover:opacity-100 flex items-center"
          onMouseDown={(e) => {
            // blur（＝確定）が先に走らないようにする
            e.preventDefault();
            e.stopPropagation();
            onCancel();
          }}
        >
          <Icon name="close" size={12} />
        </button>
      )}
    </div>
  );
}
