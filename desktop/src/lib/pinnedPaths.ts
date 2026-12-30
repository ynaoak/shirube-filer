/**
 * ピン留め（表示フォルダ → 絶対パスの配列）の保存と、移動/リネーム/削除への追従。
 *
 * タグやラベルと違いフォルダごとに分けて保存しているため、パスの書き換えだけでなく
 * 「どのフォルダのレコードに置くか」も付け替える必要がある。
 */
import { isPathOrDescendant, remapPath } from "./pathMetadata";

export type PinRecords = Record<string, string[]>;

export const PIN_KEY_PREFIX = "kf-pinned-";

// read_dir は渡されたパスをそのまま返すので、フォルダ名は末尾の区切りの有無が揺れる。
// "/" だけは残す（ホーム画面のレコード "" と同一視しないため）。
// 後読み (?<=) は古い macOS の WebKit で構文エラーになるので使わない。
const normDir = (p: string) => p.replace(/(.)[\\/]+$/, "$1");

const sameDir = (a: string, b: string) => normDir(a) === normDir(b);

const isInside = (path: string, dir: string) =>
  isPathOrDescendant(path, dir.replace(/[\\/]+$/, ""));

/** 親フォルダ。ルート（"/"・"C:\"）は区切りを残す（currentPath がその形になるため）。 */
function parentDir(path: string): string {
  const at = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  const parent = path.slice(0, at);
  return parent === "" || /^[A-Za-z]:$/.test(parent) ? path.slice(0, at + 1) : parent;
}

/** 移動/リネームに追従させる。変化が無ければ同一参照を返す。 */
export function remapPins(pins: PinRecords, from: string, to: string): PinRecords {
  if (from === to) return pins;
  let changed = false;
  const records = Object.entries(pins).map(([dir, paths]) => {
    const newDir = remapPath(dir, from, to);
    const moves = paths.map((path) => ({ path, next: remapPath(path, from, to) }));
    if (newDir !== dir || moves.some((m) => m.next !== m.path)) changed = true;
    return { dir, newDir, moves };
  });
  if (!changed) return pins;

  const result: PinRecords = {};
  for (const { newDir } of records) result[newDir] = [];
  const keyFor = (dir: string) =>
    dir in result ? dir : Object.keys(result).find((k) => sameDir(k, dir)) ?? dir;

  for (const { dir, newDir, moves } of records) {
    for (const { path, next } of moves) {
      let target = newDir;
      if (next !== path) {
        // 直下の項目は新しい親へ。再帰検索で留めた深い項目は、
        // 検索ルートの中にある限りそのレコードに残す。
        const direct = sameDir(parentDir(path), dir);
        const stays = direct
          ? sameDir(parentDir(next), newDir)
          : isInside(next, newDir);
        if (!stays) target = keyFor(parentDir(next));
      }
      const list = (result[target] ??= []);
      if (!list.includes(next)) list.push(next);
    }
  }
  for (const [dir, paths] of Object.entries(result)) {
    if (paths.length === 0) delete result[dir];
  }
  return result;
}

/** 削除されたパス（と配下）を外す。変化が無ければ同一参照を返す。 */
export function removePins(pins: PinRecords, deleted: string[]): PinRecords {
  const gone = (p: string) => deleted.some((base) => isPathOrDescendant(p, base));
  let changed = false;
  const result: PinRecords = {};
  for (const [dir, paths] of Object.entries(pins)) {
    const kept = gone(dir) ? [] : paths.filter((p) => !gone(p));
    if (gone(dir) || kept.length !== paths.length) changed = true;
    if (kept.length > 0) result[dir] = kept;
  }
  return changed ? result : pins;
}

/** 壊れた値は null（呼び出し側は触らずに残す）。 */
function parsePins(raw: string | null): string[] | null {
  if (raw === null) return [];
  try {
    const value: unknown = JSON.parse(raw);
    return Array.isArray(value) && value.every((p) => typeof p === "string") ? value : null;
  } catch {
    return null;
  }
}

export function loadPins(dir: string): string[] {
  try {
    return parsePins(localStorage.getItem(PIN_KEY_PREFIX + dir)) ?? [];
  } catch {
    return [];
  }
}

export function savePins(dir: string, paths: string[]): void {
  try {
    localStorage.setItem(PIN_KEY_PREFIX + dir, JSON.stringify(paths));
  } catch {
    // 保存できない環境ではピンが残らないだけにする
  }
}

function updateStored(update: (pins: PinRecords) => PinRecords): void {
  try {
    const pins: PinRecords = {};
    const corrupt = new Set<string>();
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (!key?.startsWith(PIN_KEY_PREFIX)) continue;
      const dir = key.slice(PIN_KEY_PREFIX.length);
      const paths = parsePins(localStorage.getItem(key));
      if (paths) pins[dir] = paths;
      else corrupt.add(dir);
    }
    const next = update(pins);
    if (next === pins) return;
    // 書き込みを先にする。容量超過などで失敗しても、移動元のピンは消えずに残る。
    for (const [dir, paths] of Object.entries(next)) {
      const value = JSON.stringify(paths);
      if (!corrupt.has(dir) && value !== JSON.stringify(pins[dir])) {
        localStorage.setItem(PIN_KEY_PREFIX + dir, value);
      }
    }
    for (const dir of Object.keys(pins)) {
      if (!(dir in next)) localStorage.removeItem(PIN_KEY_PREFIX + dir);
    }
  } catch {
    // ピンの付け替えに失敗しても、ファイル操作の後始末は続ける
  }
}

export const movePins = (from: string, to: string) => updateStored((p) => remapPins(p, from, to));

export const forgetPins = (paths: string[]) => updateStored((p) => removePins(p, paths));
