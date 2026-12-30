import { afterEach, describe, expect, it, vi } from "vitest";
import { withJobLock } from "./jobLock";

/** Web Locks の最小の代わり（名前ごとに 1 つだけ保持できる）。 */
function fakeLocks() {
  const held = new Map<string, Promise<unknown>>();
  return {
    request: async (name: string, opts: { ifAvailable: boolean }, cb: (lock: object | null) => unknown) => {
      while (held.has(name)) {
        if (opts.ifAvailable) return cb(null);
        await held.get(name);
      }
      const run = Promise.resolve(cb({}));
      held.set(name, run.catch(() => {}));
      try { return await run; } finally { held.delete(name); }
    },
  };
}

afterEach(() => vi.unstubAllGlobals());

describe.each([["Web Locks", true], ["ウィンドウ内", false]])("withJobLock（%s）", (_, hasLocks) => {
  const setup = () => vi.stubGlobal("navigator", hasLocks ? { locks: fakeLocks() } : {});

  it("使用中の接続は飛ばし、別の接続は実行する", async () => {
    setup();
    let release!: () => void;
    const first = withJobLock("a", () => new Promise<string>((r) => { release = () => r("first"); }));
    expect(await withJobLock("a", async () => "skipped?")).toBeUndefined();
    expect(await withJobLock("b", async () => "other")).toBe("other");
    await vi.waitFor(() => expect(release).toBeDefined());
    release();
    expect(await first).toBe("first");
    expect(await withJobLock("a", async () => "after")).toBe("after");
  });

  it("wait は前の処理の後に実行し、失敗してもロックは残らない", async () => {
    setup();
    const order: string[] = [];
    let release!: () => void;
    const first = withJobLock("a", () => new Promise<void>((r) => { release = () => { order.push("1"); r(); }; }));
    const second = withJobLock("a", async () => { order.push("2"); throw new Error("x"); }, { wait: true });
    await vi.waitFor(() => expect(release).toBeDefined());
    release();
    await first;
    await expect(second).rejects.toThrow("x");
    expect(order).toEqual(["1", "2"]);
    expect(await withJobLock("a", async () => "free")).toBe("free");
  });
});
