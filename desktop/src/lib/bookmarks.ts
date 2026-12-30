import { invoke } from "@tauri-apps/api/core";
import { APP_EVENTS } from "./appEvents";
import { withSharedLock } from "./sharedStore";
import { remapPath } from "./pathMetadata";

export type Bookmark = {
  name: string;
  path: string;
  group?: string;
};

const baseName = (p: string) => p.split(/[\\/]/).filter(Boolean).pop() ?? p;

/** 移動/リネームに追従させる。変化が無ければ同一参照を返す。 */
export function remapBookmarks(list: Bookmark[], from: string, to: string): Bookmark[] {
  const moved = new Set<string>();
  const next = list.map((b) => {
    const path = remapPath(b.path, from, to);
    if (path === b.path) return b;
    moved.add(path);
    // 自分で付けた名前は残し、フォルダ名のままのものだけ付け直す
    const name = b.name === baseName(b.path) ? baseName(path) : b.name;
    return { ...b, name, path };
  });
  if (moved.size === 0) return list;
  // 付け替えで同じパスになった分は、先のものを残す
  return next.filter((b, i) => !moved.has(b.path) || next.findIndex((o) => o.path === b.path) === i);
}

// ── 保存 ──────────────────────────────────────────────────────────────────
// 「読み込み → 書き換え → 保存」が重なると後勝ちで変更が消えるので、順番に実行する。
let tail: Promise<unknown> = Promise.resolve();

function enqueue<T>(job: () => Promise<T>): Promise<T> {
  // 他のウィンドウの読み書きとも重ならないようにする
  const result = tail.then(() => withSharedLock("kf-bookmarks", job));
  tail = result.catch(() => {});
  return result;
}

/** 順番待ちの移動。一括リネームでは続けて届くので、1 回の読み書きにまとめる。 */
let waiting: { moves: [string, string][]; done: Promise<void> } | null = null;

/** 読み込みに失敗したときは何も保存しない（例外になる）。 */
async function apply(update: (list: Bookmark[]) => Bookmark[]): Promise<boolean> {
  const list = await invoke<Bookmark[]>("load_bookmarks");
  if (!Array.isArray(list)) throw new Error("load_bookmarks: unexpected data");
  const next = update(list);
  if (next === list) return false;
  await invoke("save_bookmarks", { bookmarks: next });
  window.dispatchEvent(new CustomEvent(APP_EVENTS.BOOKMARKS_CHANGED));
  return true;
}

/** 保存済みの最新の一覧に変更を適用する。変更が無ければ同じ配列を返すこと。 */
export function updateBookmarks(update: (list: Bookmark[]) => Bookmark[]): Promise<boolean> {
  // これより後の移動は、この変更より先に適用してはいけない
  waiting = null;
  return enqueue(() => apply(update));
}

/** ブックマークを移動/リネームに追従させる。 */
export function moveBookmarks(from: string, to: string): Promise<void> {
  if (waiting) {
    waiting.moves.push([from, to]);
    return waiting.done;
  }
  const moves: [string, string][] = [[from, to]];
  const done = enqueue(async () => {
    if (waiting?.moves === moves) waiting = null;
    await apply((list) => moves.reduce((l, [f, t]) => remapBookmarks(l, f, t), list));
  }).catch((e) => console.error("[moveBookmarks]", e));
  waiting = { moves, done };
  return done;
}

/**
 * Add a folder path to the favorites (bookmarks) list at the backend level,
 * so it works whether or not the BookmarkPanel is currently mounted.
 *
 * Returns "added" when a new entry was saved, or "exists" when the path was
 * already bookmarked. Dispatches BOOKMARKS_CHANGED on success so an open
 * BookmarkPanel can reload.
 */
export async function addBookmark(path: string): Promise<"added" | "exists"> {
  if (!path) return "exists";
  const added = await updateBookmarks((list) =>
    list.some((b) => b.path === path)
      ? list
      : [...list, { name: path.split(/[\\/]/).pop() || path, path }]
  );
  return added ? "added" : "exists";
}
