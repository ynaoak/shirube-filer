import { useEffect } from "react";
import { APP_EVENTS } from "../lib/appEvents";
import type { Edit } from "../lib/sharedStore";

/**
 * 保存している一覧の中のパスを、移動/リネームに追従させる。
 *
 * 書き換えるのは移動した当のウィンドウだけ（他のウィンドウは保存の通知で読み直す）。
 * 引数の関数は固定のものを渡すこと。
 */
export function useFollowStoredPaths<T>(
  remap: (items: T, from: string, to: string) => T,
  edit: (fn: Edit<T>) => void,
) {
  useEffect(() => {
    const onMoved = (e: Event) => {
      const { from, to, remote } = (e as CustomEvent).detail as { from: string; to: string; remote?: boolean };
      if (!remote) edit((prev) => remap(prev, from, to));
    };
    window.addEventListener(APP_EVENTS.PATH_MOVED, onMoved);
    return () => window.removeEventListener(APP_EVENTS.PATH_MOVED, onMoved);
  }, [remap, edit]);
}
