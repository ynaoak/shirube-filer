/**
 * パスに紐づくメタデータ（タグ・カラーラベル）を、移動/リネームに追従させるための
 * 純粋なパス書き換えロジック。
 *
 * タグもカラーラベルも「絶対パス → 値」のマップで保存しているため、ファイルを
 * 移動・リネームすると参照先が消えて設定が失われる。フォルダを移動した場合は
 * その配下すべてが動くので、子孫も一緒に付け替える必要がある。
 */

/** パス区切り（Windows のバックスラッシュも受け付ける）。 */
function isSep(ch: string | undefined): boolean {
  return ch === "/" || ch === "\\";
}

/**
 * `path` が `base` 自身、またはその配下かどうか。
 *
 * 前方一致だけで判定すると "/a/foo" に対して "/a/foobar" まで巻き込むため、
 * 直後が区切り文字であることを必ず確認する。
 */
export function isPathOrDescendant(path: string, base: string): boolean {
  if (path === base) return true;
  return path.startsWith(base) && isSep(path[base.length]);
}

/**
 * `path` が `from`（自身または配下）なら `to` 側へ読み替えた新しいパスを返す。
 * 対象外ならそのまま返す。
 */
export function remapPath(path: string, from: string, to: string): string {
  if (path === from) return to;
  if (isPathOrDescendant(path, from)) return to + path.slice(from.length);
  return path;
}

/**
 * `path → 値` のマップを移動/リネームに追従させた新しいマップを返す。
 * 変化が無ければ同一参照を返す（不要な再レンダー・保存を避けるため）。
 *
 * 移動先に既存の値があった場合は「移動してきた側」を優先する
 * （上書き移動でファイル自体が置き換わっているため）。
 */
export function remapPathMap<T>(
  map: Record<string, T>,
  from: string,
  to: string
): Record<string, T> {
  if (from === to) return map;

  const moved: Array<[string, T]> = [];
  const kept: Array<[string, T]> = [];
  for (const [p, value] of Object.entries(map)) {
    const next = remapPath(p, from, to);
    if (next === p) kept.push([p, value]);
    else moved.push([next, value]);
  }
  if (moved.length === 0) return map;

  const result: Record<string, T> = {};
  for (const [p, value] of kept) result[p] = value;
  // 移動側を後に入れて、衝突時は移動してきた値で上書きする。
  for (const [p, value] of moved) result[p] = value;
  return result;
}

/**
 * 削除されたパス（と、フォルダなら配下すべて）の項目をマップから取り除く。
 * 変化が無ければ同一参照を返す。
 */
export function removePathsFromMap<T>(
  map: Record<string, T>,
  paths: string[]
): Record<string, T> {
  if (paths.length === 0) return map;

  const result: Record<string, T> = {};
  let removed = false;
  for (const [p, value] of Object.entries(map)) {
    if (paths.some((base) => isPathOrDescendant(p, base))) {
      removed = true;
      continue;
    }
    result[p] = value;
  }
  return removed ? result : map;
}

/** `isPathOrDescendant` と同じだが、"/" や "C:\\" のように区切りで終わる root も扱える。 */
function isInside(path: string, root: string): boolean {
  return path === root || isPathOrDescendant(path, root.replace(/[\\/]+$/, ""));
}

/**
 * リネーム後の項目の name と extension を、新しい path に合わせる。
 * 拡張子はバックエンド（Rust の `Path::extension`）と同じ規則にする:
 * 先頭のドットは拡張子の区切りにしない・大文字小文字は保つ・フォルダにも付ける。
 */
export function renamedEntry<T extends { path: string; name: string; extension: string | null }>(entry: T): T {
  const name = entry.path.split(/[\\/]/).pop() ?? entry.path;
  const dot = name.lastIndexOf(".");
  return { ...entry, name, extension: dot > 0 ? name.slice(dot + 1) : null };
}

/**
 * 検索結果を移動/リネームに追従させる。変化が無ければ同一参照を返す。
 *
 * 検索ルートの外へ出た項目は外す。移動先に元からあった項目（上書きされた側）も外すが、
 * 内容検索は 1 ファイルに複数の一致があるので、移動してきた項目同士はまとめない。
 *
 * @param patch 移動・リネームされた本人（配下は含まない）の表示情報を直す
 */
export function remapSearchResults<T extends { path: string }>(
  items: T[],
  from: string,
  to: string,
  root: string,
  patch?: (moved: T) => T
): T[] {
  if (from === to) return items;
  const next = items.map((item) => {
    const path = remapPath(item.path, from, to);
    if (path === item.path) return item;
    const moved = { ...item, path };
    return item.path === from && patch ? patch(moved) : moved;
  });
  const movedPaths = new Set(next.filter((item, i) => item !== items[i]).map((item) => item.path));
  if (movedPaths.size === 0) return items;
  return next.filter((item, i) =>
    item === items[i] ? !movedPaths.has(item.path) : isInside(item.path, root)
  );
}

/** 削除されたパス（と配下）を検索結果から外す。変化が無ければ同一参照を返す。 */
export function removeSearchResults<T extends { path: string }>(items: T[], paths: string[]): T[] {
  const next = items.filter((item) => !paths.some((base) => isPathOrDescendant(item.path, base)));
  return next.length === items.length ? items : next;
}

/**
 * 一覧の各項目が持つパス（`key`）を移動/リネームに追従させる。空のままの項目は触らない。
 * 変化が無ければ同一参照を返す。
 */
export function remapPathField<K extends string, T extends Record<K, string>>(
  items: T[],
  key: K,
  from: string,
  to: string
): T[] {
  let changed = false;
  const next = items.map((item) => {
    const path = item[key] && remapPath(item[key], from, to);
    if (path === item[key]) return item;
    changed = true;
    return { ...item, [key]: path };
  });
  return changed ? next : items;
}

/** 読み込んだ内容が「パス → 値」の形でなければ例外にする（その内容は上書きしない）。 */
export function asPathMap<T extends object>(value: unknown, source: string): T {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error(`${source}: unexpected data`);
  return value as T;
}
