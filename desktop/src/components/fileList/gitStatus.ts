// 詳細一覧の「Git」列のための、git_repo_status の結果 → 行ごとの状態コード変換。
import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { FileEntry } from "../../types/fs";
import { isArchivePath } from "../../lib/archive";
import { isMtpPath } from "../../lib/mtp";

/** git_repo_status の戻り値のうち、Git 列で使う部分 */
export type GitRepoStatusLite = {
  root: string;
  files: { path: string; status: string }[];
};

/**
 * git_commands.rs の git_repo_status が `status` に入れる文字列 → 列に出す短縮コード。
 * ステージ済みかどうかは区別しない（列幅が狭いため 1 文字に揃える）。
 */
const STATUS_CODE: Record<string, string> = {
  "staged-new": "A",
  "staged-modified": "M",
  "staged-deleted": "D",
  modified: "M",
  deleted: "D",
  untracked: "U",
};

/** 状態文字列を 1〜2 文字の短縮コードにする。未知の文字列は "?"。 */
export function gitStatusCode(status: string): string {
  return STATUS_CODE[status] ?? "?";
}

/**
 * パス比較用の正規化。git2 の workdir は Windows でも "/" 区切りで返る一方、
 * 一覧の entry.path は "\" 区切りなので、両方を "/" に揃え、ドライブ文字も大文字に揃える。
 */
function normalizePath(p: string): string {
  const s = p.replace(/\\/g, "/").replace(/\/+$/, "");
  return /^[a-z]:/.test(s) ? s[0].toUpperCase() + s.slice(1) : s;
}

/**
 * git_repo_status の結果から「entry.path（絶対パス）→ 状態コード」の Map を作る。
 * ファイルは自身の状態、ディレクトリは配下に変更が 1 つでもあれば "M"。
 * entries に含まれるパスだけを Map に入れる。
 */
export function buildGitStatusMap(
  repo: GitRepoStatusLite | null,
  entries: readonly FileEntry[],
): Map<string, string> {
  const result = new Map<string, string>();
  if (!repo || repo.files.length === 0) return result;

  // root の区切り（"/" か "\"）に合わせて結合し、比較用に正規化する。
  const sep = repo.root.includes("\\") && !repo.root.includes("/") ? "\\" : "/";
  const root = repo.root.replace(/[\\/]+$/, "");

  const fileCodes = new Map<string, string>();
  // 変更を含むディレクトリ（変更ファイルの祖先すべて）
  const dirtyDirs = new Set<string>();
  for (const f of repo.files) {
    const rel = f.path.replace(/[\\/]+$/, "");
    if (!rel) continue;
    const abs = normalizePath(`${root}${sep}${rel.replace(/[\\/]/g, sep)}`);
    fileCodes.set(abs, gitStatusCode(f.status));
    let i = abs.lastIndexOf("/");
    while (i > 0) {
      const dir = abs.slice(0, i);
      if (dirtyDirs.has(dir)) break; // これより上は登録済み
      dirtyDirs.add(dir);
      i = dir.lastIndexOf("/");
    }
  }

  for (const e of entries) {
    const key = normalizePath(e.path);
    const own = fileCodes.get(key);
    if (own) {
      result.set(e.path, own);
    } else if (e.isDir && dirtyDirs.has(key)) {
      result.set(e.path, "M");
    }
  }
  return result;
}

/**
 * Git 列を表示しているときだけ、entries が変わるたびに currentPath の Git 状態を取り直す。
 * リポジトリ外・アーカイブ内・MTP・ホーム画面（空パス）では空 Map。
 */
export function useGitStatusMap({
  enabled,
  currentPath,
  entries,
}: {
  enabled: boolean;
  currentPath: string;
  entries: readonly FileEntry[];
}): Map<string, string> {
  const [repo, setRepo] = useState<GitRepoStatusLite | null>(null);

  useEffect(() => {
    if (!enabled || !currentPath || isArchivePath(currentPath) || isMtpPath(currentPath)) {
      setRepo(null);
      return;
    }
    let cancelled = false;
    invoke<GitRepoStatusLite>("git_repo_status", { path: currentPath })
      .then((r) => { if (!cancelled) setRepo(r); })
      // リポジトリ外では失敗する。表示するものが無いだけなので握りつぶす。
      .catch(() => { if (!cancelled) setRepo(null); });
    return () => { cancelled = true; };
  }, [enabled, currentPath, entries]);

  return useMemo(
    () => (enabled ? buildGitStatusMap(repo, entries) : new Map<string, string>()),
    [enabled, repo, entries],
  );
}
