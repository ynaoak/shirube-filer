import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a) }));

import { confirmRemoteDeletes, runAutoSync, syncedSnapshot } from "./cloudSyncEngine";
import type { CloudSyncJob, SyncMode } from "../store/syncStore";

const job = (syncMode: SyncMode, patch: Partial<CloudSyncJob> = {}): CloudSyncJob => ({
  id: "j",
  name: "j",
  enabled: true,
  provider: "webdav",
  localPath: "/w/sync",
  webdav: { url: "https://dav/", username: "u", password: "p" },
  autoDownloadInterval: 1,
  recursive: true,
  syncMode,
  deletePropagation: true,
  lastSyncedPaths: ["a.txt", "sub/b.txt"],
  lastSyncedAt: null,
  ...patch,
});

const file = (name: string, dir: string) => ({ name, path: `${dir}/${name}`, isDir: false, size: 1, modified: 100 });
const folder = (name: string, dir: string) => ({ name, path: `${dir}/${name}`, isDir: true, size: 0, modified: 100 });
const remoteFile = (name: string, href: string) => ({ name, href, isDir: false, size: 1, modified: 100 });

/** ローカルの内容。null は読めないフォルダ。 */
let local: Record<string, unknown[] | null>;
const commands = () => invoke.mock.calls.map((c) => c[0] as string);

beforeEach(() => {
  local = {
    "/w/sync": [file("a.txt", "/w/sync"), folder("sub", "/w/sync")],
    "/w/sync/sub": [file("b.txt", "/w/sync/sub")],
  };
  invoke.mockReset();
  invoke.mockImplementation(async (cmd: string, args: { path?: string; url?: string }) => {
    if (cmd === "read_dir") {
      // 空文字は Rust 側でホームフォルダになる
      const entries = local[args.path ?? ""];
      if (!entries) throw new Error(`cannot read ${args.path}`);
      return { path: args.path, entries };
    }
    if (cmd === "webdav_list_dir") {
      return args.url === "https://dav/sub"
        ? [remoteFile("b.txt", "https://dav/sub/b.txt")]
        : [remoteFile("a.txt", "https://dav/a.txt"), { name: "sub", href: "https://dav/sub", isDir: true, size: 0, modified: 100 }];
    }
    return null;
  });
});

describe.each(["bidirectional", "upload"] as const)("削除の反映（%s）", (mode) => {
  it("ルートが読めないときは失敗し、何も削除しない", async () => {
    local["/w/sync"] = null;
    await expect(runAutoSync(job(mode))).rejects.toThrow("cannot read");
    expect(commands().filter((c) => c.includes("delete"))).toEqual([]);
  });

  it("下位フォルダが読めないときも失敗し、何も削除しない", async () => {
    local["/w/sync/sub"] = null;
    await expect(runAutoSync(job(mode))).rejects.toThrow("cannot read");
    expect(commands().filter((c) => c.includes("delete"))).toEqual([]);
  });

  it("ローカルフォルダが未設定なら失敗する（ホームフォルダと比べない）", async () => {
    local[""] = [];
    await expect(runAutoSync(job(mode, { localPath: "" }))).rejects.toThrow();
    expect(commands().filter((c) => c.includes("delete"))).toEqual([]);
  });

  it("ローカルで削除したファイルは、消さずに確認待ちにする", async () => {
    local["/w/sync/sub"] = [];
    for (let run = 0; run < 2; run++) {
      const res = await runAutoSync(job(mode));
      expect(res.failed).toBe(0);
      expect(res.pendingRemoteDeletes.map((e) => e.relPath)).toEqual(["sub/b.txt"]);
      expect(res.nextSnapshot?.sort()).toEqual(["a.txt", "sub/b.txt"]);
    }
    expect(commands().filter((c) => /delete|download/.test(c))).toEqual([]);
  });

  it("同期後の読み直しに失敗しても、確認待ちは記録に残る", async () => {
    local["/w/sync/sub"] = [];
    const base = invoke.getMockImplementation()!;
    let reads = 0;
    invoke.mockImplementation(async (cmd: string, args: { path?: string }) => {
      if (cmd === "read_dir" && args.path === "/w/sync" && ++reads > 1) throw new Error("gone");
      return base(cmd, args);
    });
    const res = await runAutoSync(job(mode));
    expect(res.nextSnapshot?.sort()).toEqual(["a.txt", "sub/b.txt"]);
  });
});

describe.each(["bidirectional", "upload"] as const)("空になったローカルフォルダ（%s）", (mode) => {
  const writes = () => commands().filter((c) => /delete|upload|download|create_dir/.test(c));

  it("前回のファイルが 1 つも無ければ中止し、何も変えない", async () => {
    local["/w/sync"] = [];
    await expect(runAutoSync(job(mode))).rejects.toThrow("同期を中止しました");
    expect(writes()).toEqual([]);
  });

  it("無関係なファイルしか無くても中止する", async () => {
    local["/w/sync"] = [file("other.txt", "/w/sync")];
    await expect(runAutoSync(job(mode))).rejects.toThrow("同期を中止しました");
    expect(writes()).toEqual([]);
  });

  it("1 件でも残っていれば中止せず、消した方は確認待ちにする", async () => {
    local["/w/sync"] = [file("a.txt", "/w/sync")];
    const res = await runAutoSync(job(mode));
    expect(res.pendingRemoteDeletes.map((e) => e.relPath)).toEqual(["sub/b.txt"]);
    expect(commands().filter((c) => c.includes("delete"))).toEqual([]);
  });

  it("前回のファイルがリモートにも無ければ、そのまま通す", async () => {
    local["/w/sync"] = [];
    await expect(runAutoSync(job(mode, { lastSyncedPaths: ["gone.txt"] }))).resolves.toMatchObject({ failed: 0 });
  });

  it("初回（前回の記録なし）は通す", async () => {
    local["/w/sync"] = [];
    await expect(runAutoSync(job(mode, { lastSyncedPaths: [] }))).resolves.toBeDefined();
  });

  it("削除の反映が無効なら、これまでどおり", async () => {
    local["/w/sync"] = [];
    await expect(runAutoSync(job(mode, { deletePropagation: false }))).resolves.toBeDefined();
  });
});

