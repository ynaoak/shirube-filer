import { test, expect } from "./support/fixtures";
import { installTauriMock } from "./support/tauri-mock";

/**
 * 設定「アイコンセット」に、ペイン内の「種類を表すアイコン」が追従すること。
 * 操作アイコン（「すべて」・更新など）はどのセットでも Material のまま。
 */
const PNG =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAAF0lEQVR4nGP4f4aBJEQa+D+qYVTDkNIAAGFL/wG5+RTvAAAAAElFTkSuQmCC";

const installMock = ({ iconSet, platform, png }: { iconSet: string; platform: string; png: string }) => {
  localStorage.setItem("shirube-ui-settings", JSON.stringify({ iconSet }));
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
  const entries = [mk("alpha.txt", false), mk("beta.png", false), mk("gamma", true)];
  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      const a = (args ?? {}) as { path?: string };
      if (cmd === "read_dir") return Promise.resolve({ path: a.path ?? "", entries });
      if (cmd === "get_parent_dir") return Promise.resolve("/home/user");
      if (cmd === "get_platform") return Promise.resolve(platform);
      if (cmd === "get_file_type_icon") return Promise.resolve(png);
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

async function openDir(page: Page, iconSet: string, platform = "linux") {
  await page.addInitScript(installMock, { iconSet, platform, png: PNG });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");
  await expect(page.locator("#root")).not.toBeEmpty();
  const pathInput = page.locator("input").first();
  await pathInput.locator("xpath=..").click();
  await pathInput.fill("/home/user/work");
  await pathInput.press("Enter");
  await expect(page.locator("[data-name-cell]")).toHaveCount(3);
}

/** 種類を表すアイコンを持つ箇所。 */
const kindSpots = (page: Page) => {
  const toolbar = page.locator("[data-toolbar-row]");
  return {
    chip: toolbar.getByRole("button", { name: /^フォルダ$|^Folder$/ }),
    newFolder: toolbar.locator('button[title$="(Ctrl+Shift+N)"]'),
    newFile: toolbar.locator('button[title$="(Ctrl+N)"]'),
    tab: page.locator("[data-tab-id]").first(),
    pathBar: page.locator(".kf-path-scroll").locator("xpath=.."),
    parentRow: page.locator("[data-parent-drop]"),
  };
};

/** 操作アイコン（どのセットでも Material のまま）。 */
async function expectActionIconsMaterial(page: Page) {
  const toolbar = page.locator("[data-toolbar-row]");
  for (const button of [
    toolbar.getByRole("button", { name: /^すべて$|^All$/ }),
    toolbar.locator('button[title^="更新"], button[title^="Refresh"]'),
  ]) {
    await expect(button.locator(".material-symbols-rounded")).toHaveCount(1);
    await expect(button.locator("svg, img")).toHaveCount(0);
  }
}

async function expectAll(page: Page, selector: "svg" | "img") {
  for (const [name, spot] of Object.entries(kindSpots(page))) {
    await expect(spot.locator(selector).first(), name).toBeVisible();
  }
}

async function expectMaterial(page: Page) {
  for (const [name, spot] of Object.entries(kindSpots(page))) {
    await expect(spot.locator(".material-symbols-rounded").first(), name).toBeVisible();
    await expect(spot.locator("svg, img"), name).toHaveCount(0);
  }
}

test.describe("icon set", () => {
  test("material keeps font icons", async ({ page }) => {
    await openDir(page, "material");
    await expectMaterial(page);
  });

  test("dimensional draws SVG for kinds and keeps action icons", async ({ page }) => {
    await openDir(page, "dimensional");
    await expectAll(page, "svg");
    await expectActionIconsMaterial(page);
  });

  test("system shows shell icons on Windows", async ({ page }) => {
    await openDir(page, "system", "windows");
    await expectAll(page, "img");
    await expectActionIconsMaterial(page);
  });

  test("system falls back to font icons elsewhere", async ({ page }) => {
    await openDir(page, "system", "linux");
    await expectMaterial(page);
  });

  test("changing the setting applies without reload", async ({ page }) => {
    await openDir(page, "material");
    // 設定は別ウィンドウ。同じコンテキストの別ページで開き、BroadcastChannel 経由で反映させる
    const settings = await page.context().newPage();
    await settings.addInitScript(installTauriMock);
    await settings.goto("/?mode=settings&tab=display");
    const select = settings.locator("select").filter({ has: settings.locator('option[value="dimensional"]') });
    await select.selectOption("dimensional");
    await expectAll(page, "svg");
    await select.selectOption("material");
    await expectMaterial(page);
  });
});
