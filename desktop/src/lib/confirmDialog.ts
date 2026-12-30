/**
 * 答えるまで待つ確認ダイアログ。
 *
 * Tauri の dialog プラグインは window.confirm を非同期版に差し替えるうえ、権限が無くて
 * 失敗する。`if (!window.confirm(...)) return` は素通りするので、こちらを使うこと。
 *
 * React の外（操作キューなど）からも、どのウィンドウからも呼べるよう、自前でマウントする。
 * 何かに失敗したときは false（実行しない）。
 */
import { Component, createElement, useEffect, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import ConfirmDialog, { type ConfirmOptions } from "../components/common/ConfirmDialog";

export type { ConfirmOptions };

let tail: Promise<unknown> = Promise.resolve();
let open = false;

/** 表示中か。window の capture で受けるショートカットは、表示中は何もしないこと。 */
export const isConfirmOpen = () => open;

class Guard extends Component<{ onError: () => void; children?: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  componentDidCatch() { this.props.onError(); }
  render() { return this.state.failed ? null : this.props.children; }
}

/** アンマウントされたら「いいえ」。 */
function CancelOnUnmount({ onUnmount, children }: { onUnmount: () => void; children?: ReactNode }) {
  useEffect(() => onUnmount, [onUnmount]);
  return children;
}

function show(options: ConfirmOptions): Promise<boolean> {
  return new Promise((resolve) => {
    const previous = document.activeElement as HTMLElement | null;
    const host = document.createElement("div");
    let root: ReturnType<typeof createRoot> | null = null;
    let done = false;

    const button = (kind: "ok" | "cancel") => host.querySelector<HTMLElement>(`[data-confirm-${kind}]`);
    const focusDefault = () => button(options.danger ? "cancel" : "ok")?.focus({ preventScroll: true });

    // window の capture で受けて、後ろの画面・モーダル・ショートカットに届かせない
    const onKey = (e: KeyboardEvent) => {
      e.stopPropagation();
      if (e.key === "Escape") {
        e.preventDefault();
        finish(false);
      } else if (e.key === "Tab") {
        e.preventDefault();
        (document.activeElement === button("cancel") ? button("ok") : button("cancel"))?.focus();
      } else if (e.repeat || !host.contains(e.target as Node)) {
        // 押しっぱなしのキーで決定しない
        e.preventDefault();
      }
    };
    // 後ろのメニューなどの「外側クリックで閉じる」を動かさない
    const onPointer = (e: Event) => {
      if (host.contains(e.target as Node)) e.stopPropagation();
    };
    const onFocus = (e: FocusEvent) => {
      if (!host.contains(e.target as Node)) focusDefault();
    };

    const finish = (ok: boolean) => {
      if (done) return;
      done = true;
      open = false;
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onPointer, true);
      window.removeEventListener("pointerdown", onPointer, true);
      document.removeEventListener("focusin", onFocus);
      // クリックやキー入力の処理中なので、後片付けは一拍おく
      setTimeout(() => { root?.unmount(); host.remove(); }, 0);
      host.style.display = "none";
      if (previous?.isConnected) previous.focus({ preventScroll: true });
      resolve(ok);
    };

    try {
      open = true;
      window.addEventListener("keydown", onKey, true);
      window.addEventListener("mousedown", onPointer, true);
      window.addEventListener("pointerdown", onPointer, true);
      document.addEventListener("focusin", onFocus);
      document.body.appendChild(host);
      root = createRoot(host);
      const cancel = () => finish(false);
      root.render(
        createElement(Guard, { onError: cancel },
          createElement(CancelOnUnmount, { onUnmount: cancel },
            createElement(ConfirmDialog, { ...options, onResult: finish }),
            createElement(AfterMount, { run: focusDefault }),
          ),
        ),
      );
    } catch (e) {
      console.error("[confirmDialog]", e);
      finish(false);
    }
  });
}

function AfterMount({ run }: { run: () => void }) {
  useEffect(run, [run]);
  return null;
}

/** 確認を出して答えを待つ。同時に呼ばれた分は順番に出す。 */
export function confirmDialog(options: ConfirmOptions): Promise<boolean> {
  const result = tail.then(() => show(options)).catch((e) => {
    console.error("[confirmDialog]", e);
    return false;
  });
  tail = result;
  return result;
}
