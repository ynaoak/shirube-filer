/**
 * フォルダツリーでパスを根から辿るための分解。
 *
 * ドライブ文字（C:\）や "/" だけでなく、ネットワーク形式のパス
 * （\\wsl.localhost\Ubuntu\home など）も扱う。ネットワーク形式では
 * \\サーバー\共有\ までを1つの根とみなし、ドライブ一覧の項目と照合する。
 */

/**
 * 同じ場所を指す表記の揺れを、ツリーの照合用に1つの形へ揃える。
 * - 拡張形式 \\?\UNC\server\share → \\server\share、\\?\C:\ → C:\
 * - ネットワーク形式の / は \ に揃える
 * - WSL の旧名 \\wsl$\ は、ドライブ一覧が使う \\wsl.localhost\ に揃える
 */
export function normalizeTreePath(p: string): string {
  let s = p;
  if (/^\\\\\?\\UNC\\/i.test(s)) s = "\\\\" + s.slice(8);
  else if (s.startsWith("\\\\?\\")) s = s.slice(4);
  if (s.startsWith("\\\\")) s = s.replace(/\//g, "\\");
  return s.replace(/^\\\\wsl\$\\/i, "\\\\wsl.localhost\\");
}

export type TreePath = {
  /** 根（"C:\"、"\\server\share\"、"/"）。 */
  root: string;
  /** 根より下の各階層の名前。 */
  rest: string[];
  sep: "\\" | "/";
};

export function splitTreePath(p: string): TreePath | null {
  const s = normalizeTreePath(p);
  if (s.startsWith("\\\\")) {
    const parts = s.slice(2).split("\\").filter(Boolean);
    if (parts.length < 2) return null;
    return { root: `\\\\${parts[0]}\\${parts[1]}\\`, rest: parts.slice(2), sep: "\\" };
  }
  const parts = s.split(/[\\/]/).filter(Boolean);
  if (/^[A-Za-z]:/.test(s)) {
    if (parts.length === 0) return null;
    return { root: parts[0] + "\\", rest: parts.slice(1), sep: "\\" };
  }
  if (!s.startsWith("/")) return null;
  return { root: "/", rest: parts, sep: "/" };
}

/** 根から depth 階層下までのパス（depth 0 は根そのもの）。 */
export function treeAncestor(tp: TreePath, depth: number): string {
  if (depth === 0) return tp.root;
  return tp.root + tp.rest.slice(0, depth).join(tp.sep);
}
