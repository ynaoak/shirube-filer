/**
 * ターミナルの出力に現れるファイル／フォルダのパスを見つけ、解決するための純関数群。
 *
 * 見つけるだけで「実在するか」は見ない（実在確認は呼び出し側が Tauri 経由で行う）。
 * 疑わしい文字列（`and/or` など）も候補にするので、リンクにするのは実在したものだけ。
 */

export type PathCandidate = {
  /** 元の文字列内での範囲（start 以上 end 未満）。引用符・末尾の句読点・`:行:列` は含まない */
  start: number;
  end: number;
  /** 範囲内の文字列（そのままのパス表記） */
  raw: string;
  /** 末尾の `:行[:列]` があれば行番号 */
  line?: number;
};

const OPEN_WRAPPERS = "([{<\"'`";
const TRAIL_PUNCT = ")]}>\"'`,;:.!?";

/** URL スキーム（`https://` など）。ドライブ文字（1 文字）とは区別する */
const SCHEME_RE = /^[A-Za-z][A-Za-z0-9+.-]+:\/\//;

function isWindowsDrivePath(s: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(s);
}

function isUncPath(s: string): boolean {
  return /^\\\\[^\\/\s]+[\\/][^\\/\s]/.test(s);
}

/** パスらしい形か（実在確認の前の足切り） */
export function looksLikePath(s: string): boolean {
  if (!s || s.length < 2) return false;
  if (SCHEME_RE.test(s)) return false;
  if (isWindowsDrivePath(s) || isUncPath(s)) return true;
  if (s.startsWith("~/") || s.startsWith("~\\")) return true;
  if (s.startsWith("/")) return /^\/[^/\s]/.test(s);
  if (/^\.{1,2}[\\/]/.test(s)) return true;
  // 区切りを含む相対パス（`src/foo.ts`）。先頭が区切りでないこと
  return /[^\\/]+[\\/][^\\/]/.test(s) && !s.includes("://");
}

/** 末尾の `:行[:列]` を外す */
function stripLineSuffix(s: string): { text: string; line?: number } {
  const m = /:(\d+)(?::\d+)?$/.exec(s);
  if (!m) return { text: s };
  const text = s.slice(0, m.index);
  // `C:12` のようにドライブ文字だけが残る場合は suffix ではない
  if (text.length < 2 || /^[A-Za-z]$/.test(text)) return { text: s };
  return { text, line: Number(m[1]) };
}

/**
 * 1 行（論理行）のテキストからパス候補を取り出す。
 *
 * - 引用符（" ' `）で囲まれた部分は空白を含んでよい
 * - それ以外は空白区切りの語を見て、前後の括弧・引用符・句読点を落とす
 */
