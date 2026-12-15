import type { FileOp, UndoStep } from "../store/undoStore";

export type UndoDeps = {
  invoke: (cmd: string, args: Record<string, unknown>) => Promise<unknown>;
  followPathChange: (from: string, to: string) => void;
  forgetPathMetadata: (paths: string[]) => void;
  setFileTags: (path: string, tags: string[]) => void;
  setColorLabel: (paths: string[], color: string | null) => void;
};
export type UndoResult = { ok: number; failed: { step: UndoStep; error: string }[] };

export function splitPath(p: string): { dir: string; name: string; sep: "/" | "\\" } {
  const sep: "/" | "\\" = p.includes("\\") && !p.includes("/") ? "\\" : "/";
  const i = p.lastIndexOf(sep);
  if (i < 0) return { dir: "", name: p, sep };
  return { dir: p.slice(0, i), name: p.slice(i + 1), sep };
}

export function legacyOpToSteps(op: Exclude<FileOp, { type: "batch" }>): UndoStep[] {
  switch (op.type) {
    case "rename":
      return [{ kind: "move", from: op.oldPath, to: op.newPath }];
    case "move":
    case "copy":
      return op.srcPaths.map((src) => {
        const { name, sep } = splitPath(src);
        const dest = op.destDir.endsWith(sep) ? op.destDir : op.destDir + sep;
        return { kind: op.type, from: src, to: dest + name } as UndoStep;
      });
    case "delete":
      return [];
  }
}

async function runStep(step: UndoStep, reverse: boolean, d: UndoDeps): Promise<void> {
  switch (step.kind) {
    case "move": {
      const [src, dest] = reverse ? [step.to, step.from] : [step.from, step.to];
      await d.invoke("move_item", { src, dest, overwrite: false });
      d.followPathChange(src, dest);
      return;
    }
    case "mkdir":
      if (reverse) await d.invoke("remove_empty_dir", { path: step.path });
      else await d.invoke("create_dir", { path: step.path });
      return;
    case "copy":
      if (reverse) {
        await d.invoke("delete_item", { path: step.to, trash: true });
        d.forgetPathMetadata([step.to]);
      } else {
        await d.invoke("copy_item", { src: step.from, dest: step.to, overwrite: false });
      }
      return;
    case "create":
      if (!reverse) throw new Error("redo unsupported");
      await d.invoke("delete_item", { path: step.path, trash: true });
      d.forgetPathMetadata([step.path]);
      return;
    case "trash":
      if (reverse) await d.invoke("restore_trash_item", { originalPath: step.path });
      else await d.invoke("delete_item", { path: step.path, trash: true });
      return;
    case "tags":
      d.setFileTags(step.path, reverse ? step.before : step.after);
      return;
    case "label":
      d.setColorLabel([step.path], reverse ? step.before : step.after);
      return;
  }
}

async function run(steps: UndoStep[], reverse: boolean, deps: UndoDeps): Promise<UndoResult> {
  const result: UndoResult = { ok: 0, failed: [] };
  const ordered = reverse ? [...steps].reverse() : steps;
  for (const step of ordered) {
    // やり直しで前の手順が失敗していたら、ゴミ箱へ送る手順は行わない（コピー・圧縮などの元を消さないため）
    if (!reverse && step.kind === "trash" && result.failed.length > 0) {
      result.failed.push({ step, error: "skipped because an earlier step failed" });
      continue;
    }
    try {
      await runStep(step, reverse, deps);
      result.ok++;
    } catch (e) {
      result.failed.push({ step, error: e instanceof Error ? e.message : String(e) });
    }
  }
  return result;
}

export const undoSteps = (steps: UndoStep[], deps: UndoDeps) => run(steps, true, deps);
export const redoSteps = (steps: UndoStep[], deps: UndoDeps) => run(steps, false, deps);

const stepsOf = (op: FileOp): UndoStep[] => (op.type === "batch" ? op.steps : legacyOpToSteps(op));
export const undoFileOp = (op: FileOp, deps: UndoDeps) => undoSteps(stepsOf(op), deps);
export const redoFileOp = (op: FileOp, deps: UndoDeps) => redoSteps(stepsOf(op), deps);
