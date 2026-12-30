import { test, expect } from "./support/fixtures";

/**
 * ピン留めがリネーム・移動に追従すること。
 *
 * ピンは「表示フォルダ → 絶対パスの配列」で保存しているため、
 * パスが変わると付け替えないかぎり外れてしまう。
 */
const DIR = "/home/user/work";

const installMock = () => {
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
  type Entry = ReturnType<typeof mk>;
  const tree: Record<string, Entry[]> = {
    "/home/user/work": [
      mk("/home/user/work", "box", true),
      mk("/home/user/work", "dest", true),
      mk("/home/user/work", "aaa.txt", false),
      mk("/home/user/work", "note.txt", false),
    ],
    "/home/user/work/dest": [mk("/home/user/work/dest", "aaa.txt", false)],
    "/home/user/work/box": [
      mk("/home/user/work/box", "aaa.txt", false),
      mk("/home/user/work/box", "inner.txt", false),
    ],
  };

  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as { path?: string; src?: string; dest?: string; newName?: string };
      if (cmd === "read_dir") {
        return Promise.resolve({ path: a.path ?? "", entries: [...(tree[a.path ?? ""] ?? [])] });
      }
      if (cmd === "rename_item" || cmd === "move_item") {
        const src = a.src ?? "";
        const srcDir = src.replace(/\/[^/]*$/, "");
        const dest = cmd === "move_item" ? a.dest ?? "" : `${srcDir}/${a.newName}`;
        const destDir = dest.replace(/\/[^/]*$/, "");
        const list = tree[srcDir] ?? [];
        const idx = list.findIndex((e) => e.path === src);
        if (idx >= 0) {
          const [item] = list.splice(idx, 1);
          (tree[destDir] ??= []).push({ ...item, path: dest, name: dest.split("/").pop() ?? "" });
          // フォルダは配下のパスも付け替える
          if (item.isDir) {
            tree[dest] = (tree[src] ?? []).map((e) => ({ ...e, path: `${dest}/${e.name}` }));
            delete tree[src];
          }
        }
        const w = window as unknown as { __moves?: number };
        if (cmd === "move_item") w.__moves = (w.__moves ?? 0) + 1;
        return Promise.resolve(null);
      }
      if (cmd === "get_parent_dir") return Promise.resolve((a.path ?? "").replace(/\/[^/]*$/, "") || "/");
      if (cmd === "get_file_metadata") return Promise.resolve({ size: 100, isDir: false });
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

const rows = (page: Page) => page.locator("[data-name-cell]");
const row = (page: Page, name: string) => rows(page).filter({ hasText: name });
// ピンのアイコンは名前セルの外（行の左端）にあるので、行全体から探す
const pin = (page: Page, name: string) =>
  page.locator('[role="option"]').filter({ hasText: name }).getByTitle(/^ピン留め$|^Pinned$/);

async function openDir(page: Page, dir = DIR) {
  await page.goto("/");
  await expect(page.locator("#root")).not.toBeEmpty();
  const pathInput = page.locator("input").first();
  await pathInput.locator("xpath=..").click();
  await expect(pathInput).toBeVisible();
  await pathInput.fill(dir);
  await pathInput.press("Enter");
  await expect(rows(page).first()).toBeVisible();
}

async function pinItem(page: Page, name: string) {
  await row(page, name).click({ button: "right" });
  await page.getByRole("menuitem", { name: /^ピン留め|^Pin\b/ }).click();
  await expect(pin(page, name)).toHaveCount(1);
}

async function rename(page: Page, name: string, newName: string) {
  await row(page, name).click({ button: "right" });
  await page.getByRole("menuitem", { name: /^リネーム|^Rename/ }).click();
  const input = page.locator('[role="option"] input');
  await input.fill(newName);
  await input.press("Enter");
  await expect(row(page, newName)).toHaveCount(1);
}

test.describe("pins follow the file", () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(installMock);
    await openDir(page);
  });

  test("keeps the pin after renaming a file", async ({ page }) => {
    await pinItem(page, "note.txt");
    await rename(page, "note.txt", "zzz.txt");

    await expect(pin(page, "zzz.txt")).toHaveCount(1);
    await expect(rows(page).first()).toContainText("zzz.txt");
  });

  test("keeps the pin after a drag move into a folder", async ({ page }) => {
    await pinItem(page, "note.txt");
    await row(page, "note.txt").dragTo(row(page, "dest"));
    // ファイル監視は発火しないので、移動元の一覧ではなく呼び出しを待つ
    await expect.poll(() => page.evaluate(() => (window as unknown as { __moves?: number }).__moves)).toBe(1);

    await row(page, "dest").dblclick();
    await expect(pin(page, "note.txt")).toHaveCount(1);
    await expect(rows(page).first()).toContainText("note.txt");
  });

  test("keeps the pins inside a renamed folder", async ({ page }) => {
    await row(page, "box").dblclick();
    await pinItem(page, "inner.txt");
    await openDir(page);
    await rename(page, "box", "crate");

    await row(page, "crate").dblclick();
    await expect(pin(page, "inner.txt")).toHaveCount(1);
    await expect(rows(page).first()).toContainText("inner.txt");
  });
});
