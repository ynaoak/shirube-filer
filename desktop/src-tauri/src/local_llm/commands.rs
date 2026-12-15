//! ローカル LLM の Tauri コマンド。モデル管理（一覧・ダウンロード・キャンセル・削除・使用モデルの選択）と、
//! ローカル整理の実行・キャンセル（実行管理は runner.rs）。

use super::catalog::{self, ModelStatus};
use super::download::{self, DownloadPhase, DownloadProgress};
use super::engine::{ChatEngine, LlamaEngine};
use super::runner::{local_folder, LlmState, LocalRunResult, OrganizeProgress, ERR_INTERNAL_PREFIX};
use crate::config::config_dir;
use crate::organize::model::{fingerprint, read_entries, OrganizePlan, ValidatedPlan};
use crate::organize::validate::validate_plan;
use crate::organize::settings::{load_ai_settings_at, update_ai_settings_at};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

pub const EVENT_PROGRESS: &str = "llm:download-progress";
pub const EVENT_DONE: &str = "llm:download-done";
/// ローカル整理の進捗（[`OrganizeProgress`]）。
pub const EVENT_ORGANIZE_PROGRESS: &str = "llm:organize-progress";

pub fn models_dir() -> PathBuf {
    config_dir().join("models")
}

fn total_ram() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.total_memory()
}

/// 実行中のダウンロード（同時に 1 件）。
struct Current {
    id: String,
    cancel: Arc<AtomicBool>,
    /// 直近の進捗（設定画面を開き直した時の表示用）。最初の進捗が来るまでは None。
    progress: Option<DownloadProgress>,
}

static CURRENT: Mutex<Option<Current>> = Mutex::new(None);

fn current() -> std::sync::MutexGuard<'static, Option<Current>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// 抜けるときに（パニックでも）実行中のダウンロードの枠を空ける。
struct CurrentSlotGuard;
impl Drop for CurrentSlotGuard {
    fn drop(&mut self) {
        *current() = None;
    }
}

/// `llm_current_download` の結果。
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CurrentDownload {
    pub model_id: String,
    pub downloaded: u64,
    pub total: u64,
    pub phase: DownloadPhase,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct DownloadDone {
    id: String,
    ok: bool,
    error: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub total_ram_bytes: u64,
    /// モデル保存先のあるディスクの空き容量。判定できなければ None。
    pub free_disk_bytes: Option<u64>,
}

/// 搭載メモリと、モデル保存先の空きディスク容量（設定画面の表示用）。
/// 保存先フォルダが未作成のときは、存在する最も近い親で判定する。
#[tauri::command(async)]
pub fn llm_system_info() -> SystemInfo {
    let mut dir = models_dir();
    while !dir.exists() {
        if !dir.pop() {
            break;
        }
    }
    SystemInfo { total_ram_bytes: total_ram(), free_disk_bytes: download::free_space(&dir) }
}

#[tauri::command(async)]
pub fn llm_models() -> Vec<ModelStatus> {
    let active = load_ai_settings_at(&config_dir()).local_model;
    catalog::statuses(&models_dir(), total_ram(), active.as_deref())
}

#[tauri::command]
pub fn llm_download(app: AppHandle, id: String) -> Result<(), String> {
    let info = catalog::find(&id).ok_or_else(|| format!("unknown model: {id}"))?;
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut cur = current();
        if let Some(running) = cur.as_ref() {
            return Err(format!("another download is in progress: {}", running.id));
        }
        *cur = Some(Current { id: id.clone(), cancel: cancel.clone(), progress: None });
    }
    tauri::async_runtime::spawn_blocking(move || {
        let guard = CurrentSlotGuard;
        let progress_app = app.clone();
        let result = download::download_model(&models_dir(), info, &cancel, &move |p: DownloadProgress| {
            if let Some(cur) = current().as_mut() {
                cur.progress = Some(p.clone());
            }
            let _ = progress_app.emit(EVENT_PROGRESS, p);
        });
        drop(guard);
        let done = match result.and_then(|_| activate_if_unset(&config_dir(), &id)) {
            Ok(_) => DownloadDone { id: id.clone(), ok: true, error: None },
            Err(e) => DownloadDone { id: id.clone(), ok: false, error: Some(e) },
        };
        let _ = app.emit(EVENT_DONE, done);
    });
    Ok(())
}

/// 使うモデルがまだ選ばれていなければ `id` を選ぶ（最初のダウンロードの後すぐ使えるように）。選んだら true。
fn activate_if_unset(config_dir: &Path, id: &str) -> Result<bool, String> {
    update_ai_settings_at(config_dir, |s| {
        if s.local_model.is_some() {
            return false;
        }
        s.local_model = Some(id.to_string());
        true
    })
}

