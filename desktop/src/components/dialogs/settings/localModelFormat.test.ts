import { describe, expect, it } from "vitest";
import { formatGb, isLowRam, percent, progressFromCurrent, progressText } from "./localModelFormat";

describe("localModelFormat", () => {
  it("formats GB with one decimal", () => {
    expect(formatGb(12_109_566_624)).toBe("12.1");
    expect(formatGb(0)).toBe("0.0");
  });
  it("computes clamped percent", () => {
    expect(percent(50, 200)).toBe(25);
    expect(percent(5, 0)).toBe(0);
    expect(percent(300, 200)).toBe(100);
  });
  it("flags RAM under 16GB", () => {
    expect(isLowRam(8_000_000_000)).toBe(true);
    expect(isLowRam(15_999_999_999)).toBe(true);
    expect(isLowRam(16 * 1024 ** 3)).toBe(false);
  });
});

describe("download progress text", () => {
  const t = (key: string, opts?: Record<string, unknown>) => (opts ? `${key}${JSON.stringify(opts)}` : key);
  it("shows preparing, progress and verifying", () => {
    expect(progressText(null, t)).toBe("settings.llmPreparing");
    expect(progressText({ id: "m", downloaded: 500_000_000, total: 2_000_000_000, phase: "downloading" }, t)).toBe(
      'settings.llmProgress{"done":"0.5","total":"2.0","percent":25}',
    );
    expect(progressText({ id: "m", downloaded: 2, total: 2, phase: "verifying" }, t)).toBe("settings.llmVerifying");
  });
  it("converts the in-flight download to a progress event", () => {
    expect(progressFromCurrent({ modelId: "m", downloaded: 1, total: 2, phase: "verifying" })).toEqual({
      id: "m",
      downloaded: 1,
      total: 2,
      phase: "verifying",
    });
  });
});
