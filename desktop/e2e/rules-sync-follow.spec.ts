import { test, expect } from "./support/fixtures";

/**
 * 自動化ルールの監視フォルダと、クラウド同期のローカルフォルダがリネームに追従すること。
 */
const DIR = "/home/user/work";

const installMock = () => {
  const mk = (name: string, isDir: boolean) => ({
    name,
    path: `/home/user/work/${name}`,
    isDir,
    isSymlink: false,
    isHidden: false,
    size: isDir ? 0 : 100,
    modified: 1_750_000_000,
    extension: isDir ? null : "txt",
  });
  let entries = [mk("box", true), mk("note.txt", false)];
  const w = window as unknown as { __saved: { cmd: string; args: unknown }[] };
  w.__saved = [];

  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as { path?: string; src?: string; newName?: string };
      if (cmd === "read_dir") return Promise.resolve({ path: a.path ?? "", entries: [...entries] });
      if (cmd === "rename_item") {
        entries = entries.map((e) => (e.path === a.src ? mk(a.newName ?? "", e.isDir) : e));
        return Promise.resolve(null);
      }
      // 読み込みが遅い・失敗する場合を作る
      const load = <T,>(value: T) => {
        const mode = sessionStorage.getItem("e2e-load");
        if (mode === "fail") return Promise.reject(new Error("load failed"));
        if (mode !== "slow") return Promise.resolve(value);
        return new Promise<T>((r) => setTimeout(() => r(value), 6000));
      };
      if (cmd === "load_rules") {
        return load([
          { id: "r", name: "r", enabled: false, autoRun: false, watchPath: "/home/user/work/box", conditions: {}, actions: [] },
        ]);
      }
      if (cmd === "load_sync_jobs") {
        return load([
          {
            id: "j", name: "j", enabled: false, provider: "webdav", localPath: "/home/user/work/box",
            webdav: { url: "https://dav/", username: "u", password: "" },
            autoDownloadInterval: 0, recursive: false, syncMode: "upload",
            deletePropagation: true, lastSyncedPaths: ["x.txt"], lastSyncedAt: null,
          },
        ]);
      }
      if (cmd === "save_rules" || cmd === "save_sync_jobs" || cmd === "secret_delete") {
        w.__saved.push({ cmd, args });
        return Promise.resolve(null);
      }
      if (cmd === "path_exists") return Promise.resolve(false);
      if (cmd === "paths_exist") return Promise.resolve([]);
      return orig(cmd, args);
    };
    (internals as { __p?: boolean }).__p = true;
    return true;
  };
  if (!install()) {
    const timer = setInterval(() => install() && clearInterval(timer), 5);
    setTimeout(() => clearInterval(timer), 5000);
  }
};

type Page = import("@playwright/test").Page;

const row = (page: Page, name: string) => page.locator("[data-name-cell]").filter({ hasText: name });
const saved = (page: Page) =>
  page.evaluate(() => (window as unknown as { __saved: { cmd: string; args: unknown }[] }).__saved);

async function rename(page: Page, name: string, newName: string) {
  await row(page, name).click({ button: "right" });
  await page.getByRole("menuitem", { name: /^リネーム|^Rename/ }).click();
  const input = page.locator('[role="option"] input');
  await input.fill(newName);
  await input.press("Enter");
  await expect(row(page, newName)).toHaveCount(1);
}

test.describe("rules and sync folders follow a rename", () => {
  async function open(page: Page) {
    await page.goto("/");
    await expect(page.locator("#root")).not.toBeEmpty();
    const input = page.locator("input").first();
    await input.locator("xpath=..").click();
    await input.fill(DIR);
    await input.press("Enter");
    await expect(row(page, "box")).toHaveCount(1);
  }

  test.beforeEach(async ({ page }) => {
    await page.addInitScript(installMock);
    await open(page);
  });

  test("a rename made before loading finishes is not lost", async ({ page }) => {
    await page.evaluate(() => sessionStorage.setItem("e2e-load", "slow"));
    await open(page);
    await rename(page, "box", "crate");
    // この時点ではまだ読み込めていない
    expect(await saved(page)).toEqual([]);
    await expect.poll(async () => (await saved(page)).map((s) => s.cmd).sort(), { timeout: 10_000 })
      .toEqual(["save_rules", "save_sync_jobs"]);
    expect(JSON.stringify(await saved(page))).toContain(`${DIR}/crate`);
  });

  test("nothing is saved when loading failed", async ({ page }) => {
    await page.evaluate(() => sessionStorage.setItem("e2e-load", "fail"));
    await open(page);
    await rename(page, "box", "crate");
    await page.waitForTimeout(1200);
    expect(await saved(page)).toEqual([]);
  });

  test("saves the new folder path", async ({ page }) => {
    await rename(page, "box", "crate");
    await expect.poll(async () => (await saved(page)).map((s) => s.cmd).sort())
      .toEqual(["save_rules", "save_sync_jobs"]);
    const all = await saved(page);
    expect(all.find((s) => s.cmd === "save_rules")?.args).toMatchObject({
      rules: [{ watchPath: `${DIR}/crate` }],
    });
    expect(all.find((s) => s.cmd === "save_sync_jobs")?.args).toMatchObject({
      jobs: [{ localPath: `${DIR}/crate`, lastSyncedPaths: ["x.txt"] }],
    });
  });

  test("renaming an unrelated file saves nothing", async ({ page }) => {
    await rename(page, "note.txt", "memo.txt");
    // 保存はまとめて少し後に行われる
    await page.waitForTimeout(1200);
    expect(await saved(page)).toEqual([]);
  });
});
