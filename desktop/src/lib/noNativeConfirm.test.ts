import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

/**
 * Tauri では window.confirm / alert / prompt が期待どおりに動かない（confirm は待たずに
 * 先へ進む）。確認には lib/confirmDialog を使うこと。
 */
const NATIVE = /(^|[^\w.$])(confirm|alert|prompt)\s*\(|\b(window|globalThis|self)\s*\??\.\s*(confirm|alert|prompt)\b/;

const sources = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const path = join(dir, e.name);
    if (e.isDirectory()) return e.name === "node_modules" || e.name === "ui" ? [] : sources(path);
    return /\.tsx?$/.test(e.name) && !/\.test\.tsx?$/.test(e.name) ? [path] : [];
  });

describe("ネイティブの確認ダイアログ", () => {
  it("src と addons では使わない", () => {
    const hits = ["src", "addons"].flatMap(sources).flatMap((path) =>
      readFileSync(path, "utf8").split("\n").flatMap((line, i) =>
        !/^\s*(\/\/|\*|\/\*)/.test(line) && NATIVE.test(line) ? [`${path}:${i + 1}`] : [],
      ),
    );
    expect(hits).toEqual([]);
  });
});
