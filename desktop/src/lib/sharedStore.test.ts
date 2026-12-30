import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createSharedStore, type SharedStore } from "./sharedStore";
import { remapPathMap } from "./pathMetadata";

type Map_ = Record<string, string>;

/** 2 つのウィンドウに見立てたストアが同じ「ディスク」を読み書きする。 */
function setup(initialDisk: Map_ = {}) {
  const disk = { value: initialDisk, fail: false, saves: 0 };
  const stops: (() => void)[] = [];
  const open = (start = true): SharedStore<Map_> => {
    const store = createSharedStore<Map_>({
      name: "t",
      initial: {},
      load: async () => {
        if (disk.fail) throw new Error("load failed");
        return { ...disk.value };
      },
      save: async (next) => {
        disk.saves++;
        disk.value = next;
      },
      delay: 5,
    });
    if (start) stops.push(store.start());
    return store;
  };
  return { disk, open, stop: () => stops.forEach((s) => s()) };
}

const set = (k: string, v: string) => (prev: Map_) => ({ ...prev, [k]: v });
const value = (s: SharedStore<Map_>) => s.getSnapshot().value;
const loaded = (s: SharedStore<Map_>) => vi.waitFor(() => expect(s.getSnapshot().loaded).toBe(true));

let env: ReturnType<typeof setup>;
beforeEach(() => { vi.spyOn(console, "error").mockImplementation(() => {}); });
afterEach(() => { env.stop(); vi.restoreAllMocks(); });

describe("createSharedStore", () => {
  it("2 つのウィンドウの同時の変更は両方残り、互いの画面にも出る", async () => {
    env = setup();
    const a = env.open(), b = env.open();
    await loaded(a); await loaded(b);
    a.edit(set("a", "1"));
    b.edit(set("b", "2"));
    await vi.waitFor(() => expect(env.disk.value).toEqual({ a: "1", b: "2" }));
    await vi.waitFor(() => expect(value(a)).toEqual({ a: "1", b: "2" }));
    await vi.waitFor(() => expect(value(b)).toEqual({ a: "1", b: "2" }));
  });

  it("古い内容を持つウィンドウが、移動で付け替えたパスを戻さない", async () => {
    env = setup({ "/w/box/x": "red" });
    const a = env.open(), b = env.open();
    await loaded(a); await loaded(b);
    a.edit((m) => remapPathMap(m, "/w/box", "/w/crate"));
    b.edit(set("/w/y", "blue"));
    await vi.waitFor(() => expect(env.disk.value).toEqual({ "/w/crate/x": "red", "/w/y": "blue" }));
  });

  it("読み込みに失敗したら保存せず、次の変更でまとめて適用する", async () => {
    env = setup({ keep: "1" });
    env.disk.fail = true;
    const a = env.open();
    a.edit(set("a", "1"));
    await a.flush();
    expect(env.disk.saves).toBe(0);
    expect(env.disk.value).toEqual({ keep: "1" });
    expect(value(a)).toEqual({ a: "1" });

    env.disk.fail = false;
    a.edit(set("b", "2"));
    await vi.waitFor(() => expect(env.disk.value).toEqual({ keep: "1", a: "1", b: "2" }));
  });

  it("保存前の変更は、読み直しても画面に残る", async () => {
    env = setup();
    const a = env.open(), b = env.open();
    await loaded(a); await loaded(b);
    const slow = createSharedStore<Map_>({
      name: "t", initial: {}, delay: 60_000,
      load: async () => ({ ...env.disk.value }),
      save: async (next) => { env.disk.value = next; },
    });
    const stop = slow.start();
    await loaded(slow);
    slow.edit(set("mine", "1"));
    a.edit(set("theirs", "2"));
    await vi.waitFor(() => expect(value(slow)).toEqual({ theirs: "2", mine: "1" }));
    stop();
  });

  it("読み込み前の変更は、読み込んだ内容の上に適用する", async () => {
    env = setup({ old: "1" });
    const a = env.open();
    a.edit(set("new", "2"));
    await vi.waitFor(() => expect(env.disk.value).toEqual({ old: "1", new: "2" }));
    expect(value(a)).toEqual({ old: "1", new: "2" });
  });

  it("何も変わらない変更では保存しない", async () => {
    env = setup({ a: "1" });
    const a = env.open();
    await loaded(a);
    a.edit((m) => m);
    await a.flush();
    expect(env.disk.saves).toBe(0);
  });
});
