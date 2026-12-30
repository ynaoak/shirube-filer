import { test, expect } from "./support/fixtures";

/**
 * 再帰検索の結果が、リネーム・削除に追従すること。
 *
 * 結果は検索語を変えるまで取り直さないので、操作した側で書き換えないと
 * 古い名前のまま残る。search_files のモックは常に元の一覧を返し、
 * 再走査に頼らず追従していることを呼び出し回数で確かめる。
 */
const DIR = "/home/user/work";

const installMock = () => {
  const mk = (dir: string, name: string) => ({
    name,
    path: `${dir}/${name}`,
    isDir: false,
    isSymlink: false,
    isHidden: false,
    size: 100,
    modified: 1_750_000_000,
    extension: name.split(".").pop() ?? null,
  });
  const w = window as unknown as Record<string, unknown>;
  w.__renames = [];
  w.__scans = 0;

  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as { path?: string; src?: string; newName?: string };
      if (cmd === "read_dir") {
        return Promise.resolve({
          path: a.path ?? "",
          entries: a.path === "/home/user/work" ? [mk("/home/user/work", "note.txt")] : [],
        });
      }
      if (cmd === "search_files") {
        w.__scans = (w.__scans as number) + 1;
        return Promise.resolve([
          mk("/home/user/work/sub", "found.txt"),
          mk("/home/user/work/sub", "other.txt"),
        ]);
      }
      if (cmd === "rename_item") {
        (w.__renames as unknown[]).push({ src: a.src, newName: a.newName });
        return Promise.resolve(null);
      }
      if (cmd === "delete_item") return Promise.resolve(null);
      if (cmd === "get_parent_dir") return Promise.resolve((a.path ?? "").replace(/\/[^/]*$/, "") || "/");
      if (cmd === "path_exists") return Promise.resolve(false);
      if (cmd === "paths_exist") return Promise.resolve([]);
      if (cmd === "get_file_metadata") return Promise.resolve({ size: 100, isDir: false });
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

const list = (page: Page) => page.locator('[data-testid="file-list"]').first();
const renamesOf = (page: Page) => page.evaluate(() => (window as unknown as { __renames: unknown[] }).__renames);
const scansOf = (page: Page) => page.evaluate(() => (window as unknown as { __scans: number }).__scans);

/** presses: 詳細 → 一覧は Ctrl+= 1 回。 */
async function search(page: Page, presses: number) {
  await page.goto("/");
  await expect(page.locator("#root")).not.toBeEmpty();
  const pathInput = page.locator("input").first();
  await pathInput.locator("xpath=..").click();
  await expect(pathInput).toBeVisible();
  await pathInput.fill(DIR);
  await pathInput.press("Enter");
  await expect(page.locator("[data-name-cell]")).toHaveCount(1);
  await list(page).click({ position: { x: 300, y: 400 } });
  for (let i = 0; i < presses; i++) await page.keyboard.press("Control+=");
  await page.getByTitle(/再帰ファイル名検索に切替|Switch to Recursive/).click();
  await page.getByPlaceholder(/ファイル名を検索|Search by name/).fill("t");
}

for (const [view, presses, selector] of [
  ["details", 0, "[data-name-cell]"],
  ["compact", 1, "[data-grid-item]"],
] as const) {
  test.describe(`${view} view`, () => {
    const items = (page: Page) => page.locator(selector);
    const item = (page: Page, name: string) => items(page).filter({ hasText: name });
    // 詳細表示のリネーム中の行は名前セル（data-name-cell）を持たず、role="option" の行になる
    const input = (page: Page) => page.locator('[role="option"] input, [data-grid-item] input');

    test.beforeEach(async ({ page }) => {
      await page.addInitScript(installMock);
      await search(page, presses);
      await expect(items(page)).toHaveCount(2);
    });

    test("shows the new name after renaming, and renames again from the new path", async ({ page }) => {
      await item(page, "found.txt").click();
      await page.keyboard.press("F2");
      await expect(input(page)).toHaveValue("found.txt");
      // リネーム後は検索語に一致しない名前でも、一覧に残す
      await input(page).fill("renamed.md");
      await input(page).press("Enter");

      await expect(item(page, "renamed.md")).toHaveCount(1);
      await expect(item(page, "found.txt")).toHaveCount(0);
      await expect(items(page)).toHaveCount(2);

      await item(page, "renamed.md").click();
      await page.keyboard.press("F2");
      await expect(input(page)).toHaveValue("renamed.md");
      await input(page).fill("again.txt");
      await input(page).press("Enter");

      await expect(item(page, "again.txt")).toHaveCount(1);
      await expect.poll(() => renamesOf(page)).toEqual([
        { src: `${DIR}/sub/found.txt`, newName: "renamed.md" },
        { src: `${DIR}/sub/renamed.md`, newName: "again.txt" },
      ]);
      expect(await scansOf(page)).toBe(1);
    });

    test("removes a deleted result", async ({ page }) => {
      await item(page, "found.txt").click({ button: "right" });
      await page.getByRole("menuitem", { name: /削除（ゴミ箱）|Delete \(Trash\)/ }).click();
      await page.getByRole("alertdialog").getByRole("button", { name: "OK" }).click();

      await expect(item(page, "found.txt")).toHaveCount(0);
      await expect(items(page)).toHaveCount(1);
      expect(await scansOf(page)).toBe(1);
    });
  });
}
