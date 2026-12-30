/**
 * 複数のウィンドウのうち 1 つだけに仕事をさせる。
 * 担当のウィンドウが閉じるとロックが外れ、残ったウィンドウが引き継ぐ。
 */
export function claimLeadership(name: string): { isLeader: () => boolean; release: () => void } {
  const locks = typeof navigator === "undefined" ? undefined : navigator.locks;
  if (!locks) return { isLeader: () => true, release: () => {} };
  let leader = false;
  let done: (() => void) | undefined;
  const abort = new AbortController();
  locks
    .request(name, { signal: abort.signal }, () => {
      if (abort.signal.aborted) return;
      leader = true;
      return new Promise<void>((resolve) => { done = resolve; });
    })
    .catch(() => {}); // 順番待ちの取り消し
  return {
    isLeader: () => leader,
    release: () => {
      leader = false;
      abort.abort();
      done?.();
    },
  };
}