it("ダウンロードのみなら、空のフォルダでも取得する", async () => {
  local["/w/sync"] = [];
  await expect(runAutoSync(job("download"))).resolves.toMatchObject({ failed: 0 });
  expect(commands().filter((c) => c.includes("delete"))).toEqual([]);
});

it("削除の反映が無効なら、読めない下位フォルダは飛ばす", async () => {
  local["/w/sync/sub"] = null;
  await expect(runAutoSync(job("upload", { deletePropagation: false }))).resolves.toMatchObject({ failed: 0 });
});

it("ダウンロードのみなら、ローカルフォルダが未作成でも取得し、リモートは消さない", async () => {
  local["/w/sync"] = null;
  const res = await runAutoSync(job("download", { lastSyncedPaths: [] }));
  expect(res).toMatchObject({ ok: 2, failed: 0 });
  expect(commands().filter((c) => c.includes("delete"))).toEqual([]);
});

describe("syncedSnapshot", () => {
  it("同期中にローカルフォルダが変わったら、前回の記録を残す", () => {
    expect(syncedSnapshot(job("upload"), job("upload"), ["x"])).toEqual(["x"]);
    expect(syncedSnapshot(job("upload"), job("upload", { localPath: "/w/new" }), ["x"])).toBeUndefined();
    expect(syncedSnapshot(job("upload"), undefined, ["x"])).toBeUndefined();
  });
});

describe.each(["bidirectional", "upload"] as const)("確認してからのクラウド削除（%s）", (mode) => {
  const deletes = () => invoke.mock.calls.filter((c) => String(c[0]).includes("delete"));
  /** sub/b.txt をローカルで消して、確認待ちを取り出す。 */
  const pendingAfterDelete = async () => {
    local["/w/sync/sub"] = [];
    return (await runAutoSync(job(mode))).pendingRemoteDeletes;
  };

  it("見せたファイルだけを削除する", async () => {
    const shown = await pendingAfterDelete();
    const res = await confirmRemoteDeletes(job(mode), shown);
    expect(res).toMatchObject({ deleted: 1, skipped: 0, failed: 0, dropPaths: ["sub/b.txt"] });
    expect(deletes().map((c) => [c[0], c[1].url])).toEqual([["webdav_delete", "https://dav/sub/b.txt"]]);
  });

  it("ローカルに戻っていたら削除しない", async () => {
    const shown = await pendingAfterDelete();
    local["/w/sync/sub"] = [file("b.txt", "/w/sync/sub")];
    expect(await confirmRemoteDeletes(job(mode), shown)).toMatchObject({ deleted: 0, skipped: 1, dropPaths: [] });
    expect(deletes()).toEqual([]);
  });

  it.each([{ size: 2 }, { lastModified: 200 }, { remoteKey: "https://dav/other" }, { relPath: "sub/gone.txt" }])(
    "クラウド側が見せた内容と違えば削除しない %o",
    async (diff) => {
      const [shown] = await pendingAfterDelete();
      const res = await confirmRemoteDeletes(job(mode), [{ ...shown, ...diff }]);
      expect(res).toMatchObject({ deleted: 0, skipped: 1 });
      expect(deletes()).toEqual([]);
    },
  );

  it("前回の記録から外れていれば削除しない", async () => {
    const shown = await pendingAfterDelete();
    const res = await confirmRemoteDeletes(job(mode, { lastSyncedPaths: ["a.txt"] }), shown);
    expect(res).toMatchObject({ deleted: 0, skipped: 1 });
    expect(deletes()).toEqual([]);
  });

  it("設定が変わって反映対象でなくなれば削除しない", async () => {
    const shown = await pendingAfterDelete();
    for (const patch of [{ deletePropagation: false }, { syncMode: "download" as const }]) {
      expect(await confirmRemoteDeletes(job(mode, patch), shown)).toMatchObject({ deleted: 0, skipped: 1 });
    }
    expect(deletes()).toEqual([]);
  });

  it("フォルダが読めない・空になったように見えるときは拒否する", async () => {
    const shown = await pendingAfterDelete();
    local["/w/sync"] = null;
    await expect(confirmRemoteDeletes(job(mode), shown)).rejects.toThrow("cannot read");
    local["/w/sync"] = [];
    await expect(confirmRemoteDeletes(job(mode), shown)).rejects.toThrow("同期を中止しました");
    expect(deletes()).toEqual([]);
  });

  it("クラウドに残すと決めたら記録から外れ、双方向なら次回ダウンロードする", async () => {
    await pendingAfterDelete();
    invoke.mockClear();
    const res = await runAutoSync(job(mode, { lastSyncedPaths: ["a.txt"] }));
    expect(res.pendingRemoteDeletes).toEqual([]);
    expect(commands().filter((c) => c === "webdav_download")).toHaveLength(mode === "bidirectional" ? 1 : 0);
    expect(deletes()).toEqual([]);
  });
});
