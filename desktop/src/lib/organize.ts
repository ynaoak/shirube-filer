import type { UndoStep } from "../store/undoStore";
import type { UndoDeps } from "./undoExec";

// Rust 側 organize/model.rs（serde camelCase）のミラー。
export type PlanOp =
  | { kind: "mkdir"; path: string }
  | { kind: "move"; from: string; to: string }
  | { kind: "copy"; from: string; to: string }
  | { kind: "tag"; path: string; add: string[]; remove: string[] }
  | { kind: "label"; path: string; color: string | null }
  | { kind: "compress"; sources: string[]; to: string; format: "zip" | "targz" | "zstd" }
  | { kind: "extract"; archive: string; toDir: string }
  | { kind: "trash"; path: string };
export type PlanSource = { kind: "local"; model: string } | { kind: "mcp"; client: string };
export type OrganizePlan = {
  id: string;
  version: number;
  source: PlanSource;
  root: string;
  request: string;
  createdAt: number;
  rootFingerprint: string;
  ops: PlanOp[];
};
export type RejectReason =
  | "invalidName"
  | "reservedName"
  | "outsideRoot"
  | "tooDeep"
  | "extensionChanged"
  | "sourceMissing"
  | "sourceNotFile"
  | "duplicateSource"
  | "wouldOverwrite"
  | "conflictsWithMove"
  | "invalidColor"
  | "unsupportedArchive"
  | "tooManyFiles";
export type ValidatedPlan = {
  plan: OrganizePlan;
  ok: PlanOp[];
  rejected: { op: PlanOp; reason: RejectReason }[];
  stale: boolean;
};

type MoveOp = Extract<PlanOp, { kind: "move" }>;

const OLD_SEC = 24 * 60 * 60;

function norm(p: string): string {
  return p.replace(/\\/g, "/").replace(/\/+$/, "");
}

function dirOf(p: string): string {
  const n = norm(p);
  const i = n.lastIndexOf("/");
  return i < 0 ? "" : n.slice(0, i);
}

function isUnder(path: string, dir: string): boolean {
  return norm(path).startsWith(norm(dir) + "/");
}

/** 移動先フォルダごとにまとめる。folder は root 相対の表示名（root 直下は ""）。 */
export function groupByFolder(root: string, ops: PlanOp[]): { folder: string; moves: MoveOp[] }[] {
  const base = norm(root);
  const groups = new Map<string, MoveOp[]>();
  for (const op of ops) {
    if (op.kind !== "move") continue;
    const dir = dirOf(op.to);
    const folder = dir === base ? "" : dir.startsWith(base + "/") ? dir.slice(base.length + 1) : dir;
    const list = groups.get(folder);
    if (list) list.push(op);
    else groups.set(folder, [op]);
  }
  return [...groups].map(([folder, moves]) => ({ folder, moves }));
}

/**
 * プレビューで除外するときの、操作ごとのキー（mkdir は除外対象ではないので null）。
 * 種類を前に付ける（同じパスへのコピーとゴミ箱行きなどを別々に除外できるように）。
 */
export function exclusionKey(op: PlanOp): string | null {
  switch (op.kind) {
    case "mkdir":
      return null;
    case "move":
    case "copy":
      return `${op.kind}:${op.from}`;
    case "tag":
    case "label":
    case "trash":
      return `${op.kind}:${op.path}`;
    case "compress":
      return `compress:${op.to}`;
    case "extract":
      return `extract:${op.archive}`;
  }
}

/** コピー・圧縮・展開が読む元のパス。 */
function inputPaths(op: PlanOp): string[] {
  switch (op.kind) {
    case "copy":
      return [op.from];
    case "compress":
      return op.sources;
    case "extract":
      return [op.archive];
    default:
      return [];
  }
}

/**
 * 除外したコピー・圧縮・展開の入力（またはその親・配下）をゴミ箱へ送る操作の、除外キーの集合。
 * これらも実行しない（元を残すつもりで除外した操作の入力を消さないため）。
 */
export function blockedTrashKeys(ok: PlanOp[], excluded: Set<string>): Set<string> {
  // 大小無視で比べる（Rust 側の rel_key と同じ。大小を区別する FS では止めすぎるだけで、安全側）
  const fold = (p: string) => norm(p).toLowerCase();
  const inputs = ok.filter((op) => excluded.has(exclusionKey(op) ?? "")).flatMap(inputPaths).map(fold);
  const out = new Set<string>();
  for (const op of ok) {
    if (op.kind !== "trash") continue;
    const t = fold(op.path);
    if (inputs.some((i) => i === t || i.startsWith(t + "/") || t.startsWith(i + "/"))) {
      out.add(exclusionKey(op)!);
    }
  }
  return out;
}

/** 操作が新しく作るパス（その親フォルダの mkdir が必要になる）。 */
function createdPath(op: PlanOp): string | null {
  switch (op.kind) {
    case "mkdir":
      return op.path;
    case "move":
    case "copy":
    case "compress":
      return op.to;
    case "extract":
      return op.toDir;
    default:
      return null;
  }
}

/** 除外した操作、それに依存するゴミ箱行き、配下に作るものが残らなくなった mkdir を落とす。 */
export function selectOps(ok: PlanOp[], excluded: Set<string>): PlanOp[] {
  const blocked = blockedTrashKeys(ok, excluded);
  const kept = ok.filter((op) => {
    const key = exclusionKey(op);
    return key === null || (!excluded.has(key) && !blocked.has(key));
  });
  return kept.filter((op) => {
    if (op.kind !== "mkdir") return true;
    return kept.some((o) => {
      if (o.kind === "mkdir") return false;
      const p = createdPath(o);
      return p !== null && isUnder(p, op.path);
    });
  });
}

