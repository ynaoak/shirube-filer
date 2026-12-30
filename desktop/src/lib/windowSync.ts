/**
 * このウィンドウで起きた移動・削除・お気に入りの変更を、他のウィンドウにも知らせる。
 * 受け取った側には `detail.remote` を付けて流すので、保存内容は書き換えないこと。
 */
import { APP_EVENTS } from "./appEvents";

const FORWARDED = [APP_EVENTS.PATH_MOVED, APP_EVENTS.PATHS_FORGOTTEN, APP_EVENTS.BOOKMARKS_CHANGED];

export function startWindowSync(): () => void {
  if (typeof BroadcastChannel === "undefined") return () => {};
  const channel = new BroadcastChannel("kf-window-events");
  const forward = (e: Event) => {
    const detail = (e as CustomEvent).detail as { remote?: boolean } | null;
    if (!detail?.remote) channel.postMessage({ type: e.type, detail });
  };
  channel.onmessage = ({ data }) => {
    const { type, detail } = data as { type: string; detail: object | null };
    window.dispatchEvent(new CustomEvent(type, { detail: { ...detail, remote: true } }));
  };
  FORWARDED.forEach((type) => window.addEventListener(type, forward));
  return () => {
    FORWARDED.forEach((type) => window.removeEventListener(type, forward));
    channel.close();
  };
}
