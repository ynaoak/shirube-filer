use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::Emitter;
use std::time::UNIX_EPOCH;
use jwalk::WalkDir as JWalkDir;

/// キャンセルされた走査が返すエラー。フロントはこれを「失敗」ではなく
/// 「破棄された結果」として扱う（トーストを出さない）。
pub const SCAN_CANCELLED: &str = "走査をキャンセルしました";

/// 長時間かかる走査（フォルダサイズ計算・再帰検索・grep・ディスク使用量）の
/// キャンセル状態。
///
/// これらは 1 フォルダに何十個も同時に投げられる（例: 一覧のフォルダサイズ計算は
/// フォルダの数だけ get_dir_size を並行実行する）。中断できないと、別パスへ
/// 移動しても裏で走り続けてディスク I/O とスレッドを占有し、移動先の読み込みが
/// いつまでも始まらない。
///
/// フロントは「どこから始めた走査か」を表すトークン（ペイン ID + 連番など）を
/// 渡し、移動・キャンセル時に cancel_scan(token) でまとめて止める。
#[derive(Default, Clone)]
pub struct ScanState {
    inner: Arc<ScanStateInner>,
}

#[derive(Default)]
struct ScanStateInner {
    /// token → [(登録 ID, キャンセルフラグ)]
    map: Mutex<HashMap<String, Vec<(u64, Arc<AtomicBool>)>>>,
    next_id: AtomicU64,
}

/// 走査 1 件の登録。drop 時に自動で登録解除する。
pub struct ScanGuard {
    state: ScanState,
    entry: Option<(String, u64)>,
    flag: Arc<AtomicBool>,
}

impl ScanGuard {
    /// キャンセル済みなら true。走査ループの中で定期的に確認する。
    pub fn cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        let Some((token, id)) = self.entry.take() else { return };
        let mut map = match self.state.inner.map.lock() {
            Ok(g) => g,
            // poison しても以降の走査が登録できなくならないよう継続する
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(list) = map.get_mut(&token) {
            list.retain(|(entry_id, _)| *entry_id != id);
            if list.is_empty() {
                map.remove(&token);
            }
        }
    }
}

impl ScanState {
    /// 走査を登録してガードを返す。token が None の場合はキャンセル対象にならない
    /// （トークンを渡さない既存の呼び出しはこれまでどおり動く）。
    pub fn begin(&self, token: Option<String>) -> ScanGuard {
        let flag = Arc::new(AtomicBool::new(false));
        let entry = token.map(|token| {
            let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
            let mut map = match self.inner.map.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            map.entry(token.clone()).or_default().push((id, flag.clone()));
            (token, id)
        });
        ScanGuard {
            state: self.clone(),
            entry,
            flag,
        }
    }

