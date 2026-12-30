import { describe, expect, it } from "vitest";
import { newRule, remapRules } from "./ruleStore";
import { newSyncJob, remapSyncJobs } from "./syncStore";
import { remapSeenKeys } from "../lib/ruleExecutor";

const cases = [
  ["そのもの", "/a/foo", "/a/foo", "/a/bar", "/a/bar"],
  ["親の移動", "/a/foo/in", "/a/foo", "/b/foo", "/b/foo/in"],
  ["前方一致するだけの兄弟", "/a/foobar", "/a/foo", "/a/bar", "/a/foobar"],
  ["Windows", "C:\\a\\foo\\in", "C:\\a\\foo", "C:\\a\\bar", "C:\\a\\bar\\in"],
  ["末尾の区切り", "/a/foo/", "/a/foo", "/a/bar", "/a/bar/"],
  ["末尾の区切り（Windows）", "C:\\a\\foo\\", "C:\\a\\foo", "C:\\a\\bar", "C:\\a\\bar\\"],
  ["空", "", "/a/foo", "/a/bar", ""],
];

describe.each(cases)("移動への追従: %s", (_, path, from, to, expected) => {
  it("ルールの監視フォルダ", () => {
    const rules = [newRule(path)];
    const next = remapRules(rules, from, to);
    expect(next[0].watchPath).toBe(expected);
    if (expected === path) expect(next).toBe(rules);
  });

  it("同期のローカルフォルダ（同期の記録は変えない）", () => {
    const jobs = [{ ...newSyncJob("webdav"), localPath: path, lastSyncedPaths: ["foo/x"] }];
    const next = remapSyncJobs(jobs, from, to);
    expect(next[0]).toEqual({ ...jobs[0], localPath: expected });
    expect(next[0].lastSyncedPaths).toBe(jobs[0].lastSyncedPaths);
    if (expected === path) expect(next).toBe(jobs);
  });
});

describe("remapSeenKeys", () => {
  const moved = (keys: string[], from: string, to: string) => {
    const seen = new Set(keys);
    remapSeenKeys(seen, from, to);
    return [...seen].sort();
  };

  it("フォルダが動いたら、中のファイルは処理済みのまま", () => {
    expect(moved(["r::/w/in/a", "s::/w/in/sub/b", "r::/w/inner/c"], "/w/in", "/w/out")).toEqual([
      "r::/w/inner/c",
      "r::/w/out/a",
      "s::/w/out/sub/b",
    ]);
  });

  it("ファイルそのもののリネームは、新しいファイル扱いのまま", () => {
    expect(moved(["r::/w/a.txt"], "/w/a.txt", "/w/b.txt")).toEqual(["r::/w/a.txt"]);
  });
});
