import { describe, it, expect } from "vitest";
import {
  remapPath,
  remapPathMap,
  removePathsFromMap,
  remapSearchResults,
  removeSearchResults,
  renamedEntry,
} from "./pathMetadata";

describe("remapPath", () => {
  it("リネームされた本人を読み替える", () => {
    expect(remapPath("/a/old.txt", "/a/old.txt", "/a/new.txt")).toBe("/a/new.txt");
  });

  it("移動したフォルダの配下も読み替える", () => {
    expect(remapPath("/a/dir/x/y.txt", "/a/dir", "/b/dir")).toBe("/b/dir/x/y.txt");
  });

  it("無関係なパスはそのまま", () => {
    expect(remapPath("/other/x.txt", "/a/dir", "/b/dir")).toBe("/other/x.txt");
  });

  it("前方一致しただけの兄弟を巻き込まない", () => {
    // "/a/foo" を動かしても "/a/foobar" は別物
    expect(remapPath("/a/foobar", "/a/foo", "/b/foo")).toBe("/a/foobar");
    expect(remapPath("/a/foobar.txt", "/a/foo", "/b/foo")).toBe("/a/foobar.txt");
  });

  it("Windows のバックスラッシュ区切りでも配下を辿れる", () => {
    expect(remapPath("C:\\a\\dir\\x.txt", "C:\\a\\dir", "C:\\b\\dir")).toBe("C:\\b\\dir\\x.txt");
    expect(remapPath("C:\\a\\dirs\\x.txt", "C:\\a\\dir", "C:\\b\\dir")).toBe("C:\\a\\dirs\\x.txt");
  });
});

describe("remapPathMap", () => {
  it("該当が無ければ同一参照を返す", () => {
    const map = { "/x/a.txt": ["tag"] };
    expect(remapPathMap(map, "/y/b.txt", "/y/c.txt")).toBe(map);
  });

  it("from と to が同じなら同一参照を返す", () => {
    const map = { "/x/a.txt": ["tag"] };
    expect(remapPathMap(map, "/x/a.txt", "/x/a.txt")).toBe(map);
  });

  it("リネームでキーを付け替える（元のキーは残さない）", () => {
    const map = { "/a/old.txt": ["重要"], "/a/keep.txt": ["別"] };
    expect(remapPathMap(map, "/a/old.txt", "/a/new.txt")).toEqual({
      "/a/new.txt": ["重要"],
      "/a/keep.txt": ["別"],
    });
  });

  it("フォルダ移動で配下をまとめて付け替える", () => {
    const map = {
      "/a/dir": "#ef4444",
      "/a/dir/x.txt": "#22c55e",
      "/a/dir/sub/y.txt": "#3b82f6",
      "/a/other.txt": "#eab308",
    };
    expect(remapPathMap(map, "/a/dir", "/b/dir")).toEqual({
      "/b/dir": "#ef4444",
      "/b/dir/x.txt": "#22c55e",
      "/b/dir/sub/y.txt": "#3b82f6",
      "/a/other.txt": "#eab308",
    });
  });

  it("上書き移動では移動してきた側の値を優先する", () => {
    const map = { "/a/x.txt": ["移動元"], "/b/x.txt": ["上書きされる"] };
    expect(remapPathMap(map, "/a/x.txt", "/b/x.txt")).toEqual({ "/b/x.txt": ["移動元"] });
  });
});

describe("removePathsFromMap", () => {
  it("該当が無ければ同一参照を返す", () => {
    const map = { "/x/a.txt": ["tag"] };
    expect(removePathsFromMap(map, ["/y/b.txt"])).toBe(map);
    expect(removePathsFromMap(map, [])).toBe(map);
  });

  it("削除したファイルの項目を消す", () => {
    const map = { "/a/gone.txt": ["重要"], "/a/keep.txt": ["別"] };
    expect(removePathsFromMap(map, ["/a/gone.txt"])).toEqual({ "/a/keep.txt": ["別"] });
  });

  it("フォルダを消すと配下もまとめて消える", () => {
    const map = {
      "/a/dir": "#ef4444",
      "/a/dir/x.txt": "#22c55e",
      "/a/dir/sub/y.txt": "#3b82f6",
      "/a/other.txt": "#eab308",
    };
    expect(removePathsFromMap(map, ["/a/dir"])).toEqual({ "/a/other.txt": "#eab308" });
  });

  it("前方一致しただけの兄弟は消さない", () => {
    const map = { "/a/foo": ["x"], "/a/foobar": ["y"], "/a/foobar.txt": ["z"] };
    expect(removePathsFromMap(map, ["/a/foo"])).toEqual({
      "/a/foobar": ["y"],
      "/a/foobar.txt": ["z"],
    });
  });

  it("複数まとめて削除できる", () => {
    const map = { "/a/1.txt": ["a"], "/a/2.txt": ["b"], "/a/3.txt": ["c"] };
    expect(removePathsFromMap(map, ["/a/1.txt", "/a/3.txt"])).toEqual({ "/a/2.txt": ["b"] });
  });
});

