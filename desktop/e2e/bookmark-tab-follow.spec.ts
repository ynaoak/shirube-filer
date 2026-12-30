import { test, expect } from "./support/fixtures";

/**
 * ブックマークと開いているタブ（パス・戻る履歴）が、リネームに追従すること。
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
    "/home/user/work": [mk("/home/user/work", "box", true)],
    "/home/user/work/box": [
      mk("/home/user/work/box", "deep", true),
      mk("/home/user/work/box", "inner.txt", false),
    ],
    "/home/user/work/box/deep": [mk("/home/user/work/box/deep", "leaf.txt", false)],
  };
  const w = window as unknown as {
    __bookmarks: { name: string; path: string }[];
    __slow?: string;
    __files: Record<string, string>;
    __layout?: string;
  };
  w.__bookmarks = [];
  w.__files = { "/home/user/work/box/inner.txt": "original" };

  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as {
        path?: string; src?: string; newName?: string; content?: string;
        bookmarks?: { name: string; path: string }[];
      };
      if (cmd === "read_dir") {
        const path = a.path ?? "";
        // 存在しないフォルダは実機と同じく失敗させる（古いパスを読むと分かる）
        const read = () =>
          tree[path]
            ? Promise.resolve({ path, entries: [...tree[path]] })
            : Promise.reject(new Error(`not found: ${path}`));
        if (path !== w.__slow) return read();
        return new Promise((r) => setTimeout(r, 2500)).then(read);
      }
      if (cmd === "rename_item") {
        const src = a.src ?? "";
        const parent = src.replace(/\/[^/]*$/, "");
        const dest = `${parent}/${a.newName}`;
        tree[parent] = tree[parent].map((e) =>
          e.path === src ? { ...e, path: dest, name: a.newName ?? "" } : e
        );
        for (const dir of Object.keys(tree)) {
          if (dir !== src && !dir.startsWith(`${src}/`)) continue;
          const next = dest + dir.slice(src.length);
          tree[next] = tree[dir].map((e) => ({ ...e, path: `${next}/${e.name}` }));
          delete tree[dir];
        }
        return Promise.resolve(null);
      }
      if (cmd === "save_layout") { w.__layout = (args as { content: string }).content; return Promise.resolve(null); }
      if (cmd === "load_bookmarks") return Promise.resolve(w.__bookmarks.map((b) => ({ ...b })));
      if (cmd === "save_bookmarks") { w.__bookmarks = a.bookmarks ?? []; return Promise.resolve(null); }
      if (cmd === "load_ui_settings") {
        // 自動プレビューは分割時にペインを増やすので、使うテストだけ有効にする
        const autoShowPreview = localStorage.getItem("e2e-preview") === "1";
        return Promise.resolve(JSON.stringify({ autoShowPreview }));
      }
      if (cmd === "read_text_file") return Promise.resolve(w.__files[a.path ?? ""] ?? "original");
      if (cmd === "write_text_file") { w.__files[a.path ?? ""] = a.content ?? ""; return Promise.resolve(null); }
      if (cmd === "get_parent_dir") return Promise.resolve((a.path ?? "").replace(/\/[^/]*$/, "") || "/");
      if (cmd === "get_file_metadata") return Promise.resolve({ size: 8, isDir: false });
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
type Scope = import("@playwright/test").Locator;

const pane = (page: Page, i: number) => page.locator("[data-pane-id].flex-col").nth(i);
const rows = (scope: Scope) => scope.locator("[data-name-cell]");
const row = (scope: Scope, name: string) => rows(scope).filter({ hasText: name });
const tabAt = (scope: Scope, path: string) => scope.locator(`[data-pane-id][title="${path}"]`);
const back = (scope: Scope) => scope.getByTitle(/^戻る|^Back \(/);
const failedToast = (page: Page) => page.getByText(/ディレクトリを開けませんでした|Failed to open directory/);

async function typePath(scope: Scope, dir: string) {
  const input = scope.locator("input").first();
  await input.locator("xpath=..").click();
  await expect(input).toBeVisible();
  await input.fill(dir);
  await input.press("Enter");
}

async function rename(scope: Scope, name: string, newName: string) {
  await row(scope, name).click({ button: "right" });
  await scope.page().getByRole("menuitem", { name: /^リネーム|^Rename/ }).click();
  const input = scope.locator('[role="option"] input');
  await input.fill(newName);
  await input.press("Enter");
  await expect(row(scope, newName)).toHaveCount(1);
}

/** 保存されたレイアウトから、最初のペインのタブの履歴を読む。 */
const firstHistory = (page: Page) =>
  page.evaluate(() => {
    let node = JSON.parse((window as unknown as { __layout?: string }).__layout ?? "null")?.groups[0].root;
    while (node?.type === "split") node = node.children[0];
    return (node?.tabs[0].history ?? []) as string[];
  });

async function splitPane(page: Page) {
  await pane(page, 0).getByTitle(/^左右に分割$|^Split (horizontal|left)/i).click();
  await expect(page.locator("[data-pane-id].flex-col")).toHaveCount(2);
  await typePath(pane(page, 1), DIR);
  await expect(row(pane(page, 1), "box")).toHaveCount(1);
}

