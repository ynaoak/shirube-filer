import { isMtpPath } from "./mtp";

/**
 * アーカイブ仮想フォルダ関連のフロントヘルパー。
 *
 * 圧縮ファイル（zip / tar 系 / 7z）の中身を、解凍せずに通常のファイル一覧タブで
 * 閲覧するため、`archive://<アーカイブの絶対パス>!/<内側パス>` という仮想パスで
 * 扱う。閲覧（read_dir）とプレビュー（read_text_file 等）は Rust 側が透過的に
 * 受け付けるが、ディスク上に実体が無いため書き込み系（削除・リネーム・貼り付け等）
 * は MTP と同様に無効化し、中身は「取り出し」で利用する。
 *
 * 仮想パスの形式:
 *  - 区切りは最初の "!/"。左がディスク上のアーカイブファイル、右が内側パス。
 *  - 内側は "/" 区切り・先頭スラッシュ無し。ルートは空（`archive://C:\x\a.zip!/`）。
 *
 * ここの関数はすべて純関数（IPC を呼ばない）。get_parent_dir 等の Rust コマンドは
 * 仮想パスを受け付けないため、親やパンくずの計算はフロントで完結させる。
 */

export const ARCHIVE_PREFIX = "archive://";

/** 区切り（アーカイブファイルと内側パスの境界）。 */
const INNER_SEP = "!/";

export function isArchivePath(p: string): boolean {
  return p.startsWith(ARCHIVE_PREFIX);
}

/** 端末（MTP）・アーカイブ内など、書き込みできない仮想パスか。 */
export function isReadOnlyVirtualPath(p: string): boolean {
  return isMtpPath(p) || isArchivePath(p);
}

/** 仮想パスの分解結果。inner は末尾スラッシュ無し、ルートは ""。 */
export type ArchiveLocation = { archive: string; inner: string };

/** 最初の "!/" で分割する簡易パース。Rust 側は実在ファイル判定で厳密に解決するが、
 *  表示・親計算の用途ではこれで足りる（"!" を含むディレクトリ名は稀なケースとして許容）。 */
export function parseArchivePath(p: string): ArchiveLocation | null {
  if (!isArchivePath(p)) return null;
  const rest = p.slice(ARCHIVE_PREFIX.length);
  const idx = rest.indexOf(INNER_SEP);
  // 区切りが無い（手入力の `archive://C:\x\a.zip` 等）はルートとして扱う。
  // 末尾の "!" だけが付いた形（`...a.zip!`）も同様。
  const archive = idx < 0 ? rest.replace(/!$/, "") : rest.slice(0, idx);
  if (!archive) return null;
  const inner = idx < 0 ? "" : rest.slice(idx + INNER_SEP.length).replace(/^\/+|\/+$/g, "");
  return { archive, inner };
}

export function formatArchivePath(archive: string, inner: string): string {
  const trimmed = inner.replace(/^\/+|\/+$/g, "");
  return `${ARCHIVE_PREFIX}${archive}${INNER_SEP}${trimmed}`;
}

/** ディスク上のアーカイブファイルのパスからルートの仮想パスを作る */
export function toArchiveRoot(diskPath: string): string {
  return formatArchivePath(diskPath, "");
}

/** ディスク上のパスの末尾要素（ファイル名）。 */
function diskBaseName(p: string): string {
  const trimmed = p.replace(/[\\/]+$/, "");
  return trimmed.split(/[\\/]/).pop() || trimmed || p;
}

/** ディスク上のパスの親ディレクトリ。ルート（"/" や "C:\"）の親は null。 */
function diskParentDir(p: string): string | null {
  const trimmed = p.replace(/[\\/]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (idx < 0) return null;
  if (idx === 0) return trimmed.slice(0, 1); // "/a.zip" → "/"
  const parent = trimmed.slice(0, idx);
  // "C:\a.zip" → "C:" ではなくドライブルート "C:\" にする
  if (/^[A-Za-z]:$/.test(parent)) return parent + trimmed[idx];
  return parent;
}

/** 親パス。内側があれば 1 段上の仮想パス、ルートならアーカイブファイルがあるディスク上のディレクトリ。 */
export function archiveParentPath(p: string): string | null {
  const loc = parseArchivePath(p);
  if (!loc) return null;
  if (!loc.inner) return diskParentDir(loc.archive);
  const parts = loc.inner.split("/").filter(Boolean);
  parts.pop();
  return formatArchivePath(loc.archive, parts.join("/"));
}

/** アーカイブ内の仮想パスから、内側を全部剥がしてアーカイブのあるディスク上のディレクトリを返す。
 *  ツリー（ディスク上のフォルダしか持たない）との連動に使う。 */
export function archiveDiskParentDir(p: string): string | null {
  const loc = parseArchivePath(p);
  if (!loc) return null;
  return diskParentDir(loc.archive);
}

/** タブタイトル用。内側があれば末尾セグメント、ルートならアーカイブのファイル名。 */
export function archiveDisplayName(p: string): string {
  const loc = parseArchivePath(p);
  if (!loc) return p;
  if (loc.inner) return loc.inner.split("/").filter(Boolean).pop() ?? loc.inner;
  return diskBaseName(loc.archive);
}

/** パンくず用セグメント。ディスク側は呼び出し側が既存ロジックで作るので、ここは
 *  [アーカイブ自身（ルートへ）, 内側セグメント…] を返す。 */
export function archiveInnerSegments(p: string): { label: string; target: string }[] {
  const loc = parseArchivePath(p);
  if (!loc) return [];
  const segs = [{ label: diskBaseName(loc.archive), target: toArchiveRoot(loc.archive) }];
  let acc = "";
  for (const part of loc.inner.split("/").filter(Boolean)) {
    acc = acc ? `${acc}/${part}` : part;
    segs.push({ label: part, target: formatArchivePath(loc.archive, acc) });
  }
  return segs;
}

/**
 * 仮想フォルダとして開けるアーカイブの拡張子（Rust 側の対応形式と一致させる）。
 * 単独の .gz / .bz2 / .xz / .zst は「1 ファイルの圧縮」でフォルダ構造を持たないため含めない。
 */
const ARCHIVE_SUFFIXES = [
  ".zip",
  ".tar",
  ".tar.gz", ".tgz",
  ".tar.bz2", ".tbz2",
  ".tar.xz", ".txz",
  ".tar.zst", ".tzst",
  ".7z",
];

/** 対応するアーカイブ拡張子か（ファイル名で判定。tar.gz 等の二重拡張子も見る） */
export function isArchiveFileName(name: string): boolean {
  const lower = name.toLowerCase();
  return ARCHIVE_SUFFIXES.some((s) => lower.length > s.length && lower.endsWith(s));
}

export function isArchiveEntry(entry: { isDir: boolean; name: string }): boolean {
  return !entry.isDir && isArchiveFileName(entry.name);
}
