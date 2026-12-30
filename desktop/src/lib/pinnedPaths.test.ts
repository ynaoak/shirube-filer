import { beforeEach, describe, expect, it } from "vitest";
import { forgetPins, loadPins, movePins, remapPins, removePins, savePins } from "./pinnedPaths";

describe("remapPins", () => {
  it("ファイルのリネームに追従する", () => {
    const pins = { "/w": ["/w/a.txt", "/w/b.txt"] };
    expect(remapPins(pins, "/w/a.txt", "/w/c.txt")).toEqual({ "/w": ["/w/c.txt", "/w/b.txt"] });
  });

  it("別フォルダへ移動したら移動先のレコードに移る", () => {
    const pins = { "/w": ["/w/a.txt"] };
    expect(remapPins(pins, "/w/a.txt", "/w/dest/a.txt")).toEqual({ "/w/dest": ["/w/dest/a.txt"] });
  });

  it("移動先に既存のレコードがあれば重複なくまとめる（末尾の区切りは無視して照合）", () => {
    const pins = { "/w": ["/w/a.txt", "/w/b.txt"], "/w/dest/": ["/w/dest/x", "/w/dest/a.txt"] };
    expect(remapPins(pins, "/w/a.txt", "/w/dest/a.txt")).toEqual({
      "/w": ["/w/b.txt"],
      // ピンは Set として読むので、レコード内の順序に意味は無い
      "/w/dest/": ["/w/dest/a.txt", "/w/dest/x"],
    });
  });

  it("フォルダのリネームで、中のレコード・下位のレコード・親でのピンがすべて付いてくる", () => {
    const pins = {
      "/w": ["/w/box"],
      "/w/box": ["/w/box/a"],
      "/w/box/sub": ["/w/box/sub/b"],
    };
    expect(remapPins(pins, "/w/box", "/w/crate")).toEqual({
      "/w": ["/w/crate"],
      "/w/crate": ["/w/crate/a"],
      "/w/crate/sub": ["/w/crate/sub/b"],
    });
  });

  it("前方一致するだけの兄弟は巻き込まない", () => {
    const pins = { "/a": ["/a/foobar"], "/a/foobar": ["/a/foobar/x"] };
    expect(remapPins(pins, "/a/foo", "/a/baz")).toBe(pins);
  });

  it("Windows のパスとドライブルート", () => {
    const pins = { "C:\\w": ["C:\\w\\a.txt"] };
    const out = remapPins(pins, "C:\\w\\a.txt", "C:\\a.txt");
    expect(out).toEqual({ "C:\\": ["C:\\a.txt"] });
    expect(remapPins(out, "C:\\a.txt", "C:\\w\\a.txt")).toEqual({ "C:\\w": ["C:\\w\\a.txt"] });
  });

  it('"/" 直下への移動', () => {
    expect(remapPins({ "/w": ["/w/a"] }, "/w/a", "/a")).toEqual({ "/": ["/a"] });
  });

  it("再帰検索でピン留めした深い項目は、検索ルート内ならそのレコードに残る", () => {
    const pins = { "/w": ["/w/s/t/a"] };
    expect(remapPins(pins, "/w/s/t/a", "/w/s/b")).toEqual({ "/w": ["/w/s/b"] });
    expect(remapPins(pins, "/w/s/t/a", "/other/a")).toEqual({ "/other": ["/other/a"] });
  });

  it("関係ない移動では同じ参照を返す", () => {
    const pins = { "/w": ["/w/a"], "/e": [] };
    expect(remapPins(pins, "/x", "/y")).toBe(pins);
    expect(remapPins(pins, "/w/a", "/w/a")).toBe(pins);
  });
});

describe("removePins", () => {
  it("削除されたパスと配下、削除されたフォルダのレコードを落とす", () => {
    const pins = {
      "/w": ["/w/box", "/w/box/deep", "/w/boxed"],
      "/w/box": ["/w/box/a"],
      "/w/box/sub/": ["/w/box/sub/b"],
    };
    expect(removePins(pins, ["/w/box"])).toEqual({ "/w": ["/w/boxed"] });
  });

  it("関係ない削除では同じ参照を返す", () => {
    const pins = { "/w": ["/w/a"] };
    expect(removePins(pins, ["/x"])).toBe(pins);
    expect(removePins(pins, [])).toBe(pins);
  });
});

describe("保存", () => {
  beforeEach(() => localStorage.clear());

  it("movePins / forgetPins は変化したレコードだけを書き換える", () => {
    savePins("/w", ["/w/a"]);
    localStorage.setItem("kf-home-path", "/w/a");
    movePins("/w/a", "/w/d/a");
    expect(localStorage.getItem("kf-pinned-/w")).toBeNull();
    expect(loadPins("/w/d")).toEqual(["/w/d/a"]);
    expect(localStorage.getItem("kf-home-path")).toBe("/w/a");
    forgetPins(["/w/d/a"]);
    expect(localStorage.getItem("kf-pinned-/w/d")).toBeNull();
  });

  it("壊れたレコードは読み飛ばし、上書きもしない", () => {
    localStorage.setItem("kf-pinned-/w/d", "{broken");
    localStorage.setItem("kf-pinned-/obj", '{"a":1}');
    savePins("/w", ["/w/a"]);
    movePins("/w/a", "/w/d/a");
    forgetPins(["/w"]);
    expect(localStorage.getItem("kf-pinned-/w/d")).toBe("{broken");
    expect(localStorage.getItem("kf-pinned-/obj")).toBe('{"a":1}');
    expect(loadPins("/w/d")).toEqual([]);
  });
});
