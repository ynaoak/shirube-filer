import { describe, expect, it } from "vitest";
import { toolbarLayout } from "./usePaneWidth";

describe("toolbarLayout", () => {
  it("chips は 1040 以上でラベル、640 以上でアイコン、未満は畳む", () => {
    expect(toolbarLayout(1040).chips).toBe("labels");
    expect(toolbarLayout(1039).chips).toBe("icons");
    expect(toolbarLayout(640).chips).toBe("icons");
    expect(toolbarLayout(639).chips).toBe("folded");
  });

  it("副次ボタンは 400 以上、新規作成は 320 以上で出す", () => {
    expect(toolbarLayout(400).showSecondary).toBe(true);
    expect(toolbarLayout(399).showSecondary).toBe(false);
    expect(toolbarLayout(320).showCreate).toBe(true);
    expect(toolbarLayout(319).showCreate).toBe(false);
  });

  it("測定前（Infinity）は最も広い扱い", () => {
    expect(toolbarLayout(Number.POSITIVE_INFINITY)).toEqual({
      chips: "labels",
      showSecondary: true,
      showCreate: true,
    });
  });
});
