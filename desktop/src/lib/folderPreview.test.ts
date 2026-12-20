import { describe, it, expect, vi, beforeEach } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { invoke } from "@tauri-apps/api/core";
import {
  canFolderPreview, requestFolderPreview, peekFolderPreview,
  dropFolderPreviewMemo, resetFolderPreviewMemo, type FolderPreview,
} from "./folderPreview";

const invokeMock = vi.mocked(invoke);

const sample = (name = "a.txt"): FolderPreview => ({
  covers: [],
  items: [{ name, isDir: false, extension: "txt" }],
  total: 1,
  truncated: false,
});

beforeEach(() => {
  invokeMock.mockReset();
  resetFolderPreviewMemo();
  vi.spyOn(console, "warn").mockImplementation(() => {});
});

describe("requestFolderPreview", () => {
  it("同じ path+mtime+includeHidden への要求は invoke 1 回にまとまる", async () => {
    invokeMock.mockResolvedValue(sample());
    const [a, b] = await Promise.all([
      requestFolderPreview("/p/d", 100, false),
      requestFolderPreview("/p/d", 100, false),
    ]);
    const c = await requestFolderPreview("/p/d", 100, false);
    expect(a).toEqual(sample());
    expect(b).toBe(a);
    expect(c).toBe(a);
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("get_folder_preview", { path: "/p/d", includeHidden: false });
  });

  it("mtime や includeHidden が変わると再要求される", async () => {
    invokeMock.mockResolvedValue(sample());
    await requestFolderPreview("/p/d", 100, false);
    await requestFolderPreview("/p/d", 200, false);
    await requestFolderPreview("/p/d", 200, true);
    expect(invokeMock).toHaveBeenCalledTimes(3);
  });

  it("reject は null になり例外を投げず、失敗結果も保持される", async () => {
    invokeMock.mockRejectedValue("denied");
    await expect(requestFolderPreview("/p/bad", 1, false)).resolves.toBeNull();
    await requestFolderPreview("/p/bad", 1, false);
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(peekFolderPreview("/p/bad", 1, false)).toBeNull();
  });

  it("上限 1000 件を超えたら古いものから捨てる", async () => {
    invokeMock.mockResolvedValue(sample());
    for (let i = 0; i < 1001; i++) await requestFolderPreview(`/p/${i}`, 1, false);
    expect(invokeMock).toHaveBeenCalledTimes(1001);
    await requestFolderPreview("/p/1000", 1, false);
    expect(invokeMock).toHaveBeenCalledTimes(1001);
    await requestFolderPreview("/p/0", 1, false);
    expect(invokeMock).toHaveBeenCalledTimes(1002);
  });
});

describe("peek / drop / reset", () => {
  it("peekFolderPreview は解決済みの結果だけを同期で返す", async () => {
    invokeMock.mockResolvedValue(sample());
    expect(peekFolderPreview("/p/d", 1, false)).toBeNull();
    const p = requestFolderPreview("/p/d", 1, false);
    expect(peekFolderPreview("/p/d", 1, false)).toBeNull();
    await p;
    expect(peekFolderPreview("/p/d", 1, false)).toEqual(sample());
    expect(peekFolderPreview("/p/d", 1, true)).toBeNull();
  });

  it("dropFolderPreviewMemo で 1 件だけ再要求になる", async () => {
    invokeMock.mockResolvedValue(sample());
    await requestFolderPreview("/p/d", 1, false);
    await requestFolderPreview("/p/e", 1, false);
    dropFolderPreviewMemo("/p/d", 1, false);
    expect(peekFolderPreview("/p/d", 1, false)).toBeNull();
    expect(peekFolderPreview("/p/e", 1, false)).not.toBeNull();
    await requestFolderPreview("/p/d", 1, false);
    expect(invokeMock).toHaveBeenCalledTimes(3);
  });

  it("resetFolderPreviewMemo 後は再要求される", async () => {
    invokeMock.mockResolvedValue(sample());
    await requestFolderPreview("/p/d", 1, false);
    resetFolderPreviewMemo();
    await requestFolderPreview("/p/d", 1, false);
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });
});

describe("canFolderPreview", () => {
  it("実パスのフォルダだけ true", () => {
    expect(canFolderPreview({ isDir: true, path: "/p/d" })).toBe(true);
    expect(canFolderPreview({ isDir: true, path: "C:\\p\\d" })).toBe(true);
    expect(canFolderPreview({ isDir: false, path: "/p/a.png" })).toBe(false);
    expect(canFolderPreview({ isDir: true, path: "archive:///p/a.zip!/d" })).toBe(false);
    expect(canFolderPreview({ isDir: true, path: "mtp://phone/DCIM" })).toBe(false);
  });
});