    fn cancel(&self, token: &str) {
        let map = match self.inner.map.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(list) = map.get(token) {
            for (_, flag) in list {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// 指定トークンで開始された走査をすべて中断する。
/// 走っていなければ何もしない（呼び出し側は結果を待たなくてよい）。
#[tauri::command]
pub fn cancel_scan(state: tauri::State<'_, ScanState>, token: String) {
    state.cancel(&token);
}

fn validate_path(path: &str) -> Result<(), String> {
    if path.contains('\0') {
        return Err("パスにNULLバイトは使用できません".to_string());
    }
    if !Path::new(path).is_absolute() {
        return Err(format!("絶対パスを指定してください: {}", path));
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_hidden: bool,
    pub size: u64,
    pub modified: Option<u64>,
    pub extension: Option<String>,
    /// 作成日時（UNIX 秒）。取得できない FS・仮想パスでは None
    pub created: Option<u64>,
    /// Unix のパーミッション文字列（例: "rwxr-xr-x"）。Windows・仮想パスでは None
    pub permissions: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMetadata {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_hidden: bool,
    pub readonly: bool,
    pub size: u64,
    pub created: Option<u64>,
    pub modified: Option<u64>,
    pub accessed: Option<u64>,
    pub symlink_target: Option<String>,
    /// Unix permissions string e.g. "rwxr-xr-x" (None on Windows)
    pub permissions: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadDirResult {
    pub path: String,
    pub entries: Vec<FileEntry>,
}

// ディレクトリ一覧の取得。
//
// 実処理は spawn_blocking へ逃がす。`#[tauri::command(async)]` の同期関数は
// tokio のワーカースレッド上で走るため、応答しないパス（macOS のネットワーク
// ボリューム、スリープ中の外付けディスク、TCC の許可ダイアログ待ちなど）で
// read_dir がブロックすると、ワーカーを 1 本ずつ食い潰す。ワーカーが尽きると
// 後続の IPC コマンドが一切処理されなくなり、「移動をやめて別パスへ行く」ことも
// できなくなる。ブロッキング専用プールなら他のコマンドを巻き込まない。
#[tauri::command]
pub async fn read_dir(path: String) -> Result<ReadDirResult, String> {
    tokio::task::spawn_blocking(move || read_dir_blocking(path))
        .await
        .map_err(|e| e.to_string())?
}

/// メタデータ（取得できた場合）から `FileEntry` を組み立てる。
/// `std::fs::DirEntry` に依存しないので、通常経路とハンドル列挙のフォールバックの両方で使う。
fn build_file_entry(
    name: String,
    full_path: &Path,
    file_type: Option<std::fs::FileType>,
    metadata: Option<std::fs::Metadata>,
) -> FileEntry {
    let is_dir = file_type.as_ref().map(|t| t.is_dir()).unwrap_or(false);
    let is_symlink = file_type.as_ref().map(|t| t.is_symlink()).unwrap_or(false);
    let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified = metadata.as_ref().and_then(|m| {
        m.modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
    });
    let created = metadata.as_ref().and_then(|m| {
        m.created()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
    });
    let permissions = metadata.as_ref().and_then(permissions_string);
    let extension = Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().to_string());
    let is_hidden = is_hidden_by_metadata(&name, metadata.as_ref());

    FileEntry {
        path: full_path.to_string_lossy().to_string(),
        name,
        is_dir,
        is_symlink,
        is_hidden,
        size,
        modified,
        extension,
        created,
        permissions,
    }
}

/// 名前とメタデータから隠しファイル判定を行う（`is_hidden_entry` と同じ規則）。
fn is_hidden_by_metadata(name: &str, metadata: Option<&std::fs::Metadata>) -> bool {
    #[cfg(not(windows))]
    {
        let _ = metadata;
        name.starts_with('.')
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        match metadata {
            Some(meta) => meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0,
            None => name.starts_with('.'),
        }
    }
}

/// Windows 限定のフォールバック列挙。
///
/// Rust 標準の `fs::read_dir` は `FindFirstFileExW` が ERROR_FILE_NOT_FOUND を返すと
/// エラーにせず空のイテレータを返す（rust-lang/rust#120040）。WSL の 9P リダイレクタ
/// （\\wsl.localhost\...）は中身のあるフォルダでもこれを返すことがあり、一覧が空になる。
/// そこでディレクトリハンドルを開き、GetFileInformationByHandleEx で名前だけを列挙し直す。
#[cfg(windows)]
fn read_dir_names_by_handle(dir: &Path) -> std::io::Result<Vec<String>> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FileFullDirectoryInfo, FileFullDirectoryRestartInfo,
        GetFileInformationByHandleEx, FILE_ACCESS_RIGHTS, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let access: FILE_ACCESS_RIGHTS = FILE_LIST_DIRECTORY;
    // SAFETY: wide は NUL 終端済みで、呼び出しの間だけ生存する。
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            access.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| std::io::Error::other(e.to_string()))?;

    // FILE_FULL_DIR_INFO は 8 バイト境界を要求するため u64 の配列で確保する。
    let mut buf = vec![0u64; 64 * 1024 / 8];
    let buf_bytes = (buf.len() * 8) as u32;
    let mut names = Vec::new();
    let mut restart = true;
    let result = loop {
        let class = if restart {
            FileFullDirectoryRestartInfo
        } else {
            FileFullDirectoryInfo
        };
        restart = false;
        // SAFETY: buf は buf_bytes バイトの有効なバッファ。
        let res = unsafe {
            GetFileInformationByHandleEx(handle, class, buf.as_mut_ptr() as *mut _, buf_bytes)
        };
        if let Err(e) = res {
            // 列挙の終端は ERROR_NO_MORE_FILES で通知される。
            if e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                break Ok(());
            }
            break Err(std::io::Error::other(e.to_string()));
        }
        let base = buf.as_ptr() as *const u8;
        let mut offset = 0usize;
        loop {
            // SAFETY: カーネルが書き込んだレコード列を NextEntryOffset で辿る。
            // FileName は可変長なので、構造体のフィールド経由ではなく生ポインタで読む。
            unsafe {
                let rec = base.add(offset) as *const FILE_FULL_DIR_INFO;
                let name_len = (*rec).FileNameLength as usize / 2;
                let name_ptr = std::ptr::addr_of!((*rec).FileName) as *const u16;
                let name_u16 = std::slice::from_raw_parts(name_ptr, name_len);
                let name = String::from_utf16_lossy(name_u16);
                if name != "." && name != ".." {
                    names.push(name);
                }
                let next = (*rec).NextEntryOffset as usize;
                if next == 0 {
                    break;
                }
                offset += next;
            }
        }
    };
    // SAFETY: handle は CreateFileW が返した有効なハンドル。
    unsafe {
        let _ = CloseHandle(handle);
    }
    result.map(|_| names)
}

/// 通常経路（`std::fs::read_dir`）が空を返したときの再列挙（Windows のみ）。
#[cfg(windows)]
fn read_dir_fallback_entries(dir_path: &Path) -> Vec<FileEntry> {
    let names = match read_dir_names_by_handle(dir_path) {
        Ok(n) => n,
        Err(_) => return Vec::new(),
    };
    names
        .into_par_iter()
        .map(|name| {
            let full = dir_path.join(&name);
            let sym = std::fs::symlink_metadata(&full).ok();
            let file_type = sym.as_ref().map(|m| m.file_type());
            // DirEntry::metadata() 相当（シンボリックリンクは追跡せずリンク自体）。
            // 取れなければ追跡して再取得する。
            let metadata = sym.or_else(|| std::fs::metadata(&full).ok());
            build_file_entry(name, &full, file_type, metadata)
        })
        .collect()
}

fn read_dir_blocking(path: String) -> Result<ReadDirResult, String> {
    // MTP（スマホ等ポータブルデバイス）の仮想パスは WPD 経由で列挙する。
    if crate::mtp_commands::is_mtp_path(&path) {
        return crate::mtp_commands::read_dir(&path);
    }
    // アーカイブ（zip / tar 系 / 7z）の中身は archive:// 仮想パスで列挙する。
    if crate::archive_commands::is_archive_path(&path) {
        return crate::archive_commands::read_dir_virtual(&path);
    }
    let dir_path = if path.is_empty() {
        home_dir().ok_or("Could not determine home directory")?
    } else {
        PathBuf::from(&path)
    };

    // ディレクトリエントリをまず収集（イテレータはシリアルで消費する必要がある）。
    // 個々のエントリのエラーは無視して列挙を続ける。
    let raw_entries: Vec<std::fs::DirEntry> = std::fs::read_dir(&dir_path)
        .map_err(|e| e.to_string())?
        .filter_map(|res| res.ok())
        .collect();

    // メタデータ取得を rayon で並列化（syscall を並列実行）
    let mut entries: Vec<FileEntry> = raw_entries
        .into_par_iter()
        .map(|entry| {
            let metadata = entry.metadata().ok();
            let file_type = entry.file_type().ok();
            let name = entry.file_name().to_string_lossy().to_string();
            build_file_entry(name, &entry.path(), file_type, metadata)
        })
        .collect();

    // Windows: 標準ライブラリは ERROR_FILE_NOT_FOUND を空一覧として握りつぶすため、
    // WSL（\\wsl.localhost）などで中身があっても 0 件になることがある。
    // 0 件のときだけハンドル経由で再列挙する。
    #[cfg(windows)]
    if entries.is_empty() {
        entries = read_dir_fallback_entries(&dir_path);
    }

    // それでも 0 件なら、パスの誤りやアクセス不可を黙って空表示にしないよう確認する。
    if entries.is_empty() {
        let meta = std::fs::metadata(&dir_path).map_err(|e| e.to_string())?;
        if !meta.is_dir() {
            return Err(format!("フォルダではありません: {}", path));
        }
    }

    // ディレクトリ優先でソート
    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    Ok(ReadDirResult {
        path: dir_path.to_string_lossy().to_string(),
        entries,
    })
}

#[tauri::command]
pub fn get_home_dir() -> Result<String, String> {
    home_dir()
        .map(|p| p.to_string_lossy().to_string())
        .ok_or("Could not determine home directory".to_string())
}

#[tauri::command]
pub fn get_parent_dir(path: String) -> Option<String> {
    Path::new(&path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
}

/// Determine whether a directory entry should be considered hidden.
pub(crate) fn is_hidden_entry(name: &str, entry: &std::fs::DirEntry) -> bool {
    // Unix: any file whose name starts with '.'
    #[cfg(not(windows))]
    {
        let _ = entry;
        name.starts_with('.')
    }
    // Windows: FILE_ATTRIBUTE_HIDDEN (0x2)
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(meta) = entry.metadata() {
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
        } else {
            name.starts_with('.')
        }
    }
}

#[tauri::command(async)]
pub fn get_file_metadata(path: String) -> Result<FileMetadata, String> {
    // archive:// 仮想パスはアーカイブの一覧（キャッシュ）から返す。
    if crate::archive_commands::is_archive_path(&path) {
        return crate::archive_commands::entry_metadata(&path);
    }
    let p = Path::new(&path);
    // Use symlink_metadata so we report on the link itself, not its target.
    let meta = std::fs::symlink_metadata(p).map_err(|e| e.to_string())?;
    let file_type = meta.file_type();

    let ts = |t: std::io::Result<std::time::SystemTime>| -> Option<u64> {
        t.ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
    };

    let symlink_target = if file_type.is_symlink() {
        std::fs::read_link(p)
            .ok()
            .map(|t| t.to_string_lossy().to_string())
    } else {
        None
    };

    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    let permissions = permissions_string(&meta);

    let is_hidden = {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
        }
        #[cfg(not(windows))]
        {
            name.starts_with('.')
        }
    };

    Ok(FileMetadata {
        path: p.to_string_lossy().to_string(),
        name,
        is_dir: file_type.is_dir(),
        is_symlink: file_type.is_symlink(),
        is_hidden,
        readonly: meta.permissions().readonly(),
        size: meta.len(),
        created: ts(meta.created()),
        modified: ts(meta.modified()),
        accessed: ts(meta.accessed()),
        symlink_target,
        permissions,
    })
}

/// メタデータからパーミッション文字列（例: "rwxr-xr-x"）を作る。Unix 以外では None。
#[cfg(unix)]
fn permissions_string(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    Some(unix_mode_string(meta.permissions().mode()))
}

#[cfg(not(unix))]
fn permissions_string(_meta: &std::fs::Metadata) -> Option<String> {
    None
}

#[cfg(unix)]
fn unix_mode_string(mode: u32) -> String {
    let bits = [
        (0o400, 'r'), (0o200, 'w'), (0o100, 'x'),
        (0o040, 'r'), (0o020, 'w'), (0o010, 'x'),
        (0o004, 'r'), (0o002, 'w'), (0o001, 'x'),
    ];
    bits.iter()
        .map(|(mask, c)| if mode & mask != 0 { *c } else { '-' })
        .collect()
}

const SEARCH_EXCLUDE_DIRS: &[&str] = &["node_modules", ".git", "target", ".cache", "__pycache__"];

#[tauri::command]
pub async fn search_files(
    state: tauri::State<'_, ScanState>,
    root: String,
    query: String,
    max_results: usize,
    scan_token: Option<String>,
) -> Result<Vec<FileEntry>, String> {
    validate_path(&root)?;
    let scans = state.inner().clone();
    tokio::task::spawn_blocking(move || {
        search_files_blocking(&scans, scan_token, root, query, max_results)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn search_files_blocking(
    scans: &ScanState,
    scan_token: Option<String>,
    root: String,
    query: String,
    max_results: usize,
) -> Result<Vec<FileEntry>, String> {
    let guard = scans.begin(scan_token);
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Ok(vec![]);
    }
    let max = if max_results == 0 { 200 } else { max_results };
    let mut results = Vec::new();

    let walker = JWalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .process_read_dir(|_depth, _path, _state, children| {
            children.retain(|res| {
                res.as_ref()
                    .map(|e| {
                        if e.file_type().is_dir() {
                            let name = e.file_name.to_string_lossy();
                            !SEARCH_EXCLUDE_DIRS.contains(&&*name)
                        } else {
                            true
                        }
                    })
                    .unwrap_or(true)
            });
        });
    for entry in walker {
        if results.len() >= max {
            break;
        }
        if guard.cancelled() {
            return Err(SCAN_CANCELLED.to_string());
        }
        let e = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        // Skip the root itself
        if e.depth() == 0 {
            continue;
        }
        let name = e.file_name.to_string_lossy().to_string();
        if !name.to_lowercase().contains(&q) {
            continue;
        }
        let path_str = e.path().to_string_lossy().to_string();
        let meta = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let extension = e.path().extension().map(|x| x.to_string_lossy().to_string());
        let is_hidden = {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
                meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
            }
            #[cfg(not(windows))]
            {
                name.starts_with('.')
            }
        };
        results.push(FileEntry {
            name,
            path: path_str,
            is_dir: meta.is_dir(),
            is_symlink: meta.is_symlink(),
            is_hidden,
            size: if meta.is_file() { meta.len() } else { 0 },
            modified,
            extension,
            created: None,
            permissions: None,
        });
    }

    Ok(results)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepMatch {
    pub path: String,
    pub line_number: usize,
    pub line: String,
}

#[tauri::command]
pub async fn grep_files(
    state: tauri::State<'_, ScanState>,
    root: String,
    pattern: String,
    max_results: usize,
    scan_token: Option<String>,
) -> Result<Vec<GrepMatch>, String> {
    validate_path(&root)?;
    let scans = state.inner().clone();
    tokio::task::spawn_blocking(move || {
        let guard = scans.begin(scan_token);
        grep_core(Path::new(&root), &pattern, max_results, &|| guard.cancelled())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// grep の本体（Tauri 非依存）。大小無視の部分一致、`max == 0` は 200 件。
/// `cancelled` が true を返したら `SCAN_CANCELLED` で打ち切る。
pub fn grep_core(
    root: &Path,
    pattern: &str,
    max: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<GrepMatch>, String> {
    grep_core_skipping(root, pattern, max, cancelled, &|_| false)
}

/// `grep_core` と同じだが、`skip_name` が true を返す名前のファイル・フォルダ（配下ごと）を探さない。
pub fn grep_core_skipping(
    root: &Path,
    pattern: &str,
    max: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    skip_name: &(dyn Fn(&str) -> bool + Sync),
) -> Result<Vec<GrepMatch>, String> {
    use std::io::{BufRead, BufReader};

    let pat = pattern.trim().to_lowercase();
    if pat.is_empty() {
        return Ok(vec![]);
    }
    let max = if max == 0 { 200 } else { max };
    let mut results = Vec::new();

    // Text file extensions to search
    const TEXT_EXTS: &[&str] = &[
        "txt", "md", "rs", "ts", "tsx", "js", "jsx", "py", "go", "java", "c", "cpp", "h",
        "css", "scss", "html", "json", "yaml", "yml", "toml", "sh", "bat", "ini", "conf",
        "xml", "svg", "vue", "rb", "php", "swift", "kt", "cs",
    ];

    // Phase 1: collect candidate text files (jwalk-parallel enumeration).
    let mut files: Vec<PathBuf> = Vec::new();
    let walker = JWalkDir::new(&root)
        .skip_hidden(false)
        .follow_links(false)
        .process_read_dir(|_depth, _path, _state, children| {
            children.retain(|res| {
                res.as_ref()
                    .map(|e| {
                        if e.file_type().is_dir() {
                            let name = e.file_name.to_string_lossy();
                            !SEARCH_EXCLUDE_DIRS.contains(&&*name)
                        } else {
                            true
                        }
                    })
                    .unwrap_or(true)
            });
        });
    for entry in walker.into_iter().flatten() {
        if cancelled() {
            return Err(SCAN_CANCELLED.to_string());
        }
        if entry.file_type().is_dir() || entry.depth() == 0 {
            continue;
        }
        let path = entry.path();
        if path
            .strip_prefix(root)
            .map(|rel| rel.components().any(|c| skip_name(&c.as_os_str().to_string_lossy())))
            .unwrap_or(true)
        {
            continue;
        }
        let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase());
        if !TEXT_EXTS.contains(&ext.as_deref().unwrap_or("")) {
            continue;
        }
        // Skip large files (>1MB)
        if let Ok(m) = entry.metadata() {
            if m.len() > 1_000_000 {
                continue;
            }
        }
        files.push(path);
    }

    // Phase 2: grep each file in parallel; file order is preserved in output.
    let per_file: Vec<Vec<GrepMatch>> = files
        .par_iter()
        .map(|path| {
            let mut local = Vec::new();
            if cancelled() {
                return local;
            }
            if let Ok(file) = std::fs::File::open(path) {
                let reader = BufReader::new(file);
                for (i, line) in reader.lines().enumerate() {
                    let line = match line {
                        Ok(l) => l,
                        Err(_) => break,
                    };
                    if line.to_lowercase().contains(&pat) {
                        local.push(GrepMatch {
                            path: path.to_string_lossy().to_string(),
                            line_number: i + 1,
                            line: line.chars().take(200).collect(),
                        });
                    }
                }
            }
            local
        })
        .collect();

    if cancelled() {
        return Err(SCAN_CANCELLED.to_string());
    }

    'outer: for matches in per_file {
        for m in matches {
            results.push(m);
            if results.len() >= max {
                break 'outer;
            }
        }
    }
    Ok(results)
}

/// Recursively sum file sizes under a directory. Skips symlinks and unreadable entries.
///
/// 一覧のフォルダサイズ表示はフォルダの数だけこのコマンドを同時に投げるため、
/// ブロッキングプールで実行し（tokio のワーカーを食い潰さない）、scan_token で
/// 中断できるようにしている。
#[tauri::command]
pub async fn get_dir_size(
    state: tauri::State<'_, ScanState>,
    path: String,
    scan_token: Option<String>,
) -> Result<u64, String> {
    validate_path(&path)?;
    let scans = state.inner().clone();
    tokio::task::spawn_blocking(move || get_dir_size_blocking(&scans, scan_token, path))
        .await
        .map_err(|e| e.to_string())?
}

fn get_dir_size_blocking(
    scans: &ScanState,
    scan_token: Option<String>,
    path: String,
) -> Result<u64, String> {
    let root = Path::new(&path);
    if !root.is_dir() {
        return Err(format!("ディレクトリではありません: {}", path));
    }
    let guard = scans.begin(scan_token);
    let mut total: u64 = 0;
    for entry in JWalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if guard.cancelled() {
            return Err(SCAN_CANCELLED.to_string());
        }
        if entry.file_type().is_file() {
            total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
    Ok(total)
}

/// List immediate children of a directory with their total sizes (for treemap).
#[derive(Serialize)]
pub struct DiskEntry {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
}

#[tauri::command]
pub async fn get_disk_usage(
    state: tauri::State<'_, ScanState>,
    path: String,
    scan_token: Option<String>,
) -> Result<Vec<DiskEntry>, String> {
    validate_path(&path)?;
    let scans = state.inner().clone();
    tokio::task::spawn_blocking(move || {
        let dir_path = Path::new(&path);
        if !dir_path.is_dir() {
            return Err(format!("ディレクトリではありません: {path}"));
        }
        let guard = scans.begin(scan_token);
        disk_usage_core(dir_path, &|| guard.cancelled())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 直下の子とその再帰サイズを大きい順に返す（Tauri 非依存）。
pub fn disk_usage_core(
    dir_path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<DiskEntry>, String> {
    if !dir_path.is_dir() {
        return Err(format!("ディレクトリではありません: {}", dir_path.display()));
    }
    let read = std::fs::read_dir(dir_path).map_err(|e| e.to_string())?;
    let mut entries: Vec<DiskEntry> = Vec::new();
    for entry in read.flatten() {
        if cancelled() {
            return Err(SCAN_CANCELLED.to_string());
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        let size = if is_dir {
            let mut sum: u64 = 0;
            for e in JWalkDir::new(entry.path())
                .skip_hidden(false)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                if cancelled() {
                    return Err(SCAN_CANCELLED.to_string());
                }
                if e.file_type().is_file() {
                    sum = sum.saturating_add(e.metadata().map(|m| m.len()).unwrap_or(0));
                }
            }
            sum
        } else {
            meta.len()
        };
        entries.push(DiskEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path().to_string_lossy().into_owned(),
            size,
            is_dir,
        });
    }
    entries.sort_by(|a, b| b.size.cmp(&a.size));
    Ok(entries)
}

/// Compare two directories recursively by name + size.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompareDirEntry {
    pub relative_path: String,
    pub status: String, // "identical" | "modified" | "left_only" | "right_only"
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
    pub left_modified: Option<u64>,
    pub right_modified: Option<u64>,
    pub is_dir: bool,
}

#[tauri::command]
pub async fn compare_dirs(
    window: tauri::Window,
    left: String,
    right: String,
) -> Result<Vec<CompareDirEntry>, String> {
    validate_path(&left)?;
    validate_path(&right)?;

    tokio::task::spawn_blocking(move || {
        compare_dirs_core(Path::new(&left), Path::new(&right), &|done, total| {
            let _ = window.emit(
                "compare-progress",
                serde_json::json!({ "done": done, "total": total }),
            );
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 2 つのディレクトリを相対パス・サイズ・更新時刻で再帰比較する（Tauri 非依存）。
/// `on_progress(done, total)` は 500 件ごとに呼ばれる。
pub fn compare_dirs_core(
    left: &Path,
    right: &Path,
    on_progress: &dyn Fn(usize, usize),
) -> Result<Vec<CompareDirEntry>, String> {
    use std::collections::HashMap;

    fn collect(base: &Path) -> HashMap<String, (u64, u64, bool)> {
        let mut map = HashMap::new();
        let walker = JWalkDir::new(base).skip_hidden(false).follow_links(false).into_iter();
        for entry in walker.filter_map(|e| e.ok()) {
            if let Ok(meta) = entry.metadata() {
                let rel = entry.path()
                    .strip_prefix(base)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                if rel.is_empty() { continue; }
                let mtime = meta.modified().ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let is_dir = meta.is_dir();
                let size = if is_dir { 0 } else { meta.len() };
                map.insert(rel, (size, mtime, is_dir));
            }
        }
        map
    }

    // Scan both directories in parallel
    let (left_map, right_map) = rayon::join(|| collect(left), || collect(right));

    let mut all_keys: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    all_keys.extend(left_map.keys().cloned());
    all_keys.extend(right_map.keys().cloned());

    let total = all_keys.len();
    let mut results = Vec::with_capacity(total);
    let mut done = 0usize;

    for key in all_keys {
        let l = left_map.get(&key);
        let r = right_map.get(&key);
        let status = match (l, r) {
            (Some(l), Some(r)) => if l.0 == r.0 && l.1 == r.1 { "identical" } else { "modified" },
            (Some(_), None) => "left_only",
            (None, Some(_)) => "right_only",
            (None, None) => continue,
        };
        results.push(CompareDirEntry {
            relative_path: key,
            status: status.to_string(),
            left_size: l.map(|v| v.0),
            right_size: r.map(|v| v.0),
            left_modified: l.map(|v| v.1),
            right_modified: r.map(|v| v.1),
            is_dir: l.map(|v| v.2).or_else(|| r.map(|v| v.2)).unwrap_or(false),
        });
        done += 1;
        // Report progress every 500 entries
        if done % 500 == 0 {
            on_progress(done, total);
        }
    }
    Ok(results)
}

/// Set or clear the read-only flag on a file/directory.
#[tauri::command(async)]
pub fn set_file_readonly(path: String, readonly: bool) -> Result<(), String> {
    validate_path(&path)?;
    let p = Path::new(&path);
    let meta = std::fs::metadata(p).map_err(|e| e.to_string())?;
    let mut perms = meta.permissions();
    perms.set_readonly(readonly);
    std::fs::set_permissions(p, perms).map_err(|e| e.to_string())
}

/// Toggle FILE_ATTRIBUTE_HIDDEN on Windows. No-op on non-Windows.
/// attrib コマンドの終了を待つためバックグラウンド実行にする。
#[tauri::command(async)]
pub fn set_file_hidden(path: String, hidden: bool) -> Result<(), String> {
    validate_path(&path)?;
    #[cfg(windows)]
    {
        let flag = if hidden { "+H" } else { "-H" };
        let status = std::process::Command::new("attrib")
            .arg(flag)
            .arg(&path)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("attrib コマンドが失敗しました ({})", path));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, hidden); // hidden attribute not applicable on Unix
    }
    Ok(())
}

/// Calculate MD5 and SHA256 checksums for a file.
#[tauri::command(async)]
pub fn get_checksum(path: String) -> Result<(String, String), String> {
    validate_path(&path)?;
    use md5::{Md5, Digest as _};
    use sha2::Sha256;
    use std::io::Read;

    let mut file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let mut md5 = Md5::new();
    let mut sha256 = Sha256::new();
    let mut buf = vec![0u8; 65536];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        md5.update(&buf[..n]);
        sha256.update(&buf[..n]);
    }
    let md5_hex = format!("{:x}", md5.finalize());
    let sha256_hex = format!("{:x}", sha256.finalize());
    Ok((md5_hex, sha256_hex))
}

/// Find duplicate files in given directories by size then MD5 hash.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    pub hash: String,
    pub size: u64,
    pub paths: Vec<String>,
}

#[tauri::command(async)]
pub fn find_duplicates(dirs: Vec<String>) -> Result<Vec<DuplicateGroup>, String> {
    for dir in &dirs { validate_path(dir)?; }
    use md5::{Md5, Digest as Md5Digest};
    use std::collections::HashMap;
    use std::io::Read;

    // Collect all files with their sizes
    let mut size_map: HashMap<u64, Vec<String>> = HashMap::new();
    for dir in &dirs {
        for entry in JWalkDir::new(dir).skip_hidden(false).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() { continue; }
            let meta = match entry.metadata() { Ok(m) => m, Err(_) => continue };
            let size = meta.len();
            if size == 0 { continue; }
            size_map.entry(size).or_default().push(entry.path().to_string_lossy().into_owned());
        }
    }

    // For sizes with multiple files, compute MD5 hash
    let mut hash_map: HashMap<String, Vec<String>> = HashMap::new();
    for (size, paths) in size_map {
        if paths.len() < 2 { continue; }
        for path in paths {
            let hash = (|| -> Option<String> {
                let mut file = std::fs::File::open(&path).ok()?;
                let mut hasher = Md5::new();
                let mut buf = vec![0u8; 65536];
                loop {
                    let n = file.read(&mut buf).ok()?;
                    if n == 0 { break; }
                    hasher.update(&buf[..n]);
                }
                let key = format!("{size}:{:x}", hasher.finalize());
                Some(key)
            })();
            if let Some(h) = hash {
                hash_map.entry(h).or_default().push(path);
            }
        }
    }

    let mut groups: Vec<DuplicateGroup> = hash_map
        .into_iter()
        .filter(|(_, paths)| paths.len() >= 2)
        .map(|(key, paths)| {
            let size: u64 = key.split(':').next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let hash = key.split(':').nth(1).unwrap_or("").to_string();
            DuplicateGroup { hash, size, paths }
        })
        .collect();
    groups.sort_by(|a, b| b.size.cmp(&a.size));
    Ok(groups)
}

/// Information about a mounted drive / volume.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeInfo {
    /// Mount point path (e.g., "C:\\" on Windows, "/" on Unix)
    pub path: String,
    /// Volume label or name (e.g., "Windows", "Macintosh HD")
    pub label: String,
    /// Total capacity in bytes (0 if unavailable)
    pub total_bytes: u64,
    /// Free / available bytes (0 if unavailable)
    pub free_bytes: u64,
    /// "fixed" | "removable" | "unknown" | "wsl"
    pub kind: String,
}

#[tauri::command(async)]
pub fn list_volumes() -> Vec<VolumeInfo> {
    use sysinfo::{Disks, DiskKind};
    let disks = Disks::new_with_refreshed_list();
    let mut result: Vec<VolumeInfo> = disks
        .list()
        .iter()
        .map(|disk| {
            let kind = match disk.kind() {
                DiskKind::HDD | DiskKind::SSD => "fixed",
                DiskKind::Unknown(_) => "unknown",
            };
            let removable = if disk.is_removable() { "removable" } else { kind };
            let raw_label = disk.name().to_string_lossy().to_string();
            let mount = disk.mount_point().to_string_lossy().to_string();
            let label = if raw_label.is_empty() { mount.clone() } else { raw_label };
            VolumeInfo {
                path: mount,
                label,
                total_bytes: disk.total_space(),
                free_bytes: disk.available_space(),
                kind: removable.to_string(),
            }
        })
        .collect();
    #[cfg(windows)]
    result.extend(wsl_volumes());
    // Sort: fixed drives first, then by path
    result.sort_by(|a, b| {
        let ak = if a.kind == "fixed" { 0 } else { 1 };
        let bk = if b.kind == "fixed" { 0 } else { 1 };
        ak.cmp(&bk).then(a.path.cmp(&b.path))
    });
    result
}

#[cfg(windows)]
fn wsl_volumes() -> Vec<VolumeInfo> {
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
        KEY_READ, RRF_RT_REG_SZ,
    };

    let mut lxss = HKEY::default();
    // インストール済みの名前をユーザー別の登録情報から取得し、一覧表示で WSL を起動しない。
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss"),
            None,
            KEY_READ,
            &mut lxss,
        )
    };
    if status.is_err() {
        return Vec::new();
    }

    let mut volumes = Vec::new();
    for index in 0.. {
        // レジストリのサブキー名は最大 255 UTF-16 コード単位。
        let mut key = [0u16; 256];
        let mut key_len = key.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                lxss, index, Some(PWSTR(key.as_mut_ptr())), &mut key_len, None, None, None, None,
            )
        };
        if status.is_err() {
            break;
        }

        let mut name = [0u16; 256];
        let mut bytes = std::mem::size_of_val(&name) as u32;
        let status = unsafe {
            RegGetValueW(
                lxss, PCWSTR(key.as_ptr()), w!("DistributionName"), RRF_RT_REG_SZ,
                None, Some(name.as_mut_ptr().cast()), Some(&mut bytes),
            )
        };
        if status.is_err() {
            continue;
        }

        let end = name.iter().position(|&unit| unit == 0).unwrap_or(name.len());
        let Ok(label) = String::from_utf16(&name[..end]) else {
            continue;
        };
        if label.is_empty() || label == "." || label == ".." || label.contains(['\\', '/', ':']) {
            continue;
        }
        volumes.push(VolumeInfo {
            path: format!(r"\\wsl.localhost\{label}\"),
            label,
            total_bytes: 0,
            free_bytes: 0,
            kind: "wsl".into(),
        });
    }
    let _ = unsafe { RegCloseKey(lxss) };
    volumes
}

/// 既定の WSL ディストリビューション名を登録情報から読む（WSL は起動しない）。
#[cfg(windows)]
fn default_wsl_distro() -> Option<String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ,
    };

    let mut lxss = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss"),
            None,
            KEY_READ,
            &mut lxss,
        )
    };
    if status.is_err() {
        return None;
    }
    let read = |subkey: PCWSTR, value: PCWSTR| -> Option<String> {
        let mut buf = [0u16; 256];
        let mut bytes = std::mem::size_of_val(&buf) as u32;
        let status = unsafe {
            RegGetValueW(
                lxss, subkey, value, RRF_RT_REG_SZ,
                None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes),
            )
        };
        if status.is_err() {
            return None;
        }
        let end = buf.iter().position(|&unit| unit == 0).unwrap_or(buf.len());
        String::from_utf16(&buf[..end]).ok().filter(|s| !s.is_empty())
    };
    // 既定は GUID で記録され、名前はその GUID のサブキーにある。
    let name = read(PCWSTR::null(), w!("DefaultDistribution")).and_then(|guid| {
        let guid: Vec<u16> = guid.encode_utf16().chain(std::iter::once(0)).collect();
        read(PCWSTR(guid.as_ptr()), w!("DistributionName"))
    });
    let _ = unsafe { RegCloseKey(lxss) };
    name.filter(|n| n != "." && n != ".." && !n.contains(['\\', '/', ':']))
}

