import { describe, expect, it } from "vitest";
import type { FileOp } from "../store/undoStore";
import { legacyOpToSteps, redoFileOp, splitPath, undoFileOp, type UndoDeps } from "./undoExec";

type Call = [string, unknown];
function fakeDeps(calls: Call[], failOn?: number) {
  let n = 0;
  const deps: UndoDeps = {
    invoke: async (cmd, args) => {
      calls.push([cmd, args]);
      if (failOn === n++) throw new Error("boom");
      return undefined;
    },
    followPathChange: (a, b) => calls.push(["follow", [a, b]]),
    forgetPathMetadata: (p) => calls.push(["forget", p]),
    setFileTags: (p, t) => calls.push(["tags", [p, t]]),
    setColorLabel: (p, c) => calls.push(["label", [p, c]]),
  };
  return deps;
}
const invokes = (calls: Call[]) => calls.filter(([c]) => !["follow", "forget", "tags", "label"].includes(c));

describe("undoExec", () => {
  it("undo of batch runs steps in reverse with exact args", async () => {
    const calls: Call[] = [];
    const op: FileOp = { type: "batch", label: "x", steps: [
      { kind: "mkdir", path: "/d/new" },
      { kind: "move", from: "/d/a.txt", to: "/d/new/a (2).txt" },
    ]};
    const r = await undoFileOp(op, fakeDeps(calls));
    expect(invokes(calls)).toEqual([
      ["move_item", { src: "/d/new/a (2).txt", dest: "/d/a.txt", overwrite: false }],
      ["remove_empty_dir", { path: "/d/new" }],
    ]);
    expect(r).toEqual({ ok: 2, failed: [] });
  });
  it("continues after a failing step and reports it", async () => {
    const calls: Call[] = [];
    const op: FileOp = { type: "batch", label: "x", steps: [
      { kind: "mkdir", path: "/d/new" },
      { kind: "move", from: "/d/a", to: "/d/new/a" },
    ]};
    const r = await undoFileOp(op, fakeDeps(calls, 0));
    expect(r.ok).toBe(1);
    expect(r.failed).toHaveLength(1);
    expect(r.failed[0].error).toBe("boom");
    expect(invokes(calls)).toHaveLength(2);
  });
  it("legacy rename undo calls move with src", async () => {
    const calls: Call[] = [];
    await undoFileOp({ type: "rename", oldPath: "/d/a", newPath: "/d/b" }, fakeDeps(calls));
    expect(calls[0]).toEqual(["move_item", { src: "/d/b", dest: "/d/a", overwrite: false }]);
    expect(calls[1]).toEqual(["follow", ["/d/b", "/d/a"]]);
  });
  it("copy undo trashes the copy", async () => {
    const calls: Call[] = [];
    await undoFileOp({ type: "copy", srcPaths: ["/a/x.txt"], destDir: "/b" }, fakeDeps(calls));
    expect(calls).toEqual([
      ["delete_item", { path: "/b/x.txt", trash: true }],
      ["forget", ["/b/x.txt"]],
    ]);
  });
  it("redo skips trash steps once an earlier step failed", async () => {
    const calls: Call[] = [];
    const op: FileOp = { type: "batch", label: "x", steps: [
      { kind: "create", path: "/d/a.zip" },
      { kind: "trash", path: "/d/a" },
    ]};
    const r = await redoFileOp(op, fakeDeps(calls));
    expect(calls.some(([c]) => c === "delete_item")).toBe(false);
    expect(r.ok).toBe(0);
    expect(r.failed.map((f) => f.step.kind)).toEqual(["create", "trash"]);
    expect(r.failed[1].error).toBe("skipped because an earlier step failed");
  });
  it("redo still trashes when earlier steps succeeded", async () => {
    const calls: Call[] = [];
    const op: FileOp = { type: "batch", label: "x", steps: [
      { kind: "copy", from: "/d/a", to: "/d/b/a" },
      { kind: "trash", path: "/d/a" },
    ]};
    const r = await redoFileOp(op, fakeDeps(calls));
    expect(invokes(calls)).toEqual([
      ["copy_item", { src: "/d/a", dest: "/d/b/a", overwrite: false }],
      ["delete_item", { path: "/d/a", trash: true }],
    ]);
    expect(r).toEqual({ ok: 2, failed: [] });
  });
  it("splitPath handles windows paths", () => {
    expect(splitPath("C:\\a\\b.txt")).toEqual({ dir: "C:\\a", name: "b.txt", sep: "\\" });
  });
  it("legacyOpToSteps keeps separator and delete is empty", () => {
    expect(legacyOpToSteps({ type: "move", srcPaths: ["C:\\a\\b.txt"], destDir: "C:\\z", originalDir: "C:\\a" }))
      .toEqual([{ kind: "move", from: "C:\\a\\b.txt", to: "C:\\z\\b.txt" }]);
    expect(legacyOpToSteps({ type: "delete", paths: ["/a"] })).toEqual([]);
  });
  it("tags and label steps restore before values", async () => {
    const calls: Call[] = [];
    const op: FileOp = { type: "batch", label: "t", steps: [
      { kind: "tags", path: "/a", before: ["x"], after: ["y"] },
      { kind: "label", path: "/a", before: null, after: "red" },
    ]};
    await undoFileOp(op, fakeDeps(calls));
    expect(calls).toEqual([["label", [["/a"], null]], ["tags", ["/a", ["x"]]]]);
    calls.length = 0;
    await redoFileOp(op, fakeDeps(calls));
    expect(calls).toEqual([["tags", ["/a", ["y"]]], ["label", [["/a"], "red"]]]);
  });
  it("redo covers mkdir/copy/trash and create is unsupported", async () => {
    const calls: Call[] = [];
    const r = await redoFileOp({ type: "batch", label: "r", steps: [
      { kind: "mkdir", path: "/n" },
      { kind: "copy", from: "/a", to: "/n/a" },
      { kind: "trash", path: "/t" },
      { kind: "create", path: "/c" },
    ]}, fakeDeps(calls));
    expect(calls).toEqual([
      ["create_dir", { path: "/n" }],
      ["copy_item", { src: "/a", dest: "/n/a", overwrite: false }],
      ["delete_item", { path: "/t", trash: true }],
    ]);
    expect(r.ok).toBe(3);
    expect(r.failed[0].error).toBe("redo unsupported");
  });
  it("trash undo restores by originalPath", async () => {
    const calls: Call[] = [];
    await undoFileOp({ type: "batch", label: "t", steps: [{ kind: "trash", path: "/t" }] }, fakeDeps(calls));
    expect(calls).toEqual([["restore_trash_item", { originalPath: "/t" }]]);
  });

  it("does not follow path change when move_item rejects", async () => {
    const calls: Call[] = [];
    const op: FileOp = { type: "batch", label: "x", steps: [{ kind: "move", from: "/d/a.txt", to: "/e/a.txt" }] };
    const r = await undoFileOp(op, fakeDeps(calls, 0));
    expect(r.ok).toBe(0);
    expect(r.failed).toHaveLength(1);
    expect(calls.some(([c]) => c === "follow")).toBe(false);
  });

  it("redo of [mkdir, move] runs create_dir then move_item in forward order", async () => {
    const calls: Call[] = [];
    const op: FileOp = { type: "batch", label: "x", steps: [
      { kind: "mkdir", path: "/d/new" },
      { kind: "move", from: "/d/a.txt", to: "/d/new/a.txt" },
    ]};
    const r = await redoFileOp(op, fakeDeps(calls));
    expect(r.ok).toBe(2);
    expect(invokes(calls)).toEqual([
      ["create_dir", { path: "/d/new" }],
      ["move_item", { src: "/d/a.txt", dest: "/d/new/a.txt", overwrite: false }],
    ]);
  });
});
