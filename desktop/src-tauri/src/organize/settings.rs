//! AI 機能の設定（MCP 有効化と許可フォルダ）。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::organize::AI_SETTINGS_FILE as FILE_NAME;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiSettings {
    pub mcp_enabled: bool,
    pub allowed_folders: Vec<String>,
    /// ファイルの中身（テキスト・PDF）を AI に読ませてよいか。MCP の有効化とは別スイッチ。
    pub mcp_allow_content: bool,
    /// 組み込みローカル LLM で使うモデルの id（local_llm のカタログ）。未選択は None。
    pub local_model: Option<String>,
}

/// 無い・壊れている場合は既定値。
pub fn load_ai_settings_at(dir: &Path) -> AiSettings {
    std::fs::read_to_string(dir.join(FILE_NAME))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// ai.json の読み書き（読んで変えて書く一連の処理と、一時ファイル経由の書き込み）を直列にする。
/// 設定画面の保存・使用モデルの選択・ダウンロード後の自動選択・削除が同時に来ても互いの変更を消さない。
static AI_SETTINGS_LOCK: Mutex<()> = Mutex::new(());

fn settings_lock() -> MutexGuard<'static, ()> {
    AI_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 設定をそのまま書く（テスト用。本体は読んで変える `update_ai_settings_at` を使う）。
#[cfg(test)]
pub fn save_ai_settings_at(dir: &Path, s: &AiSettings) -> Result<(), String> {
    let _lock = settings_lock();
    write_ai_settings(dir, s)
}

/// 現在の設定を読み、`f` で変えて保存する（ロックを持ったまま）。`f` の戻り値を返す。
pub fn update_ai_settings_at<R>(dir: &Path, f: impl FnOnce(&mut AiSettings) -> R) -> Result<R, String> {
    let _lock = settings_lock();
    let mut s = load_ai_settings_at(dir);
    let r = f(&mut s);
    write_ai_settings(dir, &s)?;
    Ok(r)
}

fn write_ai_settings(dir: &Path, s: &AiSettings) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{FILE_NAME}.tmp"));
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir.join(FILE_NAME)).map_err(|e| e.to_string())
}

/// 設定画面（MCP の有効化・許可フォルダ・中身の読み取り）からの保存。`local_model` は
/// モデル管理（llm_set_active 等）だけが変えるので、渡された値は使わずディスク上の値を残す
/// （設定画面が古い値や `localModel` 無しで保存しても、選んだモデルが外れないように）。
pub fn save_ai_settings_keeping_local_model(dir: &Path, s: &AiSettings) -> Result<(), String> {
    update_ai_settings_at(dir, |cur| *cur = AiSettings { local_model: cur.local_model.take(), ..s.clone() })
}

/// 許可フォルダ外・存在しないフォルダのどちらにも同じ文言を返す（存在の有無を漏らさない）。
/// AI に返る文言なので英語。
fn not_allowed(folder: &str) -> String {
    format!(
        "folder is not in the allowed list: {folder} (call list_allowed_folders to see the folders the user allowed)"
    )
}

/// `\\?\C:\x` → `C:\x`、`\\?\UNC\srv\share` → `\\srv\share`。それ以外はそのまま。
/// Windows の canonicalize が返す拡張長パス表記では `/` 区切りや後続の結合が効かないため戻す。
pub fn simplify_verbatim(p: PathBuf) -> PathBuf {
    let Some(text) = p.to_str() else { return p };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        // `\\?\Volume{...}` などドライブ文字で始まらないものは戻せないので残す
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            PathBuf::from(rest)
        } else {
            p
        }
    } else {
        p
    }
}

fn canonical(folder: &str) -> Option<PathBuf> {
    std::fs::canonicalize(folder).ok().map(simplify_verbatim)
}

/// `folder` を canonicalize し、許可フォルダ（同じく canonicalize）のいずれかと
/// 一致する場合のみ、その正規化パス（拡張長パス表記は外す）を返す。
pub fn resolve_allowed(settings: &AiSettings, folder: &str) -> Result<PathBuf, String> {
    let target = canonical(folder).ok_or_else(|| not_allowed(folder))?;
    let allowed = settings
        .allowed_folders
        .iter()
        .filter_map(|f| canonical(f))
        .any(|f| f == target);
    if allowed {
        Ok(target)
    } else {
        Err(not_allowed(folder))
    }
}

/// 許可範囲外・存在しない・相対パスのどれにも返す文言（存在の有無を漏らさない）。AI 向けなので英語。
pub const OUTSIDE_ALLOWED: &str = "This path is not inside an allowed folder.";

/// `canonical`（正規化済み）が許可フォルダ（同じく正規化）と一致するか、その配下にあるか。
/// `Path::starts_with` は区画単位なので `Downloads2` は `Downloads` の配下にならない。
pub fn is_within_allowed(s: &AiSettings, canonical: &Path) -> bool {
    let roots = allowed_roots(s);
    roots.iter().any(|r| canonical.starts_with(r))
}

/// 正規化した許可フォルダ（存在しないもの・相対パスは除く）。多数のパスを判定するときに一度だけ求める。
pub fn allowed_roots(s: &AiSettings) -> Vec<PathBuf> {
    s.allowed_folders
        .iter()
        .filter(|f| Path::new(f).is_absolute())
        .filter_map(|f| canonical(f))
        .collect()
}