/// Linux 形式のパス（"/home/user" など）を Windows から開けるパスに変える。
/// - "/mnt/c/Users" のように WSL から見た Windows のドライブは "C:\Users" に戻す。
/// - それ以外は既定のディストリビューションの共有パス "\\wsl.localhost\<名前>\..." にする。
/// 変換の対象でなければ None。
#[cfg_attr(not(windows), allow(dead_code))]
fn linux_path_to_windows(path: &str, distro: Option<&str>) -> Option<String> {
    // "/" で始まり、ネットワーク形式（"//server"）ではないものだけが対象。
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 && parts[0] == "mnt" {
        let drive = parts[1];
        if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
            return Some(format!("{}:\\{}", drive.to_ascii_uppercase(), parts[2..].join("\\")));
        }
    }
    let distro = distro?;
    Some(format!(r"\\wsl.localhost\{}\{}", distro, parts.join("\\")))
}

/// パス入力欄に打たれたパスを、この OS で開ける形に直す。
/// Windows では Linux 形式のパスを WSL の共有パス（または元のドライブ）に変える。
/// 他の OS や変換対象でない入力はそのまま返す。
#[tauri::command(async)]
pub fn resolve_input_path(path: String) -> String {
    #[cfg(windows)]
    {
        let trimmed = path.trim();
        // /mnt/c/... は登録情報を読まずに変換できる。
        let distro = if trimmed.starts_with("/mnt/") { None } else { default_wsl_distro() };
        if let Some(converted) = linux_path_to_windows(trimmed, distro.as_deref()) {
            return converted;
        }
    }
    path
}

