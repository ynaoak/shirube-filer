import {
  createContext,
  useContext,
  useEffect,
  useCallback,
  type ReactNode,
} from "react";
import { setCredsUpdater } from "../lib/cloudSyncEngine";
import { showToast } from "../lib/toast";
import { remapPathField } from "../lib/pathMetadata";
import { useFollowStoredPaths } from "../hooks/useFollowStoredPaths";
import { useSharedStore } from "../hooks/useSharedStore";
import { createSharedStore } from "../lib/sharedStore";
import { loadSyncJobs, saveSyncJobs, patchJobEdit, removeJobEdit } from "../lib/syncJobStorage";
import i18n from "../i18n";

export type SyncProvider =
  | "s3"
  | "azblob"
  | "sftp"
  | "webdav"
  | "box"
  | "dropbox"
  | "gcs"
  | "gdrive"
  | "onedrive";

/** OAuth 2.0（PKCE）でリフレッシュトークンを用いるプロバイダ。 */
export const OAUTH_PROVIDERS: SyncProvider[] = ["box", "dropbox", "gcs", "gdrive", "onedrive"];

/** 自動ポーリング時の同期方向。 */
export type SyncMode = "download" | "upload" | "bidirectional";

export type S3SyncCreds = {
  accessKey: string;
  secretKey: string;
  region: string;
  endpoint: string;
  bucket: string;
  prefix: string;
};

/** Azure Blob Storage（SAS トークン認証）。endpoint 空=既定の *.blob.core.windows.net。 */
export type AzblobSyncCreds = {
  account: string;
  container: string;
  sasToken: string;
  prefix: string;
  endpoint: string;
};

export type SftpSyncCreds = {
  host: string;
  port: number;
  username: string;
  password: string;
  remotePath: string;
};

export type WebdavSyncCreds = {
  url: string;
  username: string;
  password: string;
};

// ── OAuth プロバイダの認証情報 ────────────────────────────────────────
// 秘匿値は refreshToken のみ（OS キーチェーンへ保存）。アクセストークンは
// 同期エンジンが refreshToken から都度発行・キャッシュするため保持しない。

/** Box（ID ベース）。rootFolderId 既定 "0"（Box ルート）。 */
export type BoxSyncCreds = {
  refreshToken: string;
  rootFolderId: string;
};

/** Dropbox（パスベース）。rootPath 既定 ""（ルート）。 */
export type DropboxSyncCreds = {
  refreshToken: string;
  rootPath: string;
};

/** Google Cloud Storage（キー/プレフィックス、S3 互換的）。 */
export type GcsSyncCreds = {
  refreshToken: string;
  bucket: string;
  prefix: string;
};

/** Google Drive（ID ベース）。rootFolderId 既定 "root"。 */
export type GdriveSyncCreds = {
  refreshToken: string;
  rootFolderId: string;
};

/** OneDrive（ID ベース）。rootFolderId 既定 "root"。 */
export type OnedriveSyncCreds = {
  refreshToken: string;
  rootFolderId: string;
};

export type CloudSyncJob = {
  id: string;
  name: string;
  enabled: boolean;
  provider: SyncProvider;
  localPath: string;
  /** 表示用のグループ名（任意）。未設定・空文字は「未分類」扱い。 */
  group?: string;
  s3?: S3SyncCreds;
  azblob?: AzblobSyncCreds;
  sftp?: SftpSyncCreds;
  webdav?: WebdavSyncCreds;
  box?: BoxSyncCreds;
  dropbox?: DropboxSyncCreds;
  gcs?: GcsSyncCreds;
  gdrive?: GdriveSyncCreds;
  onedrive?: OnedriveSyncCreds;
  /** 自動ダウンロードのポーリング間隔（分）。0 = 無効。 */
  autoDownloadInterval: number;
  /** サブディレクトリを再帰的に同期するか。 */
  recursive: boolean;
  /** 自動ポーリング時の同期方向。 */
  syncMode: SyncMode;
  /** 削除の双方向反映を有効にするか（既定 false）。 */
  deletePropagation: boolean;
  /** 前回同期時に両側に存在したファイルの relPath スナップショット（削除検出用）。 */
  lastSyncedPaths: string[];
  lastSyncedAt: number | null;
};

type SyncContextValue = {
  jobs: CloudSyncJob[];
  loaded: boolean;
  addJob: (job: CloudSyncJob) => void;
  updateJob: (id: string, patch: Partial<CloudSyncJob>) => void;
  removeJob: (id: string) => void;
  /** ドラッグ＆ドロップ並べ替え: id のジョブを targetId の前（before=true）/後ろへ移動。 */
  moveJob: (id: string, targetId: string, before: boolean) => void;
};

const SyncContext = createContext<SyncContextValue | null>(null);

