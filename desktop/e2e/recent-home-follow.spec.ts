import { test, expect } from "./support/fixtures";

/**
 * 最近開いた場所とホームの場所が、リネームに追従すること。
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
      if (cmd === "rename_item" || cmd === "move_item") {
        const src = a.src ?? "";
        const parent = src.replace(/\/[^/]*$/, "");
        const dest = cmd === "move_item" ? (args as { dest: string }).dest : `${parent}/${a.newName}`;
        tree[parent] = tree[parent].map((e) =>
          e.path === src ? { ...e, path: dest, name: dest.slice(parent.length + 1) } : e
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

async function splitPane(page: Page) {
  await pane(page, 0).getByTitle(/^左右に分割$|^Split (horizontal|left)/i).click();
  await expect(page.locator("[data-pane-id].flex-col")).toHaveCount(2);
  await typePath(pane(page, 1), DIR);
  await expect(row(pane(page, 1), "box")).toHaveCount(1);
}

// タブも同じ title を持つので、削除ボタンのある行に絞る
const recent = (page: Page, path: string) =>
  page.locator(`div.group[title="${path}"]`).filter({ has: page.getByTitle(/^履歴から削除$|^Remove from History$/) });
const home = (scope: Scope) => scope.getByTitle(/^ホームへ移動|^Go home/).first();

test.describe("recent places and the home folder follow a renamed folder", () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(installMock);
    await page.addInitScript(() => localStorage.setItem("kf-left-panel-tab", "bookmark"));
    await page.goto("/");
    await expect(page.locator("#root")).not.toBeEmpty();
    await typePath(pane(page, 0), DIR);
    await expect(row(pane(page, 0), "box")).toHaveCount(1);
  });

  test("the recent list shows the new name once and opens it", async ({ page }) => {
    await row(pane(page, 0), "box").dblclick();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await typePath(pane(page, 0), DIR);
    await rename(pane(page, 0), "box", "crate");

    await expect(recent(page, `${DIR}/crate`)).toHaveCount(1);
    await expect(recent(page, `${DIR}/box`)).toHaveCount(0);
    await recent(page, `${DIR}/crate`).click();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await expect(failedToast(page)).toHaveCount(0);
  });

  test("renaming the open folder leaves one new entry and no old one", async ({ page }) => {
    await rename(pane(page, 0), "box", "crate");
    await row(pane(page, 0), "crate").dblclick();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    // 元に戻すと、開いているフォルダ自体の名前が変わる
    await row(pane(page, 0), "inner.txt").click();
    await page.keyboard.press("Control+z");

    await expect(recent(page, `${DIR}/box`)).toHaveCount(1);
    await expect(recent(page, `${DIR}/crate`)).toHaveCount(0);
  });

  async function setHomeAndRename(page: Page) {
    await row(pane(page, 0), "box").dblclick();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await home(pane(page, 0)).click({ button: "right" });
    await page.getByRole("button", { name: /現在のパスをホーム|Set current path/i }).click();
    await typePath(pane(page, 0), DIR);
    await rename(pane(page, 0), "box", "crate");
  }

  test("the home button opens the new path", async ({ page }) => {
    await setHomeAndRename(page);
    await home(pane(page, 0)).click({ button: "right" });
    await expect(page.locator(`input[value="${DIR}/crate"]`)).toBeVisible();
    await page.keyboard.press("Escape");
    await home(pane(page, 0)).click();
    await expect(row(pane(page, 0), "inner.txt")).toHaveCount(1);
    await expect(failedToast(page)).toHaveCount(0);
  });

  test("the new home path survives a reload", async ({ page }) => {
    await setHomeAndRename(page);
    await page.reload();
    await expect(page.locator("#root")).not.toBeEmpty();
    await expect(home(pane(page, 0))).toHaveAttribute("title", new RegExp(`${DIR}/crate`));
    expect(await page.evaluate(() => localStorage.getItem("kf-home-path"))).toBe(`${DIR}/crate`);
  });
});