#[cfg(test)]
mod linux_path_tests {
    use super::linux_path_to_windows;

    #[test]
    fn mnt_drive_goes_back_to_windows_drive() {
        assert_eq!(linux_path_to_windows("/mnt/c/Users/a", None).as_deref(), Some(r"C:\Users\a"));
        assert_eq!(linux_path_to_windows("/mnt/d", Some("Ubuntu")).as_deref(), Some(r"D:\"));
    }

    #[test]
    fn other_paths_go_to_default_distro_share() {
        assert_eq!(
            linux_path_to_windows("/home/user/日本語 フォルダ/", Some("Ubuntu-24.04")).as_deref(),
            Some(r"\\wsl.localhost\Ubuntu-24.04\home\user\日本語 フォルダ")
        );
        assert_eq!(linux_path_to_windows("/", Some("Ubuntu")).as_deref(), Some(r"\\wsl.localhost\Ubuntu\"));
        // /mnt 配下でもドライブ文字でなければディストリビューション側。
        assert_eq!(
            linux_path_to_windows("/mnt/wsl", Some("Ubuntu")).as_deref(),
            Some(r"\\wsl.localhost\Ubuntu\mnt\wsl")
        );
    }

    #[test]
    fn non_linux_paths_are_left_alone() {
        assert_eq!(linux_path_to_windows(r"C:\Users", Some("Ubuntu")), None);
        assert_eq!(linux_path_to_windows("//server/share", Some("Ubuntu")), None);
        assert_eq!(linux_path_to_windows(r"\\wsl.localhost\Ubuntu", Some("Ubuntu")), None);
        // 既定のディストリビューションが無ければ変換しない。
        assert_eq!(linux_path_to_windows("/home/user", None), None);
    }
}

/// ドライブ（USB メモリ・外付け HDD・スマートフォン等）の抜き差しを OS
/// ネイティブのイベントで監視し、変化したらフロントへ `volumes-changed` を
/// 通知する。フロントはこれを受けてドライブ一覧を再取得し、接続直後の
/// デバイスへアクセスできるようにする。固定間隔ポーリングは行わない。
///
/// - Windows: `register_device_notifications`（ウィンドウの `WM_DEVICECHANGE`）
///   で処理するため、ここでは何もしない。
/// - macOS: `/Volumes` を FSEvents（notify）で監視。
/// - Linux: `/proc/self/mountinfo` を `poll()` でブロッキング待機。
#[allow(unused_variables)]
pub fn spawn_volume_watcher(app: tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    watch_volumes_macos(app);
    #[cfg(target_os = "linux")]
    watch_volumes_linux(app);
    // Windows は register_device_notifications() 側で処理する。
}

#[cfg(target_os = "macos")]
fn watch_volumes_macos(app: tauri::AppHandle) {
    use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
    use tauri::Emitter;
    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut watcher = match RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            notify::Config::default(),
        ) {
            Ok(w) => w,
            Err(_) => return,
        };
        // 外付けドライブは /Volumes 直下にマウントされる。作成/削除を監視。
        if watcher
            .watch(std::path::Path::new("/Volumes"), RecursiveMode::NonRecursive)
            .is_err()
        {
            return;
        }
        // watcher は for ループが rx を保持する間だけ生存させる。
        for res in rx {
            if let Ok(ev) = res {
                if matches!(ev.kind, EventKind::Create(_) | EventKind::Remove(_)) {
                    let _ = app.emit("volumes-changed", ());
                }
            }
        }
    });
}

#[cfg(target_os = "linux")]
fn watch_volumes_linux(app: tauri::AppHandle) {
    use std::os::unix::io::AsRawFd;
    use tauri::Emitter;
    std::thread::spawn(move || loop {
        // mountinfo は poll() の POLLPRI でマウント表の変化を通知する。
        // 通知を受けたら再オープンして待機を張り直す（これで再武装される）。
        let file = match std::fs::File::open("/proc/self/mountinfo") {
            Ok(f) => f,
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_secs(5));
                continue;
            }
        };
        let mut pfd = libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLPRI | libc::POLLERR,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut pfd, 1, -1) };
        if r < 0 {
            // 割り込み等。短く待って張り直す。
            std::thread::sleep(std::time::Duration::from_millis(500));
            continue;
        }
        if pfd.revents & (libc::POLLPRI | libc::POLLERR) != 0 {
            // マウントが落ち着くのを待ってから通知をまとめる。
            std::thread::sleep(std::time::Duration::from_millis(300));
            let _ = app.emit("volumes-changed", ());
        }
    });
}

