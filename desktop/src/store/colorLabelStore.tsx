import {
  createContext,
  useContext,
  useEffect,
  useCallback,
  type ReactNode,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { asPathMap, remapPathMap, removePathsFromMap } from "../lib/pathMetadata";
import { useSharedStore } from "../hooks/useSharedStore";
import { createSharedStore } from "../lib/sharedStore";

/** Maps an absolute file path to a hex color string (e.g. "#ef4444"). */
export type ColorLabelMap = Record<string, string>;

type ColorLabelContextValue = {
  colorLabels: ColorLabelMap;
  getColorLabel: (path: string) => string | undefined;
  /** Set or clear the color label for one or more paths. Pass null to clear. */
  setColorLabel: (paths: string[], color: string | null) => void;
  /** 移動/リネームに追従してラベルの紐づけ先を付け替える（配下も含む）。 */
  movePath: (from: string, to: string) => void;
  /** 削除されたパスのラベルを捨てる（フォルダなら配下も）。 */
  removePaths: (paths: string[]) => void;
};

const ColorLabelContext = createContext<ColorLabelContextValue | null>(null);

const LEGACY_KEY = "kf-color-labels";

const createStore = () =>
  createSharedStore<ColorLabelMap>({
    name: "color-labels",
    initial: {},
    load: async () => asPathMap<ColorLabelMap>(await invoke("load_color_labels"), "load_color_labels"),
    save: (labels) => invoke("save_color_labels", { labels }),
  });

/** 旧キーの内容。壊れていれば null。 */
function readLegacy(): ColorLabelMap | null {
  try {
    const raw = localStorage.getItem(LEGACY_KEY);
    return raw ? asPathMap<ColorLabelMap>(JSON.parse(raw), LEGACY_KEY) : null;
  } catch {
    return null;
  }
}

export function ColorLabelProvider({ children }: { children: ReactNode }) {
  const { value: colorLabels, store } = useSharedStore(createStore);

  useEffect(() => {
    const legacy = readLegacy();
    if (!legacy) return;
    // 保存先に何かあれば移行済み。排他の中で判定するので、2 回は移行しない
    store.edit((prev) => (Object.keys(prev).length > 0 ? prev : legacy));
    void store.flush().then((saved) => {
      if (saved) localStorage.removeItem(LEGACY_KEY);
    });
  }, [store]);

  const getColorLabel = useCallback((path: string) => colorLabels[path], [colorLabels]);

  const setColorLabel = useCallback((paths: string[], color: string | null) => {
    store.edit((prev) => {
      const next = { ...prev };
      for (const p of paths) {
        if (color === null) delete next[p];
        else next[p] = color;
      }
      return next;
    });
  }, [store]);

  const movePath = useCallback((from: string, to: string) => {
    store.edit((prev) => remapPathMap(prev, from, to));
  }, [store]);

  const removePaths = useCallback((paths: string[]) => {
    store.edit((prev) => removePathsFromMap(prev, paths));
  }, [store]);

  const value: ColorLabelContextValue = { colorLabels, getColorLabel, setColorLabel, movePath, removePaths };
  return <ColorLabelContext.Provider value={value}>{children}</ColorLabelContext.Provider>;
}

export function useColorLabels(): ColorLabelContextValue {
  const ctx = useContext(ColorLabelContext);
  if (!ctx) throw new Error("useColorLabels must be used within ColorLabelProvider");
  return ctx;
}
