import { useCallback } from "react";
import { useTags } from "../store/tagStore";
import { useColorLabels } from "../store/colorLabelStore";
import { APP_EVENTS, notifyPathsForgotten } from "../lib/appEvents";
import { forgetPins, movePins } from "../lib/pinnedPaths";
import { moveBookmarks } from "../lib/bookmarks";
import { movePlaces } from "../lib/storedPlaces";

/**
 * ファイルの移動・リネームに、パス紐づけのメタデータを追従させる。
 *
 * タグ・カラーラベル・ピン留め・ブックマーク・最近開いた場所・ホームの場所は絶対パスで
 * 保存しているので、パスが変わると設定が迷子になる。移動/リネームを実行した箇所からこれを呼ぶ。
 * フォルダを動かした場合は配下も一緒に付け替わる。
 *
 * ```ts
 * const followPathChange = useFollowPathChange();
 * await invoke("rename_item", { src, newName });
 * followPathChange(src, newPath);
 * ```
 */
export function useFollowPathChange() {
  const { movePath: moveTags } = useTags();
  const { movePath: moveLabels } = useColorLabels();

  return useCallback(
    (from: string, to: string) => {
      if (!from || !to || from === to) return;
      moveTags(from, to);
      moveLabels(from, to);
      // 一覧側は PATH_MOVED を受けて保存値を読み直すので、通知より先に書き換える
      movePins(from, to);
      movePlaces(from, to);
      // 失敗しても中で処理されるので待たない
      void moveBookmarks(from, to);
      window.dispatchEvent(new CustomEvent(APP_EVENTS.PATH_MOVED, { detail: { from, to } }));
    },
    [moveTags, moveLabels]
  );
}

/**
 * 削除されたファイルのタグ・カラーラベル・ピン留めを捨てる。
 * フォルダを削除した場合は配下の分もまとめて消える。
 *
 * ゴミ箱行きか完全削除かは区別しない。ゴミ箱から戻したときにタグが復活
 * しなくなるが、消したはずのファイルの設定がいつまでも残って
 * ラベル一覧を汚す方が実害が大きいため。
 *
 * ピンはここで捨てる（PATHS_FORGOTTEN の受信側では捨てない）。このイベントは
 * AI 整理のゴミ箱送りでも出るが、あちらは元に戻せるようメタデータを残すため。
 */
export function useForgetPathMetadata() {
  const { removePaths: forgetTags } = useTags();
  const { removePaths: forgetLabels } = useColorLabels();

  return useCallback(
    (paths: string[]) => {
      if (paths.length === 0) return;
      forgetTags(paths);
      forgetLabels(paths);
      forgetPins(paths);
      notifyPathsForgotten(paths);
    },
    [forgetTags, forgetLabels]
  );
}
