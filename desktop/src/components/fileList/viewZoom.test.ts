import { describe, expect, it } from "vitest";
import {
  GRID_SIZES,
  VIEW_STEPS,
  createWheelStepper,
  nextGridSize,
  normalizeWheelDelta,
  stepMode,
  stepView,
  viewStepIndex,
} from "./viewZoom";

describe("梯子の段移動", () => {
  it("全段で viewStepIndex が index と一致する", () => {
    VIEW_STEPS.forEach((s, i) => {
      expect(viewStepIndex(s.mode, s.gridSize ?? 96)).toBe(i);
    });
    expect(VIEW_STEPS).toHaveLength(2 + GRID_SIZES.length);
  });

  it("拡大方向に端まで進み、端で止まる", () => {
    let step = VIEW_STEPS[0];
    const seen = [step];
    for (let i = 0; i < 20; i++) {
      step = stepView(step.mode, step.gridSize ?? 96, 1);
      seen.push(step);
    }
    expect(step).toEqual({ mode: "grid", gridSize: 256 });
    expect(seen.slice(0, 9).map((s) => s.gridSize ?? s.mode)).toEqual([
      "details", "compact", 48, 64, 96, 128, 160, 192, 256,
    ]);
  });

  it("縮小方向に端まで戻り、端で止まる", () => {
    let step = VIEW_STEPS[VIEW_STEPS.length - 1];
    for (let i = 0; i < 20; i++) step = stepView(step.mode, step.gridSize ?? 96, -1);
    expect(step).toEqual({ mode: "details" });
  });

  it("グリッドの最小から縮小すると一覧になる", () => {
    expect(stepView("grid", 48, -1)).toEqual({ mode: "compact" });
    expect(stepView("compact", 96, 1)).toEqual({ mode: "grid", gridSize: 48 });
  });

  it("候補に無いサイズは最も近い段として扱う", () => {
    expect(viewStepIndex("grid", 100)).toBe(viewStepIndex("grid", 96));
    expect(viewStepIndex("grid", 1000)).toBe(VIEW_STEPS.length - 1);
    expect(viewStepIndex("grid", 1)).toBe(2);
  });
});

describe("stepMode", () => {
  it("3段を端で止まりながら動く", () => {
    expect(stepMode("details", 1)).toBe("compact");
    expect(stepMode("compact", 1)).toBe("grid");
    expect(stepMode("grid", 1)).toBe("grid");
    expect(stepMode("grid", -1)).toBe("compact");
    expect(stepMode("compact", -1)).toBe("details");
    expect(stepMode("details", -1)).toBe("details");
  });
});

describe("nextGridSize", () => {
  it("順に進み末尾で先頭へ戻る", () => {
    expect(nextGridSize(48)).toBe(64);
    expect(nextGridSize(256)).toBe(48);
  });
});

describe("normalizeWheelDelta", () => {
  it("deltaY が 0 なら deltaX を使う（Shift + ホイールの横スクロール変換）", () => {
    expect(normalizeWheelDelta({ deltaY: 0, deltaX: -100, deltaMode: 0 })).toBe(-100);
    expect(normalizeWheelDelta({ deltaY: 30, deltaX: 5, deltaMode: 0 })).toBe(30);
  });
  it("行・ページ単位を px へ換算する", () => {
    expect(normalizeWheelDelta({ deltaY: 3, deltaX: 0, deltaMode: 1 })).toBe(48);
    expect(normalizeWheelDelta({ deltaY: 1, deltaX: 0, deltaMode: 2 }, 600)).toBe(600);
  });
});

describe("createWheelStepper", () => {
  it("1ノッチ(±100)で丁度1段、上が拡大(1)", () => {
    const s = createWheelStepper();
    expect(s(-100, 0)).toBe(1);
    const s2 = createWheelStepper();
    expect(s2(100, 0)).toBe(-1);
  });

  it("ジェスチャ開始は小さな delta でも即1段（macOS のマウス1ノッチ想定）", () => {
    const s = createWheelStepper();
    expect(s(-4, 0)).toBe(1);
    // 間を空けて回せば、毎回1段ずつ動く。
    expect(s(-4, 400)).toBe(1);
    expect(s(4, 800)).toBe(-1);
  });

  it("続けて来る細かい delta はクールダウン後、合計がしきい値に達したときだけ1段", () => {
    const s = createWheelStepper();
    expect(s(-10, 0)).toBe(1); // 開始
    const results: number[] = [];
    // クールダウン(120ms)明けから 10ms 刻みで -10 ずつ。
    for (let i = 0; i < 10; i++) results.push(s(-10, 130 + i * 10));
    expect(results.filter((r) => r !== 0)).toEqual([1]);
    expect(results[9]).toBe(1);
  });

  it("クールダウン中は無視し、明けたら溜め直す", () => {
    const s = createWheelStepper();
    expect(s(-100, 0)).toBe(1);
    expect(s(-100, 50)).toBe(0);
    expect(s(-100, 100)).toBe(0);
    // クールダウン中の入力も最終入力時刻を更新するので idle 扱いにならず、
    // 明けた後はしきい値ぶん溜まったところで動く。
    expect(s(-100, 121)).toBe(1);
  });

  it("向きが反転したら溜めを捨てる", () => {
    const s = createWheelStepper();
    expect(s(-10, 0)).toBe(1); // 開始
    expect(s(-60, 130)).toBe(0);
    expect(s(60, 140)).toBe(0); // 反転: -60 を捨て +60 から
    expect(s(40, 150)).toBe(-1); // +100
  });

  it("クールダウン中でも逆向きは止めず、しきい値で1段", () => {
    const s = createWheelStepper();
    expect(s(-120, 0)).toBe(1);
    expect(s(120, 30)).toBe(-1);
  });

  it("入力が途切れたら新しいジェスチャとして即1段", () => {
    const s = createWheelStepper();
    expect(s(-10, 0)).toBe(1);
    expect(s(-60, 130)).toBe(0);
    expect(s(-10, 500)).toBe(1); // 250ms 超: 溜めを捨てて開始扱い
  });

  it("delta 0 は何もしない", () => {
    const s = createWheelStepper();
    expect(s(0, 0)).toBe(0);
  });
});
