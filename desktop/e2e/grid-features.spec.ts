import { test, expect } from "./support/fixtures";

/**
 * 一覧（compact）・サムネイル（grid）表示でも、詳細表示と同じ操作と情報が使えること。
 *
 * 2 つの表示はタイル描画を共有しており、詳細表示の行にだけ機能を足すと
 * こちらでは黙って何も起きなくなるため、表示ごとに確かめる。
 */
const DIR = "/home/user/work";

const installMock = () => {
  // addInitScript は関数だけを直列化するので、外側の定数は参照できない
  const DIR_ = "/home/user/work";
  const mk = (dir: string, name: string, isDir: boolean) => ({
    name,
    path: `${dir}/${name}`,
    isDir,
    isSymlink: false,
    isHidden: false,
    size: isDir ? 0 : 100,
    modified: 1_750_000_000,
    extension: isDir ? null : name.split(".").pop() ?? null,
  });
  const entries = [mk(DIR_, "dest", true), mk(DIR_, "note.txt", false), mk(DIR_, "other.txt", false)];
  const w = window as unknown as Record<string, unknown>;
  w.__renames = [];
  w.__moves = [];

  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as { path?: string; src?: string; dest?: string; newName?: string };
      // 再読込で画面が更新されるよう、毎回新しい配列を返す
      if (cmd === "read_dir") {
        return Promise.resolve({ path: a.path ?? "", entries: a.path === DIR_ ? entries.map((e) => ({ ...e })) : [] });
      }
      if (cmd === "rename_item") {
        (w.__renames as unknown[]).push({ src: a.src, newName: a.newName });
        const item = entries.find((e) => e.path === a.src);
        if (item) { item.name = a.newName ?? item.name; item.path = `${DIR_}/${item.name}`; }
        return Promise.resolve(null);
      }
      if (cmd === "move_item") {
        (w.__moves as unknown[]).push({ src: a.src, dest: a.dest });
        return Promise.resolve(null);
      }
      if (cmd === "load_color_labels") return Promise.resolve({ [`${DIR_}/note.txt`]: "#ef4444" });
      if (cmd === "grep_files") {
        return Promise.resolve([{ path: `${DIR_}/note.txt`, lineNumber: 7, line: "a needle here" }]);
      }
      if (cmd === "search_files") {
        return Promise.resolve([
          mk(`${DIR_}/sub/deep`, "found.txt", false),
          mk(`${DIR_}/sub/deep`, "found2.txt", false),
        ]);
      }
      if (cmd === "get_dir_size") return Promise.resolve(5 * 1024 * 1024);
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
const tiles = (page: Page) => page.locator("[data-grid-item]");
const tile = (page: Page, name: string) => page.locator(`[data-grid-item][data-path="${DIR}/${name}"]`);
const renameInput = (page: Page) => page.locator("[data-grid-item] input");
const renamesOf = (page: Page) => page.evaluate(() => (window as unknown as { __renames: unknown[] }).__renames);
const movesOf = (page: Page) => page.evaluate(() => (window as unknown as { __moves: unknown[] }).__moves);

/** presses: 詳細 → 一覧は 1 回、サムネイルは 2 回。 */
async function openDir(page: Page, presses: number) {
  await page.goto("/");
  await expect(page.locator("#root")).not.toBeEmpty();
  const pathInput = page.locator("input").first();
  await pathInput.locator("xpath=..").click();
  await expect(pathInput).toBeVisible();
  await pathInput.fill(DIR);
  await pathInput.press("Enter");
  await expect(page.locator("[data-name-cell]")).toHaveCount(3);
  await list(page).click({ position: { x: 300, y: 400 } });
  for (let i = 0; i < presses; i++) await page.keyboard.press("Control+=");
  await expect(tiles(page)).toHaveCount(3);
}

async function startRenameByMenu(page: Page, name: string) {
  await tile(page, name).click({ button: "right" });
  await page.getByRole("menuitem", { name: /^リネーム|^Rename/ }).click();
  await expect(renameInput(page)).toBeFocused();
}

/** タイルより下の空白をクリックする。 */
async function clickBlank(page: Page) {
  const box = (await page.locator("[role=listbox]").boundingBox())!;
  await page.mouse.click(box.x + box.width / 2, box.y + box.height + 60);
}

for (const [view, presses] of [["compact", 1], ["grid", 2]] as const) {
  test.describe(`${view} view`, () => {
    test.beforeEach(async ({ page }) => {
      await page.addInitScript(installMock);
    });

    test("renames via the context menu and Enter, then keeps keyboard focus", async ({ page }) => {
      await openDir(page, presses);
      await startRenameByMenu(page, "note.txt");
      await expect(tiles(page).filter({ has: page.locator("input") })).toHaveAttribute("draggable", "false");
      // 入力欄のクリックがタイルの操作（開く・メニュー）にならない
      await renameInput(page).dblclick();
      await renameInput(page).click({ button: "right" });
      await expect(page.getByRole("menuitem")).toHaveCount(0);
      await renameInput(page).fill("renamed.txt");
      await renameInput(page).press("Enter");

      await expect.poll(() => renamesOf(page)).toEqual([{ src: `${DIR}/note.txt`, newName: "renamed.txt" }]);
      await expect(tile(page, "renamed.txt")).toContainText("renamed.txt");
      await expect(renameInput(page)).toHaveCount(0);
      await expect(list(page)).toBeFocused();
    });

    test("starts renaming with F2", async ({ page }) => {
      await openDir(page, presses);
      await tile(page, "other.txt").click();
      await page.keyboard.press("F2");
      await expect(renameInput(page)).toHaveValue("other.txt");
    });

    test("does not commit on Enter while the IME is composing", async ({ page }) => {
      await openDir(page, presses);
      await startRenameByMenu(page, "note.txt");
      await renameInput(page).fill("にほんご.txt");
      await renameInput(page).dispatchEvent("keydown", { key: "Enter", isComposing: true });
      await expect(renameInput(page)).toBeFocused();
      expect(await renamesOf(page)).toEqual([]);
    });

    test("Escape cancels, and the next rename commits on a blank-space click", async ({ page }) => {
      await openDir(page, presses);
      await startRenameByMenu(page, "note.txt");
      await renameInput(page).fill("discarded.txt");
      await renameInput(page).press("Escape");
      await expect(renameInput(page)).toHaveCount(0);
      await expect(list(page)).toBeFocused();
      expect(await renamesOf(page)).toEqual([]);

      await startRenameByMenu(page, "note.txt");
      await renameInput(page).fill("blurred.txt");
      await clickBlank(page);
      await expect.poll(() => renamesOf(page)).toEqual([{ src: `${DIR}/note.txt`, newName: "blurred.txt" }]);
      await expect(tile(page, "blurred.txt")).toBeVisible();
      await expect(list(page)).toBeFocused();
    });

    test("shows the color label dot", async ({ page }) => {
      await openDir(page, presses);
      await expect(tile(page, "note.txt").getByTitle(/^(カラーラベル|Color Label)$/)).toBeVisible();
      await expect(tile(page, "other.txt").getByTitle(/^(カラーラベル|Color Label)$/)).toHaveCount(0);
    });

    test("outlines the focused item when it is not selected", async ({ page }) => {
      await openDir(page, presses);
      await tile(page, "note.txt").click();
      await tile(page, "note.txt").click({ modifiers: ["Control"] });
      await expect(tile(page, "note.txt")).toHaveAttribute("aria-selected", "false");
      await expect(tile(page, "note.txt")).toHaveCSS("outline-style", "solid");
      await expect(tile(page, "note.txt")).toHaveCSS("outline-width", "1px");
    });

    test("has the parent row, and dropping on it moves the file up", async ({ page }) => {
      await openDir(page, presses);
      const row = page.locator("[data-parent-drop]");
      await expect(row).toBeVisible();
      await tile(page, "note.txt").dragTo(row);
      await expect.poll(() => movesOf(page)).toEqual([{ src: `${DIR}/note.txt`, dest: "/home/user/note.txt" }]);
    });

    test("shows content search results", async ({ page }) => {
      await openDir(page, presses);
      await page.getByTitle(/再帰ファイル名検索に切替|Switch to Recursive/).click();
      await page.getByTitle(/ファイル内容検索に切替|Switch to File Content/).click();
      await page.getByPlaceholder(/ファイル名を検索|Search by name/).fill("needle");
      await expect(list(page).getByText("a needle here")).toBeVisible();
      await expect(tiles(page)).toHaveCount(0);
    });

    test("shows the sub directory of recursive search results", async ({ page }) => {
      await openDir(page, presses);
      await page.getByTitle(/再帰ファイル名検索に切替|Switch to Recursive/).click();
      await page.getByPlaceholder(/ファイル名を検索|Search by name/).fill("found");
      await expect(tiles(page)).toHaveCount(2);
      await expect(tiles(page).first().getByText("sub/deep", { exact: true })).toBeVisible();
    });

    test("keyboard actions target the visible recursive search result", async ({ page }) => {
      await openDir(page, presses);
      await page.getByTitle(/再帰ファイル名検索に切替|Switch to Recursive/).click();
      // 現在のフォルダにも一致する名前（other.txt）があると、そちらを誤って掴みうる
      await page.getByPlaceholder(/ファイル名を検索|Search by name/).fill("t");
      await expect(tiles(page)).toHaveCount(2);
      await tile(page, "sub/deep/found2.txt").click();
      await page.keyboard.press("F2");
      await expect(renameInput(page)).toHaveValue("found2.txt");
      await renameInput(page).press("Escape");
      await page.keyboard.press("Control+a");
      await expect(page.locator('[data-grid-item][aria-selected="true"]')).toHaveCount(2);
    });

    test("draws the rubber band under the cursor after scrolling", async ({ page }) => {
      await openDir(page, presses);
      const box = await page.evaluate(() => {
        const listbox = document.querySelector<HTMLElement>("[role=listbox]")!;
        listbox.style.paddingBottom = "1500px";
        const scroller = listbox.parentElement!;
        scroller.scrollTop = 500;
        const r = scroller.getBoundingClientRect();
        return { x: r.x, y: r.y };
      });
      await page.mouse.move(box.x + 20, box.y + 20);
      await page.mouse.down();
      await page.mouse.move(box.x + 100, box.y + 60);
      const band = (await page.locator("[data-file-content] .pointer-events-none.absolute.z-10").boundingBox())!;
      await page.mouse.up();
      expect(Math.abs(band.y - (box.y + 20))).toBeLessThan(2);
    });

    test("shows folder sizes", async ({ page }) => {
      await page.addInitScript(() => {
        localStorage.setItem("shirube-ui-settings", JSON.stringify({ autoCalcDirSizes: true }));
      });
      await openDir(page, presses);
      await expect(tile(page, "dest").getByText(/5(\.0)? MB/)).toBeVisible();
    });
  });
}
