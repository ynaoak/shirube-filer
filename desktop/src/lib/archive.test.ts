import { describe, expect, it } from "vitest";
import {
  ARCHIVE_PREFIX,
  archiveDiskParentDir,
  archiveDisplayName,
  archiveInnerSegments,
  archiveParentPath,
  formatArchivePath,
  isArchiveEntry,
  isArchiveFileName,
  isArchivePath,
  isReadOnlyVirtualPath,
  parseArchivePath,
  toArchiveRoot,
} from "./archive";

const WIN_ROOT = "archive://C:\\x\\a.zip!/";
const WIN_DEEP = "archive://C:\\x\\a.zip!/dir/sub/file.txt";
const UNIX_ROOT = "archive:///a/b.zip!/";

describe("isArchivePath", () => {
  it("archive:// で始まるパスだけをアーカイブ内と判定する", () => {
    expect(isArchivePath(WIN_ROOT)).toBe(true);
    expect(isArchivePath(UNIX_ROOT)).toBe(true);
    expect(isArchivePath("C:\\x\\a.zip")).toBe(false);
    expect(isArchivePath("/a/b.zip")).toBe(false);
    expect(isArchivePath("mtp://Apple iPhone/Internal Storage")).toBe(false);
  });

  it("書き込み不可の仮想パスには MTP とアーカイブの両方が含まれる", () => {
    expect(isReadOnlyVirtualPath(WIN_ROOT)).toBe(true);
    expect(isReadOnlyVirtualPath("mtp://Apple iPhone/Internal Storage")).toBe(true);
    expect(isReadOnlyVirtualPath("C:\\x")).toBe(false);
  });
});

describe("parseArchivePath", () => {
  it("内側パスのある Windows パスを分解する", () => {
    expect(parseArchivePath(WIN_DEEP)).toEqual({ archive: "C:\\x\\a.zip", inner: "dir/sub/file.txt" });
  });

  it("ルートは内側が空になる", () => {
    expect(parseArchivePath(WIN_ROOT)).toEqual({ archive: "C:\\x\\a.zip", inner: "" });
    expect(parseArchivePath(UNIX_ROOT)).toEqual({ archive: "/a/b.zip", inner: "" });
  });

  it("Unix パスでも最初の !/ で分割する", () => {
    expect(parseArchivePath("archive:///a/b.tar.gz!/x/y")).toEqual({ archive: "/a/b.tar.gz", inner: "x/y" });
  });

  it("内側の末尾スラッシュは取り除く", () => {
    expect(parseArchivePath("archive:///a/b.zip!/dir/")).toEqual({ archive: "/a/b.zip", inner: "dir" });
  });

  it("区切りの無い手入力はルートとして扱う", () => {
    expect(parseArchivePath("archive://C:\\x\\a.zip")).toEqual({ archive: "C:\\x\\a.zip", inner: "" });
  });

  it("archive:// でないものは null", () => {
    expect(parseArchivePath("C:\\x\\a.zip")).toBeNull();
    expect(parseArchivePath("mtp://Apple iPhone/a.zip!/b")).toBeNull();
    expect(parseArchivePath(ARCHIVE_PREFIX)).toBeNull();
  });
});

describe("formatArchivePath / toArchiveRoot", () => {
  it("ルートは末尾が !/ の形になる", () => {
    expect(formatArchivePath("C:\\x\\a.zip", "")).toBe(WIN_ROOT);
    expect(toArchiveRoot("C:\\x\\a.zip")).toBe(WIN_ROOT);
    expect(toArchiveRoot("/a/b.zip")).toBe(UNIX_ROOT);
  });

  it("parseArchivePath と往復できる", () => {
    for (const p of [WIN_ROOT, WIN_DEEP, UNIX_ROOT, "archive:///a/b.7z!/写真/IMG 0001.jpg"]) {
      const loc = parseArchivePath(p)!;
      expect(formatArchivePath(loc.archive, loc.inner)).toBe(p);
    }
  });
});

