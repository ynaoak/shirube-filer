import { describe, expect, it } from "vitest";
import {
  findPathCandidates,
  normalizePath,
  parentPath,
  pathTitle,
  resolveTerminalPath,
} from "./terminalPathLinks";

const raws = (s: string) => findPathCandidates(s).map((c) => c.raw);

describe("findPathCandidates", () => {
  it("Windows 絶対パス（\\ と /）を検出する", () => {
    expect(raws("cd C:\\Users\\me\\src")).toEqual(["C:\\Users\\me\\src"]);
    expect(raws("open D:/work/a.txt now")).toEqual(["D:/work/a.txt"]);
  });
  it("UNC・POSIX 絶対・~ を検出する", () => {
    expect(raws("\\\\server\\share\\dir")).toEqual(["\\\\server\\share\\dir"]);
    expect(raws("ls /usr/local/bin")).toEqual(["/usr/local/bin"]);
    expect(raws("~/projects/x")).toEqual(["~/projects/x"]);
  });
  it("相対パス（区切りあり・./ ../）を検出し、区切りの無い語は無視する", () => {
    expect(raws("edit src/lib/a.ts ./b.sh ../c")).toEqual(["src/lib/a.ts", "./b.sh", "../c"]);
    expect(raws("hello world foo.txt")).toEqual([]);
  });
  it("URL はパスとして拾わない", () => {
    expect(raws("see https://example.com/a/b and http://x/y")).toEqual([]);
  });
  it("括弧・引用符・末尾の句読点を落とす", () => {
    expect(raws("(see /tmp/foo.txt).")).toEqual(["/tmp/foo.txt"]);
    expect(raws("error: 'C:\\a\\b.txt',")).toEqual(["C:\\a\\b.txt"]);
  });
  it(":行:列 を外して行番号を返す", () => {
    const [c] = findPathCandidates("src/main.rs:12:5: error");
    expect(c.raw).toBe("src/main.rs");
    expect(c.line).toBe(12);
    expect("src/main.rs:12:5: error".slice(c.start, c.end)).toBe("src/main.rs");
  });
  it("引用符で囲まれていれば空白を含むパスも検出する", () => {
    expect(raws('cd "C:\\Program Files\\App"')).toEqual(["C:\\Program Files\\App"]);
  });
  it("範囲は元の文字列の位置と一致する", () => {
    const text = "x  /a/b  y";
    const [c] = findPathCandidates(text);
    expect(text.slice(c.start, c.end)).toBe("/a/b");
  });
});

describe("normalizePath / resolveTerminalPath", () => {
  it(". と .. を畳み、区切りを揃える", () => {
    expect(normalizePath("/a/b/../c/./d")).toBe("/a/c/d");
    expect(normalizePath("C:/a/../b\\c")).toBe("C:\\b\\c");
    expect(normalizePath("C:\\..")).toBe("C:\\");
    expect(normalizePath("\\\\srv\\share\\x\\..")).toBe("\\\\srv\\share\\");
  });
  it("相対パスは cwd を基準に解決する", () => {
    expect(resolveTerminalPath("src/a.ts", "/home/u/p", "/home/u")).toBe("/home/u/p/src/a.ts");
    expect(resolveTerminalPath("../x", "C:\\work\\p", null)).toBe("C:\\work\\x");
    expect(resolveTerminalPath("./a", null, null)).toBeNull();
  });
  it("~ はホームへ展開する", () => {
    expect(resolveTerminalPath("~/a", "/", "/home/u")).toBe("/home/u/a");
    expect(resolveTerminalPath("~/a", "/", null)).toBeNull();
  });
  it("絶対パスはそのまま正規化する", () => {
    expect(resolveTerminalPath("/a//b/", null, null)).toBe("/a/b");
  });
});

describe("parentPath / pathTitle", () => {
  it("親フォルダを返す", () => {
    expect(parentPath("/a/b/c.txt")).toBe("/a/b");
    expect(parentPath("/a")).toBe("/");
    expect(parentPath("C:\\a\\b.txt")).toBe("C:\\a");
    expect(parentPath("C:\\a")).toBe("C:\\");
  });
  it("タイトルはフォルダ名（ルートはパスそのまま）", () => {
    expect(pathTitle("/a/b")).toBe("b");
    expect(pathTitle("C:\\")).toBe("C:");
    expect(pathTitle("/")).toBe("/");
  });
});
