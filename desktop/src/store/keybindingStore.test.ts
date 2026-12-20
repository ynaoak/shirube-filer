import { afterEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_BINDINGS,
  keyAppliesToPlatform,
  matchBinding,
  shortcutLabelFor,
} from "./keybindingStore";

type Ev = { key: string; ctrlKey?: boolean; shiftKey?: boolean; altKey?: boolean; metaKey?: boolean };
const ev = (e: Ev) => e as unknown as KeyboardEvent;

function setUserAgent(ua: string) {
  vi.stubGlobal("navigator", { userAgent: ua });
}
const WIN_UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Edg/120";
const MAC_UA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15";

afterEach(() => vi.unstubAllGlobals());

describe("keyAppliesToPlatform", () => {
  it("platform 未指定は全 OS で有効", () => {
    expect(keyAppliesToPlatform({ key: "a" }, true)).toBe(true);
    expect(keyAppliesToPlatform({ key: "a" }, false)).toBe(true);
  });
  it("mac / nonMac を区別する", () => {
    expect(keyAppliesToPlatform({ key: "a", platform: "mac" }, true)).toBe(true);
    expect(keyAppliesToPlatform({ key: "a", platform: "mac" }, false)).toBe(false);
    expect(keyAppliesToPlatform({ key: "a", platform: "nonMac" }, true)).toBe(false);
    expect(keyAppliesToPlatform({ key: "a", platform: "nonMac" }, false)).toBe(true);
  });
});

describe("ウィンドウ操作の既定バインド (Windows)", () => {
  it("F11 で最大化切り替え", () => {
    setUserAgent(WIN_UA);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "F11" }), "window.toggleMaximize")).toBe(true);
  });
  it("Win+↑ で最大化、Win+↓ で元に戻す", () => {
    setUserAgent(WIN_UA);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "ArrowUp", metaKey: true }), "window.maximize")).toBe(true);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "ArrowDown", metaKey: true }), "window.restore")).toBe(true);
  });
  it("Win+↑/↓ は親フォルダ/開くに当たらない（macOS 専用キー）", () => {
    setUserAgent(WIN_UA);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "ArrowUp", metaKey: true }), "file.navigateUp")).toBe(false);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "ArrowDown", metaKey: true }), "file.open")).toBe(false);
  });
  it("macOS 用の ⌃⌘F は Windows では無効", () => {
    setUserAgent(WIN_UA);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "f", ctrlKey: true, metaKey: true }), "window.toggleMaximize")).toBe(false);
  });
  it("表示ラベルは F11 / Win+ArrowUp", () => {
    setUserAgent(WIN_UA);
    expect(shortcutLabelFor(DEFAULT_BINDINGS, "window.toggleMaximize")).toBe("F11");
    expect(shortcutLabelFor(DEFAULT_BINDINGS, "window.maximize")).toBe("Win+ArrowUp");
  });
});

describe("ウィンドウ操作の既定バインド (macOS)", () => {
  it("F11 / ⌃⌘F でフルスクリーン切り替え", () => {
    setUserAgent(MAC_UA);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "f", ctrlKey: true, metaKey: true }), "window.toggleMaximize")).toBe(true);
    expect(matchBinding(DEFAULT_BINDINGS, ev({ key: "F11" }), "window.toggleMaximize")).toBe(true);
  });
  it("⌘↑/⌘↓ は従来どおり親フォルダ/開くで、ウィンドウ操作には当たらない", () => {
    setUserAgent(MAC_UA);
    const up = ev({ key: "ArrowUp", metaKey: true });
    const down = ev({ key: "ArrowDown", metaKey: true });
    expect(matchBinding(DEFAULT_BINDINGS, up, "file.navigateUp")).toBe(true);
    expect(matchBinding(DEFAULT_BINDINGS, down, "file.open")).toBe(true);
    expect(matchBinding(DEFAULT_BINDINGS, up, "window.maximize")).toBe(false);
    expect(matchBinding(DEFAULT_BINDINGS, down, "window.restore")).toBe(false);
  });
  it("最大化/元に戻すは macOS では既定キーなし", () => {
    setUserAgent(MAC_UA);
    expect(shortcutLabelFor(DEFAULT_BINDINGS, "window.maximize")).toBeUndefined();
    expect(shortcutLabelFor(DEFAULT_BINDINGS, "window.toggleMaximize")).toBe("⌃⌘F");
  });
});
