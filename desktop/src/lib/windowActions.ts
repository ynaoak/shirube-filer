import { getCurrentWindow } from "@tauri-apps/api/window";
import type { ShortcutAction } from "../types/keybinding";

/** ウィンドウ状態の読み書きに必要な最小限の操作（テストで差し替えられるよう分離）。 */
export type WindowHandle = {
  isMaximized: () => Promise<boolean>;
  maximize: () => Promise<void>;
  unmaximize: () => Promise<void>;
  minimize: () => Promise<void>;
  isFullscreen: () => Promise<boolean>;
  setFullscreen: (fullscreen: boolean) => Promise<void>;
};

export type WindowAction = Extract<ShortcutAction, `window.${string}`>;

export const WINDOW_ACTIONS: readonly WindowAction[] = [
  "window.toggleMaximize",
  "window.maximize",
  "window.restore",
];

/**
 * ウィンドウ操作アクションを実行する。
 *
 * - toggleMaximize: Windows/Linux は「最大化 ⇔ 元に戻す」。macOS は純正の
 *   ⌃⌘F（緑ボタン既定動作）に合わせて「フルスクリーン ⇔ 元に戻す」。
 *   どの OS でもフルスクリーン中なら、まずフルスクリーンを解除する。
 * - maximize: 最大化（macOS では「拡大」）。フルスクリーン中は何もしない。
 * - restore:  フルスクリーンなら解除、最大化なら元のサイズへ戻す。
 *   Windows/Linux では Windows 標準の Win+↓ に合わせ、元のサイズのときは最小化する。
 */
export async function runWindowAction(
  action: WindowAction,
  isMac: boolean,
  win: WindowHandle = getCurrentWindow(),
): Promise<void> {
  const fullscreen = await win.isFullscreen().catch(() => false);
  switch (action) {
    case "window.toggleMaximize": {
      if (fullscreen) return win.setFullscreen(false);
      if (isMac) return win.setFullscreen(true);
      return (await win.isMaximized()) ? win.unmaximize() : win.maximize();
    }
    case "window.maximize": {
      if (fullscreen) return;
      if (!(await win.isMaximized())) await win.maximize();
      return;
    }
    case "window.restore": {
      if (fullscreen) return win.setFullscreen(false);
      if (await win.isMaximized()) return win.unmaximize();
      if (!isMac) await win.minimize();
      return;
    }
  }
}
