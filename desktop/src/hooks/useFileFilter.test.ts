import { describe, expect, it } from "vitest";
import { parseExtQuery, sortEntries } from "./useFileFilter";
import type { FileEntry } from "../types/fs";

const fe = (name: string, over: Partial<FileEntry> = {}): FileEntry => ({
  name,
  path: `/x/${name}`,
  isDir: false,
  isSymlink: false,
  isHidden: false,
  size: 0,
  modified: null,
  extension: null,
  created: null,
  permissions: null,
  ...over,
});
const names = (list: FileEntry[]) => list.map((e) => e.name);

describe("parseExtQuery（拡張子検索の判定）", () => {
  it("*.md 形式は拡張子検索", () => {
    expect(parseExtQuery("*.md")).toBe("md");
    expect(parseExtQuery("*.JPG")).toBe("jpg");
    expect(parseExtQuery(" *.tar.gz ")).toBe("tar.gz");
  });

  it("ext: 形式は拡張子検索（ドット付きも許容）", () => {
    expect(parseExtQuery("ext:md")).toBe("md");
    expect(parseExtQuery("ext:.md")).toBe("md");
  });

  it("素の .md はドットファイル検索を壊さないため部分一致のまま", () => {
    expect(parseExtQuery(".md")).toBeNull();
    expect(parseExtQuery(".git")).toBeNull();
  });

  it("通常のファイル名検索は対象外", () => {
    expect(parseExtQuery("readme")).toBeNull();
    expect(parseExtQuery("report.pdf")).toBeNull();
    expect(parseExtQuery("")).toBeNull();
    expect(parseExtQuery("*.")).toBeNull();
    expect(parseExtQuery("ext:")).toBeNull();
  });
});

describe("sortEntries（追加列での並び替え）", () => {
  it("作成日時は数値で比較し、降順で逆になる", () => {
    const list = [fe("b", { created: 300 }), fe("a", { created: 100 }), fe("c", { created: 200 })];
    expect(names(sortEntries(list, { sortKey: "created", sortDir: "asc" }))).toEqual(["a", "c", "b"]);
    expect(names(sortEntries(list, { sortKey: "created", sortDir: "desc" }))).toEqual(["b", "c", "a"]);
  });

  it("権限は文字列比較で、null は昇順・降順とも末尾", () => {
    const list = [
      fe("n", { permissions: null }),
      fe("w", { permissions: "rwxr-xr-x" }),
      fe("r", { permissions: "r--r--r--" }),
    ];
    expect(names(sortEntries(list, { sortKey: "permissions", sortDir: "asc" }))).toEqual(["r", "w", "n"]);
    expect(names(sortEntries(list, { sortKey: "permissions", sortDir: "desc" }))).toEqual(["w", "r", "n"]);
  });

  it("Git は状態ありが先・無しが後、同じ状態なら名前順", () => {
    const status: Record<string, string> = { "/x/b": "M", "/x/d": "M", "/x/a": "U" };
    const list = [fe("c"), fe("d"), fe("a"), fe("b")];
    const sorted = sortEntries(list, {
      sortKey: "git",
      sortDir: "asc",
      gitStatusOf: (p) => status[p],
    });
    expect(names(sorted)).toEqual(["b", "d", "a", "c"]);
  });

  it("タグは結合文字列で比較し、タグ無しは末尾", () => {
    const tags: Record<string, string> = { "/x/a": "work", "/x/b": "home, urgent" };
    const list = [fe("c"), fe("a"), fe("b")];
    const sorted = sortEntries(list, {
      sortKey: "tags",
      sortDir: "asc",
      tagsOf: (p) => tags[p] ?? "",
    });
    expect(names(sorted)).toEqual(["b", "a", "c"]);
    const desc = sortEntries(list, { sortKey: "tags", sortDir: "desc", tagsOf: (p) => tags[p] ?? "" });
    expect(names(desc)).toEqual(["a", "b", "c"]);
  });

  it("フォルダ優先とピン留めは新しいキーでも維持する", () => {
    const list = [fe("f", { created: 1 }), fe("d", { isDir: true, created: 9 }), fe("p", { created: 5 })];
    const sorted = sortEntries(list, { sortKey: "created", sortDir: "asc", pinnedPaths: new Set(["/x/p"]) });
    expect(names(sorted)).toEqual(["p", "d", "f"]);
  });
});