/// Windows: メインウィンドウをサブクラス化し、`WM_DEVICECHANGE`（デバイスの
/// 着脱ブロードキャスト）を受けて `volumes-changed` を発火する。ボリューム
/// (USB メモリ・外付け HDD 等) の着脱はトップレベルウィンドウへ既定で
/// ブロードキャストされるため、デバイス登録は不要。
#[cfg(windows)]
pub fn register_device_notifications(window: &tauri::WebviewWindow, app: tauri::AppHandle) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::SetWindowSubclass;

    let hwnd = match window.window_handle() {
        Ok(h) => match h.as_raw() {
            RawWindowHandle::Win32(w) => HWND(w.hwnd.get() as *mut _),
            _ => return,
        },
        Err(_) => return,
    };
    // AppHandle をヒープに確保し、サブクラスの参照データとして渡す
    // （アプリ寿命中は保持し続けるため意図的にリークさせる）。
    let boxed = Box::into_raw(Box::new(app)) as usize;
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(device_subclass_proc), DEVICE_SUBCLASS_ID, boxed);
    }
}

#[cfg(windows)]
const DEVICE_SUBCLASS_ID: usize = 0x00D1_2CE0;

#[cfg(windows)]
unsafe extern "system" fn device_subclass_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
    _uid_subclass: usize,
    dwrefdata: usize,
) -> windows::Win32::Foundation::LRESULT {
    use tauri::Emitter;
    use windows::Win32::UI::Shell::DefSubclassProc;

    const WM_DEVICECHANGE: u32 = 0x0219;
    const DBT_DEVICEARRIVAL: usize = 0x8000;
    const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;

    if msg == WM_DEVICECHANGE
        && (wparam.0 == DBT_DEVICEARRIVAL || wparam.0 == DBT_DEVICEREMOVECOMPLETE)
    {
        let app = &*(dwrefdata as *const tauri::AppHandle);
        let _ = app.emit("volumes-changed", ());
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").ok().map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME").ok().map(PathBuf::from)
    }
}

