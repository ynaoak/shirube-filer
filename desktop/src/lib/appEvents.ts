/**
 * Centralized CustomEvent name constants for cross-component communication.
 * Use these instead of raw string literals to prevent typos and enable
 * IDE navigation / find-usages.
 */
export const APP_EVENTS = {
  /** FileList → other panes: navigate to the same path (sync-nav feature). */
  SYNC_NAV: "kf-sync-nav",
  /** FileList → BookmarkPanel: current search query changed. */
  SEARCH_CHANGED: "kf-search-changed",
  /** BookmarkPanel → FileList: apply a saved search query. */
  APPLY_SAVED_QUERY: "kf-apply-saved-query",
  /** Terminal → PaneContainer: shell reported a new cwd via OSC 7. */
  TERMINAL_CWD: "kf-terminal-cwd",
  /** FileList → FileTreePanel: a directory was refreshed due to an FS change. */
  FS_DIR_CHANGED: "kf-fs-dir-changed",
  /** LayoutRoot → WindowTitleBar: the active folder path changed (drives the title). */
  ACTIVE_PATH: "kf-active-path",
  /** FileList/keybinding → BookmarkPanel: favorites list changed externally; reload. */
  BOOKMARKS_CHANGED: "kf-bookmarks-changed",
  /** BookmarkPanel → FileList: 指定パスの親フォルダを開いて、その項目を選択する
   *  （ラベル一覧からファイルを開くときの「場所を表示」相当）。 */
  REVEAL_PATH: "kf-reveal-path",
  /** FileList → LayoutRoot: プロジェクトタスクを持つマニフェスト（package.json /
   *  Cargo.toml / Makefile）にフォーカスが当たった。detail: { path: string } */
  MANIFEST_FOCUSED: "kf-manifest-focused",
  /** React の外（クラウド同期など）でファイルを削除したことの通知。
   *  LayoutRoot が受けて、タグ・カラーラベルの紐づけを捨てる。
   *  detail: { paths: string[] } */
  PATHS_DELETED: "kf-paths-deleted",
  /** Terminal → LayoutRoot: パスを新しいファイルタブで開く。
   *  detail: { path: string; selectPath?: string }（path はフォルダ、selectPath は開いた後に選択する項目） */
  OPEN_PATH_IN_NEW_TAB: "kf-open-path-in-new-tab",
  /** FileList → LayoutRoot: 「AI で整理…」の依頼ダイアログを開く。detail: { path: string }（対象フォルダ） */
  OPEN_ORGANIZE_REQUEST: "kf-open-organize-request",
  /** サムネイルを破棄して再生成させる通知（手動リフレッシュ）。
   *  Thumbnail が受けて、自分のパスが含まれていれば再要求する。detail: { paths: string[] } */
  THUMBNAILS_INVALIDATED: "kf-thumbnails-invalidated",
  /** 移動・リネームが成功したことの通知（検索結果の追従用）。detail: { from: string; to: string } */
  PATH_MOVED: "kf-path-moved",
  /** 削除が成功して項目が無くなったことの通知（検索結果の追従用）。detail: { paths: string[] }
   *  PATHS_DELETED と分けるのは、あちらを受けた LayoutRoot が後始末をした結果として
   *  これが出るため（同じ名前にすると循環する）。 */
  PATHS_FORGOTTEN: "kf-paths-forgotten",
} as const;

/** メイン → 設定ウィンドウ（Tauri イベント）: 開いている設定ウィンドウのタブを切り替える。payload: タブ id */
export const SETTINGS_OPEN_TAB_EVENT = "settings:open-tab";

export function notifyPathsForgotten(paths: string[]): void {
  if (paths.length === 0) return;
  window.dispatchEvent(new CustomEvent(APP_EVENTS.PATHS_FORGOTTEN, { detail: { paths } }));
}

export type AppEventName = (typeof APP_EVENTS)[keyof typeof APP_EVENTS];
