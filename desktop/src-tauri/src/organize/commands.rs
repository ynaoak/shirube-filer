//! 整理案・AI 設定の Tauri コマンドと inbox 監視。

use crate::config::config_dir;
use crate::organize::inbox::{self, InboxItem};
use crate::organize::model::{fingerprint, read_entries, OrganizePlan, ValidatedPlan};
use crate::organize::settings::{self, AiSettings};
use crate::organize::validate::validate_plan;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

pub fn inbox_dir() -> PathBuf {
    config_dir().join(crate::organize::INBOX_DIR)
}

#[tauri::command]
pub fn load_ai_settings() -> AiSettings {
    settings::load_ai_settings_at(&config_dir())
}

/// 設定画面からの保存。`local_model` はディスク上の値を残す（モデル管理のコマンドだけが変える）。
#[tauri::command]
pub fn save_ai_settings(settings: AiSettings) -> Result<(), String> {
    settings::save_ai_settings_keeping_local_model(&config_dir(), &settings)
}

#[tauri::command]
pub fn organize_list_inbox() -> Vec<InboxItem> {
    inbox::list_plans_at(&inbox_dir())
}

/// 読むだけ。ユーザーが実行か破棄を選ぶまで inbox に残す。
#[tauri::command]
pub fn organize_peek_inbox(id: String) -> Result<OrganizePlan, String> {
    inbox::peek_plan_at(&inbox_dir(), &id)
}

/// 実行の直前か、ユーザーが破棄したときに消す。すでに無ければ成功。
#[tauri::command]
pub fn organize_discard_inbox(id: String) -> Result<(), String> {
    inbox::discard_plan_at(&inbox_dir(), &id)
}

#[tauri::command]
pub fn organize_validate(plan: OrganizePlan) -> Result<ValidatedPlan, String> {
    validate_with_settings(&settings::load_ai_settings_at(&config_dir()), plan)
}

/// 対象フォルダが許可フォルダでなければ検証せずにエラー（inbox に置かれた案を鵜呑みにしない）。
fn validate_with_settings(ai: &AiSettings, plan: OrganizePlan) -> Result<ValidatedPlan, String> {
    settings::resolve_allowed(ai, &plan.root)
        .map_err(|_| "このフォルダは許可されていません".to_string())?;
    let current = read_entries(Path::new(&plan.root))?;
    let stale = fingerprint(&current) != plan.root_fingerprint;
    let mut v = validate_plan(plan, &current);
    v.stale = stale;
    Ok(v)
}

#[tauri::command]
pub fn organize_mcp_config_snippet() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let v = serde_json::json!({
        "mcpServers": {
            "shirube-filer": {
                "command": exe.to_string_lossy(),
                "args": ["--mcp"],
            }
        }
    });
    serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
}

/// アプリ存続中ウォッチャーを保持する managed state。
#[derive(Default)]
pub struct InboxWatcher(Mutex<Option<RecommendedWatcher>>);

/// inbox に `.json` が作られたら `organize:inbox` を emit する。
pub fn start_inbox_watcher(app: &AppHandle, state: &InboxWatcher) -> Result<(), String> {
    let dir = inbox_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let handle = app.clone();
    let mut w = RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            let relevant = matches!(
                ev.kind,
                notify::EventKind::Create(_) | notify::EventKind::Modify(_)
            ) && ev
                .paths
                .iter()
                .any(|p| p.extension().and_then(|e| e.to_str()) == Some("json"));
            if relevant {
                let _ = handle.emit("organize:inbox", ());
                // 案が届いたことに気づけるよう前面に出す（single-instance と同じ）
                if let Some(win) = handle.get_webview_window("main") {
                    let _ = win.unminimize();
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        },
        notify::Config::default(),
    )
    .map_err(|e| e.to_string())?;
    w.watch(&dir, RecursiveMode::NonRecursive)
        .map_err(|e| e.to_string())?;
    *state.0.lock().map_err(|e| e.to_string())? = Some(w);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::model::PlanSource;

    #[test]
    fn validate_rejects_plan_outside_allowed_folders() {
        let base = std::env::temp_dir().join(format!("shirube-organize-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let allowed = base.join("allowed");
        let other = base.join("other");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let ai = AiSettings { mcp_enabled: true, allowed_folders: vec![allowed.to_string_lossy().into_owned()], ..Default::default() };
        let plan = |root: &Path| OrganizePlan {
            id: "p".into(),
            version: 1,
            source: PlanSource::Mcp { client: "t".into() },
            root: root.to_string_lossy().into_owned(),
            request: String::new(),
            created_at: 0,
            root_fingerprint: String::new(),
            ops: vec![],
        };
        assert_eq!(
            validate_with_settings(&ai, plan(&other)).unwrap_err(),
            "このフォルダは許可されていません"
        );
        assert_eq!(
            validate_with_settings(&ai, plan(&base.join("missing"))).unwrap_err(),
            "このフォルダは許可されていません"
        );
        assert!(validate_with_settings(&ai, plan(&allowed)).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }
}
