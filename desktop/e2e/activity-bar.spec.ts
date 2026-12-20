import { test, expect } from "./support/fixtures";

// 左サイドメニュー（アクティビティバー）の選択状態が、aria-pressed と
// 視覚上の強調（アクセント色の背景）の両方で示されることを確認する。
test.describe("activity bar selection", () => {
  test("selected left-panel tab is marked pressed and highlighted", async ({ page }) => {
    await page.goto("/");
    await expect(page.locator("#root")).not.toBeEmpty();

    const tree = page.getByRole("button", { name: /ファイルツリー|File Tree/ });
    const bookmark = page.getByRole("button", { name: /^(ブックマーク|Bookmark)$/ });

    await bookmark.click();
    await expect(bookmark).toHaveAttribute("aria-pressed", "true");
    await expect(tree).toHaveAttribute("aria-pressed", "false");

    // 選択中は背景が透明ではない（ホバーが外れても強調が残る）
    await page.mouse.move(600, 400);
    // 背景色は 120ms のトランジションがあるため、確定するまで poll する
    const bgOf = (loc: typeof tree) => () =>
      loc.evaluate((el) => getComputedStyle(el).backgroundColor);
    await expect.poll(bgOf(bookmark)).not.toBe("rgba(0, 0, 0, 0)");
    await expect.poll(bgOf(tree)).toBe("rgba(0, 0, 0, 0)");

    await tree.click();
    await expect(tree).toHaveAttribute("aria-pressed", "true");
    await expect(bookmark).toHaveAttribute("aria-pressed", "false");
  });
});
