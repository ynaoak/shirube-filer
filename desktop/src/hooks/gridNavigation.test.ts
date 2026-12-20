import { describe, expect, it } from "vitest";
import { nextGridIndex } from "./gridNavigation";

describe("nextGridIndex（グリッド表示のキー移動）", () => {
  // 10 件 / 4 列:  0 1 2 3 / 4 5 6 7 / 8 9
  it("左右は前後の項目へ移動し、端で止まる", () => {
    expect(nextGridIndex(5, "right", 4, 10)).toBe(6);
    expect(nextGridIndex(5, "left", 4, 10)).toBe(4);
    expect(nextGridIndex(0, "left", 4, 10)).toBe(0);
    expect(nextGridIndex(9, "right", 4, 10)).toBe(9);
    // 行をまたぐ
    expect(nextGridIndex(3, "right", 4, 10)).toBe(4);
    expect(nextGridIndex(4, "left", 4, 10)).toBe(3);
  });

  it("上下は列数ぶん移動する", () => {
    expect(nextGridIndex(1, "down", 4, 10)).toBe(5);
    expect(nextGridIndex(5, "up", 4, 10)).toBe(1);
  });

  it("先頭行で上へ、最終行で下へ行っても動かない", () => {
    expect(nextGridIndex(2, "up", 4, 10)).toBe(2);
    expect(nextGridIndex(9, "down", 4, 10)).toBe(9);
    expect(nextGridIndex(8, "down", 4, 10)).toBe(8);
  });

  it("部分行の手前から下へ行くと最後の項目へ移動する", () => {
    expect(nextGridIndex(6, "down", 4, 10)).toBe(9);
    expect(nextGridIndex(7, "down", 4, 10)).toBe(9);
    expect(nextGridIndex(4, "down", 4, 10)).toBe(8);
  });

  it("列数 1 では上下が ±1 と同じ", () => {
    expect(nextGridIndex(3, "down", 1, 10)).toBe(4);
    expect(nextGridIndex(3, "up", 1, 10)).toBe(2);
    expect(nextGridIndex(9, "down", 1, 10)).toBe(9);
    expect(nextGridIndex(0, "up", 1, 10)).toBe(0);
  });

  it("列数が 1 未満なら 1 として扱う", () => {
    expect(nextGridIndex(3, "down", 0, 10)).toBe(4);
    expect(nextGridIndex(3, "up", -2, 10)).toBe(2);
  });

  it("列数が件数以上なら 1 行だけ。上下は動かない", () => {
    expect(nextGridIndex(2, "down", 10, 5)).toBe(2);
    expect(nextGridIndex(2, "up", 10, 5)).toBe(2);
  });

  it("フォーカスが範囲外なら先頭へ、空リストなら変化なし", () => {
    expect(nextGridIndex(-1, "down", 4, 10)).toBe(0);
    expect(nextGridIndex(-1, "right", 4, 10)).toBe(0);
    expect(nextGridIndex(99, "up", 4, 10)).toBe(0);
    expect(nextGridIndex(-1, "down", 4, 0)).toBe(-1);
    expect(nextGridIndex(0, "right", 4, 0)).toBe(0);
  });
});
