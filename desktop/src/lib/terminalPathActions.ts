import { invoke } from "@tauri-apps/api/core";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { APP_EVENTS } from "./appEvents";
import { genId } from "../store/layoutStore";
import { openTabInNewWindow } from "./tearoff";
import { parentPath, pathTitle } from "./terminalPathLinks";

/** ターミナルのパスリンクに対する操作。フォルダはそのもの、ファイルは親フォルダを開く。 */

export function openPathInNewTab(path: string, isDir: boolean) {
  const folder = isDir ? path : parentPath(path);
  window.dispatchEvent(
    new CustomEvent(APP_EVENTS.OPEN_PATH_IN_NEW_TAB, {
      detail: { path: folder, selectPath: isDir ? undefined : path },
    })
  );
}

export function openPathInNewWindow(path: string, isDir: boolean) {
  const folder = isDir ? path : parentPath(path);
  return openTabInNewWindow({
    id: genId(),
    paneType: "file",
    title: pathTitle(folder),
    path: folder,
    history: [],
    historyIndex: 0,
  });
}

export function revealPathInExplorer(path: string) {
  return revealItemInDir(path).catch(() => {});
}

// ── 実在確認（短時間キャッシュ） ─────────────────────────────

type Kind = { isDir: boolean } | null;
const CACHE_TTL_MS = 5000;
const CACHE_MAX = 500;
const kindCache = new Map<string, { at: number; kind: Promise<Kind> }>();

/** パスが実在するか調べる。マウス移動のたびに invoke しないよう短時間だけ覚える。 */
export function statPath(path: string): Promise<Kind> {
  const now = Date.now();
  const hit = kindCache.get(path);
  if (hit && now - hit.at < CACHE_TTL_MS) return hit.kind;
  if (kindCache.size >= CACHE_MAX) kindCache.clear();
  const kind = invoke<{ isDir: boolean }>("get_file_metadata", { path })
    .then((m) => ({ isDir: !!m.isDir }))
    .catch(() => null);
  kindCache.set(path, { at: now, kind });
  return kind;
}

let homePromise: Promise<string | null> | null = null;
/** ホームディレクトリ（`~` の展開用）。一度だけ取得する。 */
export function getHomeDir(): Promise<string | null> {
  homePromise ??= invoke<string>("get_home_dir").catch(() => null);
  return homePromise;
}