type ExecDeps = {
  invoke: UndoDeps["invoke"];
  followPathChange: UndoDeps["followPathChange"];
  getTags: (path: string) => string[];
  setFileTags: UndoDeps["setFileTags"];
  getColorLabel: (path: string) => string | null;
  setColorLabel: UndoDeps["setColorLabel"];
};

/** before に add を足し remove を引く（重複なし・順序保持）。 */
function applyTags(before: string[], add: string[], remove: string[]): string[] {
  const out: string[] = [];
  for (const t of [...before, ...add]) {
    if (!remove.includes(t) && !out.includes(t)) out.push(t);
  }
  return out;
}

/** 新しく作る項目が既にあれば失敗させる（上書き・合流しない）。 */
async function ensureAbsent(path: string, deps: ExecDeps): Promise<void> {
  const exists = (await deps.invoke("paths_exist", { paths: [path] })) as boolean[];
  if (exists[0]) throw new Error(`既に存在するため上書きしません: ${path}`);
}

/** 1 件を実行し、アンドゥ手順を record する（記録しないものもある）。 */
async function runOp(
  op: Exclude<PlanOp, { kind: "trash" }>,
  deps: ExecDeps,
  record: (step: UndoStep) => void,
): Promise<void> {
  switch (op.kind) {
    case "mkdir": {
      const exists = (await deps.invoke("paths_exist", { paths: [op.path] })) as boolean[];
      if (exists[0]) return; // 既存フォルダは作らず、アンドゥ対象にもしない
      await deps.invoke("create_dir", { path: op.path });
      record({ kind: "mkdir", path: op.path });
      return;
    }
    case "move":
      await deps.invoke("move_item", { src: op.from, dest: op.to, overwrite: false });
      deps.followPathChange(op.from, op.to);
      record({ kind: "move", from: op.from, to: op.to });
      return;
    case "copy":
      await deps.invoke("copy_item", { src: op.from, dest: op.to, overwrite: false });
      record({ kind: "copy", from: op.from, to: op.to });
      return;
    case "compress":
      // 検証後に同名のファイルができていたら上書きしない
      await ensureAbsent(op.to, deps);
      await deps.invoke("compress", { sources: op.sources, dest: op.to, format: op.format });
      record({ kind: "create", path: op.to });
      return;
    case "extract":
      await ensureAbsent(op.toDir, deps);
      await deps.invoke("create_dir", { path: op.toDir });
      // 作ったフォルダはすぐ記録する（展開が途中で失敗しても、取り消しでフォルダごとゴミ箱へ送れる）
      record({ kind: "create", path: op.toDir });
      await deps.invoke("decompress", { src: op.archive, destDir: op.toDir });
      return;
    case "tag": {
      const before = deps.getTags(op.path);
      const after = applyTags(before, op.add, op.remove);
      deps.setFileTags(op.path, after);
      record({ kind: "tags", path: op.path, before, after });
      return;
    }
    case "label": {
      const before = deps.getColorLabel(op.path);
      deps.setColorLabel([op.path], op.color);
      record({ kind: "label", path: op.path, before, after: op.color });
      return;
    }
  }
}

/**
 * 案の操作を順に実行する。失敗した操作は failed に入れて続行する。
 * ゴミ箱行きは最後にまとめて実行し、それ以外が 1 件でも失敗していれば全件スキップする
 * （失敗したコピー・圧縮・展開の入力を消してしまわないため）。
 */
export async function executePlan(
  ops: PlanOp[],
  deps: ExecDeps,
): Promise<{ steps: UndoStep[]; failed: { op: PlanOp; error: string }[] }> {
  const steps: UndoStep[] = [];
  const failed: { op: PlanOp; error: string }[] = [];
  const failedDirs: string[] = [];
  const errMsg = (e: unknown) => (e instanceof Error ? e.message : String(e));
  const trashOps: Extract<PlanOp, { kind: "trash" }>[] = [];

  for (const op of ops) {
    if (op.kind === "trash") {
      trashOps.push(op);
      continue;
    }
    const target = createdPath(op);
    const blocker = target === null ? undefined : failedDirs.find((d) => isUnder(target, d));
    if (blocker !== undefined) {
      failed.push({ op, error: `フォルダを作成できなかったためスキップ: ${blocker}` });
      if (op.kind === "mkdir") failedDirs.push(op.path);
      continue;
    }
    try {
      await runOp(op, deps, (step) => steps.push(step));
    } catch (e) {
      failed.push({ op, error: errMsg(e) });
      if (op.kind === "mkdir") failedDirs.push(op.path);
    }
  }

  const skipTrash = failed.length > 0;
  for (const op of trashOps) {
    if (skipTrash) {
      failed.push({ op, error: "前の操作が失敗したため、ゴミ箱へ送るのをスキップしました" });
      continue;
    }
    try {
      // forgetPathMetadata はしない（ゴミ箱から戻したときにタグ・ラベルも戻すため）
      await deps.invoke("delete_item", { path: op.path, trash: true });
      steps.push({ kind: "trash", path: op.path });
    } catch (e) {
      failed.push({ op, error: errMsg(e) });
    }
  }
  return { steps, failed };
}

export function isOld(plan: OrganizePlan, nowSec: number): boolean {
  return nowSec - plan.createdAt > OLD_SEC;
}
