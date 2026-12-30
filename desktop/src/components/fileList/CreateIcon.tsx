import Icon from "../common/Icon";
import KindIcon from "./KindIcon";

const FILLED = '"FILL" 1';

type Props = {
  kind: "dir" | "file";
  size: number;
};

// 新規作成用のアイコン。下地はアイコンセットに従う（内蔵フラットは塗りつぶしのフォルダ/ファイル）。右下に「＋」バッジを重ねる。
// 線画の create_new_folder / note_add は小さいと見分けにくいため、形と色で区別する。
export default function CreateIcon({ kind, size }: Props) {
  const badge = Math.round(size * 0.65);
  return (
    <span className="relative inline-flex shrink-0" style={{ width: size, height: size }} aria-hidden>
      <KindIcon
        kind={kind === "dir" ? "folder" : "text"}
        name={kind === "dir" ? "folder" : "draft"}
        size={size}
        style={{
          color: kind === "dir" ? "var(--kf-create-folder)" : "var(--kf-text-secondary)",
          fontVariationSettings: FILLED,
        }}
      />
      {/* 背後の丸はバッジの縁取り（下地のアイコンと分離する） */}
      <span
        className="absolute flex items-center justify-center rounded-full"
        style={{ right: -3, bottom: -2, width: badge, height: badge, backgroundColor: "var(--kf-bg-secondary)" }}
      >
        <Icon name="add_circle" size={badge} style={{ color: "var(--kf-accent)", fontVariationSettings: FILLED }} />
      </span>
    </span>
  );
}
