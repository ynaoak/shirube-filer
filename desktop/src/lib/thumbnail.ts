import { invoke } from "@tauri-apps/api/core";
import { isArchivePath } from "./archive";
import { isMtpPath } from "./mtp";
import { APP_EVENTS } from "./appEvents";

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

/** Rust 側のサムネイル解像度（長辺 px）。2 段で、キャッシュも段ごとに別ファイル。 */
export type ThumbEdge = 256 | 512;

/**
 * タイルの物理ピクセル数（tilePx × devicePixelRatio）から必要な段を選ぶ。
 * 256 を超えるなら 512 段。256 段のままだと HiDPI の大きいタイルでぼやける。
 */
export function thumbnailEdgeFor(tilePx: number, dpr: number): ThumbEdge {
  return tilePx * dpr > 256 ? 512 : 256;
}

// 挿入順の Map。in-flight の Promise も結果もここで共有する。
const memo = new Map<string, Promise<string | null>>();
// 解決済みの結果（成功したパスのみ）。同期で参照するため Promise とは別に持つ
// （段の切り替え中に、読み込み済みの小さい段を出し続けるのに使う）。
const resolved = new Map<string, string>();

function memoKey(path: string, mtime: number | null, edge: ThumbEdge): string {
  return `${path}\0${mtime}\0${edge}`;
}

function evictOverflow(): void {
  while (memo.size > MEMO_LIMIT) {
    const oldest = memo.keys().next().value;
    if (oldest === undefined) break;
    memo.delete(oldest);
    resolved.delete(oldest);
  }
}

/**
 * メモリ上の重複排除。同じ path+mtime+edge への要求は 1 回の invoke にまとめ、
 * 結果（成功: キャッシュパス / 失敗: null）を保持する。例外は投げない。
 */
export function requestThumbnail(path: string, mtime: number | null, edge: ThumbEdge = 256): Promise<string | null> {
  const key = memoKey(path, mtime, edge);
  const hit = memo.get(key);
  if (hit) return hit;
  const p = invoke<string>("get_thumbnail", { path, edge })
    .then((cachePath) => {
      // 破棄（invalidate / reset）された後に返ってきた古い結果は同期キャッシュに入れない。
      if (memo.get(key) === p) resolved.set(key, cachePath);
      return cachePath as string | null;
    })
    .catch((e) => {
      console.warn("get_thumbnail failed:", path, e);
      return null;
    });
  memo.set(key, p);
  evictOverflow();
  return p;
}

/** 解決済みのキャッシュパスを同期で返す（未解決・失敗・未要求は null）。 */
export function peekThumbnail(path: string, mtime: number | null, edge: ThumbEdge): string | null {
  return resolved.get(memoKey(path, mtime, edge)) ?? null;
}

/** 1 エントリ分のメモを捨てる（キャッシュファイルが消えていた場合の自己修復用）。 */
export function dropThumbnailMemo(path: string, mtime: number | null, edge: ThumbEdge): void {
  const key = memoKey(path, mtime, edge);
  memo.delete(key);
  resolved.delete(key);
}

/**
 * 指定パスのサムネイルを全 mtime・全段ぶんメモから捨て、表示中の Thumbnail に再要求させる。
 * Rust 側のキャッシュファイル削除（refresh_thumbnails）の後に呼ぶ。
 */
export function invalidateThumbnails(paths: string[]): void {
  const targets = new Set(paths);
  for (const key of [...memo.keys()]) {
    if (targets.has(key.split("\0")[0])) {
      memo.delete(key);
      resolved.delete(key);
    }
  }
  window.dispatchEvent(new CustomEvent(APP_EVENTS.THUMBNAILS_INVALIDATED, { detail: { paths } }));
}

/** テスト用 / キャッシュ削除後にメモリキャッシュを捨てる */
export function resetThumbnailMemo(): void {
  memo.clear();
  resolved.clear();
}