/// 指定アプリでファイルを開く
#[tauri::command(async)]
pub fn open_with_app(file_path: String, app_path: String) -> Result<(), String> {
    validate_path(&file_path)?;
    // Windows: .bat / .cmd は CreateProcess で直接起動できないため cmd /c を挟む。
    let lower = app_path.to_lowercase();
    // macOS: .app バンドルはディレクトリなので直接 exec できず、open -a 経由で起動する。
    let is_mac_app_bundle = cfg!(target_os = "macos")
        && lower.trim_end_matches('/').ends_with(".app");
    let mut cmd = if is_mac_app_bundle {
        let mut c = std::process::Command::new("open");
        c.arg("-a").arg(&app_path).arg(&file_path);
        c
    } else if cfg!(target_os = "windows") && (lower.ends_with(".bat") || lower.ends_with(".cmd")) {
        let mut c = std::process::Command::new("cmd");
        c.arg("/c").arg(&app_path).arg(&file_path);
        c
    } else {
        let mut c = std::process::Command::new(&app_path);
        c.arg(&file_path);
        c
    };
    cmd.spawn()
        .map_err(|e| format!("起動失敗 ({}): {}", app_path, e))?;
    Ok(())
}

/// 指定ディレクトリで外部ターミナルを起動する。
///
/// 受け取るのは実行ファイルのパスと作業ディレクトリのみで、任意のコマンド文字列は
/// 一切受け付けない（`sh -c` / `cmd /c` に文字列を渡すことは絶対にしない）。これは
/// Microsoft Store のポリシー対応上の要点であり、変更してはならない。
#[tauri::command(async)]
pub fn open_external_terminal(
    dir_path: String,
    terminal: Option<String>,
    shell: Option<String>,
) -> Result<(), String> {
    validate_path(&dir_path)?;
    let dir = Path::new(&dir_path);
    if !dir.is_dir() {
        return Err(format!("ディレクトリが見つかりません: {}", dir_path));
    }

    let terminal = terminal.filter(|s| !s.trim().is_empty());
    // shell は Windows の「ターミナル未指定」時にだけ使う（コンソールで起動するシェル）。
    #[cfg_attr(not(windows), allow(unused_variables))]
    let shell = shell.filter(|s| !s.trim().is_empty());

    #[cfg(windows)]
    {
        let is_wt = |p: &str| {
            Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case("wt.exe"))
                .unwrap_or(false)
        };

        // terminal 未指定でも、シェル設定が wt.exe ならターミナル指定として扱う。
        let terminal = terminal.or_else(|| shell.clone().filter(|s| is_wt(s)));

        return match terminal {
            Some(term) if is_wt(&term) => {
                // 末尾の区切り文字は -d の引数のクォートを壊しうるので落とす（ドライブルート除く）。
                let mut d = dir_path.clone();
                while d.len() > 3 && (d.ends_with('\\') || d.ends_with('/')) {
                    d.pop();
                }
                std::process::Command::new(&term)
                    .args(["-w", "new", "-d"])
                    .arg(&d)
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| format!("起動失敗 ({}): {}", term, e))
            }
            Some(term) => spawn_in_new_console(&term, &dir_path),
            None => {
                let shell_path = shell.unwrap_or_else(|| {
                    std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
                });
                spawn_in_new_console(&shell_path, &dir_path)
            }
        };
    }

    #[cfg(target_os = "macos")]
    {
        // .app バンドルはディレクトリなので直接 exec できず、必ず `open -a` 経由で起動する。
        let app = terminal.unwrap_or_else(|| "Terminal".to_string());
        std::process::Command::new("open")
            .arg("-a")
            .arg(&app)
            .arg(&dir_path)
            .spawn()
            .map_err(|e| format!("起動失敗 (open): {}", e))?;
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(term) = terminal {
            std::process::Command::new(&term)
                .current_dir(&dir_path)
                .spawn()
                .map_err(|e| format!("起動失敗 ({}): {}", term, e))?;
            return Ok(());
        }

        const CANDIDATES: [&str; 5] = [
            "x-terminal-emulator",
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "xterm",
        ];
        for candidate in CANDIDATES {
            if std::process::Command::new(candidate)
                .current_dir(&dir_path)
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }
        return Err("利用可能なターミナルが見つかりませんでした".to_string());
    }

    #[allow(unreachable_code)]
    Err("このプラットフォームでは外部ターミナルの起動に対応していません".to_string())
}

