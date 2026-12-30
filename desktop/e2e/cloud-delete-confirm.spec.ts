import { test, expect } from "./support/fixtures";

/**
 * ローカルで消したファイルは、確認するまでクラウドから削除しないこと。
 */
const installMock = (syncMode: string) => {
  const w = window as unknown as {
    __cmds: { cmd: string; url?: string }[];
    __saved: string[][];
  };
  w.__cmds = [];
  w.__saved = [];
  const file = (name: string) => ({ name, path: `/w/sync/${name}`, isDir: false, size: 1, modified: 100 });
  const remote = ["keep.txt", "gone1.txt", "gone2.txt"].map((name) => ({
    name, href: `https://dav/${name}`, isDir: false, size: 1, modified: 100,
  }));

  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as { path?: string; url?: string; jobs?: { lastSyncedPaths: string[] }[] };
      if (/delete|download|upload|webdav_list/.test(cmd)) w.__cmds.push({ cmd, url: a.url });
      if (cmd === "read_dir" && a.path === "/w/sync") return Promise.resolve({ path: a.path, entries: [file("keep.txt")] });
      if (cmd === "webdav_list_dir") return Promise.resolve(remote);
      // 削除中の画面を見るため、テストが指示したら終わるまで待たせる
      if (cmd === "webdav_delete" && sessionStorage.getItem("e2e-hold")) {
        return new Promise((r) => { const t = setInterval(() => { if (!sessionStorage.getItem("e2e-hold")) { clearInterval(t); r(null); } }, 50); });
      }
      if (cmd === "webdav_delete" || cmd === "webdav_download") return Promise.resolve(null);
      if (cmd === "load_sync_jobs") {
        return Promise.resolve([{
          id: "j", name: "j", enabled: true, provider: "webdav", localPath: "/w/sync",
          webdav: { url: "https://dav/", username: "u", password: "" },
          autoDownloadInterval: 60, recursive: false, syncMode, deletePropagation: true,
          lastSyncedPaths: ["keep.txt", "gone1.txt", "gone2.txt"], lastSyncedAt: null,
        }]);
      }
      if (cmd === "save_sync_jobs") { w.__saved.push(a.jobs![0].lastSyncedPaths); return Promise.resolve(null); }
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

const commands = (page: Page, pattern: RegExp) =>
  page.evaluate((source) => (window as unknown as { __cmds: { cmd: string; url?: string }[] }).__cmds
    .filter((c) => new RegExp(source).test(c.cmd)), pattern.source);
const lastSaved = (page: Page) =>
  page.evaluate(() => (window as unknown as { __saved: string[][] }).__saved.at(-1)?.slice().sort());
const waiting = (page: Page) => page.getByText(/クラウド側の削除待ち 2 件|2 cloud deletion\(s\) waiting/);
const review = (page: Page) => page.getByRole("button", { name: /^確認…$|^Review…$/ });
const dialog = (page: Page) => page.getByRole("dialog", { name: /クラウド側の削除の確認|Confirm cloud deletion/ });

async function open(page: Page, syncMode = "bidirectional") {
  await page.addInitScript(installMock, syncMode);
  await page.goto("/");
  await page.getByTitle(/^クラウド接続$|^Cloud/).first().click();
  await expect(waiting(page)).toBeVisible();
  await review(page).click();
  await expect(dialog(page).getByRole("listitem")).toHaveText(["gone1.txt", "gone2.txt"]);
}

test.describe("cloud deletions wait for confirmation", () => {
  test("auto sync deletes nothing and remembers the files", async ({ page }) => {
    await open(page);
    expect(await commands(page, /webdav_delete|webdav_download/)).toEqual([]);
    await expect.poll(() => lastSaved(page)).toEqual(["gone1.txt", "gone2.txt", "keep.txt"]);
  });

  test("Enter, Esc and \"later\" delete nothing", async ({ page }) => {
    await open(page);
    const later = dialog(page).getByRole("button", { name: /^あとで決める$|^Decide later$/ });
    await expect(later).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(dialog(page)).toHaveCount(0);
    await review(page).click();
    await page.keyboard.press("Escape");
    await expect(dialog(page)).toHaveCount(0);
    await review(page).click();
    await later.click();
    await expect(waiting(page)).toBeVisible();
    expect(await commands(page, /webdav_delete/)).toEqual([]);
  });

  test("\"keep in cloud\" deletes nothing and forgets the files", async ({ page }) => {
    await open(page, "upload");
    await dialog(page).getByRole("button", { name: /^クラウドに残す$|^Keep in cloud$/ }).click();
    await expect(dialog(page)).toHaveCount(0);
    await expect(waiting(page)).toHaveCount(0);
    await expect.poll(() => lastSaved(page)).toEqual(["keep.txt"]);
    expect(await commands(page, /webdav_delete/)).toEqual([]);
  });

  test("delete removes exactly the listed files", async ({ page }) => {
    await open(page);
    await dialog(page).getByRole("button", { name: /^クラウドから削除$|^Delete from cloud$/ }).click();
    await expect(dialog(page)).toHaveCount(0);
    await expect(waiting(page)).toHaveCount(0);
    expect((await commands(page, /webdav_delete/)).map((c) => c.url)).toEqual(["https://dav/gone1.txt", "https://dav/gone2.txt"]);
    await expect.poll(() => lastSaved(page)).toEqual(["keep.txt"]);
  });

  test("cannot be closed while the deletion is running", async ({ page }) => {
    await open(page);
    await page.evaluate(() => sessionStorage.setItem("e2e-hold", "1"));
    await dialog(page).getByRole("button", { name: /^クラウドから削除$|^Delete from cloud$/ }).click();

    await expect(dialog(page).getByRole("button", { name: /^削除中…$|^Deleting…$/ })).toBeDisabled();
    await expect(dialog(page).getByRole("button", { name: /^あとで決める$|^Decide later$/ })).toBeDisabled();
    await page.keyboard.press("Escape");
    await page.mouse.click(5, 5);
    await expect(dialog(page)).toHaveCount(1);

    await page.evaluate(() => sessionStorage.removeItem("e2e-hold"));
    await expect(dialog(page)).toHaveCount(0);
  });
});
