export type FileEntry = {
  name: string;
  path: string;
  isDir: boolean;
  isSymlink: boolean;
  isHidden: boolean;
  size: number;
  modified: number | null;
  extension: string | null;
  /** 作成日時（UNIX 秒）。取得できない場合は null */
  created: number | null;
  /** Unix のパーミッション文字列（例: "rwxr-xr-x"）。Windows・仮想パスでは null */
  permissions: string | null;
};

export type ReadDirResult = {
  path: string;
  entries: FileEntry[];
};

export type FileMetadata = {
  path: string;
  name: string;
  isDir: boolean;
  isSymlink: boolean;
  isHidden: boolean;
  readonly: boolean;
  size: number;
  created: number | null;
  modified: number | null;
  accessed: number | null;
  symlinkTarget: string | null;
  permissions: string | null;
};
