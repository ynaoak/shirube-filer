import type { TFunction } from "i18next";
import type { OptionalCol } from "./constants";

const COL_LABEL_KEYS: Record<OptionalCol, string> = {
  size: "fileList.colSize",
  modified: "fileList.colDate",
  created: "fileList.colCreated",
  ext: "fileList.colExt",
  type: "fileList.colType",
  permissions: "fileList.colPermissions",
  git: "fileList.colGit",
  tags: "fileList.colTags",
};

/** 詳細一覧の任意列の表示名（列ヘッダ・列表示メニュー・並び替えメニューで共用） */
export function colLabel(t: TFunction, col: OptionalCol): string {
  return t(COL_LABEL_KEYS[col]);
}
