/**
 * 接続ごとの排他。自動同期は複数のウィンドウで動きうるので、Web Locks でまたいで排他する。
 * 使えない環境ではウィンドウ内だけの排他になる。
 */
const queues = new Map<string, Promise<unknown>>();

/**
 * `fn` をロックを持った状態で実行する。wait が false なら、使用中のとき実行せずに undefined を返す。
 */
export async function withJobLock<T>(
  jobId: string,
  fn: () => Promise<T>,
  { wait = false } = {},
): Promise<T | undefined> {
  const name = `kf-cloud-sync-${jobId}`;
  if (typeof navigator !== "undefined" && navigator.locks) {
    return navigator.locks.request(name, { ifAvailable: !wait }, (lock) => (lock ? fn() : undefined));
  }
  const running = queues.get(name);
  if (running && !wait) return undefined;
  const next = (running ?? Promise.resolve()).then(fn, fn);
  queues.set(name, next);
  try {
    return await next;
  } finally {
    if (queues.get(name) === next) queues.delete(name);
  }
}
