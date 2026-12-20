//! フォルダサムネイル用の中身プレビュー。
//!
//! グリッド表示のフォルダに「代表画像（最大 3 枚）+ 中身の種類アイコン」を出すため、フォルダ直下を
//! 少しだけ読んで、代表画像（サムネイル生成対象の画像を名前順に最大 3 枚）と見せる項目（最大 4 件）を返す。
//! 巨大フォルダ・ネットワークドライブで重くならないよう、読む件数・同時実行数を絞る。

use crate::fs_commands::is_hidden_entry;
use crate::thumbnail_commands::{is_supported_extension, THUMB_MAX_SOURCE_BYTES};
use serde::Serialize;
use std::path::Path;
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;
use tokio::sync::Semaphore;

/// `read_dir` から読む最大件数。これを超えるフォルダは先頭だけで判断する。
const MAX_SCAN: usize = 500;
/// 返す項目（代表画像を除く）の最大件数。
const MAX_ITEMS: usize = 4;
/// 代表画像の最大枚数。
const MAX_COVERS: usize = 3;
/// 同時に走らせるスキャン数。
const MAX_CONCURRENT: usize = 4;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderPreviewCover {
    pub path: String,
    /// 更新日時（UNIX 秒）。FileEntry.modified と同じ形式（サムネイルのメモのキーに使う）。
    pub modified: Option<u64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderPreviewItem {
    pub name: String,
    pub is_dir: bool,
    pub extension: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderPreview {
    /// 代表画像（名前順で最大 MAX_COVERS 枚。無ければ空）。
    pub covers: Vec<FolderPreviewCover>,
    pub items: Vec<FolderPreviewItem>,
    /// 読んだ件数（隠しファイル除外後）。
    pub total: usize,
    /// MAX_SCAN で打ち切ったか。
    pub truncated: bool,
}

fn scan_semaphore() -> &'static Semaphore {
    static SEMAPHORE: OnceLock<Semaphore> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Semaphore::new(MAX_CONCURRENT))
}

struct Scanned {
    name: String,
    is_dir: bool,
    extension: Option<String>,
    path: std::path::PathBuf,
}

/// フォルダを読んでプレビューを組み立てる純粋なロジック（テストから直接呼ぶ）。
pub(crate) fn scan_folder(dir: &Path, include_hidden: bool) -> Result<FolderPreview, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut scanned: Vec<Scanned> = Vec::new();
    let mut truncated = false;
    for (n, entry) in rd.enumerate() {
        if n >= MAX_SCAN {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && is_hidden_entry(&name, &entry) {
            continue;
        }
        let path = entry.path();
        let is_dir = match entry.file_type() {
            Ok(ft) if ft.is_symlink() => std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false),
            Ok(ft) => ft.is_dir(),
            Err(_) => false,
        };
        let extension = if is_dir {
            None
        } else {
            path.extension().map(|e| e.to_string_lossy().into_owned())
        };
        scanned.push(Scanned { name, is_dir, extension, path });
    }
    scanned.sort_by_key(|s| s.name.to_lowercase());
    let total = scanned.len();

    // 代表画像: 名前順で先頭から最大 MAX_COVERS 枚の、サムネイル対象かつサイズ上限以下のファイル。
    let mut cover_idxs: Vec<usize> = Vec::new();
    let mut covers: Vec<FolderPreviewCover> = Vec::new();
    for (i, s) in scanned.iter().enumerate() {
        if covers.len() >= MAX_COVERS {
            break;
        }
        if s.is_dir || !is_supported_extension(&s.path) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&s.path) else { continue };
        if !meta.is_file() || meta.len() > THUMB_MAX_SOURCE_BYTES {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        covers.push(FolderPreviewCover { path: s.path.to_string_lossy().into_owned(), modified });
        cover_idxs.push(i);
    }

    // 見せる項目: 種類（拡張子。フォルダは 1 種類）ごとに 1 件だけ、ファイル優先・足りなければフォルダ。
    // 同じ種類が並んでも中身の手がかりにならないので重複は捨てる。代表画像と同じ拡張子も、
    // 画像そのものが見えているので重ねて出さない（代表画像すべての種類が対象）。
    let kind = |s: &Scanned| -> Option<String> {
        if s.is_dir { None } else { Some(s.extension.as_deref().unwrap_or("").to_ascii_lowercase()) }
    };
    let mut seen: Vec<Option<String>> = Vec::new();
    for &i in &cover_idxs {
        let k = kind(&scanned[i]);
        if !seen.contains(&k) {
            seen.push(k);
        }
    }
    let mut items: Vec<FolderPreviewItem> = Vec::new();
    for s in scanned.iter().filter(|s| !s.is_dir).chain(scanned.iter().filter(|s| s.is_dir)) {
        if items.len() >= MAX_ITEMS {
            break;
        }
        let k = kind(s);
        if seen.contains(&k) {
            continue;
        }
        seen.push(k);
        items.push(FolderPreviewItem { name: s.name.clone(), is_dir: s.is_dir, extension: s.extension.clone() });
    }

    Ok(FolderPreview { covers, items, total, truncated })
}

