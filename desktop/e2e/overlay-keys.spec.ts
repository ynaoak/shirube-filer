import { test, expect } from "./support/fixtures";

/**
 * オーバーレイ（右クリックメニュー / Space クイックプレビュー）表示中の矢印キー。
 *
 * リグレッション対象（issue #5）: フォーカスがファイル一覧に残るため、
 * メニューやプレビューを開いたまま矢印キーを押すと、メニュー内の移動や
 * プレビューのスクロールではなく背後のファイル一覧の選択が動いていた。
 */
const DIR = "/home/user/work";

const installFsMock = () => {
  const entry = (name: string) => ({
    name,
    path: `/home/user/work/${name}`,
    isDir: false,
    isSymlink: false,
    isHidden: false,
    size: 10,
    modified: 1_750_000_000,
    extension: name.split(".").pop() ?? null,
  });
  const longText = Array.from({ length: 300 }, (_, i) => `line ${i}`).join("\n");
  const install = () => {
    const internals = window.__TAURI_INTERNALS__ as
      | { invoke: (c: string, a?: unknown) => Promise<unknown>; __fsPatched?: boolean }
      | undefined;
    if (!internals || internals.__fsPatched) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      if (cmd === "read_dir") {
        return Promise.resolve({
          path: "/home/user/work",
          entries: ["a.txt", "b.txt", "c.txt"].map(entry),
        });
      }
      if (cmd === "read_text_file_sniffed") {
        return Promise.resolve({ isText: true, content: longText });
      }
      if (cmd === "path_exists") return Promise.resolve(false);
      if (cmd === "paths_exist") return Promise.resolve([]);
      return orig(cmd, args);
    };
    internals.__fsPatched = true;
    return true;
  };
  if (!install()) {
    const timer = setInterval(() => install() && clearInterval(timer), 5);
    setTimeout(() => clearInterval(timer), 5000);
  }
};

type Page = import("@playwright/test").Page;

const nameCell = (page: Page, name: string) =>
  page.locator("[data-name-cell]", { hasText: new RegExp(`^${name.replace(".", "\\.")}$`) }).first();

/** a.txt を選択済みの一覧を開く。 */
async function openList(page: Page) {
  await page.goto("/");
  await expect(page.locator("#root")).not.toBeEmpty();
  const pathInput = page.locator("input").first();
  await pathInput.locator("xpath=..").click();
  await expect(pathInput).toBeVisible();
  await pathInput.fill(DIR);
  await pathInput.press("Enter");
  await nameCell(page, "a.txt").click();
}

const selectedNames = (page: Page) =>
  page.locator('[aria-selected="true"] [data-name-cell]').allTextContents();

test.describe("overlay keyboard handling", () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(installFsMock);
  });

  test("context menu: arrows move between items, not the file list", async ({ page }) => {
    await openList(page);
    expect(await selectedNames(page)).toEqual(["a.txt"]);

    await nameCell(page, "a.txt").click({ button: "right" });
    const menu = page.getByRole("menu");
    await expect(menu).toBeVisible();

    const activeRole = () => page.evaluate(() => document.activeElement?.getAttribute("role"));
    const activeText = () => page.evaluate(() => document.activeElement?.textContent ?? "");

    await page.keyboard.press("ArrowDown");
    await expect.poll(activeRole).toBe("menuitem");
    const first = await activeText();

    await page.keyboard.press("ArrowDown");
    await expect.poll(activeText).not.toBe(first);
    await expect.poll(activeRole).toBe("menuitem");

    // 背後の一覧の選択は動かない
    expect(await selectedNames(page)).toEqual(["a.txt"]);

    await page.keyboard.press("Escape");
    await expect(menu).toHaveCount(0);
    expect(await selectedNames(page)).toEqual(["a.txt"]);
  });

  test("quick preview: arrows scroll the preview, not the file list", async ({ page }) => {
    await openList(page);
    expect(await selectedNames(page)).toEqual(["a.txt"]);

    await page.keyboard.press("Space");
    const dialog = page.getByRole("dialog");
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("line 0");

    const scrollTop = () =>
      dialog.locator("div.overflow-auto").first().evaluate((el) => el.scrollTop);
    expect(await scrollTop()).toBe(0);

    await page.keyboard.press("ArrowDown");
    await expect(dialog).toBeVisible();
    expect(await selectedNames(page)).toEqual(["a.txt"]);
    await expect.poll(scrollTop).toBeGreaterThan(0);

    // Space で閉じても一覧側のトグルが二重に走らない
    await page.keyboard.press("Space");
    await expect(dialog).toHaveCount(0);
  });
});
