import { test, expect } from "./support/fixtures";
import { installTauriMock } from "./support/tauri-mock";

/**
 * 切り離したウィンドウ（= 同じブラウザ内の別ページ）どうしが、保存内容を
 * 打ち消し合わず、移動にも追従すること。保存先は Node 側に置いて共有する。
 */
type Page = import("@playwright/test").Page;
type Context = import("@playwright/test").BrowserContext;

const DIR = "/home/user/work";

function makeBackend() {
  const entry = (name: string, isDir: boolean) => ({
    name, path: `${DIR}/${name}`, isDir, isSymlink: false, isHidden: false,
    size: isDir ? 0 : 100, modified: 1_750_000_000, extension: isDir ? null : "txt",
  });
  const state = {
    entries: [entry("box", true), entry("note.txt", false)],
    tags: { [`${DIR}/box`]: ["keep"] } as Record<string, string[]>,
    labels: {} as Record<string, string>,
    rules: [{ id: "r", name: "rule-r", enabled: false, autoRun: false, watchPath: `${DIR}/box`,
      conditions: { extensions: [], namePattern: null, minSize: null }, actions: [] }] as Record<string, unknown>[],
    jobs: [{ id: "j", name: "job-j", enabled: false, provider: "webdav", localPath: `${DIR}/box`,
      webdav: { url: "https://dav/", username: "u", password: "" }, autoDownloadInterval: 0,
      recursive: false, syncMode: "upload", deletePropagation: false, lastSyncedPaths: [], lastSyncedAt: null }] as Record<string, unknown>[],
    bookmarks: [{ name: "box", path: `${DIR}/box` }],
    saves: [] as string[],
  };
  const handle = (cmd: string, a: Record<string, never>): unknown => {
    switch (cmd) {
      case "read_dir": return { path: (a.path as string) ?? "", entries: state.entries };
      case "rename_item":
        state.entries = state.entries.map((e) => (e.path === a.src ? entry(a.newName, e.isDir) : e));
        return null;
      case "load_tags": return state.tags;
      case "load_color_labels": return state.labels;
      case "load_rules": return state.rules;
      case "load_sync_jobs": return state.jobs;
      case "load_bookmarks": return state.bookmarks;
      case "save_tags": state.tags = a.tags; break;
      case "save_color_labels": state.labels = a.labels; break;
      case "save_rules": state.rules = a.rules; break;
      case "save_sync_jobs": state.jobs = a.jobs; break;
      case "save_bookmarks": state.bookmarks = a.bookmarks; break;
      case "path_exists": return false;
      case "paths_exist": return [];
    }
    state.saves.push(cmd);
    return null;
  };
  return { state, handle };
}

const HANDLED = [
  "read_dir", "rename_item", "load_tags", "load_color_labels", "load_rules", "load_sync_jobs", "load_bookmarks",
  "save_tags", "save_color_labels", "save_rules", "save_sync_jobs", "save_bookmarks", "path_exists", "paths_exist",
];

const installMock = (handled: string[]) => {
  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) =>
      handled.includes(cmd)
        ? (window as unknown as { __backend: (c: string, a: unknown) => Promise<unknown> }).__backend(cmd, args ?? {})
        : orig(cmd, args);
    (internals as { __p?: boolean }).__p = true;
    return true;
  };
  if (!install()) {
    const timer = setInterval(() => install() && clearInterval(timer), 5);
    setTimeout(() => clearInterval(timer), 5000);
  }
};

const row = (page: Page, name: string) => page.locator("[data-name-cell]").filter({ hasText: name });

async function openAt(page: Page, dir: string) {
  await page.goto("/");
  await expect(page.locator("#root")).not.toBeEmpty();
  const input = page.locator("input").first();
  await input.locator("xpath=..").click();
  await input.fill(dir);
  await input.press("Enter");
}

async function twoWindows(context: Context, page: Page) {
  const backend = makeBackend();
  await context.exposeBinding("__backend", (_src, cmd: string, args: Record<string, never>) => backend.handle(cmd, args));
  await page.addInitScript(installMock, HANDLED);
  // 同じ context の別ページを 2 つ目のウィンドウにする
  await openAt(page, DIR);
  await expect(row(page, "box")).toHaveCount(1);
  const other = await context.newPage();
  await other.addInitScript(installTauriMock);
  await other.addInitScript(installMock, HANDLED);
  return { backend, other };
}