/// 指定ディレクトリを OS のファイルマネージャー（Explorer / Finder / 既定のファイラ）で開く。
/// 引数として渡すのはパスのみで、シェル経由の文字列実行はしない。
#[tauri::command(async)]
pub fn open_in_file_manager(dir_path: String) -> Result<(), String> {
    validate_path(&dir_path)?;
    if !Path::new(&dir_path).is_dir() {
        return Err(format!("ディレクトリが見つかりません: {}", dir_path));
    }

    // explorer は `/` 区切りのパスを解釈できず「ドキュメント」を開いてしまうため `\` に揃える。
    #[cfg(windows)]
    let dir_path = dir_path.replace('/', "\\");
    #[cfg(windows)]
    let prog = "explorer";
    #[cfg(target_os = "macos")]
    let prog = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let prog = "xdg-open";

    // explorer.exe は成功時でも終了コード 1 を返すため、終了を待たず起動エラーだけを扱う。
    // ドライブルート（`C:\`）の末尾バックスラッシュは落とさない（落とすと別の場所が開く）。
    std::process::Command::new(prog)
        .arg(&dir_path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("起動失敗 ({}): {}", prog, e))
}

/// 実行ファイル `exe` を作業ディレクトリ `dir` で「新しいコンソール」付きで起動する（Windows）。
///
/// `std::process::Command` を使わない理由: このアプリは windows_subsystem = "windows" で
/// 標準ハンドルを持たないが、std の Command は常に STARTF_USESTDHANDLES を付けて親の
/// （無効な）標準ハンドルを子へ渡す。そのためコンソールアプリの子が無効な stdio で
/// 即終了し、ウィンドウが出ない。ここでは STARTF_USESTDHANDLES を付けず
/// bInheritHandles = false で CreateProcessW を直接呼ぶ。新しいコンソールは OS が
/// 「既定のターミナル アプリケーション」設定（conhost / Windows Terminal）に引き渡す。
/// 受け取るのは実行ファイルのパスのみで、コマンド文字列は一切渡さない。
#[cfg(windows)]
fn spawn_in_new_console(exe: &str, dir: &str) -> Result<(), String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        CreateProcessW, CREATE_NEW_CONSOLE, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        STARTUPINFOW,
    };

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };

    let dir_w = wide(dir);
    // lpCommandLine は書き込み可能なバッファが必要。実行ファイルのパスだけをクォートして渡す。
    // lpApplicationName は PATH 検索をしないため null にし、"pwsh.exe" のような
    // ファイル名だけの指定でもコマンドラインの先頭トークンから解決させる。
    let mut cmdline_w = wide(&format!("\"{}\"", exe.trim_matches('"')));

    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(cmdline_w.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
            None,
            PCWSTR(dir_w.as_ptr()),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("起動失敗 ({}): {}", exe, e))?;
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::permissions_string;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn permissions_string_formats_unix_mode() {
        let dir = std::env::temp_dir().join(format!("kf-perm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, b"x").unwrap();

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        let meta = std::fs::metadata(&file).unwrap();
        assert_eq!(permissions_string(&meta).as_deref(), Some("rwxr-xr-x"));

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let meta = std::fs::metadata(&file).unwrap();
        assert_eq!(permissions_string(&meta).as_deref(), Some("rw-r--r--"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_dir_blocking_missing_dir_is_err() {
        let dir = std::env::temp_dir().join(format!("kf-rd-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(super::read_dir_blocking(dir.to_string_lossy().to_string()).is_err());
    }

    #[test]
    fn read_dir_blocking_empty_dir_is_ok_with_no_entries() {
        let dir = std::env::temp_dir().join(format!("kf-rd-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let res = super::read_dir_blocking(dir.to_string_lossy().to_string());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(res.unwrap().entries.len(), 0);
    }

    #[test]
    fn read_dir_blocking_file_path_is_err() {
        let dir = std::env::temp_dir().join(format!("kf-rd-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        let res = super::read_dir_blocking(file.to_string_lossy().to_string());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(res.is_err());
    }

    use super::{compare_dirs_core, disk_usage_core, grep_core};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("kf-core-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn compare_dirs_core_reports_all_statuses() {
        let root = tmp("cmp");
        let (l, r) = (root.join("l"), root.join("r"));
        std::fs::create_dir_all(&l).unwrap();
        std::fs::create_dir_all(&r).unwrap();
        std::fs::write(l.join("same.txt"), b"abc").unwrap();
        std::fs::write(r.join("same.txt"), b"abc").unwrap();
        std::fs::write(l.join("mod.txt"), b"abc").unwrap();
        std::fs::write(r.join("mod.txt"), b"abcdef").unwrap();
        std::fs::write(l.join("lonly.txt"), b"x").unwrap();
        std::fs::write(r.join("ronly.txt"), b"x").unwrap();
        // 更新時刻を揃えて identical を確実にする
        let t = std::fs::metadata(l.join("same.txt")).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(r.join("same.txt")).unwrap().set_modified(t).unwrap();

        let res = compare_dirs_core(&l, &r, &|_, _| {}).unwrap();
        let st = |name: &str| res.iter().find(|e| e.relative_path == name).unwrap().status.clone();
        assert_eq!(st("same.txt"), "identical");
        assert_eq!(st("mod.txt"), "modified");
        assert_eq!(st("lonly.txt"), "left_only");
        assert_eq!(st("ronly.txt"), "right_only");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn disk_usage_core_sums_recursively_largest_first() {
        let root = tmp("du");
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::write(root.join("sub/a.bin"), vec![0u8; 100]).unwrap();
        std::fs::write(root.join("sub/deep/b.bin"), vec![0u8; 200]).unwrap();
        std::fs::write(root.join("small.bin"), vec![0u8; 10]).unwrap();
        let res = disk_usage_core(&root, &|| false).unwrap();
        assert_eq!(res.len(), 2);
        assert_eq!((res[0].name.as_str(), res[0].size, res[0].is_dir), ("sub", 300, true));
        assert_eq!((res[1].name.as_str(), res[1].size, res[1].is_dir), ("small.bin", 10, false));
        assert!(disk_usage_core(&root, &|| true).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn grep_core_case_insensitive_and_capped() {
        let root = tmp("grep");
        std::fs::write(root.join("a.txt"), "Hello World\nnothing\nhello again\n").unwrap();
        std::fs::write(root.join("b.bin"), "hello binary\n").unwrap();
        let res = grep_core(&root, "HELLO", 0, &|| false).unwrap();
        assert_eq!(res.len(), 2);
        assert_eq!((res[0].line_number, res[1].line_number), (1, 3));
        assert_eq!(grep_core(&root, "hello", 1, &|| false).unwrap().len(), 1);
        assert!(grep_core(&root, "  ", 5, &|| false).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