describe("archiveParentPath", () => {
  it("内側 2 段 → 1 段", () => {
    expect(archiveParentPath("archive://C:\\x\\a.zip!/dir/sub")).toBe("archive://C:\\x\\a.zip!/dir");
  });

  it("内側 1 段 → ルート", () => {
    expect(archiveParentPath("archive://C:\\x\\a.zip!/dir")).toBe(WIN_ROOT);
  });

  it("ルート → アーカイブのあるディスク上のディレクトリ（Windows）", () => {
    expect(archiveParentPath(WIN_ROOT)).toBe("C:\\x");
  });

  it("ルート → アーカイブのあるディスク上のディレクトリ（Unix）", () => {
    expect(archiveParentPath(UNIX_ROOT)).toBe("/a");
  });

  it("ドライブ直下・ファイルシステム直下のアーカイブはルートディレクトリへ", () => {
    expect(archiveParentPath("archive://C:\\a.zip!/")).toBe("C:\\");
    expect(archiveParentPath("archive:///a.zip!/")).toBe("/");
  });

  it("archive:// でないものは null", () => {
    expect(archiveParentPath("C:\\x")).toBeNull();
  });
});

describe("archiveDiskParentDir", () => {
  it("内側の深さに関係なくアーカイブのあるディレクトリを返す", () => {
    expect(archiveDiskParentDir(WIN_DEEP)).toBe("C:\\x");
    expect(archiveDiskParentDir(UNIX_ROOT)).toBe("/a");
    expect(archiveDiskParentDir("/a")).toBeNull();
  });
});

describe("archiveDisplayName", () => {
  it("内側があれば末尾セグメント", () => {
    expect(archiveDisplayName(WIN_DEEP)).toBe("file.txt");
    expect(archiveDisplayName("archive:///a/b.zip!/dir")).toBe("dir");
  });

  it("ルートならアーカイブのファイル名", () => {
    expect(archiveDisplayName(WIN_ROOT)).toBe("a.zip");
    expect(archiveDisplayName(UNIX_ROOT)).toBe("b.zip");
  });
});

describe("archiveInnerSegments", () => {
  it("ルートではアーカイブ自身のみ", () => {
    expect(archiveInnerSegments(WIN_ROOT)).toEqual([{ label: "a.zip", target: WIN_ROOT }]);
  });

  it("アーカイブ自身に続けて内側を累積パスで並べる", () => {
    expect(archiveInnerSegments("archive:///a/b.zip!/dir/sub")).toEqual([
      { label: "b.zip", target: "archive:///a/b.zip!/" },
      { label: "dir", target: "archive:///a/b.zip!/dir" },
      { label: "sub", target: "archive:///a/b.zip!/dir/sub" },
    ]);
  });

  it("archive:// でないものは空", () => {
    expect(archiveInnerSegments("/a/b")).toEqual([]);
  });
});

describe("isArchiveFileName / isArchiveEntry", () => {
  it("対応形式を判定する（二重拡張子・大文字小文字を含む）", () => {
    for (const n of [
      "a.zip", "A.ZIP", "a.tar", "a.tar.gz", "a.tgz", "a.tar.bz2", "a.tbz2",
      "a.tar.xz", "a.txz", "a.tar.zst", "a.tzst", "a.7z",
    ]) {
      expect(isArchiveFileName(n), n).toBe(true);
    }
  });

  it("非対応の形式は弾く（単独の gz 等はフォルダ構造を持たない）", () => {
    for (const n of ["a.txt", "a.gz", "a.bz2", "a.xz", "a.zst", "a.rar", "zip", "a.zipx"]) {
      expect(isArchiveFileName(n), n).toBe(false);
    }
  });

  it("フォルダはアーカイブ扱いしない", () => {
    expect(isArchiveEntry({ isDir: false, name: "a.zip" })).toBe(true);
    expect(isArchiveEntry({ isDir: true, name: "a.zip" })).toBe(false);
    expect(isArchiveEntry({ isDir: false, name: "a.txt" })).toBe(false);
  });
});
