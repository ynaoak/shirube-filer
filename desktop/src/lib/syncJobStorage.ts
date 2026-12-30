/**
 * クラウド同期の接続の読み書き。
 *
 * 各プロバイダの「秘匿フィールド」は OS キーチェーンに保管し、YAML には空文字で
 * 書き出す（cloud-sync.yaml に平文を残さない）。account は `<jobId>:<provider>.<field>`。
 */
import { invoke } from "@tauri-apps/api/core";
import type { Edit } from "./sharedStore";
import type { CloudSyncJob, SyncProvider } from "../store/syncStore";

type SecretField = { provider: SyncProvider; key: string };
const SECRET_FIELDS: SecretField[] = [
  { provider: "s3", key: "secretKey" },
  { provider: "azblob", key: "sasToken" },
  { provider: "sftp", key: "password" },
  { provider: "webdav", key: "password" },
  { provider: "box", key: "refreshToken" },
  { provider: "dropbox", key: "refreshToken" },
  { provider: "gcs", key: "refreshToken" },
  { provider: "gdrive", key: "refreshToken" },
  { provider: "onedrive", key: "refreshToken" },
];

/** キーチェーンに書けなかった値。このウィンドウを開いている間は覚えておく。 */
const unsaved = new Map<string, string>();

const secretAccount = (jobId: string, f: SecretField) => `${jobId}:${f.provider}.${f.key}`;
const fieldsOf = (job: CloudSyncJob) => SECRET_FIELDS.filter((f) => f.provider === job.provider);
const credsOf = (job: CloudSyncJob) =>
  (job as unknown as Record<string, Record<string, string> | undefined>)[job.provider];

/** ジョブから秘匿フィールドの現在値を取り出す（無ければ ""）。 */
const readSecret = (job: CloudSyncJob | undefined, f: SecretField) =>
  (job && f.provider === job.provider ? credsOf(job)?.[f.key] : "") ?? "";

async function writeSecret(account: string, value: string): Promise<void> {
  try {
    if (value) await invoke("secret_set", { account, secret: value });
    else await invoke("secret_delete", { account });
    unsaved.delete(account);
  } catch {
    // キーチェーン不可な環境（CI 等）
    if (value) unsaved.set(account, value);
  }
}

export async function loadSyncJobs(): Promise<CloudSyncJob[]> {
  const jobs = await invoke<CloudSyncJob[]>("load_sync_jobs");
  if (!Array.isArray(jobs)) throw new Error("load_sync_jobs: unexpected data");
  return Promise.all(
    jobs.map(async (raw) => {
      // 旧データに無いフィールドはフォールバック（後方互換）。
      const job: CloudSyncJob = JSON.parse(JSON.stringify({
        ...raw,
        syncMode: raw.syncMode ?? "download",
        deletePropagation: raw.deletePropagation ?? false,
        lastSyncedPaths: raw.lastSyncedPaths ?? [],
      }));
      const creds = credsOf(job);
      for (const f of fieldsOf(job)) {
        if (!creds) break;
        const account = secretAccount(job.id, f);
        const stored = await invoke<string | null>("secret_get", { account }).catch(() => null);
        // YAML に残っている平文は、保存で消える前にキーチェーンへ移す
        if (!stored && creds[f.key]) await writeSecret(account, creds[f.key]);
        const value = stored || unsaved.get(account);
        if (value) creds[f.key] = value;
      }
      return job;
    }),
  );
}

/** ジョブの秘匿フィールドを空文字に置換したコピーを返す（YAML 保存用）。 */
function stripSecrets(job: CloudSyncJob): CloudSyncJob {
  const copy: CloudSyncJob = JSON.parse(JSON.stringify(job));
  const creds = credsOf(copy);
  for (const f of fieldsOf(copy)) {
    if (creds && f.key in creds) creds[f.key] = "";
  }
  return copy;
}

/**
 * `prev`（直前に読んだ内容）から変わった分だけキーチェーンを書き換えて保存する。
 * 変えていない値は書かないので、古い画面がトークンを巻き戻すことも、
 * 読めずに空になっただけの値を消すこともない。
 */
export async function saveSyncJobs(next: CloudSyncJob[], prev: CloudSyncJob[]): Promise<void> {
  const removed = prev.filter((p) => !next.some((j) => j.id === p.id));
  await Promise.all([
    ...removed.flatMap((job) => fieldsOf(job).map((f) => writeSecret(secretAccount(job.id, f), ""))),
    ...next.flatMap((job) => {
      const before = prev.find((p) => p.id === job.id);
      return fieldsOf(job)
        .filter((f) => readSecret(job, f) !== readSecret(before, f))
        .map((f) => writeSecret(secretAccount(job.id, f), readSecret(job, f)));
    }),
  ]);
  await invoke("save_sync_jobs", { jobs: next.map(stripSecrets) });
}

const isObject = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

/**
 * 画面の `shown` に対する変更を、最新の内容へ適用する関数にする。
 * 認証情報は丸ごと置き換えず、変えた項目だけを反映する。
 * 別の場所で削除された接続は復活しない。
 */
export function patchJobEdit(shown: CloudSyncJob, patch: Partial<CloudSyncJob>): Edit<CloudSyncJob[]> {
  const entries = Object.entries(patch).map(([key, value]) => {
    const current = (shown as unknown as Record<string, unknown>)[key];
    if (!isObject(value) || !isObject(current)) return { key, value, partial: false };
    const changed = Object.fromEntries(Object.entries(value).filter(([k, v]) => v !== current[k]));
    return { key, value: changed, partial: true };
  });
  return (jobs) =>
    jobs.map((job) => {
      if (job.id !== shown.id) return job;
      const next = { ...job } as unknown as Record<string, unknown>;
      for (const { key, value, partial } of entries) {
        next[key] = partial ? { ...(next[key] as object), ...(value as object) } : value;
      }
      return next as unknown as CloudSyncJob;
    });
}

export const removeJobEdit = (id: string): Edit<CloudSyncJob[]> => (jobs) => {
  const next = jobs.filter((j) => j.id !== id);
  return next.length === jobs.length ? jobs : next;
};
