import { useEffect, useRef } from "react";
import type { KeyBinding } from "../types/keybinding";
import { isMacPlatform, matchBinding } from "../store/keybindingStore";
import { runWindowAction, WINDOW_ACTIONS } from "../lib/windowActions";
import { isConfirmOpen } from "../lib/confirmDialog";

/** キー割り当ての入力中（設定画面のキー取得欄）であることを示す属性。 */
export const KEY_CAPTURE_ATTR = "data-key-capture";

/**
 * ウィンドウ操作（最大化/元に戻す/切り替え）のショートカットを受ける。
 *
 * capture フェーズで window に張るのは、
 *  - ファイル一覧などの子要素の keydown ハンドラより先に処理するため
 *    （Windows の Win+↑ は旧設定の ⌘↑=親フォルダ と同じ meta+ArrowUp で届く）
 *  - テキスト入力中でも F11 等を効かせるため
 * 設定画面でキーを割り当て中のときだけは横取りしない。
 */
export function useWindowShortcuts(bindings: KeyBinding[]) {
  const bindingsRef = useRef(bindings);
  bindingsRef.current = bindings;

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      // 確認ダイアログの表示中は、後ろを操作させない
      if (e.defaultPrevented || e.isComposing || isConfirmOpen()) return;
      const target = e.target as Element | null;
      if (target?.closest?.(`[${KEY_CAPTURE_ATTR}]`)) return;
      const action = WINDOW_ACTIONS.find((a) => matchBinding(bindingsRef.current, e, a));
      if (!action) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.repeat) return; // 押しっぱなしで最大化/復元を往復させない
      runWindowAction(action, isMacPlatform()).catch(() => {});
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);
}
