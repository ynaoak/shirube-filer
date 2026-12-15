import { describe, expect, it } from "vitest";
import { buildGitStatusMap, gitStatusCode } from "./gitStatus";
import type { FileEntry } from "../../types/fs";

const fe = (path: string, isDir = false): FileEntry => ({
  name: path.split(/[\\/]/).pop()!,
  path,
  isDir,
  isSymlink: false,
  isHidden: false,
  size: 0,
  modified: null,
  extension: null,
  created: null,
  permissions: null,
});

describe("gitStatusCode", () => {
  it("git_repo_status の状態文字列を短縮コードにする", () => {
    expect(gitStatusCode("modified")).toBe("M");
    expect(gitStatusCode("staged-modified")).toBe("M");
    expect(gitStatusCode("staged-new")).toBe("A");
    expect(gitStatusCode("deleted")).toBe("D");
    expect(gitStatusCode("staged-deleted")).toBe("D");
    expect(gitStatusCode("untracked")).toBe("U");
    expect(gitStatusCode("something-else")).toBe("?");
  });
});

describe("buildGitStatusMap", () => {
  it("ファイルは自身の状態、配下に変更があるフォルダは M", () => {
    const repo = {
      root: "/repo/",
      files: [
        { path: "README.md", status: "modified" },
        { path: "src/a/new.ts", status: "untracked" },
      ],
    };
    const map = buildGitStatusMap(repo, [
      fe("/repo/README.md"),
      fe("/repo/src", true),
      fe("/repo/docs", true),
      fe("/repo/clean.txt"),
    ]);
    expect(map.get("/repo/README.md")).toBe("M");
    expect(map.get("/repo/src")).toBe("M");
    expect(map.has("/repo/docs")).toBe(false);
    expect(map.has("/repo/clean.txt")).toBe(false);
  });

  it("前方一致だけの別フォルダは変更扱いにしない", () => {
    const repo = { root: "/repo", files: [{ path: "src2/x.ts", status: "modified" }] };
    const map = buildGitStatusMap(repo, [fe("/repo/src", true), fe("/repo/src2", true)]);
    expect(map.has("/repo/src")).toBe(false);
    expect(map.get("/repo/src2")).toBe("M");
  });

  it("Windows: root が / 区切りでも \\ 区切りの entry.path と突き合わせる", () => {
    const repo = { root: "C:/work/repo/", files: [{ path: "src/main.rs", status: "staged-new" }] };
    const map = buildGitStatusMap(repo, [fe("C:\\work\\repo\\src", true), fe("C:\\work\\repo\\src\\main.rs")]);
    expect(map.get("C:\\work\\repo\\src")).toBe("M");
    expect(map.get("C:\\work\\repo\\src\\main.rs")).toBe("A");
  });

  it("リポジトリ外（null）は空", () => {
    expect(buildGitStatusMap(null, [fe("/a")]).size).toBe(0);
  });
});