/// 実行中のダウンロード（設定画面を開き直した時に進捗を出し直すため）。無ければ None。
#[tauri::command]
pub fn llm_current_download() -> Option<CurrentDownload> {
    current().as_ref().map(current_download)
}

fn current_download(cur: &Current) -> CurrentDownload {
    match &cur.progress {
        Some(p) => CurrentDownload { model_id: cur.id.clone(), downloaded: p.downloaded, total: p.total, phase: p.phase },
        None => CurrentDownload {
            model_id: cur.id.clone(),
            downloaded: 0,
            total: catalog::find(&cur.id).map_or(0, |m| m.size),
            phase: DownloadPhase::Downloading,
        },
    }
}

/// 実行中の `id` のダウンロードを中断する（`.part` は残して再開できる）。
#[tauri::command]
pub fn llm_cancel_download(id: String) {
    if let Some(cur) = current().as_ref() {
        if cur.id == id {
            cur.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// モデルを削除する。そのモデルを読み込み済みなら先にエンジンを解放し、そのモデルで整理を実行中なら
/// `llm.error.inUse`。ほかのモデル（実行中の整理と関係ないもの）はそのまま消す。
#[tauri::command(async)]
pub fn llm_delete_model(app: AppHandle, id: String) -> Result<(), String> {
    if current().as_ref().is_some_and(|cur| cur.id == id) {
        return Err("the model is being downloaded; cancel it first".into());
    }
    let state = app.state::<LlmState>();
    let delete = || delete_model_at(&models_dir(), &config_dir(), &id);
    if state.holds_model(&id) {
        state.with_unloaded(delete)?
    } else {
        delete()
    }
}

/// ローカル AI が動いているか（整理の実行中か、モデルのダウンロード中か）。
/// データの初期化の前に、資格情報などを消し始める前に確かめる。
#[tauri::command]
pub fn llm_is_busy(state: State<'_, LlmState>) -> bool {
    state.is_running() || download_in_progress()
}

/// モデルのダウンロード中か。
pub fn download_in_progress() -> bool {
    current().is_some()
}

/// モデルのファイルを消し、使用中のモデルだったら選択を外す。
fn delete_model_at(models_dir: &Path, config_dir: &Path, id: &str) -> Result<(), String> {
    download::delete_model(models_dir, id)?;
    update_ai_settings_at(config_dir, |s| {
        if s.local_model.as_deref() == Some(id) {
            s.local_model = None;
        }
    })
}

/// 使用するモデルを選ぶ（`ai.json` の `local_model`）。None で解除。未インストールは Err。
#[tauri::command(async)]
pub fn llm_set_active(id: Option<String>) -> Result<(), String> {
    let dir = config_dir();
    if let Some(id) = &id {
        let path = catalog::model_path(&models_dir(), id).ok_or_else(|| format!("unknown model: {id}"))?;
        if !path.is_file() {
            return Err(format!("model is not installed: {id}"));
        }
    }
    update_ai_settings_at(&dir, |s| s.local_model = id)
}

fn load_llama(path: &Path, cancel: &AtomicBool) -> Result<Box<dyn ChatEngine>, String> {
    LlamaEngine::load_with_cancel(path, cancel).map(|e| Box::new(e) as Box<dyn ChatEngine>)
}

/// `folder`（ローカルの実在フォルダ）を選択中のモデルで整理し、プレビュー用の検証済み整理案を返す。
/// 進捗は `llm:organize-progress`（表示用）。終えた理由は結果の `doneReason` で返す（イベントの到着順に頼らない）。
/// エラーは `llm.error.*` の i18n キー（runner.rs の `ERR_*`）。
#[tauri::command]
pub async fn organize_local_run(
    app: AppHandle,
    state: State<'_, LlmState>,
    folder: String,
    request: String,
) -> Result<LocalRunResult, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        state.run(&config_dir(), &models_dir(), &folder, &request, &load_llama, &|p: OrganizeProgress| {
            let _ = app.emit(EVENT_ORGANIZE_PROGRESS, p);
        })
    })
    .await
    .map_err(|e| format!("{ERR_INTERNAL_PREFIX}{e}"))?
}

/// ローカル AI が作った整理案をプレビュー用に検証し直す。
/// `organize_validate` と同じだが、MCP 用の許可フォルダの確認はしない（ユーザーが自分で開いたフォルダの案のため）。
/// 代わりに `plan.root` がローカルの実在フォルダであることを確かめる（仮想パス・存在しないパスは
/// `llm.error.invalidFolder`）。フォルダを読むので blocking スレッドで動かす。
#[tauri::command(async)]
pub fn organize_validate_local(plan: OrganizePlan) -> Result<ValidatedPlan, String> {
    let root = local_folder(&plan.root)?;
    let current = read_entries(&root)?;
    let stale = fingerprint(&current) != plan.root_fingerprint;
    let mut v = validate_plan(plan, &current);
    v.stale = stale;
    Ok(v)
}

