import { describe, expect, it, vi } from "vitest";
import { blockedTrashKeys, executePlan, groupByFolder, isOld, selectOps, type OrganizePlan, type PlanOp } from "./organize";

const R = "/r";
const mk = (path: string): PlanOp => ({ kind: "mkdir", path });
const mv = (from: string, to: string): PlanOp => ({ kind: "move", from, to });

function fake(
  opts: {
    existing?: string[];
    failCreate?: string[];
    failMove?: string[];
    /** この名前のコマンドを失敗させる */
    failCmd?: string[];
    tags?: Record<string, string[]>;
    labels?: Record<string, string>;
  } = {},
) {
  const calls: [string, Record<string, unknown>][] = [];
  const tags: Record<string, string[]> = { ...(opts.tags ?? {}) };
  const labels: Record<string, string> = { ...(opts.labels ?? {}) };
  const invoke = vi.fn(async (cmd: string, args: Record<string, unknown>) => {
    calls.push([cmd, args]);
    if (opts.failCmd?.includes(cmd)) throw new Error(`${cmd} failed`);
    if (cmd === "paths_exist") return (args.paths as string[]).map((p) => (opts.existing ?? []).includes(p));
    if (cmd === "create_dir" && opts.failCreate?.includes(args.path as string)) throw new Error("denied");
    if (cmd === "move_item" && opts.failMove?.includes(args.src as string)) throw new Error("busy");
    return undefined;
  });
  return {
    invoke,
    calls,
    tags,
    labels,
    followPathChange: vi.fn(),
    getTags: (path: string) => tags[path] ?? [],
    setFileTags: vi.fn((path: string, next: string[]) => {
      tags[path] = next;
    }),
    getColorLabel: (path: string) => labels[path] ?? null,
    setColorLabel: vi.fn((paths: string[], color: string | null) => {
      for (const p of paths) {
        if (color === null) delete labels[p];
        else labels[p] = color;
      }
    }),
  };
}

const cp = (from: string, to: string): PlanOp => ({ kind: "copy", from, to });
const tag = (path: string, add: string[], remove: string[] = []): PlanOp => ({ kind: "tag", path, add, remove });
const label = (path: string, color: string | null): PlanOp => ({ kind: "label", path, color });
const zip = (sources: string[], to: string): PlanOp => ({ kind: "compress", sources, to, format: "zip" });
const ext = (archive: string, toDir: string): PlanOp => ({ kind: "extract", archive, toDir });
const trash = (path: string): PlanOp => ({ kind: "trash", path });