test.describe("bookmarks and tabs follow a renamed folder", () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(installMock);
    await page.addInitScript(() => localStorage.setItem("kf-left-panel-tab", "bookmark"));
    await page.goto("/");
    await expect(page.locator("#root")).not.toBeEmpty();
    await typePath(pane(page, 0), DIR);
    await expect(row(pane(page, 0), "box")).toHaveCount(1);
  });

  test("the bookmark shows the new name and opens the new path", async ({ page }) => {
    await row(pane(page, 0), "box").dblclick();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await page.getByTitle(/^現在のディレクトリを追加$|^Add current/).click();
    const bookmark = (name: string) => page.getByTitle(`${DIR}/${name}`, { exact: true }).filter({ hasText: name }).last();
    await expect(bookmark("box")).toBeVisible();
    await typePath(pane(page, 0), DIR);
    await rename(pane(page, 0), "box", "crate");

    await expect.poll(() => page.evaluate(() => (window as unknown as { __bookmarks: unknown }).__bookmarks))
      .toEqual([{ name: "crate", path: `${DIR}/crate` }]);
    await bookmark("crate").click();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await expect(failedToast(page)).toHaveCount(0);
  });

  test("a tab inside the renamed folder follows, and back goes once", async ({ page }) => {
    // 分割はペインを作り直して読み直すので、フォルダに入る前に済ませる
    await splitPane(page);
    await row(pane(page, 0), "box").dblclick();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await row(pane(page, 0), "inner.txt").click();
    await expect.poll(async () => (await firstHistory(page)).at(-1)).toBe(`${DIR}/box`);
    const before = await firstHistory(page);
    await rename(pane(page, 1), "box", "crate");

    await expect(tabAt(pane(page, 0), `${DIR}/crate`)).toHaveCount(1);
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    // 古いパスを指す選択は残さない
    await expect(pane(page, 0).locator('[role="option"][aria-selected="true"]')).toHaveCount(0);
    // 履歴は書き換わるだけで増えない
    await expect.poll(() => firstHistory(page)).toEqual([...before.slice(0, -1), `${DIR}/crate`]);
    await expect(failedToast(page)).toHaveCount(0);

    await back(pane(page, 0)).click();
    await expect(row(pane(page, 0), "crate")).toHaveCount(1);
    await expect(failedToast(page)).toHaveCount(0);
  });

  test("an inactive tab opens the new path", async ({ page }) => {
    await row(pane(page, 0), "box").dblclick();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await pane(page, 0).getByTitle(/^タブを追加|^Add tab|^New tab/i).click();
    await typePath(pane(page, 0), DIR);
    await rename(pane(page, 0), "box", "crate");

    await tabAt(pane(page, 0), `${DIR}/crate`).click();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await expect(failedToast(page)).toHaveCount(0);
  });

  test("back history through the renamed folder works", async ({ page }) => {
    await splitPane(page);
    await row(pane(page, 0), "box").dblclick();
    await row(pane(page, 0), "deep").dblclick();
    await expect(row(pane(page, 0), "leaf.txt")).toHaveCount(1);
    await typePath(pane(page, 0), DIR);
    await expect(row(pane(page, 0), "box")).toHaveCount(1);
    await rename(pane(page, 1), "box", "crate");

    await back(pane(page, 0)).click();
    await expect(row(pane(page, 0), "leaf.txt")).toHaveCount(1);
    await back(pane(page, 0)).click();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await expect(failedToast(page)).toHaveCount(0);
  });

  test("a load still in flight is restarted on the new path", async ({ page }) => {
    await splitPane(page);
    await page.evaluate((p) => { (window as unknown as { __slow?: string }).__slow = p; }, `${DIR}/box`);
    await row(pane(page, 0), "box").dblclick();
    await rename(pane(page, 1), "box", "crate");

    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await expect(tabAt(pane(page, 0), `${DIR}/crate`)).toHaveCount(1);
    // 古い読み込みが後から返っても、状態は変わらずトーストも出ない
    await page.waitForTimeout(3000);
    await expect(tabAt(pane(page, 0), `${DIR}/crate`)).toHaveCount(1);
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await expect(failedToast(page)).toHaveCount(0);
  });

  test("unsaved edits in the preview survive and are saved to the new path", async ({ page }) => {
    await page.evaluate(() => localStorage.setItem("e2e-preview", "1"));
    await page.reload();
    await typePath(pane(page, 0), DIR);
    await row(pane(page, 0), "box").dblclick();
    await row(pane(page, 0), "inner.txt").click();
    await page.getByTitle(/^編集$|^Edit$/).first().click();
    const editor = page.locator(".view-lines");
    await editor.click();
    await page.keyboard.press("Control+A");
    await page.keyboard.insertText("edited");
    await typePath(pane(page, 0), DIR);
    await rename(pane(page, 0), "box", "crate");

    await page.getByTitle(/^保存 |^Save /).first().click();
    await expect.poll(() => page.evaluate(
      (p) => (window as unknown as { __files: Record<string, string> }).__files[p],
      `${DIR}/crate/inner.txt`,
    )).toBe("edited");
  });
});