/// 実行中のローカル整理を中断させる（`organize_local_run` は `llm.error.cancelled` で終わる）。
#[tauri::command]
pub fn organize_local_cancel(state: State<'_, LlmState>) {
    state.cancel();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::model::PlanSource;

    fn local_plan(root: &str) -> OrganizePlan {
        OrganizePlan {
            id: "p".into(),
            version: 1,
            source: PlanSource::Local { model: "m".into() },
            root: root.to_string(),
            request: String::new(),
            created_at: 0,
            root_fingerprint: String::new(),
            ops: vec![],
        }
    }

    #[test]
    fn validate_local_accepts_any_real_local_folder_without_allow_list() {
        // 許可フォルダに入っていない一時フォルダでも検証できる
        let base = std::env::temp_dir().join(format!("shirube-validate-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("a.txt"), b"x").unwrap();
        let v = organize_validate_local(local_plan(&base.to_string_lossy())).unwrap();
        assert!(v.stale, "fingerprint is empty, so the folder must look changed");
        assert!(v.ok.is_empty() && v.rejected.is_empty());

        assert_eq!(
            organize_validate_local(local_plan(&base.join("missing").to_string_lossy())).unwrap_err(),
            super::super::runner::ERR_INVALID_FOLDER
        );
        assert_eq!(
            organize_validate_local(local_plan("archive://C:/a.zip!/x")).unwrap_err(),
            super::super::runner::ERR_INVALID_FOLDER
        );
        assert_eq!(organize_validate_local(local_plan("relative/dir")).unwrap_err(), super::super::runner::ERR_INVALID_FOLDER);
        // ファイルは対象外
        assert_eq!(
            organize_validate_local(local_plan(&base.join("a.txt").to_string_lossy())).unwrap_err(),
            super::super::runner::ERR_INVALID_FOLDER
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shirube-llm-cmd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn first_download_activates_the_model_only_when_none_is_set() {
        let dir = temp("activate");
        assert!(activate_if_unset(&dir, "gpt-oss-20b").unwrap());
        assert_eq!(load_ai_settings_at(&dir).local_model.as_deref(), Some("gpt-oss-20b"));
        // 既に選んでいれば変えない
        assert!(!activate_if_unset(&dir, "gemma-4-26b-a4b").unwrap());
        assert_eq!(load_ai_settings_at(&dir).local_model.as_deref(), Some("gpt-oss-20b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_the_active_model_clears_the_selection() {
        let (models, config) = (temp("del-models"), temp("del-config"));
        std::fs::write(catalog::model_file(&models, "gpt-oss-20b"), b"x").unwrap();
        activate_if_unset(&config, "gpt-oss-20b").unwrap();
        let state = LlmState::default();
        state.with_unloaded(|| delete_model_at(&models, &config, "gpt-oss-20b")).unwrap().unwrap();
        assert!(!catalog::model_file(&models, "gpt-oss-20b").exists());
        assert_eq!(load_ai_settings_at(&config).local_model, None);
        let _ = std::fs::remove_dir_all(&models);
        let _ = std::fs::remove_dir_all(&config);
    }

    /// CURRENT は全体で 1 つなので、触るテストはこれだけにする。
    #[test]
    fn current_download_slot_reports_progress_and_is_cleared_even_on_panic() {
        assert_eq!(llm_current_download(), None);
        *current() = Some(Current { id: "gpt-oss-20b".into(), cancel: Arc::default(), progress: None });
        let cur = llm_current_download().unwrap();
        assert_eq!((cur.model_id.as_str(), cur.downloaded, cur.phase), ("gpt-oss-20b", 0, DownloadPhase::Downloading));
        assert!(cur.total > 0);
        current().as_mut().unwrap().progress =
            Some(DownloadProgress { id: "gpt-oss-20b".into(), downloaded: 5, total: 10, phase: DownloadPhase::Verifying });
        let json = serde_json::to_value(llm_current_download().unwrap()).unwrap();
        assert_eq!(json, serde_json::json!({"modelId": "gpt-oss-20b", "downloaded": 5, "total": 10, "phase": "verifying"}));

        let r = std::panic::catch_unwind(|| {
            let _guard = CurrentSlotGuard;
            panic!("download thread panicked");
        });
        assert!(r.is_err());
        assert_eq!(llm_current_download(), None);
    }

    #[test]
    fn system_info_reports_ram() {
        let info = llm_system_info();
        assert!(info.total_ram_bytes > 0);
        let json = serde_json::to_value(&info).unwrap();
        assert!(json.get("totalRamBytes").is_some() && json.get("freeDiskBytes").is_some());
    }
}
