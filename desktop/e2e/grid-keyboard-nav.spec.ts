import { test, expect } from "./support/fixtures";

/**
 * グリッド（サムネイル／一覧）表示でのキー移動。
 * 左右は前後の項目、上下は列数ぶん移動する。
 */
const DIR = "/home/user/work";

const installMock = () => {
  const mk = (name: string, isDir: boolean) => ({
    name,
    path: `/home/user/work/${name}`,
    isDir,
    isSymlink: false,
    isHidden: false,
    size: 12345,
    modified: 1_750_000_000,
    extension: isDir ? null : name.split(".").pop() ?? null,
  });
  const entries = Array.from({ length: 10 }, (_, i) => mk(`file${String(i).padStart(2, "0")}.txt`, false));
  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as { path?: string };
      if (cmd === "read_dir") return Promise.resolve({ path: a.path ?? "", entries });
      if (cmd === "get_parent_dir") return Promise.resolve("/home/user");
      if (cmd === "path_exists") return Promise.resolve(false);
      if (cmd === "paths_exist") return Promise.resolve([]);
      if (cmd === "get_file_metadata") return Promise.resolve({ size: 1, isDir: false });
      if (cmd === "read_text_file_preview") return Promise.resolve({ content: "hello", truncated: false });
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

async function openDir(page: Page) {
  await page.addInitScript(installMock);
  await page.goto("/");
  await expect(page.locator("#root")).not.toBeEmpty();
  const pathInput = page.locator("input").first();
  await pathInput.locator("xpath=..").click();
  await expect(pathInput).toBeVisible();
  await pathInput.fill(DIR);
  await pathInput.press("Enter");
  await expect(page.locator("[data-name-cell]")).toHaveCount(10);
  await page.locator('[data-testid="file-list"]').first().click({ position: { x: 300, y: 400 } });
}

const selectedPath = (page: Page) =>
  page.locator('[data-grid-item][aria-selected="true"]').getAttribute("data-path");
const pathOf = (i: number) => `${DIR}/file${String(i).padStart(2, "0")}.txt`;

async function columnCount(page: Page) {
  return page.evaluate(() => {
    const el = document.querySelector("[role=listbox]")!;
    return getComputedStyle(el).gridTemplateColumns.trim().split(/\s+/).length;
  });
}

test.describe("grid keyboard navigation", () => {
  for (const [label, presses] of [["compact", 1], ["grid", 2]] as const) {
    test(`arrow keys respect the column count in ${label} view`, async ({ page }) => {
      // 列数が 10 未満（= 複数行）になるよう、幅を絞る。
      await page.setViewportSize({ width: 900, height: 700 });
      await openDir(page);
      for (let i = 0; i < presses; i++) await page.keyboard.press("Control+=");
      await expect(page.locator("[data-grid-item]")).toHaveCount(10);

      const cols = await columnCount(page);
      expect(cols).toBeGreaterThanOrEqual(2);
      expect(cols).toBeLessThan(10);

      await page.locator("[data-grid-item]").first().click();
      await expect.poll(() => selectedPath(page)).toBe(pathOf(0));

      await page.keyboard.press("ArrowRight");
      await expect.poll(() => selectedPath(page)).toBe(pathOf(1));

      await page.keyboard.press("ArrowLeft");
      await expect.poll(() => selectedPath(page)).toBe(pathOf(0));

      await page.keyboard.press("ArrowDown");
      await expect.poll(() => selectedPath(page)).toBe(pathOf(cols));

      await page.keyboard.press("ArrowUp");
      await expect.poll(() => selectedPath(page)).toBe(pathOf(0));
    });
  }
});