async function rename(page: Page, name: string, newName: string) {
  await row(page, name).click({ button: "right" });
  await page.getByRole("menuitem", { name: /^リネーム|^Rename/ }).click();
  const input = page.locator('[role="option"] input');
  await input.fill(newName);
  await input.press("Enter");
  await expect(row(page, newName)).toHaveCount(1);
}

test("a rename in one window reaches the other, whose later edits keep the new path", async ({ context, page }) => {
  const { backend, other } = await twoWindows(context, page);
  await openAt(other, `${DIR}/box`);
  const tabTitle = (p: Page, path: string) => p.locator(`[title="${path}"]`).first();
  await expect(tabTitle(other, `${DIR}/box`)).toBeVisible();

  await rename(page, "box", "crate");

  await expect(tabTitle(other, `${DIR}/crate`)).toBeVisible();
  await expect.poll(() => Object.keys(backend.state.tags)).toEqual([`${DIR}/crate`]);
  await expect.poll(() => backend.state.rules[0].watchPath).toBe(`${DIR}/crate`);
  await expect.poll(() => backend.state.jobs[0].localPath).toBe(`${DIR}/crate`);
  await expect.poll(() => backend.state.bookmarks[0].path).toBe(`${DIR}/crate`);

  // ルールを別のウィンドウで直しても、付け替えたパスは戻らない
  await other.getByTitle(/^自動化ルール|^Automation/).click();
  await other.getByTitle(/^展開$|^Expand$/).click();
  await expect(other.locator(`input[value="${DIR}/crate"]`).filter({ visible: true }).first()).toBeVisible();
  await other.locator('input[value="rule-r"]').fill("rule-b");
  await expect.poll(() => backend.state.rules[0].name).toBe("rule-b");
  expect(backend.state.rules[0].watchPath).toBe(`${DIR}/crate`);
  expect(backend.state.jobs[0].localPath).toBe(`${DIR}/crate`);
});

test("edits made in both windows both survive", async ({ context, page }) => {
  const { backend, other } = await twoWindows(context, page);
  await openAt(other, DIR);
  await expect(row(other, "box")).toHaveCount(1);

  const label = async (p: Page, name: string) => {
    await row(p, name).click({ button: "right" });
    await p.getByRole("menuitemradio", { name: /^赤$|^Red$/ }).click();
  };
  await label(page, "box");
  await expect.poll(() => Object.keys(backend.state.labels)).toEqual([`${DIR}/box`]);
  await label(other, "note.txt");
  await expect.poll(() => Object.keys(backend.state.labels).sort()).toEqual([`${DIR}/box`, `${DIR}/note.txt`]);
});

test("a legacy color label is migrated once even with two windows", async ({ context, page }) => {
  await page.addInitScript(() => {
    if (!sessionStorage.getItem("e2e-seeded")) {
      sessionStorage.setItem("e2e-seeded", "1");
      localStorage.setItem("kf-color-labels", JSON.stringify({ "/home/user/work/box": "#ef4444" }));
    }
  });
  const { backend, other } = await twoWindows(context, page);
  await openAt(other, DIR);
  await expect.poll(() => backend.state.labels).toEqual({ [`${DIR}/box`]: "#ef4444" });
  await expect.poll(() => page.evaluate(() => localStorage.getItem("kf-color-labels"))).toBeNull();
  await page.waitForTimeout(800);
  expect(backend.state.saves.filter((c) => c === "save_color_labels")).toHaveLength(1);
});

/** Tauri のイベント（全ウィンドウに届く）を、テストから起こせるようにする。 */
const installEvents = () => {
  const install = () => {
    const internals = window.__TAURI_INTERNALS__ as unknown as
      | { transformCallback: (cb: unknown) => number; invoke: (c: string, a?: unknown) => Promise<unknown>; __e?: boolean }
      | undefined;
    if (!internals || internals.__e) return false;
    const callbacks = new Map<number, (e: unknown) => void>();
    const listeners: { event: string; id: number }[] = [];
    let next = 1000;
    internals.transformCallback = (cb) => { callbacks.set(++next, cb as (e: unknown) => void); return next; };
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd, args) => {
      if (cmd === "plugin:event|unlisten") {
        const { eventId } = args as { eventId: number };
        const at = listeners.findIndex((l) => l.id === eventId);
        if (at >= 0) listeners.splice(at, 1);
        return Promise.resolve(null);
      }
      if (cmd !== "plugin:event|listen") return orig(cmd, args);
      const { event, handler } = args as { event: string; handler: number };
      listeners.push({ event, id: handler });
      return Promise.resolve(handler);
    };
    (window as unknown as { __emit: unknown }).__emit = (event: string, payload: unknown) => {
      for (const l of listeners) if (l.event === event) callbacks.get(l.id)?.({ event, id: l.id, payload });
    };
    (window as unknown as Record<string, unknown>).__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
    internals.__e = true;
    return true;
  };
  if (!install()) {
    const timer = setInterval(() => install() && clearInterval(timer), 5);
    setTimeout(() => clearInterval(timer), 5000);
  }
};