describe("remapSearchResults", () => {
  const entry = (path: string) => ({
    path,
    name: path.split(/[\\/]/).pop()!,
    isDir: false,
    isSymlink: false,
    isHidden: false,
    size: 1,
    modified: null,
    extension: "txt" as string | null,
  });
  const paths = (list: { path: string }[]) => list.map((e) => e.path);

  it("リネームした本人はパス・名前・拡張子を更新する", () => {
    const [r] = remapSearchResults([entry("/a/x/old.txt")], "/a/x/old.txt", "/a/x/new.MD", "/a", renamedEntry);
    expect(r).toMatchObject({ path: "/a/x/new.MD", name: "new.MD", extension: "MD", size: 1 });
  });

  it("フォルダの配下はパスだけ付け替え、patch は本人にだけ使う", () => {
    const items = [entry("/a/foo"), entry("/a/foo/in.txt")];
    const out = remapSearchResults(items, "/a/foo", "/a/bar", "/a", renamedEntry);
    expect(paths(out)).toEqual(["/a/bar", "/a/bar/in.txt"]);
    expect(out.map((e) => e.name)).toEqual(["bar", "in.txt"]);
  });

  it("前方一致しただけの兄弟は変えない", () => {
    const items = [entry("/a/foo"), entry("/a/foobar")];
    expect(paths(remapSearchResults(items, "/a/foo", "/a/baz", "/a"))).toEqual(["/a/baz", "/a/foobar"]);
  });

  it("Windows の区切りでも付け替える（ドライブ直下の root も扱える）", () => {
    const items = [entry("C:\\dir\\x.txt"), entry("C:\\dirs\\y.txt")];
    const out = remapSearchResults(items, "C:\\dir", "C:\\new", "C:\\", renamedEntry);
    expect(paths(out)).toEqual(["C:\\new\\x.txt", "C:\\dirs\\y.txt"]);
  });

  it("検索ルートの外へ移動した項目は外す", () => {
    const items = [entry("/a/root/x.txt"), entry("/a/root/y.txt")];
    expect(paths(remapSearchResults(items, "/a/root/x.txt", "/a/rootx/x.txt", "/a/root"))).toEqual(["/a/root/y.txt"]);
  });

  it("ルートが / でも中に残った項目は外さない", () => {
    expect(paths(remapSearchResults([entry("/x.txt")], "/x.txt", "/y.txt", "/"))).toEqual(["/y.txt"]);
  });

  it("上書き移動では移動してきた側だけを残す", () => {
    const moved = { ...entry("/a/src.txt"), size: 10 };
    const items = [entry("/a/dest.txt"), moved];
    const out = remapSearchResults(items, "/a/src.txt", "/a/dest.txt", "/a");
    expect(out).toEqual([{ ...moved, path: "/a/dest.txt" }]);
  });

  it("同じファイルの複数の一致行はまとめず、上書きされた側の一致だけ捨てる", () => {
    const m = (path: string, lineNumber: number) => ({ path, lineNumber, line: "hit" });
    const items = [m("/a/dest.txt", 9), m("/a/src.txt", 1), m("/a/src.txt", 2)];
    expect(remapSearchResults(items, "/a/src.txt", "/a/dest.txt", "/a")).toEqual([
      m("/a/dest.txt", 1),
      m("/a/dest.txt", 2),
    ]);
  });

  it("該当が無ければ同一参照を返す", () => {
    const items = [entry("/a/x.txt")];
    expect(remapSearchResults(items, "/a/y.txt", "/a/z.txt", "/a")).toBe(items);
  });
});

describe("removeSearchResults", () => {
  it("削除した項目と配下を外し、兄弟は残す", () => {
    const items = [{ path: "/a/foo" }, { path: "/a/foo/x" }, { path: "/a/foobar" }, { path: "C:\\d\\f" }];
    expect(removeSearchResults(items, ["/a/foo", "C:\\d"])).toEqual([{ path: "/a/foobar" }]);
  });

  it("該当が無ければ同一参照を返す", () => {
    const items = [{ path: "/a/x" }];
    expect(removeSearchResults(items, ["/a/y"])).toBe(items);
    expect(removeSearchResults(items, [])).toBe(items);
  });
});

describe("renamedEntry", () => {
  // Rust の Path::extension と同じ結果にする
  it.each([
    ["/a/.gitignore", null],
    ["/a/.env.local", "local"],
    ["/a/x.tar.GZ", "GZ"],
    ["/a/Makefile", null],
    ["/a/trail.", ""],
    ["C:\\v1.0\\readme", null],
  ])("%s の拡張子は %s", (path, ext) => {
    expect(renamedEntry({ path, name: "", extension: "old" }).extension).toBe(ext);
  });
});
