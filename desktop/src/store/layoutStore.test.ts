import { describe, it, expect } from "vitest";
import { collectTerminalIds, layoutReducer } from "./layoutStore";
import type { LayoutNode, PaneNode, Tab, Workspace } from "../types/layout";

const fileTab = (id: string): Tab => ({
  id,
  paneType: "file",
  title: id,
  path: `/${id}`,
  history: [],
  historyIndex: 0,
});

const terminalTab = (id: string): Tab => ({
  id,
  paneType: "terminal",
  title: id,
  cwd: "/home/u",
  terminalId: `pty-${id}`,
});

const pane = (id: string, tabs: Tab[]): PaneNode => ({
  type: "pane",
  id,
  tabs,
  activeTabId: tabs[0].id,
});

const split = (id: string, children: LayoutNode[]): LayoutNode => ({
  type: "split",
  id,
  direction: "vertical",
  sizes: children.map(() => 100 / children.length),
  children,
});

const workspace = (root: LayoutNode, extra?: LayoutNode): Workspace => ({
  version: 3,
  groups: extra
    ? [
        { id: "g1", label: "1", root },
        { id: "g2", label: "2", root: extra },
      ]
    : [{ id: "g1", label: "1", root }],
  activeGroupId: "g1",
});

describe("collectTerminalIds", () => {
  it("木の奥にあるターミナルも集める", () => {
    const ws = workspace(
      split("root", [
        pane("p1", [fileTab("f1"), terminalTab("t1")]),
        split("inner", [pane("p2", [terminalTab("t2")])]),
      ])
    );
    expect(collectTerminalIds(ws)).toEqual(new Set(["pty-t1", "pty-t2"]));
  });

  it("非アクティブなグループのターミナルも数に入れる", () => {
    // グループを跨いだとき、見えていないグループのシェルを落とさないため
    const ws = workspace(
      pane("p1", [terminalTab("t1")]),
      pane("p2", [terminalTab("t2")])
    );
    expect(collectTerminalIds(ws)).toEqual(new Set(["pty-t1", "pty-t2"]));
  });

  it("ターミナルが無ければ空", () => {
    expect(collectTerminalIds(workspace(pane("p1", [fileTab("f1")])))).toEqual(new Set());
  });
});

describe("ペインを閉じたときのターミナル", () => {
  it("閉じたペインのタブは残ったペインへ移るので、シェルは生き残る", () => {
    // 分割が 1 つになると split ノードは消えて木の形が変わる（React では
    // 残ったペインも作り直しになる）。それでもタブ自体は失われないことを固定する。
    const ws = workspace(
      split("root", [
        pane("p1", [fileTab("f1")]),
        pane("p2", [terminalTab("t1")]),
      ])
    );
    const next = layoutReducer(ws, { type: "CLOSE_PANE", paneId: "p1" });
    const root = next.groups[0].root;

    expect(root.type).toBe("pane");
    expect(collectTerminalIds(next)).toEqual(new Set(["pty-t1"]));
  });

  it("ターミナルのあるペインを閉じると、そのタブは隣のペインへ引き継がれる", () => {
    const ws = workspace(
      split("root", [
        pane("p1", [fileTab("f1")]),
        pane("p2", [terminalTab("t1")]),
      ])
    );
    const next = layoutReducer(ws, { type: "CLOSE_PANE", paneId: "p2" });
    // タブは消えない（= シェルも片付けられない）
    expect(collectTerminalIds(next)).toEqual(new Set(["pty-t1"]));
  });

  it("タブを閉じたときはレイアウトから消える（片付けの対象になる）", () => {
    const ws = workspace(pane("p1", [fileTab("f1"), terminalTab("t1")]));
    const next = layoutReducer(ws, { type: "CLOSE_TAB", paneId: "p1", tabId: "t1" });
    expect(collectTerminalIds(next)).toEqual(new Set());
  });
});