fn preview_in(path: &str, include_hidden: bool) -> Result<FolderPreview, String> {
    if crate::archive_commands::is_archive_path(path) || crate::mtp_commands::is_mtp_path(path) {
        return Err("folder preview is not supported for virtual paths".into());
    }
    let dir = Path::new(path);
    if !dir.is_absolute() {
        return Err(format!("not an absolute path: {path}"));
    }
    scan_folder(dir, include_hidden)
}

/// フォルダの中身プレビュー（代表画像（最大 3 枚）+ 項目）を返す。仮想パス・相対パス・読めないフォルダは Err。
#[tauri::command]
pub async fn get_folder_preview(path: String, include_hidden: Option<bool>) -> Result<FolderPreview, String> {
    let _permit = scan_semaphore()
        .acquire()
        .await
        .map_err(|e| e.to_string())?;
    let include_hidden = include_hidden.unwrap_or(false);
    tokio::task::spawn_blocking(move || preview_in(&path, include_hidden))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod folder_preview_tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-folderprev-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).expect("create temp dir");
            TempDir(base)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn touch(dir: &Path, name: &str) {
        std::fs::write(dir.join(name), b"x").unwrap();
    }

    #[test]
    fn folder_preview_picks_images_by_name_as_covers() {
        let t = TempDir::new("cover");
        touch(&t.0, "b.png");
        touch(&t.0, "A.JPG");
        touch(&t.0, "c.jpg");
        touch(&t.0, "note.txt");
        let p = scan_folder(&t.0, false).unwrap();
        // 画像は 3 枚なので全部が代表画像になり、items には画像の種類（jpg / png）が出ない。
        assert_eq!(p.covers.len(), 3);
        assert!(p.covers[0].path.ends_with("A.JPG"));
        assert!(p.covers[0].modified.is_some());
        let names: Vec<_> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["note.txt"]);
        assert_eq!(p.total, 4);
        assert!(!p.truncated);
    }

    #[test]
    fn folder_preview_picks_three_covers_in_name_order() {
        let t = TempDir::new("covers3");
        for n in ["d.png", "b.png", "a.png", "c.png", "e.png"] {
            touch(&t.0, n);
        }
        let p = scan_folder(&t.0, false).unwrap();
        let names: Vec<_> = p
            .covers
            .iter()
            .map(|c| Path::new(&c.path).file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.png", "b.png", "c.png"]);
    }

    #[test]
    fn folder_preview_two_images_give_two_covers() {
        let t = TempDir::new("covers2");
        touch(&t.0, "b.png");
        touch(&t.0, "a.png");
        touch(&t.0, "z.txt");
        let p = scan_folder(&t.0, false).unwrap();
        assert_eq!(p.covers.len(), 2);
        assert!(p.covers[0].path.ends_with("a.png"));
        assert!(p.covers[1].path.ends_with("b.png"));
    }

    #[test]
    fn folder_preview_cover_extensions_are_excluded_from_items() {
        let t = TempDir::new("coverkinds");
        touch(&t.0, "a.jpg");
        touch(&t.0, "b.png");
        touch(&t.0, "c.webp");
        touch(&t.0, "d.jpg"); // 4 枚目は代表にならないが、jpg は代表の種類なので items にも出ない
        touch(&t.0, "e.gif"); // 代表にならない画像の種類は items に残る
        touch(&t.0, "f.txt");
        let p = scan_folder(&t.0, false).unwrap();
        assert_eq!(p.covers.len(), 3);
        let names: Vec<_> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["e.gif", "f.txt"]);
    }

    #[test]
    fn folder_preview_without_image_has_no_cover_and_files_before_dirs() {
        let t = TempDir::new("nocover");
        std::fs::create_dir(t.0.join("aaa")).unwrap();
        touch(&t.0, "z.txt");
        touch(&t.0, "m.svg"); // svg は対象外
        let p = scan_folder(&t.0, false).unwrap();
        assert!(p.covers.is_empty());
        let names: Vec<_> = p.items.iter().map(|i| (i.name.as_str(), i.is_dir)).collect();
        assert_eq!(names, vec![("m.svg", false), ("z.txt", false), ("aaa", true)]);
    }

    #[test]
    fn folder_preview_skips_duplicate_kinds() {
        let t = TempDir::new("dedupe");
        touch(&t.0, "a.pdf");
        touch(&t.0, "b.PDF");
        touch(&t.0, "c.txt");
        std::fs::create_dir(t.0.join("d1")).unwrap();
        std::fs::create_dir(t.0.join("d2")).unwrap();
        let p = scan_folder(&t.0, false).unwrap();
        let names: Vec<_> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["a.pdf", "c.txt", "d1"]);
    }

    #[test]
    fn folder_preview_limits_items_to_four() {
        let t = TempDir::new("limit");
        for i in 0..10 {
            touch(&t.0, &format!("f{i}.ext{i}"));
        }
        let p = scan_folder(&t.0, false).unwrap();
        assert_eq!(p.items.len(), MAX_ITEMS);
        assert_eq!(p.total, 10);
    }

    #[test]
    #[cfg(not(windows))]
    fn folder_preview_hidden_files_follow_include_hidden() {
        let t = TempDir::new("hidden");
        touch(&t.0, ".secret.png");
        touch(&t.0, "a.txt");
        let p = scan_folder(&t.0, false).unwrap();
        assert!(p.covers.is_empty());
        assert_eq!(p.total, 1);
        let p = scan_folder(&t.0, true).unwrap();
        assert!(p.covers[0].path.ends_with(".secret.png"));
        assert_eq!(p.total, 2);
    }

    #[test]
    fn folder_preview_empty_folder() {
        let t = TempDir::new("empty");
        let p = scan_folder(&t.0, false).unwrap();
        assert!(p.covers.is_empty());
        assert!(p.items.is_empty());
        assert_eq!(p.total, 0);
    }

    #[test]
    fn folder_preview_truncates_at_max_scan() {
        let t = TempDir::new("trunc");
        for i in 0..(MAX_SCAN + 5) {
            touch(&t.0, &format!("f{i}.ext{i}"));
        }
        let p = scan_folder(&t.0, false).unwrap();
        assert!(p.truncated);
        assert_eq!(p.total, MAX_SCAN);
    }

    #[test]
    fn folder_preview_rejects_virtual_relative_and_missing_paths() {
        assert!(preview_in("archive:///tmp/a.zip!/dir", false).is_err());
        assert!(preview_in("mtp://Phone/DCIM", false).is_err());
        assert!(preview_in("relative/dir", false).is_err());
        let t = TempDir::new("missing");
        assert!(preview_in(&t.0.join("nope").to_string_lossy(), false).is_err());
    }
}
