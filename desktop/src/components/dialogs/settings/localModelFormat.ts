/** バイト数を GB（10^9）表記にする。モデルの公称サイズと揃えるため GiB ではない。 */
export function formatGb(bytes: number): string {
  return (bytes / 1_000_000_000).toFixed(1);
}

/** 0〜100 の整数（total が 0 以下なら 0）。 */
export function percent(downloaded: number, total: number): number {
  if (total <= 0) return 0;
  return Math.min(100, Math.max(0, Math.floor((downloaded / total) * 100)));
}

/** 16GB 未満（10^9 バイト換算、catalog.rs の判定と同じ）か。 */
export function isLowRam(totalRamBytes: number): boolean {
  return Math.floor(totalRamBytes / 1_000_000_000) < 16;
}

export type DownloadPhase = "downloading" | "verifying";
/** `llm:download-progress` の本文。 */
export type DownloadProgress = { id: string; downloaded: number; total: number; phase: DownloadPhase };
/** `llm_current_download` の結果。 */
export type CurrentDownload = { modelId: string; downloaded: number; total: number; phase: DownloadPhase };

/** 設定画面を開いた時点で進行中のダウンロードを、進捗イベントと同じ形にする。 */
export function progressFromCurrent(cur: CurrentDownload): DownloadProgress {
  return { id: cur.modelId, downloaded: cur.downloaded, total: cur.total, phase: cur.phase };
}

type T = (key: string, opts?: Record<string, unknown>) => string;

/** 進捗バーの下の文。進捗がまだ無ければ「準備中…」、検証中は「検証中…」。 */
export function progressText(p: DownloadProgress | null, t: T): string {
  if (!p) return t("settings.llmPreparing");
  if (p.phase === "verifying") return t("settings.llmVerifying");
  return t("settings.llmProgress", {
    done: formatGb(p.downloaded),
    total: formatGb(p.total),
    percent: percent(p.downloaded, p.total),
  });
}
