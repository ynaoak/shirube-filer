import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({}) }));

import { runWindowAction, type WindowHandle } from "./windowActions";

function fakeWindow(init: { maximized?: boolean; fullscreen?: boolean } = {}) {
  const state = { maximized: !!init.maximized, fullscreen: !!init.fullscreen };
  const win: WindowHandle = {
    isMaximized: vi.fn(async () => state.maximized),
    maximize: vi.fn(async () => { state.maximized = true; }),
    unmaximize: vi.fn(async () => { state.maximized = false; }),
    minimize: vi.fn(async () => {}),
    isFullscreen: vi.fn(async () => state.fullscreen),
    setFullscreen: vi.fn(async (v: boolean) => { state.fullscreen = v; }),
  };
  return { win, state };
}

describe("runWindowAction (Windows/Linux)", () => {
  it("toggleMaximize: 通常 → 最大化 → 通常", async () => {
    const { win, state } = fakeWindow();
    await runWindowAction("window.toggleMaximize", false, win);
    expect(state.maximized).toBe(true);
    await runWindowAction("window.toggleMaximize", false, win);
    expect(state.maximized).toBe(false);
    expect(win.setFullscreen).not.toHaveBeenCalled();
  });
  it("maximize は最大化済みなら何もしない", async () => {
    const { win } = fakeWindow({ maximized: true });
    await runWindowAction("window.maximize", false, win);
    expect(win.maximize).not.toHaveBeenCalled();
  });
  it("restore: 最大化中は元に戻し、元のサイズなら最小化（Windows 標準の Win+↓）", async () => {
    const { win, state } = fakeWindow({ maximized: true });
    await runWindowAction("window.restore", false, win);
    expect(state.maximized).toBe(false);
    expect(win.minimize).not.toHaveBeenCalled();
    await runWindowAction("window.restore", false, win);
    expect(win.unmaximize).toHaveBeenCalledTimes(1);
    expect(win.minimize).toHaveBeenCalledTimes(1);
  });
});

describe("runWindowAction (macOS)", () => {
  it("toggleMaximize はフルスクリーンを切り替える", async () => {
    const { win, state } = fakeWindow();
    await runWindowAction("window.toggleMaximize", true, win);
    expect(state.fullscreen).toBe(true);
    await runWindowAction("window.toggleMaximize", true, win);
    expect(state.fullscreen).toBe(false);
    expect(win.maximize).not.toHaveBeenCalled();
  });
  it("restore はフルスクリーンを先に解除する", async () => {
    const { win, state } = fakeWindow({ fullscreen: true, maximized: true });
    await runWindowAction("window.restore", true, win);
    expect(state.fullscreen).toBe(false);
    expect(state.maximized).toBe(true);
  });
  it("restore は元のサイズでも最小化しない", async () => {
    const { win } = fakeWindow();
    await runWindowAction("window.restore", true, win);
    expect(win.minimize).not.toHaveBeenCalled();
  });
  it("maximize はフルスクリーン中は何もしない", async () => {
    const { win } = fakeWindow({ fullscreen: true });
    await runWindowAction("window.maximize", true, win);
    expect(win.maximize).not.toHaveBeenCalled();
  });
});