/** ローカルフォルダを移動/リネームに追従させる（lastSyncedPaths は相対パスなので変えない）。 */
export const remapSyncJobs = (jobs: CloudSyncJob[], from: string, to: string) =>
  remapPathField(jobs, "localPath", from, to);

function rotatesToken(shown: CloudSyncJob, patch: Partial<CloudSyncJob>): boolean {
  type Creds = { refreshToken?: string } | undefined;
  const next = (patch as Record<string, unknown>)[shown.provider] as Creds;
  const current = (shown as unknown as Record<string, unknown>)[shown.provider] as Creds;
  return !!next && next.refreshToken !== current?.refreshToken;
}

export function newSyncJob(provider: SyncProvider = "s3"): CloudSyncJob {
  return {
    id: Math.random().toString(36).slice(2) + Date.now().toString(36),
    // ハードコードすると英語 UI でも日本語名になるため i18n を通す
    name: i18n.t("cloudSync.newConnectionName"),
    enabled: true,
    provider,
    localPath: "",
    autoDownloadInterval: 0,
    recursive: false,
    syncMode: "download",
    deletePropagation: false,
    lastSyncedPaths: [],
    lastSyncedAt: null,
    ...(provider === "s3" && {
      s3: { accessKey: "", secretKey: "", region: "us-east-1", endpoint: "", bucket: "", prefix: "" },
    }),
    ...(provider === "azblob" && {
      azblob: { account: "", container: "", sasToken: "", prefix: "", endpoint: "" },
    }),
    ...(provider === "sftp" && {
      sftp: { host: "", port: 22, username: "", password: "", remotePath: "/" },
    }),
    ...(provider === "webdav" && {
      webdav: { url: "", username: "", password: "" },
    }),
    ...(provider === "box" && {
      box: { refreshToken: "", rootFolderId: "0" },
    }),
    ...(provider === "dropbox" && {
      dropbox: { refreshToken: "", rootPath: "" },
    }),
    ...(provider === "gcs" && {
      gcs: { refreshToken: "", bucket: "", prefix: "" },
    }),
    ...(provider === "gdrive" && {
      gdrive: { refreshToken: "", rootFolderId: "root" },
    }),
    ...(provider === "onedrive" && {
      onedrive: { refreshToken: "", rootFolderId: "root" },
    }),
  };
}

const createStore = () =>
  createSharedStore<CloudSyncJob[]>({
    name: "sync-jobs",
    initial: [],
    load: loadSyncJobs,
    save: (next, prev) =>
      // 保存失敗を握りつぶすと「接続を追加したのに再起動で消える」事故に
      // 気付けないため、必ずトーストで可視化する。
      saveSyncJobs(next, prev).catch((e) => {
        showToast(i18n.t("cloudSync.saveFailed", { error: String(e) }));
        throw e;
      }),
  });

export function SyncProvider_({ children }: { children: ReactNode }) {
  const { value: jobs, loaded, store } = useSharedStore(createStore);
  useFollowStoredPaths(remapSyncJobs, store.edit);

  const addJob = useCallback((job: CloudSyncJob) => {
    store.edit((prev) => (prev.some((j) => j.id === job.id) ? prev : [...prev, job]));
  }, [store]);

  const updateJob = useCallback((id: string, patch: Partial<CloudSyncJob>) => {
    const shown = store.getSnapshot().value.find((j) => j.id === id);
    if (!shown) return;
    // 同期の結果とローテーションしたトークンは、他のウィンドウがすぐ使えるように待たずに書く
    const now = "lastSyncedPaths" in patch || "lastSyncedAt" in patch || rotatesToken(shown, patch);
    store.edit(patchJobEdit(shown, patch), { now });
  }, [store]);

  // 同期エンジンへ updateJob を登録（ローテーションしたリフレッシュトークンの反映用）。
  useEffect(() => {
    setCredsUpdater(updateJob);
    return () => setCredsUpdater(null);
  }, [updateJob]);

  const moveJob = useCallback((id: string, targetId: string, before: boolean) => {
    store.edit((prev) => {
      if (id === targetId) return prev;
      const from = prev.findIndex((j) => j.id === id);
      if (from < 0 || !prev.some((j) => j.id === targetId)) return prev;
      const next = [...prev];
      const [moved] = next.splice(from, 1);
      const at = next.findIndex((j) => j.id === targetId) + (before ? 0 : 1);
      next.splice(at, 0, moved);
      return next;
    });
  }, [store]);

  const removeJob = useCallback((id: string) => store.edit(removeJobEdit(id)), [store]);

  return (
    <SyncContext.Provider value={{ jobs, loaded, addJob, updateJob, removeJob, moveJob }}>
      {children}
    </SyncContext.Provider>
  );
}

export function useSyncJobs(): SyncContextValue {
  const ctx = useContext(SyncContext);
  if (!ctx) throw new Error("useSyncJobs must be used within SyncProvider_");
  return ctx;
}
