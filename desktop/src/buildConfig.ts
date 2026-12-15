const variant = (import.meta.env.VITE_BUILD_VARIANT ?? "") as string;

export const BUILD_VARIANT = variant as "msstore" | "mas" | "";

/**
 * Mac App Store 版。App Sandbox により外部プロセスの起動も待ち受けソケットも
 * できないため、ここでの制限は「技術的に不可能」なものが中心になる。
 */
const IS_MAS = variant === "mas";

/**
 * Microsoft Store 版。MSIX だが runFullTrust / Windows.FullTrustApplication の
 * パッケージ済みデスクトップアプリなので、OS レベルの機能制限は受けない。
 * したがって制限はストアの配信方式に由来するものだけに留める。
 */
const IS_MSSTORE = variant === "msstore";

/** PTY ターミナルペインが使用可能か。MAS は App Sandbox で PTY を起動できない。 */
export const HAS_TERMINAL = !IS_MAS;

/**
 * シェルコマンド実行（ユーザー定義コマンド／外部コマンド）が使用可能か。
 * Microsoft Store 版はフルトラストのため OS 制約を受けず、現在はどのビルドでも有効。
 * ただし MAS は App Sandbox で外部プロセスを起動できないため実際には動作しない
 * 可能性が高い。こちらは別途調査のうえ扱いを決める。
 */
export const HAS_SHELL_COMMANDS = true;

/**
 * 組み込みの静的サーバーが使用可能か。
 * MAS の App Sandbox には com.apple.security.network.server が無く待ち受けできない。
 */
export const HAS_BUILTIN_SERVER = !IS_MAS;

/**
 * アプリ内アップデート確認を表示するか。
 * ストア版（MAS / Microsoft Store）はストアが更新を配信するため無効。
 * Microsoft Store 版に残る唯一の制限がこれ。
 */
export const HAS_UPDATER = !IS_MAS && !IS_MSSTORE;

/**
 * 外部ターミナル起動が使用可能か。
 * MAS は App Sandbox により外部プロセスを起動できないため無効。
 */
export const HAS_EXTERNAL_TERMINAL = !IS_MAS;
