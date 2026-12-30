import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a) }));

import { addBookmark, moveBookmarks, remapBookmarks, updateBookmarks, type Bookmark } from "./bookmarks";

const bm = (path: string, name = path.split(/[\\/]/).pop()!, group?: string): Bookmark =>
  group ? { name, path, group } : { name, path };

describe("remapBookmarks", () => {
  it("リネームでパスと名前が付いてくる（グループと並び順は保つ）", () => {
    const list = [bm("/w/x"), bm("/w/box", "box", "g"), bm("/w/y")];
    expect(remapBookmarks(list, "/w/box", "/w/crate")).toEqual([
      bm("/w/x"),
      bm("/w/crate", "crate", "g"),
      bm("/w/y"),
    ]);
  });

  it("配下のブックマークも付いてくる", () => {
    expect(remapBookmarks([bm("/w/box/sub")], "/w/box", "/w/crate")).toEqual([bm("/w/crate/sub")]);
  });

  it("前方一致するだけの兄弟は巻き込まず、同一参照を返す", () => {
    const list = [bm("/a/foobar")];
    expect(remapBookmarks(list, "/a/foo", "/a/baz")).toBe(list);
  });

  it("自分で付けた名前は残す", () => {
    expect(remapBookmarks([bm("/w/box", "作業箱")], "/w/box", "/w/crate")).toEqual([
      bm("/w/crate", "作業箱"),
    ]);
  });

  it("同じパスになったら先のものを残す", () => {
    const list = [bm("/w/b", "先"), bm("/w/a", "後")];
    expect(remapBookmarks(list, "/w/a", "/w/b")).toEqual([bm("/w/b", "先")]);
  });

  it("Windows のパス", () => {
    expect(remapBookmarks([bm("C:\\w\\box"), bm("C:\\w\\box\\in")], "C:\\w\\box", "C:\\w\\crate")).toEqual([
      bm("C:\\w\\crate"),
      bm("C:\\w\\crate\\in"),
    ]);
  });
});

describe("保存の直列化", () => {
  let stored: Bookmark[];
  let saves: number;
  let failLoad: boolean;
  const tick = () => new Promise((r) => setTimeout(r, 1));

  beforeEach(() => {
    stored = [];
    saves = 0;
    failLoad = false;
    vi.stubGlobal("window", { dispatchEvent: vi.fn() });
    vi.spyOn(console, "error").mockImplementation(() => {});
    invoke.mockReset();
    invoke.mockImplementation(async (cmd: string, args?: { bookmarks: Bookmark[] }) => {
      await tick();
      if (cmd === "load_bookmarks") {
        if (failLoad) throw new Error("load");
        return stored.map((b) => ({ ...b }));
      }
      saves++;
      stored = args!.bookmarks;
      return null;
    });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("続けて呼んだ移動は順に適用し、まとめて 1 回で保存する", async () => {
    stored = [bm("/w/a"), bm("/w/b")];
    await Promise.all([
      moveBookmarks("/w/a", "/w/tmp"),
      moveBookmarks("/w/b", "/w/a"),
      moveBookmarks("/w/tmp", "/w/b"),
    ]);
    expect(stored).toEqual([bm("/w/b"), bm("/w/a")]);
    expect(saves).toBe(1);
  });

  it("移動と追加が混ざっても、呼んだ順に適用される", async () => {
    stored = [bm("/w/a")];
    await Promise.all([
      moveBookmarks("/w/a", "/w/b"),
      addBookmark("/w/a"),
      moveBookmarks("/w/b", "/w/c"),
    ]);
    expect(stored).toEqual([bm("/w/c"), bm("/w/a")]);
  });

  it("対象が無ければ保存しない", async () => {
    stored = [bm("/w/a")];
    await moveBookmarks("/w/z", "/w/y");
    expect(saves).toBe(0);
  });

  it("読み込みに失敗したら保存せず、後続は処理する", async () => {
    stored = [bm("/w/a")];
    failLoad = true;
    await moveBookmarks("/w/a", "/w/b");
    await expect(addBookmark("/w/n")).rejects.toThrow("load");
    await expect(updateBookmarks(() => [])).rejects.toThrow("load");
    expect(saves).toBe(0);
    failLoad = false;
    await moveBookmarks("/w/a", "/w/b");
    expect(stored).toEqual([bm("/w/b")]);
  });

  it("画面からの編集は、直前の移動を反映した一覧に適用する", async () => {
    stored = [bm("/w/a"), bm("/w/x")];
    await Promise.all([
      moveBookmarks("/w/a", "/w/b"),
      updateBookmarks((list) => list.filter((b) => b.path !== "/w/x")),
    ]);
    expect(stored).toEqual([bm("/w/b")]);
  });
});
