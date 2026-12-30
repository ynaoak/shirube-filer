/**
 * 複数のウィンドウが同じ保存ファイルを読み書きするためのストア。
 *
 * 各ウィンドウが手元の全体を保存すると、古い内容を持つウィンドウが他の変更を打ち消す。
 * そこで変更は「T → T の純粋関数」として積み、保存するときは排他を取って
 * 最新の内容を読み、積んだ関数を適用して書く。関数は何度も実行されうるので、
 * ID や時刻は外で作り、「もうあるなら何もしない」の判定は中で行うこと。
 */
export type Edit<T> = (prev: T) => T;

export type SharedStore<T> = {
  /** 他のウィンドウの保存を受け取り始め、読み込む。戻り値で停止する。 */
  start: () => () => void;
  subscribe: (listener: () => void) => () => void;
  getSnapshot: () => { value: T; loaded: boolean };
  edit: (fn: Edit<T>, options?: { now?: boolean }) => void;
  /** 積んだ変更を保存する。全部書けたら true。 */
  flush: () => Promise<boolean>;
};

const tails = new Map<string, Promise<unknown>>();

/** ウィンドウをまたぐ排他。Web Locks が無ければ、このウィンドウ内の順番待ちにする。 */
export function withSharedLock<R>(name: string, fn: () => Promise<R>): Promise<R> {
  const locks = typeof navigator === "undefined" ? undefined : navigator.locks;
  if (locks) return locks.request(name, fn) as Promise<R>;
  const result = (tails.get(name) ?? Promise.resolve()).then(fn);
  tails.set(name, result.catch(() => {}));
  return result;
}

export function createSharedStore<T>(options: {
  name: string;
  initial: T;
  /** 失敗や形の違う内容は例外にすること（そのときは保存しない）。 */
  load: () => Promise<T>;
  save: (next: T, prev: T) => Promise<void>;
  delay?: number;
}): SharedStore<T> {
  const { name, initial, load, save, delay = 400 } = options;
  const lockName = `kf-store-${name}`;
  const listeners = new Set<() => void>();
  let base: T | undefined;
  let queue: Edit<T>[] = [];
  let attempted = false;
  let snapshot = { value: initial, loaded: false };
  let timer: ReturnType<typeof setTimeout> | undefined;
  let channel: BroadcastChannel | null = null;

  const publish = () => {
    snapshot = { value: queue.reduce<T>((v, fn) => fn(v), base ?? initial), loaded: attempted };
    listeners.forEach((l) => l());
  };

  /** 最新を読み、write なら積んだ変更を適用して保存する。排他の中で呼ぶこと。 */
  const sync = async (write: boolean) => {
    let ok = false;
    try {
      const disk = await load();
      // 保存中に積まれた分は、次の回に回す
      const batch = write ? queue.slice() : [];
      const next = batch.reduce<T>((v, fn) => fn(v), disk);
      if (next !== disk) {
        await save(next, disk);
        announce();
      }
      base = next;
      queue = queue.slice(batch.length);
      ok = true;
    } catch (e) {
      // 変更は残しておき、次の変更のときにやり直す
      console.error(`[${name}]`, e);
    }
    attempted = true;
    publish();
    return ok;
  };

  // 最初の読み込みまでに積まれた変更は、そのまま書く（読み直しを重ねない）
  const reload = () => withSharedLock(lockName, () => sync(!attempted));

  const flush = () => {
    clearTimeout(timer);
    return withSharedLock(lockName, async () => queue.length === 0 || sync(true));
  };

  const announce = () => {
    if (typeof BroadcastChannel === "undefined") return;
    if (channel) return channel.postMessage(null);
    const once = new BroadcastChannel(lockName);
    once.postMessage(null);
    once.close();
  };

  return {
    start() {
      if (typeof BroadcastChannel !== "undefined") {
        channel = new BroadcastChannel(lockName);
        channel.onmessage = () => void reload();
      }
      const onHide = () => void flush();
      const target = typeof window === "undefined" ? undefined : window;
      target?.addEventListener?.("pagehide", onHide);
      void reload();
      return () => {
        target?.removeEventListener?.("pagehide", onHide);
        if (queue.length > 0) void flush();
        channel?.close();
        channel = null;
      };
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    getSnapshot: () => snapshot,
    edit(fn, opts) {
      queue.push(fn);
      publish();
      clearTimeout(timer);
      if (opts?.now) void flush();
      else timer = setTimeout(() => void flush(), delay);
    },
    flush,
  };
}