describe("executePlan", () => {
  it("runs mkdir then move in order and records undo steps", async () => {
    const f = fake();
    const r = await executePlan([mk("/r/A"), mv("/r/a.txt", "/r/A/a.txt")], f);
    expect(f.calls.map((c) => c[0])).toEqual(["paths_exist", "create_dir", "move_item"]);
    expect(f.calls[2][1]).toEqual({ src: "/r/a.txt", dest: "/r/A/a.txt", overwrite: false });
    expect(f.followPathChange).toHaveBeenCalledWith("/r/a.txt", "/r/A/a.txt");
    expect(r.steps).toEqual([
      { kind: "mkdir", path: "/r/A" },
      { kind: "move", from: "/r/a.txt", to: "/r/A/a.txt" },
    ]);
    expect(r.failed).toEqual([]);
  });

  it("does not create or record an already existing folder", async () => {
    const f = fake({ existing: ["/r/A"] });
    const r = await executePlan([mk("/r/A"), mv("/r/a.txt", "/r/A/a.txt")], f);
    expect(f.calls.some((c) => c[0] === "create_dir")).toBe(false);
    expect(r.steps).toEqual([{ kind: "move", from: "/r/a.txt", to: "/r/A/a.txt" }]);
  });

  it("checks nested mkdirs one level at a time", async () => {
    const f = fake({ existing: ["/r/A"] });
    const r = await executePlan([mk("/r/A"), mk("/r/A/B")], f);
    expect(f.calls.filter((c) => c[0] === "create_dir").map((c) => c[1].path)).toEqual(["/r/A/B"]);
    expect(r.steps).toEqual([{ kind: "mkdir", path: "/r/A/B" }]);
  });

  it("fails moves under a folder whose mkdir failed", async () => {
    const f = fake({ failCreate: ["/r/A"] });
    const ops = [mk("/r/A"), mv("/r/a.txt", "/r/A/a.txt"), mv("/r/b.txt", "/r/B/b.txt")];
    const r = await executePlan(ops, f);
    expect(r.failed.map((x) => x.op)).toEqual([ops[0], ops[1]]);
    expect(r.failed[0].error).toBe("denied");
    expect(r.steps).toEqual([{ kind: "move", from: "/r/b.txt", to: "/r/B/b.txt" }]);
  });

  it("records a failed move without a step", async () => {
    const f = fake({ failMove: ["/r/a.txt"] });
    const r = await executePlan([mv("/r/a.txt", "/r/A/a.txt")], f);
    expect(r.steps).toEqual([]);
    expect(r.failed).toHaveLength(1);
    expect(f.followPathChange).not.toHaveBeenCalled();
  });

  it("copies without overwrite and records a copy step", async () => {
    const f = fake();
    const r = await executePlan([cp("/r/a.txt", "/r/B/a.txt")], f);
    expect(f.calls).toEqual([["copy_item", { src: "/r/a.txt", dest: "/r/B/a.txt", overwrite: false }]]);
    expect(r.steps).toEqual([{ kind: "copy", from: "/r/a.txt", to: "/r/B/a.txt" }]);
    expect(f.followPathChange).not.toHaveBeenCalled();
  });

  it("compresses and records the archive as created", async () => {
    const f = fake();
    const r = await executePlan([zip(["/r/a", "/r/b.txt"], "/r/out/a.zip")], f);
    expect(f.calls).toEqual([
      ["paths_exist", { paths: ["/r/out/a.zip"] }],
      ["compress", { sources: ["/r/a", "/r/b.txt"], dest: "/r/out/a.zip", format: "zip" }],
    ]);
    expect(r.steps).toEqual([{ kind: "create", path: "/r/out/a.zip" }]);
  });

  it("creates the folder, extracts into it and records only the folder as created", async () => {
    const f = fake();
    const r = await executePlan([ext("/r/x.zip", "/r/x")], f);
    expect(f.calls).toEqual([
      ["paths_exist", { paths: ["/r/x"] }],
      ["create_dir", { path: "/r/x" }],
      ["decompress", { src: "/r/x.zip", destDir: "/r/x" }],
    ]);
    expect(r.steps).toEqual([{ kind: "create", path: "/r/x" }]);
  });

  it("adds and removes tags without duplicates, keeping order", async () => {
    const f = fake({ tags: { "/r/a": ["work", "old", "x"] } });
    const r = await executePlan([tag("/r/a", ["new", "work", "new"], ["old"])], f);
    expect(f.setFileTags).toHaveBeenCalledWith("/r/a", ["work", "x", "new"]);
    expect(r.steps).toEqual([{ kind: "tags", path: "/r/a", before: ["work", "old", "x"], after: ["work", "x", "new"] }]);
    expect(f.calls).toEqual([]);
  });

  it("sets a color label and records before/after", async () => {
    const f = fake({ labels: { "/r/a": "#ff0000" } });
    const r = await executePlan([label("/r/a", "#00ff00"), label("/r/b", null)], f);
    expect(f.setColorLabel).toHaveBeenNthCalledWith(1, ["/r/a"], "#00ff00");
    expect(f.setColorLabel).toHaveBeenNthCalledWith(2, ["/r/b"], null);
    expect(r.steps).toEqual([
      { kind: "label", path: "/r/a", before: "#ff0000", after: "#00ff00" },
      { kind: "label", path: "/r/b", before: null, after: null },
    ]);
  });

  it("sends to the trash and records a trash step", async () => {
    const f = fake();
    const r = await executePlan([trash("/r/old")], f);
    expect(f.calls).toEqual([["delete_item", { path: "/r/old", trash: true }]]);
    expect(r.steps).toEqual([{ kind: "trash", path: "/r/old" }]);
  });

  it("runs every kind in the given order", async () => {
    const f = fake();
    const ops = [
      mk("/r/out"),
      mv("/r/a.jpg", "/r/photos/a.jpg"),
      cp("/r/d/a.pdf", "/r/backup/a.pdf"),
      zip(["/r/d/sub"], "/r/out/sub.zip"),
      ext("/r/arch.zip", "/r/arch"),
      tag("/r/d/a.pdf", ["work"]),
      label("/r/notes.txt", "#00ff00"),
      trash("/r/d/b.txt"),
    ];
    const r = await executePlan(ops, f);
    expect(f.calls.map((c) => c[0])).toEqual([
      "paths_exist",
      "create_dir",
      "move_item",
      "copy_item",
      "paths_exist",
      "compress",
      "paths_exist",
      "create_dir",
      "decompress",
      "delete_item",
    ]);
    expect(r.steps.map((s) => s.kind)).toEqual(["mkdir", "move", "copy", "create", "create", "tags", "label", "trash"]);
    expect(r.failed).toEqual([]);
  });

  it("continues after a failed step", async () => {
    const f = fake({ failCmd: ["copy_item"] });
    const ops = [cp("/r/a", "/r/B/a"), zip(["/r/c"], "/r/c.zip"), tag("/r/d", ["t"])];
    const r = await executePlan(ops, f);
    expect(r.failed).toEqual([{ op: ops[0], error: "copy_item failed" }]);
    expect(r.steps.map((s) => s.kind)).toEqual(["create", "tags"]);
  });

  it("records the created folder even when decompress fails, and reports the failure", async () => {
    const f = fake({ failCmd: ["decompress"] });
    const op = ext("/r/x.zip", "/r/x");
    const r = await executePlan([op], f);
    expect(r.steps).toEqual([{ kind: "create", path: "/r/x" }]);
    expect(r.failed).toEqual([{ op, error: "decompress failed" }]);
  });

  it("does not record an extract whose folder could not be created", async () => {
    const f = fake({ failCreate: ["/r/x"] });
    const r = await executePlan([ext("/r/x.zip", "/r/x")], f);
    expect(r.steps).toEqual([]);
    expect(r.failed).toHaveLength(1);
  });

  it.each([
    ["compress", zip(["/r/a"], "/r/a.zip"), "/r/a.zip"],
    ["extract", ext("/r/a.zip", "/r/a"), "/r/a"],
  ] as const)("fails a %s whose destination appeared after validation, without overwriting", async (_k, op, dest) => {
    const f = fake({ existing: [dest] });
    const r = await executePlan([op, trash("/r/old")], f);
    expect(f.calls.map((c) => c[0])).toEqual(["paths_exist"]);
    expect(r.steps).toEqual([]);
    expect(r.failed[0].op).toEqual(op);
    expect(r.failed[0].error).toContain("既に存在");
    expect(r.failed[1].op).toEqual(trash("/r/old"));
  });

  it("skips copies, archives and extracts under a folder whose mkdir failed", async () => {
    const f = fake({ failCreate: ["/r/A"] });
    const ops = [mk("/r/A"), cp("/r/a", "/r/A/a"), zip(["/r/b"], "/r/A/b.zip"), ext("/r/c.zip", "/r/A/c")];
    const r = await executePlan(ops, f);
    expect(r.failed.map((x) => x.op)).toEqual(ops);
    expect(f.calls.map((c) => c[0])).toEqual(["paths_exist", "create_dir"]);
  });

  it.each([
    ["copy_item", cp("/r/a", "/r/B/a")],
    ["compress", zip(["/r/a"], "/r/a.zip")],
    ["decompress", ext("/r/a.zip", "/r/a2")],
  ] as const)("skips every trash op once a %s step failed", async (cmd, op) => {
    const f = fake({ failCmd: [cmd] });
    const ops = [op, trash("/r/a"), trash("/r/unrelated")];
    const r = await executePlan(ops, f);
    expect(f.calls.some((c) => c[0] === "delete_item")).toBe(false);
    expect(r.failed.map((x) => x.op)).toEqual(ops);
    expect(r.failed[1].error).toBe(r.failed[2].error);
    expect(r.failed[1].error).toMatch(/スキップ/);
    // 展開の失敗では、作った展開先フォルダだけが記録される（取り消しで片付けられる）
    expect(r.steps).toEqual(cmd === "decompress" ? [{ kind: "create", path: "/r/a2" }] : []);
  });

  it("runs trash ops after the other ops even if listed earlier", async () => {
    const f = fake({ failCmd: ["compress"] });
    const ops = [trash("/r/a"), zip(["/r/a"], "/r/a.zip")];
    const r = await executePlan(ops, f);
    expect(f.calls.map((c) => c[0])).toEqual(["paths_exist", "compress"]);
    expect(r.failed.map((x) => x.op)).toEqual([ops[1], ops[0]]);
  });
});

