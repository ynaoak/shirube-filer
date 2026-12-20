export type GridDirection = "up" | "down" | "left" | "right";

/**
 * グリッド（サムネイル／一覧）表示でのキー移動先インデックスを返す。
 * 行優先で並ぶ前提。columns は 1 未満なら 1 として扱う。
 */
export function nextGridIndex(
  current: number,
  dir: GridDirection,
  columns: number,
  length: number,
): number {
  if (length <= 0) return current;
  // フォーカスが未設定／範囲外なら先頭から始める。
  if (current < 0 || current >= length) return 0;
  const cols = columns >= 1 ? Math.floor(columns) : 1;
  switch (dir) {
    case "left":
      return Math.max(0, current - 1);
    case "right":
      return Math.min(length - 1, current + 1);
    case "up":
      return current - cols >= 0 ? current - cols : current;
    case "down": {
      if (current + cols < length) return current + cols;
      // 最終行が部分行のとき、下の行があるなら最後の項目へ（Explorer と同じ挙動）。
      if (Math.floor((length - 1) / cols) > Math.floor(current / cols)) return length - 1;
      return current;
    }
  }
}
