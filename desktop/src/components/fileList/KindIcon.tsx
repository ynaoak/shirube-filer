import type { CSSProperties } from "react";
import Icon from "../common/Icon";
import { useEmbeddedIcon } from "../../lib/embeddedIcons";
import { useUiSettings } from "../../store/uiSettingsStore";
import { KIND_SAMPLE_ENTRIES, type FileIconKind } from "./fileIconSpec";
import DimensionalIcon from "./DimensionalIcon";

/** OS シェルから取得したアイコン画像。 */
export function SystemIconImg({ src, size = 16 }: { src: string; size?: number }) {
  return (
    <img
      src={src}
      alt=""
      aria-hidden
      draggable={false}
      width={size}
      height={size}
      style={{ width: size, height: size, objectFit: "contain", flexShrink: 0, pointerEvents: "none" }}
    />
  );
}

type Props = {
  kind: FileIconKind;
  /** 内蔵（フラット）のときの Material Symbols 名。 */
  name: string;
  size: number;
  /** 内蔵（フラット）のときだけ適用する。他のセットは固有の色を持つ。 */
  style?: CSSProperties;
};

// ファイル一覧の行以外で「種類」を表すアイコン。設定「アイコンセット」に追従する。
export default function KindIcon({ kind, name, size, style }: Props) {
  const [{ iconSet }] = useUiSettings();
  const system = useEmbeddedIcon(KIND_SAMPLE_ENTRIES[kind], iconSet === "system");
  if (system) return <SystemIconImg src={system} size={size} />;
  if (iconSet === "dimensional") return <DimensionalIcon kind={kind} size={size} />;
  return <Icon name={name} size={size} style={style} />;
}
