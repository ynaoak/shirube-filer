import { beforeEach, describe, expect, it, vi } from "vitest";

const disk = { jobs: [] as unknown[] };
const keychain = new Map<string, string>();
const calls: string[] = [];
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, a: Record<string, string> & { jobs?: unknown[] }) => {
    if (cmd !== "load_sync_jobs" && cmd !== "secret_get") calls.push(`${cmd} ${a.account ?? ""}`.trim());
    if (cmd === "load_sync_jobs") return structuredClone(disk.jobs);
    if (cmd === "save_sync_jobs") disk.jobs = structuredClone(a.jobs!);
    if (cmd === "secret_get") return keychain.get(a.account) ?? null;
    if (cmd === "secret_set") keychain.set(a.account, a.secret);
    if (cmd === "secret_delete") keychain.delete(a.account);
    return null;
  }),
}));

const { loadSyncJobs, saveSyncJobs, patchJobEdit, removeJobEdit } = await import("./syncJobStorage");
type Jobs = Awaited<ReturnType<typeof loadSyncJobs>>;

const boxJob = { id: "j", name: "j", provider: "box", localPath: "/w/box", box: { refreshToken: "", rootFolderId: "0" } };

/** 保存と同じ手順（最新を読む → 変更を適用 → 保存）。 */
async function commit(edit: (jobs: Jobs) => Jobs) {
  const prev = await loadSyncJobs();
  await saveSyncJobs(edit(prev), prev);
}

beforeEach(() => {
  disk.jobs = [structuredClone(boxJob)];
  keychain.clear();
  keychain.set("j:box.refreshToken", "t1");
  calls.length = 0;
});

describe("syncJobStorage", () => {
  it("古い画面から別の項目を直しても、ローテーション後のトークンを戻さない", async () => {
    const stale = (await loadSyncJobs())[0];
    await commit(patchJobEdit(stale, { box: { refreshToken: "t2", rootFolderId: "0" } } as never));
    await commit(patchJobEdit(stale, { box: { refreshToken: "t1", rootFolderId: "9" } } as never));
    expect(keychain.get("j:box.refreshToken")).toBe("t2");
    expect((await loadSyncJobs())[0].box).toEqual({ refreshToken: "t2", rootFolderId: "9" });
  });

  it("別のウィンドウで削除された接続は、更新で復活しない", async () => {
    const stale = (await loadSyncJobs())[0];
    await commit(removeJobEdit("j"));
    await commit(patchJobEdit(stale, { lastSyncedAt: 1 }));
    expect(disk.jobs).toEqual([]);
    expect(keychain.size).toBe(0);
  });

  it("パスの付け替えでは、キーチェーンを書き換えも削除もしない", async () => {
    await commit((jobs) => jobs.map((j) => ({ ...j, localPath: "/w/crate" })));
    expect(calls).toEqual(["save_sync_jobs"]);
    expect((disk.jobs[0] as { box: { refreshToken: string } }).box.refreshToken).toBe("");
  });

  it("利用者が空にした値だけは、キーチェーンから消す", async () => {
    const job = (await loadSyncJobs())[0];
    await commit(patchJobEdit(job, { box: { refreshToken: "", rootFolderId: "0" } } as never));
    expect(keychain.size).toBe(0);
  });

  it("YAML に平文で残っている古い値は、消す前にキーチェーンへ移す", async () => {
    keychain.clear();
    (disk.jobs[0] as { box: { refreshToken: string } }).box.refreshToken = "plain";
    await commit((jobs) => jobs.map((j) => ({ ...j, name: "renamed" })));
    expect(keychain.get("j:box.refreshToken")).toBe("plain");
    expect((disk.jobs[0] as { box: { refreshToken: string } }).box.refreshToken).toBe("");
  });

  it("配列でない内容は読み込み失敗にする", async () => {
    disk.jobs = null as never;
    await expect(loadSyncJobs()).rejects.toThrow();
  });
});
