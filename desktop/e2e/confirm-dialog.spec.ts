import { test, expect } from "./support/fixtures";

/**
 * 削除などの操作は、確認に答えるまで実行しないこと。
 * 共通のモックは window.confirm を実アプリと同じ「待たずに失敗する」ものにしている。
 */
const DIR = "/home/user/work";

type Call = { cmd: string; args: Record<string, unknown> };

const installMock = () => {
  const mk = (name: string) => ({
    name, path: `/home/user/work/${name}`, isDir: false, isSymlink: false, isHidden: false,
    size: 100, modified: 1_750_000_000, extension: "txt",
  });
  const w = window as unknown as { __calls: Call[]; __noTrash?: boolean };
  w.__calls = [];

  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as Record<string, unknown>;
      if (/^(delete_item|purge_trash_item|empty_trash|webdav_delete)$/.test(cmd)) w.__calls.push({ cmd, args: a });
      if (cmd === "read_dir") {
        return Promise.resolve({ path: a.path, entries: [mk("a.txt"), mk("b.txt"), mk("c.txt")] });
      }
      if (cmd === "delete_item" && a.trash && w.__noTrash) {
        return Promise.reject(new Error("[TRASH_UNAVAILABLE] no trash"));
      }
      if (cmd === "list_trash_items") {
        return Promise.resolve([{ id: "1", name: "old.txt", original_path: "/w/old.txt", deleted_at: 1_750_000_000, size: 1, is_dir: false }]);
      }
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
const calls = (page: Page) => page.evaluate(() => (window as unknown as { __calls: Call[] }).__calls);
const dialog = (page: Page) => page.getByRole("alertdialog");
const cancel = (page: Page) => dialog(page).getByRole("button", { name: /^キャンセル$|^Cancel$/ });
const ok = (page: Page) => dialog(page).getByRole("button", { name: /^OK$/ });
/** 呼ばれないことを見るので、少し待ってから確かめる。 */
async function expectNoCalls(page: Page) {
  await page.waitForTimeout(300);
  expect(await calls(page)).toEqual([]);
}

async function selectTwo(page: Page) {
  await row(page, "a.txt").click();
  await row(page, "b.txt").click({ modifiers: ["Control"] });
}

test.describe("destructive actions wait for confirmation", () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(installMock);
    await page.goto("/");
    await expect(page.locator("#root")).not.toBeEmpty();
    const input = page.locator("input").first();
    await input.locator("xpath=..").click();
    await input.fill(DIR);
    await input.press("Enter");
    await expect(row(page, "a.txt")).toHaveCount(1);
  });

  test("permanent delete: nothing until confirmed, then exactly the selection", async ({ page }) => {
    await selectTwo(page);
    await page.keyboard.press("Shift+Delete");
    await expectNoCalls(page);
    await expect(cancel(page)).toBeFocused();
    // 表示中はキーが後ろに届かず、押し直しても確認は重ならない
    await page.keyboard.press("Shift+Delete");
    await page.keyboard.press("Control+a");
    await expect(dialog(page)).toHaveCount(1);
    await page.keyboard.press("Enter");
    await expect(dialog(page)).toHaveCount(0);
    await expectNoCalls(page);

    await page.keyboard.press("Shift+Delete");
    await page.keyboard.press("Escape");
    await expect(dialog(page)).toHaveCount(0);
    await expectNoCalls(page);

    await page.keyboard.press("Shift+Delete");
    await ok(page).click();
    await expect.poll(() => calls(page)).toEqual([
      { cmd: "delete_item", args: { path: `${DIR}/a.txt`, trash: false } },
      { cmd: "delete_item", args: { path: `${DIR}/b.txt`, trash: false } },
    ]);
  });

  test("delete to trash asks first", async ({ page }) => {
    await selectTwo(page);
    await page.keyboard.press("Delete");
    await expectNoCalls(page);
    await cancel(page).click();
    await expectNoCalls(page);
    await page.keyboard.press("Delete");
    await ok(page).click();
    await expect.poll(async () => (await calls(page)).map((c) => c.args)).toEqual([
      { path: `${DIR}/a.txt`, trash: true },
      { path: `${DIR}/b.txt`, trash: true },
    ]);
  });

  test("trash unavailable: permanent delete only after a yes", async ({ page }) => {
    await page.evaluate(() => { (window as unknown as { __noTrash?: boolean }).__noTrash = true; });
    const permanent = async () => (await calls(page)).filter((c) => c.args.trash === false).map((c) => c.args.path);
    await selectTwo(page);
    await page.keyboard.press("Delete");
    await ok(page).click();
    // 2 つ目の確認（完全削除への切り替え）
    await expect(dialog(page)).toContainText("a.txt");
    await page.waitForTimeout(300);
    expect(await permanent()).toEqual([]);
    await page.keyboard.press("Escape");
    await page.waitForTimeout(300);
    expect(await permanent()).toEqual([]);

    await selectTwo(page);
    await page.keyboard.press("Delete");
    await ok(page).click();
    await ok(page).click();
    await expect.poll(permanent).toEqual([`${DIR}/a.txt`, `${DIR}/b.txt`]);
  });

  test("trash view: purge and empty ask first", async ({ page }) => {
    await row(page, "a.txt").click();
    await page.keyboard.press("Control+Shift+P");
    await page.getByText(/ゴミ箱タブを開く|Open Trash/i).first().click();
    await expect(page.getByText("old.txt").first()).toBeVisible();

    const empty = page.getByRole("button", { name: /ゴミ箱を空にする|Empty Trash/i }).first();
    await empty.click();
    await expectNoCalls(page);
    await cancel(page).click();
    await expectNoCalls(page);

    await page.getByText("old.txt").first().click();
    await page.getByRole("button", { name: /^delete_forever 完全削除|完全削除|Delete Permanently/i }).first().click();
    await expectNoCalls(page);
    await page.keyboard.press("Escape");
    await expectNoCalls(page);
    await page.getByRole("button", { name: /^delete_forever 完全削除|完全削除|Delete Permanently/i }).first().click();
    await ok(page).click();
    await expect.poll(() => calls(page)).toEqual([{ cmd: "purge_trash_item", args: { originalPath: "/w/old.txt" } }]);

    await empty.click();
    await ok(page).click();
    await expect.poll(async () => (await calls(page)).at(-1)?.cmd).toBe("empty_trash");
  });
});