describe("selectOps", () => {
  it("drops excluded moves and mkdirs left without moves", () => {
    const ok = [mk("/r/A"), mv("/r/a", "/r/A/a"), mk("/r/B"), mv("/r/b", "/r/B/b")];
    expect(selectOps(ok, new Set(["move:/r/a"]))).toEqual([mk("/r/B"), mv("/r/b", "/r/B/b")]);
  });
  it("keeps parent mkdir while a nested move remains", () => {
    const ok = [mk("/r/A"), mk("/r/A/B"), mv("/r/a", "/r/A/B/a")];
    expect(selectOps(ok, new Set())).toEqual(ok);
    expect(selectOps(ok, new Set(["move:/r/a"]))).toEqual([]);
  });
  it("excludes each kind by its own key", () => {
    const ok = [
      cp("/r/c", "/r/B/c"),
      tag("/r/t", ["x"]),
      label("/r/l", null),
      zip(["/r/s"], "/r/z.zip"),
      ext("/r/e.zip", "/r/e"),
      trash("/r/g"),
    ];
    expect(selectOps(ok, new Set())).toEqual(ok);
    expect(
      selectOps(ok, new Set(["copy:/r/c", "tag:/r/t", "label:/r/l", "compress:/r/z.zip", "extract:/r/e.zip", "trash:/r/g"])),
    ).toEqual([]);
    // 種類が違えば同じパスでも別々に除外できる
    expect(selectOps([tag("/r/a", ["x"]), label("/r/a", null)], new Set(["tag:/r/a"]))).toEqual([label("/r/a", null)]);
  });
  it("keeps a mkdir needed by a copy, archive or extract destination", () => {
    const ok = [mk("/r/A"), mk("/r/B"), mk("/r/C"), cp("/r/c", "/r/A/c"), zip(["/r/s"], "/r/B/s.zip"), ext("/r/e.zip", "/r/C/e")];
    expect(selectOps(ok, new Set())).toEqual(ok);
    expect(selectOps(ok, new Set(["copy:/r/c", "compress:/r/B/s.zip", "extract:/r/e.zip"]))).toEqual([]);
  });
  it("drops a mkdir that only tag, label or trash ops point into", () => {
    const ok = [mk("/r/A"), tag("/r/A/t", ["x"]), trash("/r/A/g")];
    expect(selectOps(ok, new Set())).toEqual([tag("/r/A/t", ["x"]), trash("/r/A/g")]);
  });
});