export function findPathCandidates(text: string): PathCandidate[] {
  const out: PathCandidate[] = [];
  const taken: Array<[number, number]> = [];
  const overlaps = (s: number, e: number) => taken.some(([a, b]) => s < b && e > a);

  const push = (start: number, end: number, line?: number) => {
    const raw = text.slice(start, end);
    if (!looksLikePath(raw)) return;
    out.push({ start, end, raw, line });
    taken.push([start, end]);
  };

  // 1) 引用符で囲まれた部分
  const quoted = /(["'`])((?:(?!\1).){2,}?)\1/g;
  for (let m = quoted.exec(text); m; m = quoted.exec(text)) {
    const inner = m[2];
    const innerStart = m.index + 1;
    const { text: body, line } = stripLineSuffix(inner);
    // 空白を含む引用の中身は丸ごとパス、含まなければ後段の語分割に任せてもよいが同じ結果になる
    if (!looksLikePath(body)) continue;
    push(innerStart, innerStart + body.length, line);
  }

  // 2) 空白区切りの語
  const word = /\S+/g;
  for (let m = word.exec(text); m; m = word.exec(text)) {
    let start = m.index;
    let end = start + m[0].length;
    if (overlaps(start, end)) continue;
    // 前後の括弧・引用符・句読点と、末尾の `:行[:列]` を落とす
    while (start < end && OPEN_WRAPPERS.includes(text[start])) start++;
    let line: number | undefined;
    for (let changed = true; changed && end > start; ) {
      changed = false;
      while (end > start && TRAIL_PUNCT.includes(text[end - 1])) {
        end--;
        changed = true;
      }
      const stripped = stripLineSuffix(text.slice(start, end));
      if (stripped.line !== undefined) {
        line = stripped.line;
        end = start + stripped.text.length;
        changed = true;
      }
    }
    if (end <= start || overlaps(start, end)) continue;
    push(start, end, line);
  }

  return out.sort((a, b) => a.start - b.start);
}

function usesBackslash(s: string): boolean {
  return isWindowsDrivePath(s) || isUncPath(s) || s.startsWith("\\");
}

/** `.` / `..` を畳み、区切りを統一する。ドライブ・UNC・ルートは保つ。 */
export function normalizePath(p: string): string {
  const win = usesBackslash(p) || (/^[A-Za-z]:$/.test(p));
  const sep = win ? "\\" : "/";
  let prefix = "";
  let rest = p;
  if (isUncPath(p)) {
    const parts = p.slice(2).split(/[\\/]+/);
    prefix = `\\\\${parts[0]}\\${parts[1] ?? ""}`;
    rest = parts.slice(2).join("/");
  } else if (/^[A-Za-z]:/.test(p)) {
    prefix = p.slice(0, 2);
    rest = p.slice(2);
  } else if (p.startsWith("/")) {
    prefix = "";
  }
  const absolute = prefix !== "" ? true : p.startsWith("/");
  const stack: string[] = [];
  for (const seg of rest.split(/[\\/]+/)) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (stack.length && stack[stack.length - 1] !== "..") stack.pop();
      else if (!absolute) stack.push("..");
      continue;
    }
    stack.push(seg);
  }
  const body = stack.join(sep);
  if (prefix.startsWith("\\\\")) return body ? `${prefix}${sep}${body}` : prefix + sep;
  if (/^[A-Za-z]:$/.test(prefix)) return body ? `${prefix}${sep}${body}` : `${prefix}${sep}`;
  if (absolute) return `/${body}`;
  return body;
}

/**
 * 候補を絶対パスへ解決する。解決できない（相対なのに cwd が無い等）ときは null。
 *
 * @param raw   ターミナルに表示されていたパス
 * @param cwd   ターミナルの現在のディレクトリ
 * @param home  ホームディレクトリ（`~` 用）
 */
export function resolveTerminalPath(
  raw: string,
  cwd: string | null | undefined,
  home: string | null | undefined
): string | null {
  if (!raw) return null;
  if (raw === "~" || raw.startsWith("~/") || raw.startsWith("~\\")) {
    if (!home) return null;
    return normalizePath(`${home}/${raw.slice(1)}`);
  }
  if (isWindowsDrivePath(raw) || isUncPath(raw) || raw.startsWith("/")) {
    return normalizePath(raw);
  }
  if (!cwd) return null;
  return normalizePath(`${cwd}/${raw}`);
}

/** 親フォルダ。ルートはそのまま返す。 */
export function parentPath(p: string): string {
  const trimmed = p.length > 1 ? p.replace(/[\\/]+$/, "") : p;
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (idx < 0) return p;
  if (idx === 0) return trimmed.slice(0, 1);
  const parent = trimmed.slice(0, idx);
  // `C:` → `C:\`
  return /^[A-Za-z]:$/.test(parent) ? `${parent}${trimmed[idx]}` : parent;
}

/** タブタイトル（フォルダ名。ルートはパスそのまま） */
export function pathTitle(p: string): string {
  return p.split(/[\\/]/).filter(Boolean).pop() || p;
}
