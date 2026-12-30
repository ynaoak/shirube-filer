import { describe, it, expect } from "vitest";
import { dimensionalIconArt, DIMENSIONAL_PALETTE } from "./dimensionalIconArt";
import type { FileIconKind } from "./fileIconSpec";

const kinds = Object.keys(DIMENSIONAL_PALETTE) as FileIconKind[];
const paperKinds = kinds.filter((k) => k !== "folder" && k !== "link");
const shapes = (k: FileIconKind) => dimensionalIconArt(k, "t").shapes;

describe("dimensionalIconArt", () => {
  it("色を除いても全種類の図形が互いに異なる", () => {
    expect(new Set(kinds.map((k) => JSON.stringify(shapes(k)))).size).toBe(kinds.length);
  });

  it("紙もの（ファイル）は紙本体が共通", () => {
    expect(new Set(paperKinds.map((k) => JSON.stringify(shapes(k)[0]))).size).toBe(1);
  });

  it("塗りも線もない図形がない（path の fill 省略は黒塗りになるので許さない）", () => {
    for (const kind of kinds) {
      for (const s of shapes(kind)) {
        expect(s.fill, kind).toBeTruthy();
        if (s.fill === "none") expect(s.tag === "path" && !!s.stroke && !!s.strokeWidth, kind).toBe(true);
      }
    }
  });
});