const emit = (page: Page, event: string, payload: unknown) =>
  page.evaluate(([e, p]) => (window as unknown as { __emit: (e: string, p: unknown) => void }).__emit(e as string, p), [event, payload]);

test("an auto-run rule processes a change in one window only, also after the first one closes", async ({ context, page }) => {
  await page.addInitScript(installEvents);
  const backend = makeBackend();
  backend.state.rules = [{ id: "a", name: "auto", enabled: true, autoRun: true, watchPath: DIR,
    conditions: { extensions: ["txt"], namePattern: null, minSize: null }, actions: [{ type: "move", destSubdir: "done" }] }];
  await context.exposeBinding("__backend", (_src, cmd: string, args: Record<string, never>) => backend.handle(cmd, args));
  await page.addInitScript(installMock, [...HANDLED, "move_item", "create_dir"]);
  await openAt(page, DIR);
  await expect(row(page, "box")).toHaveCount(1);
  const other = await context.newPage();
  await other.addInitScript(installTauriMock);
  await other.addInitScript(installEvents);
  await other.addInitScript(installMock, [...HANDLED, "move_item", "create_dir"]);
  await openAt(other, DIR);
  await expect(row(other, "box")).toHaveCount(1);
  const moves = () => backend.state.saves.filter((c) => c === "move_item").length;

  await page.waitForTimeout(500);
  await Promise.all([emit(page, "fs:changed", { path: DIR }), emit(other, "fs:changed", { path: DIR })]);
  await expect.poll(moves).toBe(1);
  await page.waitForTimeout(800);
  expect(moves()).toBe(1);

  await page.close();
  await expect.poll(async () => { await emit(other, "fs:changed", { path: DIR }); return moves(); }).toBeGreaterThan(1);
});

test("cancelling in the queue window while the permanent-delete question is open deletes nothing", async ({ context, page }) => {
  await page.addInitScript(() => {
    const w = window as unknown as { __deletes: unknown[] };
    w.__deletes = [];
    const install = () => {
      const internals = window.__TAURI_INTERNALS__;
      if (!internals || (internals as { __d?: boolean }).__d) return false;
      const orig = internals.invoke.bind(internals);
      internals.invoke = (cmd: string, args?: unknown) => {
        if (cmd !== "delete_item") return orig(cmd, args);
        w.__deletes.push(args);
        return (args as { trash: boolean }).trash
          ? Promise.reject(new Error("[TRASH_UNAVAILABLE] no trash"))
          : Promise.resolve(null);
      };
      (internals as { __d?: boolean }).__d = true;
      return true;
    };
    if (!install()) {
      const timer = setInterval(() => install() && clearInterval(timer), 5);
      setTimeout(() => clearInterval(timer), 5000);
    }
  });
  const { other } = await twoWindows(context, page);
  const deletes = () => page.evaluate(() => (window as unknown as { __deletes: { trash: boolean }[] }).__deletes.map((d) => d.trash));
  const dialog = page.getByRole("alertdialog");

  await row(page, "note.txt").click();
  await page.keyboard.press("Delete");
  await dialog.getByRole("button", { name: "OK" }).click();
  await expect(dialog).toContainText("no trash");

  await other.goto("/?mode=queue");
  await other.getByTitle(/^キャンセル$|^Cancel$/).click();
  await expect(other.getByTitle(/^キャンセル$|^Cancel$/)).toHaveCount(0);

  await dialog.getByRole("button", { name: "OK" }).click();
  await expect(dialog).toHaveCount(0);
  await page.waitForTimeout(500);
  expect(await deletes()).toEqual([true]);
});
