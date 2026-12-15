import { describe, expect, it } from "vitest";
import { normalizeTreePath, splitTreePath, treeAncestor } from "./treePath";

describe("normalizeTreePath", () => {
  it("拡張形式とWSLの旧名を通常のネットワーク形式に揃える", () => {
    expect(normalizeTreePath("\\\\?\\UNC\\wsl.localhost\\Ubuntu\\tmp/a")).toBe("\\\\wsl.localhost\\Ubuntu\\tmp\\a");
    expect(normalizeTreePath("\\\\wsl$\\Ubuntu\\home")).toBe("\\\\wsl.localhost\\Ubuntu\\home");
    expect(normalizeTreePath("\\\\?\\C:\\Users")).toBe("C:\\Users");
    expect(normalizeTreePath("C:\\Users")).toBe("C:\\Users");
  });
});

describe("splitTreePath", () => {
  it("ネットワーク形式は \\\\サーバー\\共有\\ を根にする", () => {
    const tp = splitTreePath("\\\\wsl.localhost\\Ubuntu\\home\\user")!;
    expect(tp.root).toBe("\\\\wsl.localhost\\Ubuntu\\");
    expect(tp.rest).toEqual(["home", "user"]);
    expect(treeAncestor(tp, 0)).toBe("\\\\wsl.localhost\\Ubuntu\\");
    expect(treeAncestor(tp, 1)).toBe("\\\\wsl.localhost\\Ubuntu\\home");
    expect(treeAncestor(tp, 2)).toBe("\\\\wsl.localhost\\Ubuntu\\home\\user");
  });

  it("ドライブ文字と Unix のパス", () => {
    const win = splitTreePath("C:\\Users\\a")!;
    expect([win.root, win.rest]).toEqual(["C:\\", ["Users", "a"]]);
    expect(treeAncestor(win, 1)).toBe("C:\\Users");
    const unix = splitTreePath("/home/a")!;
    expect([unix.root, unix.rest]).toEqual(["/", ["home", "a"]]);
    expect(treeAncestor(unix, 2)).toBe("/home/a");
  });

  it("根の分からないパスは扱わない", () => {
    expect(splitTreePath("\\\\server")).toBeNull();
    expect(splitTreePath("mtp://phone")).toBeNull();
  });
});
