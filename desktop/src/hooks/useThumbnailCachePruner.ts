import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useUiSettings } from "../store/uiSettingsStore";

/** 起動直後はファイル一覧の読み込み・サムネイル生成を優先するため、少し待ってから初回を走らせる。 */
export const PRUNE_STARTUP_DELAY_MS = 10_000;
/** 起動しっぱなしでも肥大化しないよう、定期的にも回す。 */
export const PRUNE_INTERVAL_MS = 6 * 60 * 60 * 1000;

/** 設定値（0 = 無制限）を Rust コマンドの引数（None = 無制限）に変換する。 */
export function pruneArgs(maxAgeDays: number, maxMB: number) {
  return {
    maxAgeDays: maxAgeDays > 0 ? maxAgeDays : null,
    maxBytes: maxMB > 0 ? maxMB * 1024 * 1024 : null,
  };
}

export type PruneResult = { removedFiles: number; freedBytes: number; remainingBytes: number };

/**
 * 使われていないサムネイルキャッシュを自動削除する（メインウィンドウのみで使う）。
 * 起動 10 秒後・以後 6 時間ごと・設定変更時に `prune_thumbnail_cache` を呼ぶ。
 * 失敗してもアプリの動作には影響しないので握りつぶす。
 */
export function useThumbnailCachePruner(enabled: boolean) {
  const [settings] = useUiSettings();
  const { thumbnailCacheMaxAgeDays: maxAgeDays, thumbnailCacheMaxMB: maxMB } = settings;
  // 初回（起動時）だけ遅延し、設定変更による再実行は即時に回す。
  const firstRunRef = useRef(true);

  useEffect(() => {
    if (!enabled) return;
    const run = () => {
      invoke<PruneResult>("prune_thumbnail_cache", pruneArgs(maxAgeDays, maxMB)).catch(() => {});
    };
    let startTimer: number | undefined;
    if (firstRunRef.current) {
      firstRunRef.current = false;
      startTimer = window.setTimeout(run, PRUNE_STARTUP_DELAY_MS);
    } else {
      run();
    }
    const interval = window.setInterval(run, PRUNE_INTERVAL_MS);
    return () => {
      window.clearTimeout(startTimer);
      window.clearInterval(interval);
    };
  }, [enabled, maxAgeDays, maxMB]);
}
