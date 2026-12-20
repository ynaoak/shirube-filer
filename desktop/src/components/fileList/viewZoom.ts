import type { ViewMode } from "../../types/fileListTypes";

/**
 * 表示形式の切替ルール（Explorer / Finder に近い操作感）。
 *
 * - Ctrl/⌘ + ホイール・ピンチ・Ctrl + "+" "-": 詳細 → 一覧 → サムネイル 48 → … → 256 の
 *   「密度の梯子」を一段ずつ動く（サイズも含めた切替）。
 * - Shift + ホイール: 詳細 ↔ 一覧 ↔ サムネイルの3段だけを動く（サイズは触らない）。
 *
 * 拡大方向（ホイール上、"+"）で右へ、縮小方向で左へ動く。
 */

/** サムネイル一辺の候補（px）。小さい順。 */
export const GRID_SIZES = [48, 64, 96, 128, 160, 192, 256] as const;

export type GridItemSize = (typeof GRID_SIZES)[number];

export type ViewStep = {
  mode: ViewMode;
  /** grid のときの一辺（px）。他のモードでは使わない。 */
  gridSize?: GridItemSize;
};

/** 密度の高い順。index がそのまま段数になる。 */
export const VIEW_STEPS: ViewStep[] = [
  { mode: "details" },
  { mode: "compact" },
  ...GRID_SIZES.map((gridSize): ViewStep => ({ mode: "grid", gridSize })),
];

/** 値が梯子の候補サイズかどうか（localStorage の値の検証用）。 */
export function isGridSize(v: number): v is GridItemSize {
  return (GRID_SIZES as readonly number[]).includes(v);
}

/**
 * 現在の状態が梯子のどの段にいるかを返す。
 *
 * 候補に無いサイズ（通常は起きないが、将来候補を変えた後に古い値が残る場合など）は
 * 最も近い段として扱う。段に無い値に留まり続けて「押しても変わらない」ように
 * 見えるのを避けるため。
 */
export function viewStepIndex(mode: ViewMode, gridSize: number): number {
  if (mode === "details") return 0;
  if (mode === "compact") return 1;
  let best = 0;
  for (let i = 1; i < GRID_SIZES.length; i++) {
    if (Math.abs(GRID_SIZES[i] - gridSize) < Math.abs(GRID_SIZES[best] - gridSize)) best = i;
  }
  return 2 + best;
}

/**
 * 一段ぶん動かした先を返す。両端では動かない（端で反対側へ回り込むと、
 * 詳細表示から一気に最大サムネイルへ飛んで面食らうため）。
 */
export function stepView(mode: ViewMode, gridSize: number, direction: 1 | -1): ViewStep {
  const current = viewStepIndex(mode, gridSize);
  const next = Math.min(VIEW_STEPS.length - 1, Math.max(0, current + direction));
  return VIEW_STEPS[next];
}

const MODE_ORDER: ViewMode[] = ["details", "compact", "grid"];

/**
 * 表示モードだけを一段動かす（Shift + ホイール）。サムネイルのサイズは
 * 呼び出し側が保持したままにする。両端では動かない。
 */
export function stepMode(mode: ViewMode, direction: 1 | -1): ViewMode {
  const i = MODE_ORDER.indexOf(mode);
  const next = Math.min(MODE_ORDER.length - 1, Math.max(0, i + direction));
  return MODE_ORDER[next];
}

/** ツールバーのサイズ切替用。候補を順に回し、末尾の次は先頭へ戻る。 */
export function nextGridSize(size: number): GridItemSize {
  const i = GRID_SIZES.findIndex((s) => s === size);
  return GRID_SIZES[(i + 1) % GRID_SIZES.length];
}

/** ホイール量を px 相当へ正規化する（行単位・ページ単位で来る環境がある）。 */
export function normalizeWheelDelta(
  e: { deltaY: number; deltaX: number; deltaMode: number },
  pageSize = 800,
): number {
  // macOS や一部の Windows では Shift + ホイールが OS 側で横スクロールに
  // 変換され、deltaY が 0 で deltaX に値が入る。
  const d = e.deltaY !== 0 ? e.deltaY : e.deltaX;
  if (e.deltaMode === 1) return d * 16;
  if (e.deltaMode === 2) return d * pageSize;
  return d;
}

export type WheelStepperOptions = {
  /** この量（px）が溜まったら一段動く。 */
  threshold?: number;
  /** 一段動いた直後に入力を無視する時間（ms）。慣性スクロールで連続して飛ぶのを防ぐ。 */
  cooldownMs?: number;
  /** 前回の入力からこれだけ空いたら溜めた量を捨てる（ms）。 */
  idleResetMs?: number;
};

/**
 * ホイール量を溜めて、しきい値ごとに 1 / -1 を返すステッパ。
 *
 * トラックパッドやピンチは細かい delta を大量に出すため、1 イベント 1 段にすると
 * 一瞬で端まで走ってしまう。ジェスチャの開始は即 1 段、以降はしきい値ごとに 1 段。
 * 戻り値は「上へ回した（delta < 0）= 拡大方向 = 1」。0 は動かさない。
 */
export function createWheelStepper(opts: WheelStepperOptions = {}) {
  const { threshold = 100, cooldownMs = 120, idleResetMs = 250 } = opts;
  let acc = 0;
  let lastTime = -Infinity;
  let cooldownUntil = -Infinity;
  /** 直近の入力の向き（-1 / 1）。0 は未入力。 */
  let lastDir = 0;
  return (delta: number, now: number): 1 | -1 | 0 => {
    if (delta === 0) return 0;
    const idle = now - lastTime > idleResetMs;
    lastTime = now;
    // 向きが反転したら別の操作として扱う。クールダウンは同じ向きへの連続（慣性）を
    // 間引くためのものなので、すぐ逆へ回したときは止めない（しきい値は効かせる）。
    if (!idle && lastDir !== 0 && Math.sign(delta) !== lastDir) {
      lastDir = Math.sign(delta);
      cooldownUntil = -Infinity;
      acc = 0;
    }
    if (now < cooldownUntil) return 0;
    // 間が空いた・向きが反転した場合は別のジェスチャとして溜め直す。
    // ジェスチャの最初の1回は量に関係なく即1段動かす。macOS の WebKit では
    // マウス1ノッチが数 px しか来ないことがあり、しきい値まで溜めると
    // 「回しても変わらない」になるため。続けて回した分だけをしきい値で間引く。
    if (idle) {
      lastDir = Math.sign(delta);
      acc = 0;
      cooldownUntil = now + cooldownMs;
      return delta < 0 ? 1 : -1;
    }
    if (Math.sign(acc) !== Math.sign(delta)) acc = 0;
    acc += delta;
    if (Math.abs(acc) < threshold) return 0;
    const dir = acc < 0 ? 1 : -1;
    acc = 0;
    cooldownUntil = now + cooldownMs;
    return dir;
  };
}