describe("CLOSE_TAB", () => {
  it("最後の 1 枚を閉じるとペインごと消え、タブは隣のペインへ移らない", () => {
    const ws = workspace(
      split("root", [pane("p1", [fileTab("f1")]), pane("p2", [fileTab("f2")])])
    );
    const next = layoutReducer(ws, { type: "CLOSE_TAB", paneId: "p2", tabId: "f2" });
    // 子が 1 つになった split は畳まれ、残るのは p1 のみ
    const root = next.groups[0].root;
    expect(root.type).toBe("pane");
    expect((root as PaneNode).id).toBe("p1");
    // 閉じた f2 が p1 に混ざっていないこと（CLOSE_PANE との違い）
    expect((root as PaneNode).tabs.map((t) => t.id)).toEqual(["f1"]);
  });

  it("CLOSE_PANE は閉じたペインのタブを隣のペインへ引き継ぐ", () => {
    const ws = workspace(
      split("root", [pane("p1", [fileTab("f1")]), pane("p2", [fileTab("f2")])])
    );
    const next = layoutReducer(ws, { type: "CLOSE_PANE", paneId: "p2" });
    const root = next.groups[0].root;
    expect((root as PaneNode).tabs.map((t) => t.id)).toEqual(["f1", "f2"]);
  });
});

describe("REMAP_PATHS", () => {
  const at = (id: string, path: string, title: string, history: string[] = [path]): Tab => ({
    id,
    paneType: "file",
    title,
    path,
    history,
    historyIndex: history.length - 1,
  });
  const remap = (ws: Workspace, from: string, to: string) =>
    layoutReducer(ws, { type: "REMAP_PATHS", from, to });
  const tabsOf = (node: LayoutNode): Tab[] =>
    node.type === "pane" ? node.tabs : node.children.flatMap(tabsOf);

  it("非アクティブなグループと入れ子の分割にも適用し、履歴も付け替える", () => {
    const ws = workspace(
      split("s", [
        pane("p1", [at("t1", "/w/box", "box", ["/w", "/w/box", "/w/foobar"])]),
        split("s2", [pane("p2", [at("t2", "/w/box/sub", "sub")]), pane("p3", [at("t3", "/w", "w")])]),
      ]),
      pane("p4", [at("t4", "/w/box", "box")]),
    );
    const next = remap(ws, "/w/box", "/w/crate");
    const [t1, t2, t3] = tabsOf(next.groups[0].root);
    expect(t1).toMatchObject({ path: "/w/crate", title: "crate", history: ["/w", "/w/crate", "/w/foobar"], historyIndex: 2 });
    expect(t2).toMatchObject({ path: "/w/crate/sub", title: "sub", history: ["/w/crate/sub"] });
    expect(t3).toBe(tabsOf(ws.groups[0].root)[2]);
    expect(tabsOf(next.groups[1].root)[0]).toMatchObject({ path: "/w/crate", title: "crate" });
  });

  it("自分で変えた題名は残す", () => {
    const next = remap(workspace(pane("p", [at("t", "/w/box", "作業")])), "/w/box", "/w/crate");
    expect(tabsOf(next.groups[0].root)[0]).toMatchObject({ path: "/w/crate", title: "作業" });
  });

  it("アーカイブ内のパスは、ディスク側だけ付け替える", () => {
    const next = remap(
      workspace(
        pane("p", [
          at("t", "archive:///w/box/a.zip!/in/box", "box"),
          at("u", "archive:///w/box.zip!/", "box.zip"),
        ]),
      ),
      "/w/box.zip",
      "/w/new.zip",
    );
    const [t, u] = tabsOf(next.groups[0].root);
    expect(t).toMatchObject({ path: "archive:///w/box/a.zip!/in/box" });
    expect(u).toMatchObject({ path: "archive:///w/new.zip!/", title: "new.zip" });
    const moved = remap(next, "/w/box", "/w/crate");
    expect(tabsOf(moved.groups[0].root)[0]).toMatchObject({ path: "archive:///w/crate/a.zip!/in/box", title: "box" });
  });

  it("ターミナルの cwd も付け替える", () => {
    const next = remap(workspace(pane("p", [terminalTab("t")])), "/home/u", "/home/v");
    expect(tabsOf(next.groups[0].root)[0]).toMatchObject({ cwd: "/home/v", title: "t" });
  });

  it("変化が無ければ同一参照", () => {
    const ws = workspace(split("s", [pane("p", [at("t", "/w/foobar", "foobar")]), pane("q", [terminalTab("u")])]));
    expect(remap(ws, "/w/foo", "/w/bar")).toBe(ws);
  });
});
