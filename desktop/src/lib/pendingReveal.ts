/**
 * 「新しいタブで開いた後に、そのタブでこの項目を選択したい」という予約。
 *
 * REVEAL_PATH イベントは全ペインの FileList が拾ってしまうため、新しく作る
 * タブ専用の選択予約はタブ id をキーにここへ預け、そのタブの FileList が
 * 最初に描画されるときに受け取る。
 */
const pending = new Map<string, string>();

export function setPendingReveal(tabId: string, path: string) {
  pending.set(tabId, path);
}

/** 予約を読む（消さない。StrictMode の二重描画でも同じ値が読めるように）。 */
export function peekPendingReveal(tabId: string): string | null {
  return pending.get(tabId) ?? null;
}

/** 予約を消す。読み取った側が、マウント後に呼ぶ。 */
export function clearPendingReveal(tabId: string) {
  pending.delete(tabId);
}
