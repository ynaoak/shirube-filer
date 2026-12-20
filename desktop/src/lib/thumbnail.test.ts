import { describe, it, expect, vi, beforeEach } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { invoke } from "@tauri-apps/api/core";
import {
  canThumbnail, requestThumbnail, resetThumbnailMemo, THUMB_EXTS,
  thumbnailEdgeFor, peekThumbnail, invalidateThumbnails, dropThumbnailMemo,
} from "./thumbnail";
import { APP_EVENTS } from "./appEvents";

const invokeMock = vi.mocked(invoke);

beforeEach(() => {
  invokeMock.mockReset();
  resetThumbnailMemo();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  // vitest は node 環境のため、window イベント用に EventTarget で代用する。
  vi.stubGlobal("window", new EventTarget());
});

describe("requestThumbnail", () => {
  it("同じ path+mtime への要求は invoke 1 回にまとまる", async () => {
    invokeMock.mockResolvedValue("/cache/a.png");
    const [a, b] = await Promise.all([requestThumbnail("/p/a.jpg", 100), requestThumbnail("/p/a.jpg", 100)]);
    const c = await requestThumbnail("/p/a.jpg", 100);
    expect(a).toBe("/cache/a.png");
    expect(b).toBe("/cache/a.png");
    expect(c).toBe("/cache/a.png");
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("get_thumbnail", { path: "/p/a.jpg", edge: 256 });
  });

  it("mtime が変わると再要求される", async () => {
    invokeMock.mockResolvedValueOnce("/cache/1.png").mockResolvedValueOnce("/cache/2.png");
    expect(await requestThumbnail("/p/a.jpg", 100)).toBe("/cache/1.png");
    expect(await requestThumbnail("/p/a.jpg", 200)).toBe("/cache/2.png");
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });

  it("reject は null になり例外を投げない", async () => {
    invokeMock.mockRejectedValue("unsupported");
    await expect(requestThumbnail("/p/bad.jpg", 1)).resolves.toBeNull();
    // 失敗結果も保持される
    await requestThumbnail("/p/bad.jpg", 1);
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });

  it("resetThumbnailMemo 後は再要求される", async () => {
    invokeMock.mockResolvedValue("/cache/a.png");
    await requestThumbnail("/p/a.jpg", 1);
    resetThumbnailMemo();
    await requestThumbnail("/p/a.jpg", 1);
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });

  it("上限 2000 件を超えたら古いものから捨てる", async () => {
    invokeMock.mockResolvedValue("/cache/x.png");
    for (let i = 0; i < 2001; i++) await requestThumbnail(`/p/${i}.jpg`, 1);
    expect(invokeMock).toHaveBeenCalledTimes(2001);
    // 最古（0 番）は捨てられて再要求、最新は保持
    await requestThumbnail("/p/2000.jpg", 1);
    expect(invokeMock).toHaveBeenCalledTimes(2001);
    await requestThumbnail("/p/0.jpg", 1);
    expect(invokeMock).toHaveBeenCalledTimes(2002);
  });
});

