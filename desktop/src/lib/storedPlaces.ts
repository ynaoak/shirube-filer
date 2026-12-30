/**
 * 「最近開いた場所」とホームの場所の保存、および移動/リネームへの追従。
 *
 * どちらも絶対パスを localStorage に持つので、付け替えないと古いパスを開こうとする。
 * 削除では消さない（ゴミ箱から戻せるため。ブックマークと同じ扱い）。
 */
import { remapTabPath } from "./tabPath";

const RECENT_KEY = "kf-recent-paths";
const HOME_KEY = "kf-home-path";

/** 移動/リネームに追従させる。変化が無ければ同一参照を返す。重複は新しい側（先頭側）を残す。 */
export function remapRecentPaths(list: string[], from: string, to: string): string[] {
  const next = list.map((p) => remapTabPath(p, from, to));
  return next.every((p, i) => p === list[i]) ? list : [...new Set(next)];
}

/** 壊れた値は空として扱う（移動では書き換えないので、保存値はそのまま残る）。 */
export function loadRecentPaths(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(RECENT_KEY) ?? "[]");
    return Array.isArray(value) && value.every((p) => typeof p === "string") ? value : [];
  } catch {
    return [];
  }
}

function write(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    // 保存できない環境では記憶されないだけにする
  }
}

export const saveRecentPaths = (paths: string[]) => write(RECENT_KEY, JSON.stringify(paths));

/** 未設定は ""。 */
export function loadHomePath(): string {
  try {
    return localStorage.getItem(HOME_KEY) ?? "";
  } catch {
    return "";
  }
}

export const saveHomePath = (path: string) => write(HOME_KEY, path);

export const PLACE_KEYS = { recent: RECENT_KEY, home: HOME_KEY };

/** 他のウィンドウが localStorage を書き換えたら呼ぶ（反映が移動の通知より遅れることがある）。 */
export function onStorageChange(matches: (key: string) => boolean, handler: () => void): () => void {
  const listener = (e: StorageEvent) => {
    if (e.key && matches(e.key)) handler();
  };
  window.addEventListener("storage", listener);
  return () => window.removeEventListener("storage", listener);
}

export function movePlaces(from: string, to: string): void {
  const recent = loadRecentPaths();
  const nextRecent = remapRecentPaths(recent, from, to);
  if (nextRecent !== recent) saveRecentPaths(nextRecent);

  const home = loadHomePath();
  const nextHome = home && remapTabPath(home, from, to);
  if (nextHome !== home) saveHomePath(nextHome);
}
