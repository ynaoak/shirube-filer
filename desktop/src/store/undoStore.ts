import { createContext, useContext } from "react";

export type UndoStep =
  | { kind: "move"; from: string; to: string } // 移動・リネーム共通（フルパス）
  | { kind: "mkdir"; path: string }
  | { kind: "copy"; from: string; to: string } // to が作られた
  | { kind: "create"; path: string } // 圧縮・展開などで新規作成されたもの
  | { kind: "trash"; path: string } // ゴミ箱へ送った元のパス
  | { kind: "tags"; path: string; before: string[]; after: string[] }
  | { kind: "label"; path: string; before: string | null; after: string | null };

export type FileOp =
  | { type: "rename"; oldPath: string; newPath: string }
  | { type: "move"; srcPaths: string[]; destDir: string; originalDir: string }
  | { type: "copy"; srcPaths: string[]; destDir: string }
  | { type: "delete"; paths: string[] }
  | { type: "batch"; label: string; steps: UndoStep[] };

export type UndoContextValue = {
  push: (op: FileOp) => void;
  undo: () => FileOp | null;
  canUndo: boolean;
  redo: () => FileOp | null;
  canRedo: boolean;
};

export const UndoContext = createContext<UndoContextValue>({
  push: () => {},
  undo: () => null,
  canUndo: false,
  redo: () => null,
  canRedo: false,
});

export function useUndo() {
  return useContext(UndoContext);
}
