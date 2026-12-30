import { test, expect } from "./support/fixtures";

/**
 * アドオンのクラウド削除は、パネル内の確認に答えるまで実行しないこと（WebDAV で確認）。
 * アドオンは開発サーバーがソースのまま配信したものを読み込む。
 */
const installMock = () => {
  localStorage.setItem("kf-webdav-connections", JSON.stringify([
    { id: "c", name: "nas", baseUrl: "https://dav.example/files", username: "u", password: "p" },
  ]));
  const w = window as unknown as { __deleted: string[] };
  w.__deleted = [];
  const install = () => {
    const internals = window.__TAURI_INTERNALS__;
    if (!internals || (internals as { __p?: boolean }).__p) return false;
    const orig = internals.invoke.bind(internals);
    internals.invoke = (cmd: string, args?: unknown) => {
      if (cmd === "list_addons") {
        return Promise.resolve([{
          meta: { id: "webdav", name: "WebDAV", version: "1", description: "webdav-addon", author: "", license: "MIT", entryUi: "" },
          enabled: true, dir: "",
        }]);
      }
      if (cmd === "get_addon_entry_path") return Promise.resolve("/addons/webdav/src/index.tsx");
      if (cmd === "webdav_list_dir") {
        return Promise.resolve([{ name: "a.txt", href: "/files/a.txt", isDir: false, size: 1, modified: 100 }]);
      }
      if (cmd === "webdav_delete") {
        w.__deleted.push((args as { url: string }).url);
        return Promise.resolve(null);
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

test("addon cloud delete waits for the in-panel confirmation", async ({ page }) => {
  await page.addInitScript(installMock);
  await page.goto("/");
  await page.getByTitle("webdav-addon").click();
  await page.getByRole("button", { name: /^接続$/ }).click();
  await page.getByText("a.txt").click();
  const deleted = () => page.evaluate(() => (window as unknown as { __deleted: string[] }).__deleted);
  const ask = page.getByRole("alertdialog");

  await page.getByRole("button", { name: /^削除 \(1\)$/ }).click();
  await expect(ask).toContainText("1 件");
  await expect(ask.getByRole("button", { name: "キャンセル" })).toBeFocused();
  expect(await deleted()).toEqual([]);
  await page.keyboard.press("Enter");
  await expect(ask).toHaveCount(0);
  expect(await deleted()).toEqual([]);

  await page.getByRole("button", { name: /^削除 \(1\)$/ }).click();
  await ask.getByRole("button", { name: "削除する" }).click();
  await expect.poll(deleted).toEqual(["https://dav.example/files/a.txt"]);
});
