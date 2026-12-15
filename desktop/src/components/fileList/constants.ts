// FileList で共有する定数・型。
export const IMAGE_EXTS = new Set([
  "jpg", "jpeg", "png", "gif", "webp", "svg", "bmp", "tiff", "ico", "avif",
]);

export type OptionalCol = "size" | "modified" | "created" | "ext" | "type" | "permissions" | "git" | "tags";
export const ALL_OPTIONAL_COLS: readonly OptionalCol[] = ["size", "modified", "created", "ext", "type", "permissions", "git", "tags"];
/** 既定の列幅 */
// 更新日・作成日時は "2026/12/15" のような絶対日付が省略されずに収まる幅を既定にする
export const DEFAULT_COL_WIDTHS: Record<OptionalCol, number> = { size: 76, modified: 110, created: 110, ext: 48, type: 48, permissions: 84, git: 44, tags: 120 };
/** ペインが狭いときに畳む順（先頭ほど先に消える） */
export const COL_DROP_ORDER: readonly OptionalCol[] = ["tags", "git", "permissions", "created", "type", "ext", "modified", "size"];
