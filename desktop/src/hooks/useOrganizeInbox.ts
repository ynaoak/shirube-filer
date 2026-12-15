import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { OrganizePlan } from "../lib/organize";

type InboxItem = { id: string; createdAt: number };

export type OrganizeInbox = {
  current: OrganizePlan | null;
  /** 閉じるだけ（inbox に残す）。次の inbox 通知か次回起動まで再表示しない。 */
  later: (id: string) => void;
  /** inbox から消して閉じる（すでに消えていてもよい）。 */
  discard: (id: string) => Promise<void>;
  /** 実行の直前に inbox から消す（ダイアログは開いたまま）。 */
  consume: (id: string) => Promise<void>;
};

/**
 * MCP などから inbox に届いた整理案を 1 件ずつ受け取る。
 * 案は peek するだけで、実行（consume）か破棄（discard）を選んだときに初めて消す。
 * 表示中・取得中は次を取らない（`organize:inbox` は 1 件の案で複数回発火しうる）。
 * 取得中に届いた通知は pending として覚え、取得後に取り直す。
 */
export function useOrganizeInbox(): OrganizeInbox {
  const [current, setCurrent] = useState<OrganizePlan | null>(null);
  const currentIdRef = useRef<string | null>(null);
  const busyRef = useRef(false);
  const pendingRef = useRef(false);
  const aliveRef = useRef(true);
  /** 「あとで」にした案。次の inbox 通知まで取らない。 */
  const laterRef = useRef<Set<string>>(new Set());
  /** 読めなかった・消せなかった案。このセッション中は取らない。 */
  const skipRef = useRef<Set<string>>(new Set());

  const fetchNext = useCallback(async (): Promise<void> => {
    if (busyRef.current) {
      pendingRef.current = true;
      return;
    }
    busyRef.current = true;
    pendingRef.current = false;
    let shown = false;
    try {
      const items = (await invoke("organize_list_inbox")) as InboxItem[];
      const candidates = items
        .filter((i) => !skipRef.current.has(i.id) && !laterRef.current.has(i.id))
        .sort((a, b) => a.createdAt - b.createdAt);
      if (aliveRef.current && candidates.length > 0) {
        const oldest = candidates[0];
        try {
          const plan = (await invoke("organize_peek_inbox", { id: oldest.id })) as OrganizePlan;
          if (aliveRef.current) {
            currentIdRef.current = plan.id;
            setCurrent(plan); // busy は閉じるまで保持する
            shown = true;
          }
        } catch {
          skipRef.current.add(oldest.id);
          pendingRef.current = true; // 次の案を試す
        }
      }
    } catch {
      // 一覧が取れなければ次の通知を待つ
    } finally {
      if (!shown) {
        busyRef.current = false;
        if (pendingRef.current && aliveRef.current) {
          pendingRef.current = false;
          void fetchNext();
        }
      }
    }
  }, []);

  useEffect(() => {
    aliveRef.current = true;
    void fetchNext();
    const unlisten = listen("organize:inbox", () => {
      laterRef.current.clear();
      void fetchNext();
    }).catch(() => null);
    return () => {
      aliveRef.current = false;
      void unlisten.then((fn) => fn?.());
    };
  }, [fetchNext]);

  /** 表示中の案が `id` のときだけ閉じて次を取る（別の案を閉じない）。 */
  const close = useCallback(
    (id: string) => {
      if (currentIdRef.current !== id) return;
      currentIdRef.current = null;
      setCurrent(null);
      busyRef.current = false;
      void fetchNext();
    },
    [fetchNext],
  );

  const later = useCallback(
    (id: string) => {
      laterRef.current.add(id);
      close(id);
    },
    [close],
  );

  const consume = useCallback(async (id: string) => {
    try {
      await invoke("organize_discard_inbox", { id });
    } catch {
      // 消せなくても続行（次回起動時に再表示されても、移動済みの項目は検証で弾かれる）
      skipRef.current.add(id);
    }
  }, []);

  const discard = useCallback(
    async (id: string) => {
      await consume(id);
      close(id);
    },
    [consume, close],
  );

  return { current, later, discard, consume };
}
