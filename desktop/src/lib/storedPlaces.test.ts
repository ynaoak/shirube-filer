import { beforeEach, describe, expect, it, vi } from "vitest";
import { loadHomePath, loadRecentPaths, movePlaces, remapRecentPaths, saveHomePath, saveRecentPaths } from "./storedPlaces";

const RECENT = "kf-recent-paths";
const HOME = "kf-home-path";

describe("remapRecentPaths", () => {
  it("本体と配下を付け替え、順番は保つ", () => {
    expect(remapRecentPaths(["/x", "/w/box", "/w/box/sub"], "/w/box", "/w/crate"))
      .toEqual(["/x", "/w/crate", "/w/crate/sub"]);
  });

  it("前方一致するだけの兄弟は巻き込まず、変化が無ければ同じ参照を返す", () => {
    const list = ["/w/boxed", "/w"];
    expect(remapRecentPaths(list, "/w/box", "/w/crate")).toBe(list);
  });

  it("Windows のパス", () => {
    expect(remapRecentPaths(["C:\\w\\box\\sub", "C:\\w\\boxed"], "C:\\w\\box", "C:\\w\\crate"))
      .toEqual(["C:\\w\\crate\\sub", "C:\\w\\boxed"]);
  });

  it("archive:// はディスク上のアーカイブ側に追従する", () => {
    expect(remapRecentPaths(["archive:///w/box/a.zip!/w/box"], "/w/box", "/w/crate"))
      .toEqual(["archive:///w/crate/a.zip!/w/box"]);
  });

  it("付け替えで重複したら、新しい方（先頭側）を残す", () => {
    expect(remapRecentPaths(["/w/crate", "/x", "/w/box"], "/w/box", "/w/crate")).toEqual(["/w/crate", "/x"]);
  });
});

describe("保存", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.restoreAllMocks();
  });

  it("movePlaces は最近の場所とホームを付け替える", () => {
    saveRecentPaths(["/w/box/sub", "/w"]);
    saveHomePath("/w/box");
    movePlaces("/w/box", "/w/crate");
    expect(loadRecentPaths()).toEqual(["/w/crate/sub", "/w"]);
    expect(loadHomePath()).toBe("/w/crate");
  });

  it("ホームが配下でも付いてくる", () => {
    saveHomePath("/w/box/sub");
    movePlaces("/w/box", "/w/crate");
    expect(loadHomePath()).toBe("/w/crate/sub");
  });

  it("変化が無ければ書き込まない", () => {
    saveRecentPaths(["/w/boxed"]);
    saveHomePath("/w");
    const set = vi.spyOn(localStorage, "setItem");
    movePlaces("/w/box", "/w/crate");
    expect(set).not.toHaveBeenCalled();
  });

  it("未設定は未設定のまま", () => {
    movePlaces("/w/box", "/w/crate");
    expect(localStorage.getItem(HOME)).toBeNull();
    expect(localStorage.getItem(RECENT)).toBeNull();
  });

  it.each(["{broken", '{"a":1}', '["/w/box",1]', "null"])("壊れた値 %s は空として扱い、移動では触らない", (raw) => {
    localStorage.setItem(RECENT, raw);
    expect(loadRecentPaths()).toEqual([]);
    movePlaces("/w/box", "/w/crate");
    expect(localStorage.getItem(RECENT)).toBe(raw);
  });

  it("保存領域が例外を投げても落ちない", () => {
    const fail = () => { throw new Error("denied"); };
    vi.spyOn(localStorage, "getItem").mockImplementation(fail);
    vi.spyOn(localStorage, "setItem").mockImplementation(fail);
    expect(loadRecentPaths()).toEqual([]);
    expect(loadHomePath()).toBe("");
    expect(() => { movePlaces("/w/box", "/w/crate"); saveRecentPaths(["/a"]); saveHomePath("/a"); }).not.toThrow();
  });
});