describe("段（256 / 512）", () => {
  it("thumbnailEdgeFor は物理 px が 256 を超えたら 512", () => {
    expect(thumbnailEdgeFor(128, 2)).toBe(256);
    expect(thumbnailEdgeFor(256, 1)).toBe(256);
    expect(thumbnailEdgeFor(160, 2)).toBe(512);
    expect(thumbnailEdgeFor(257, 1)).toBe(512);
    expect(thumbnailEdgeFor(48, 1)).toBe(256);
  });

  it("256 と 512 は別メモで、edge 付きで invoke される", async () => {
    invokeMock.mockImplementation(async (_cmd, args) => `/cache/${(args as { edge: number }).edge}.jpg`);
    expect(await requestThumbnail("/p/a.jpg", 1, 256)).toBe("/cache/256.jpg");
    expect(await requestThumbnail("/p/a.jpg", 1, 512)).toBe("/cache/512.jpg");
    await requestThumbnail("/p/a.jpg", 1, 512);
    expect(invokeMock).toHaveBeenCalledTimes(2);
    expect(invokeMock).toHaveBeenCalledWith("get_thumbnail", { path: "/p/a.jpg", edge: 512 });
  });

  it("peekThumbnail は解決済みの結果だけを同期で返す", async () => {
    invokeMock.mockResolvedValue("/cache/a.jpg");
    expect(peekThumbnail("/p/a.jpg", 1, 256)).toBeNull();
    const p = requestThumbnail("/p/a.jpg", 1, 256);
    expect(peekThumbnail("/p/a.jpg", 1, 256)).toBeNull();
    await p;
    expect(peekThumbnail("/p/a.jpg", 1, 256)).toBe("/cache/a.jpg");
    expect(peekThumbnail("/p/a.jpg", 1, 512)).toBeNull();
  });

  it("dropThumbnailMemo で 1 件だけ再要求になる", async () => {
    invokeMock.mockResolvedValue("/cache/a.jpg");
    await requestThumbnail("/p/a.jpg", 1, 256);
    dropThumbnailMemo("/p/a.jpg", 1, 256);
    expect(peekThumbnail("/p/a.jpg", 1, 256)).toBeNull();
    await requestThumbnail("/p/a.jpg", 1, 256);
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });
});

describe("invalidateThumbnails", () => {
  it("対象パスの全 mtime・全段を捨て、他は残し、イベントを発火する", async () => {
    invokeMock.mockResolvedValue("/cache/x.jpg");
    await requestThumbnail("/p/a.jpg", 1, 256);
    await requestThumbnail("/p/a.jpg", 1, 512);
    await requestThumbnail("/p/a.jpg", 2, 256);
    await requestThumbnail("/p/b.jpg", 1, 256);
    const handler = vi.fn();
    window.addEventListener(APP_EVENTS.THUMBNAILS_INVALIDATED, handler);

    invalidateThumbnails(["/p/a.jpg"]);
    window.removeEventListener(APP_EVENTS.THUMBNAILS_INVALIDATED, handler);

    expect(handler).toHaveBeenCalledTimes(1);
    expect((handler.mock.calls[0][0] as CustomEvent).detail).toEqual({ paths: ["/p/a.jpg"] });
    expect(peekThumbnail("/p/a.jpg", 1, 256)).toBeNull();
    expect(peekThumbnail("/p/a.jpg", 1, 512)).toBeNull();
    expect(peekThumbnail("/p/a.jpg", 2, 256)).toBeNull();
    expect(peekThumbnail("/p/b.jpg", 1, 256)).toBe("/cache/x.jpg");
  });
});

describe("canThumbnail", () => {
  const file = (path: string, extension: string | null, isDir = false) => ({ isDir, path, extension });

  it("対象拡張子は true（大文字小文字を問わない）", () => {
    for (const ext of THUMB_EXTS) expect(canThumbnail(file(`/p/a.${ext}`, ext))).toBe(true);
    expect(canThumbnail(file("/p/a.JPG", "JPG"))).toBe(true);
  });

  it("svg / avif / 非画像は false", () => {
    expect(canThumbnail(file("/p/a.svg", "svg"))).toBe(false);
    expect(canThumbnail(file("/p/a.avif", "avif"))).toBe(false);
    expect(canThumbnail(file("/p/a.txt", "txt"))).toBe(false);
    expect(canThumbnail(file("/p/a", null))).toBe(false);
  });

  it("ディレクトリは false", () => {
    expect(canThumbnail(file("/p/dir.png", "png", true))).toBe(false);
  });

  it("archive:// と mtp:// は false", () => {
    expect(canThumbnail(file("archive:///p/a.zip!/x.png", "png"))).toBe(false);
    expect(canThumbnail(file("mtp://phone/DCIM/x.jpg", "jpg"))).toBe(false);
  });
});
