import { invoke } from "@tauri-apps/api/core";
import { isArchivePath } from "./archive";
import { isMtpPath } from "./mtp";

/** Rust 側でサムネイルを生成する拡張子。svg（ベクタ）と avif（デコーダ非搭載）は対象外で直接表示する。 */
export const THUMB_EXTS: ReadonlySet<string> = new Set([
  "jpg", "jpeg", "png", "gif", "webp", "bmp", "tiff", "tif", "ico",
]);

/** メモリ上に保持する結果の上限件数。超えたら古いものから捨てる。 */
const MEMO_LIMIT = 2000;

export function canThumbnail(entry: { isDir: boolean; path: string; extension: string | null }): boolean {
  if (entry.isDir) return false;
  const ext = (entry.extension ?? "").toLowerCase();
  return THUMB_EXTS.has(ext) && !isArchivePath(entry.path) && !isMtpPath(entry.path);
}

// 挿入順の Map。in-flight の Promise も結果もここで共有する。
const memo = new Map<string, Promise<string | null>>();

/**
 * メモリ上の重複排除。同じ path+mtime への要求は 1 回の invoke にまとめ、
 * 結果（成功: キャッシュパス / 失敗: null）を保持する。例外は投げない。
 */
export function requestThumbnail(path: string, mtime: number | null): Promise<string | null> {
  const key = `${path}\0${mtime}`;
  const hit = memo.get(key);
  if (hit) return hit;
  const p = invoke<string>("get_thumbnail", { path })
    .then((cachePath) => cachePath as string | null)
    .catch((e) => {
      console.warn("get_thumbnail failed:", path, e);
      return null;
    });
  memo.set(key, p);
  while (memo.size > MEMO_LIMIT) {
    const oldest = memo.keys().next().value;
    if (oldest === undefined) break;
    memo.delete(oldest);
  }
  return p;
}

/** テスト用 / キャッシュ削除後にメモリキャッシュを捨てる */
export function resetThumbnailMemo(): void {
  memo.clear();
}