describe("blockedTrashKeys / dependent trash", () => {
  it("drops a trash of the input of an excluded copy, archive or extract", () => {
    const ok = [cp("/r/a", "/r/B/a"), zip(["/r/s", "/r/t"], "/r/z.zip"), ext("/r/e.zip", "/r/e"), trash("/r/a"), trash("/r/t"), trash("/r/e.zip"), trash("/r/other")];
    expect(selectOps(ok, new Set())).toEqual(ok);
    const excluded = new Set(["copy:/r/a", "compress:/r/z.zip", "extract:/r/e.zip"]);
    expect(blockedTrashKeys(ok, excluded)).toEqual(new Set(["trash:/r/a", "trash:/r/t", "trash:/r/e.zip"]));
    expect(selectOps(ok, excluded)).toEqual([trash("/r/other")]);
  });
  it("also drops a trash of a folder containing the input, or of an item inside it", () => {
    const ok = [cp("/r/d/a.pdf", "/r/B/a.pdf"), zip(["/r/s"], "/r/s.zip"), trash("/r/d"), trash("/r/s/x.txt"), trash("/r/dd")];
    const excluded = new Set(["copy:/r/d/a.pdf", "compress:/r/s.zip"]);
    expect(selectOps(ok, excluded)).toEqual([trash("/r/dd")]);
  });
  it("matches the input case-insensitively", () => {
    const ok = [cp("/R/Docs/a.txt", "/R/B/a.txt"), trash("/R/docs/a.txt"), trash("/R/DOCS")];
    const excluded = new Set(["copy:/R/Docs/a.txt"]);
    expect(blockedTrashKeys(ok, excluded)).toEqual(new Set(["trash:/R/docs/a.txt", "trash:/R/DOCS"]));
    expect(selectOps(ok, excluded)).toEqual([]);
  });
  it("keeps the trash while its copy stays selected", () => {
    const ok = [cp("/r/a", "/r/B/a"), tag("/r/a", ["x"]), trash("/r/a")];
    expect(selectOps(ok, new Set(["tag:/r/a"]))).toEqual([cp("/r/a", "/r/B/a"), trash("/r/a")]);
  });
});

describe("groupByFolder", () => {
  it("groups by root-relative destination folder", () => {
    const g = groupByFolder("C:\\r", [
      mk("C:\\r\\A"),
      mv("C:\\r\\a", "C:\\r\\A\\a"),
      mv("C:\\r\\b", "C:\\r\\A\\b"),
      mv("C:\\r\\c", "C:\\r\\c"),
    ]);
    expect(g.map((x) => [x.folder, x.moves.length])).toEqual([["A", 2], ["", 1]]);
  });
});

describe("isOld", () => {
  const plan = { createdAt: 1000 } as OrganizePlan;
  it("is old only after 24h", () => {
    expect(isOld(plan, 1000 + 86400)).toBe(false);
    expect(isOld(plan, 1000 + 86401)).toBe(true);
  });
});
