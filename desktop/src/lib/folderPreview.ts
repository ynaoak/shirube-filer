import { invoke } from "@tauri-apps/api/core";

/** フォルダ中身プレビューの 1 項目（代表画像以外）。 */
export type FolderPreviewItem = {
  name: string;
  isDir: boolean;
  extension: string | null;
};

/** Rust の get_folder_preview の戻り値。 */
export type FolderPreview = {
  /** 代表画像（名前順で最大 3 枚。無ければ空）。modified は UNIX 秒（サムネイルのメモのキーにそのまま使う）。 */
  covers: { path: string; modified: number | null }[];
  items: FolderPreviewItem[];
  total: number;
  truncated: boolean;
};

/** メモリ上に保持する結果の上限件数。超えたら古いものから捨てる。 */
const MEMO_LIMIT = 1000;

/** 中身プレビューの対象か。フォルダかつ実パス（archive:// / mtp:// などの仮想パスは対象外）。 */
export function canFolderPreview(entry: { isDir: boolean; path: string }): boolean {
  return entry.isDir && !entry.path.includes("://");
}

// 挿入順の Map。in-flight の Promise も結果もここで共有する。
const memo = new Map<string, Promise<FolderPreview | null>>();
// 解決済みの結果（成功のみ）。同期で参照するため Promise とは別に持つ。
const resolved = new Map<string, FolderPreview>();

function memoKey(path: string, mtime: number | null, includeHidden: boolean): string {
  return `${path}\0${mtime}\0${includeHidden ? 1 : 0}`;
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
 * フォルダ中身プレビューの重複排除付き取得。同じ path + フォルダ mtime + includeHidden への
 * 要求は 1 回の invoke にまとめ、結果（成功: プレビュー / 失敗: null）を保持する。例外は投げない。
 */
export function requestFolderPreview(path: string, mtime: number | null, includeHidden: boolean): Promise<FolderPreview | null> {
  const key = memoKey(path, mtime, includeHidden);
  const hit = memo.get(key);
  if (hit) return hit;
  const p = invoke<FolderPreview>("get_folder_preview", { path, includeHidden })
    .then((preview) => {
      // 破棄された後に返ってきた古い結果は同期キャッシュに入れない。
      if (memo.get(key) === p) resolved.set(key, preview);
      return preview as FolderPreview | null;
    })
    .catch((e) => {
      console.warn("get_folder_preview failed:", path, e);
      return null;
    });
  memo.set(key, p);
  evictOverflow();
  return p;
}

/** 解決済みの結果を同期で返す（未解決・失敗・未要求は null）。 */
export function peekFolderPreview(path: string, mtime: number | null, includeHidden: boolean): FolderPreview | null {
  return resolved.get(memoKey(path, mtime, includeHidden)) ?? null;
}

/** 1 フォルダ分のメモを捨てる（代表画像のキャッシュが消えていた場合などの再取得用）。 */
export function dropFolderPreviewMemo(path: string, mtime: number | null, includeHidden: boolean): void {
  const key = memoKey(path, mtime, includeHidden);
  memo.delete(key);
  resolved.delete(key);
}

/** テスト用 / 設定変更時にメモリキャッシュを捨てる */
export function resetFolderPreviewMemo(): void {
  memo.clear();
  resolved.clear();
}
