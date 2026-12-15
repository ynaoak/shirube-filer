/**
 * ローカル LLM による整理（「AI で整理…」）のフロント側の純粋ロジック。
 * Rust 側（src-tauri/src/local_llm/runner.rs・agent.rs）のエラーキー・進捗イベントに合わせる。
 */

type T = (key: string, opts?: Record<string, unknown>) => string;

/** `organize_local_run` の進捗イベント名。 */
export const ORGANIZE_PROGRESS_EVENT = "llm:organize-progress";

/** `llm:organize-progress` の本文。 */
export type OrganizeProgress =
  | { kind: "loading"; model: string }
  | { kind: "step"; n: number; tool: string; summary: string }
  | { kind: "retry"; n: number; error: string }
  | { kind: "done"; reason: string };

/** `organize_local_run` の結果。`doneReason` はエージェントが終えた理由（理由が無ければ null）。 */
export type LocalRunResult<P> = { validated: P; doneReason: string | null };

/** エージェントが最後まで終えたときの `done.reason`。 */
export const DONE_FINISHED = "finished";

const ERR_NO_MODEL = "llm.error.noModel";
const ERR_CANCELLED = "llm.error.cancelled";
/** 詳細を伴わないエラーキー。 */
const PLAIN_ERRORS = new Set([
  ERR_NO_MODEL,
  "llm.error.busy",
  "llm.error.inUse",
  "llm.error.invalidFolder",
  ERR_CANCELLED,
]);
/** `キー:詳細` の形で返るエラーキー。 */
const DETAIL_ERRORS = new Set(["llm.error.loadFailed", "llm.error.cpuUnsupported", "llm.error.internal"]);
/** 途中で終えた理由ごとの注記（`organizeRequest.partial.*`）。 */
const PARTIAL_REASONS = new Set(["maxSteps", "timeout", "repeatedError", "contextFull"]);

/** ローカル整理の対象にできるフォルダか（ローカルの絶対パス。ホーム・仮想パスは不可）。
 *  Rust 側の `local_folder` と同じ判定（存在確認は Rust 側に任せる）。 */
export function canOrganizeLocally(path: string): boolean {
  if (!path || path.includes("://")) return false;
  return path.startsWith("/") || path.startsWith("\\\\") || /^[A-Za-z]:[\\/]/.test(path);
}

/** 2 つのパスが同じフォルダを指すか（区切り文字の違いと末尾の区切りを無視する）。 */
export function isSameFolder(a: string, b: string): boolean {
  const norm = (p: string) => {
    const s = p.replace(/\\/g, "/");
    const trimmed = s.replace(/\/+$/, "");
    return trimmed === "" ? s.slice(0, 1) : trimmed;
  };
  return norm(a) === norm(b);
}

export function isNoModelError(e: unknown): boolean {
  return e === ERR_NO_MODEL;
}

export function isCancelledError(e: unknown): boolean {
  return e === ERR_CANCELLED;
}

/** `organize_local_run` のエラーを表示用の文に変える。知らないものは internal 扱いで詳細に入れる。 */
export function llmErrorMessage(e: unknown, t: T): string {
  const raw = typeof e === "string" ? e : String(e);
  if (typeof e === "string") {
    if (PLAIN_ERRORS.has(raw)) return t(raw);
    const sep = raw.indexOf(":");
    if (sep > 0 && DETAIL_ERRORS.has(raw.slice(0, sep))) {
      return t(raw.slice(0, sep), { detail: raw.slice(sep + 1) });
    }
  }
  return t("llm.error.internal", { detail: raw });
}

/** ローカル AI 以外も返しうるコマンド（モデル削除・データ初期化）のエラーの表示。
 *  `llm.error.*` のキーなら翻訳し、それ以外はそのまま文字列にする。 */
export function backendErrorMessage(e: unknown, t: T): string {
  if (typeof e === "string" && e.startsWith("llm.error.")) return llmErrorMessage(e, t);
  return String(e);
}

/** `llm_models` の結果のうち、実行前の確認に使う部分。 */
export type ModelRamStatus = { name: string; minRamGb: number; ramOk: boolean; active: boolean };

/** 使用中のモデルがこの PC のメモリでは足りない（catalog.rs の判定 `ramOk`）なら、そのモデル。
 *  実行前に確認を出すかどうかに使う。 */
export function lowRamActiveModel<M extends ModelRamStatus>(models: M[]): M | null {
  return models.find((m) => m.active && !m.ramOk) ?? null;
}

/** 途中までの整理案に添える注記のキー。最後まで終えた（または理由が分からない）なら null。 */
export function doneReasonNoteKey(reason: string | null): string | null {
  if (reason === null || reason === DONE_FINISHED) return null;
  return `organizeRequest.partial.${PARTIAL_REASONS.has(reason) ? reason : "other"}`;
}

/** 進捗イベントの表示。 */
export function progressMessage(p: OrganizeProgress, t: T): string {
  switch (p.kind) {
    case "loading":
      return t("organizeRequest.progress.loading", { model: p.model });
    case "step":
      return t("organizeRequest.progress.step", { n: p.n, tool: p.tool, summary: p.summary });
    case "retry":
      return t("organizeRequest.progress.retry", { n: p.n, error: p.error });
    case "done":
      return t("organizeRequest.progress.done");
  }
}

// ── 依頼文の履歴（localStorage） ─────────────────────────────────────────────

export const REQUEST_HISTORY_KEY = "kf-organize-request-history";
export const REQUEST_HISTORY_MAX = 5;

type KeyValueStorage = Pick<Storage, "getItem" | "setItem">;

/** localStorage（使えない環境・アクセスで例外が出るときは null）。 */
function defaultStorage(): KeyValueStorage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

/** 新しい依頼文を先頭に足す（重複は前に寄せ、最大 [`REQUEST_HISTORY_MAX`] 件）。空は足さない。 */
export function addRequestHistory(history: string[], request: string): string[] {
  const r = request.trim();
  if (!r) return history;
  return [r, ...history.filter((h) => h !== r)].slice(0, REQUEST_HISTORY_MAX);
}

export function loadRequestHistory(storage: KeyValueStorage | null = defaultStorage()): string[] {
  try {
    const raw = storage?.getItem(REQUEST_HISTORY_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((x): x is string => typeof x === "string" && x.trim() !== "").slice(0, REQUEST_HISTORY_MAX);
  } catch {
    return [];
  }
}

export function saveRequestHistory(history: string[], storage: KeyValueStorage | null = defaultStorage()): void {
  try {
    storage?.setItem(REQUEST_HISTORY_KEY, JSON.stringify(history));
  } catch {
    // 保存できなくても整理は続ける
  }
}