/// `path` を正規化し（symlink・`..` を解く）、許可フォルダと一致するかその配下なら正規化パスを返す。
/// 調べる道具はすべてこれを通す。`resolve_allowed`（完全一致）はフェーズ2の整理用でそのまま残す。
pub fn resolve_within_allowed(s: &AiSettings, path: &str) -> Result<PathBuf, String> {
    if !Path::new(path).is_absolute() {
        return Err(OUTSIDE_ALLOWED.to_string());
    }
    match canonical(path) {
        Some(c) if is_within_allowed(s, &c) => Ok(c),
        _ => Err(OUTSIDE_ALLOWED.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-organize-settings-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).unwrap();
            TempDir(base)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn settings_default_and_roundtrip() {
        let t = TempDir::new("rt");
        assert_eq!(load_ai_settings_at(&t.0), AiSettings::default());
        assert!(!load_ai_settings_at(&t.0).mcp_enabled);
        let s = AiSettings {
            mcp_enabled: true,
            allowed_folders: vec!["/a".into(), "/b".into()],
            mcp_allow_content: true,
            local_model: Some("gpt-oss-20b".into()),
        };
        save_ai_settings_at(&t.0, &s).unwrap();
        assert_eq!(load_ai_settings_at(&t.0), s);
        std::fs::write(t.0.join(FILE_NAME), "{broken").unwrap();
        assert_eq!(load_ai_settings_at(&t.0), AiSettings::default());
    }

    #[test]
    fn concurrent_updates_do_not_lose_changes() {
        let t = TempDir::new("concurrent");
        std::thread::scope(|scope| {
            for i in 0..8 {
                let dir = &t.0;
                scope.spawn(move || {
                    for j in 0..10 {
                        update_ai_settings_at(dir, |s| s.allowed_folders.push(format!("/{i}/{j}"))).unwrap();
                    }
                });
            }
        });
        assert_eq!(load_ai_settings_at(&t.0).allowed_folders.len(), 80);
        assert_eq!(update_ai_settings_at(&t.0, |s| s.allowed_folders.len()).unwrap(), 80);
    }

    #[test]
    fn saving_from_the_settings_screen_keeps_the_local_model() {
        let t = TempDir::new("keep-model");
        let chosen = AiSettings { local_model: Some("gpt-oss-20b".into()), ..Default::default() };
        save_ai_settings_at(&t.0, &chosen).unwrap();
        // 設定画面は localModel を知らない（古い値 / null）まま保存する
        let stale = AiSettings { mcp_enabled: true, allowed_folders: vec!["/a".into()], ..Default::default() };
        save_ai_settings_keeping_local_model(&t.0, &stale).unwrap();
        let saved = load_ai_settings_at(&t.0);
        assert_eq!(saved.local_model.as_deref(), Some("gpt-oss-20b"));
        assert!(saved.mcp_enabled);
        assert_eq!(saved.allowed_folders, vec!["/a".to_string()]);
        // 渡された local_model も無視する（変えるのはモデル管理だけ）
        let other = AiSettings { local_model: Some("x".into()), ..Default::default() };
        save_ai_settings_keeping_local_model(&t.0, &other).unwrap();
        assert_eq!(load_ai_settings_at(&t.0).local_model.as_deref(), Some("gpt-oss-20b"));
    }

    #[test]
    fn resolve_allowed_rejects_other_and_symlink_escape() {
        let t = TempDir::new("resolve");
        let allowed = t.0.join("allowed");
        let other = t.0.join("other");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let s = AiSettings {
            mcp_enabled: true,
            allowed_folders: vec![allowed.to_string_lossy().into_owned()],
            ..Default::default()
        };
        assert!(resolve_allowed(&s, allowed.to_str().unwrap()).is_ok());
        let other_err = resolve_allowed(&s, other.to_str().unwrap()).unwrap_err();
        let missing = t.0.join("missing");
        let missing_err = resolve_allowed(&s, missing.to_str().unwrap()).unwrap_err();
        // 存在しないフォルダと許可外フォルダは同じ文言（パス部分以外）
        assert_eq!(
            other_err.replace(other.to_str().unwrap(), "<p>"),
            missing_err.replace(missing.to_str().unwrap(), "<p>")
        );
        assert!(other_err.contains("not in the allowed list"));
        // 許可外の親や兄弟へ ".." で抜けるパスは canonicalize 後に不一致
        let escape = allowed.join("..").join("other");
        assert!(resolve_allowed(&s, escape.to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            // 許可フォルダへの symlink は canonicalize で一致するので Ok
            let link = t.0.join("link-to-allowed");
            std::os::unix::fs::symlink(&allowed, &link).unwrap();
            assert!(resolve_allowed(&s, link.to_str().unwrap()).is_ok());
            // 許可外フォルダへの symlink は Err
            let bad = t.0.join("link-to-other");
            std::os::unix::fs::symlink(&other, &bad).unwrap();
            assert!(resolve_allowed(&s, bad.to_str().unwrap()).is_err());
        }
    }

    #[test]
    fn simplify_verbatim_strips_prefixes() {
        let f = |s: &str| simplify_verbatim(PathBuf::from(s)).to_string_lossy().into_owned();
        assert_eq!(f(r"\\?\C:\Users\a"), r"C:\Users\a");
        assert_eq!(f(r"\\?\UNC\srv\share\x"), r"\\srv\share\x");
        assert_eq!(f(r"\\?\Volume{abc}\x"), r"\\?\Volume{abc}\x");
        assert_eq!(f("/home/a"), "/home/a");
        assert_eq!(f(r"C:\x"), r"C:\x");
    }
}
