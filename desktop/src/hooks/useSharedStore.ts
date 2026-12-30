import { useEffect, useState, useSyncExternalStore } from "react";
import type { SharedStore } from "../lib/sharedStore";

/** ストアを 1 つ作り、マウントしている間は他のウィンドウの保存を反映する。 */
export function useSharedStore<T>(create: () => SharedStore<T>) {
  const [store] = useState(create);
  useEffect(() => store.start(), [store]);
  const { value, loaded } = useSyncExternalStore(store.subscribe, store.getSnapshot);
  return { value, loaded, store };
}
