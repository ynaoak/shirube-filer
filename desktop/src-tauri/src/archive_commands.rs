use crate::config::safe_join;
use crate::fs_commands::{FileEntry, FileMetadata, ReadDirResult};
use crate::progress::{CancelState, ProgressPayload};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use jwalk::WalkDir as JWalkDir;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tauri::Emitter;

/// Maximum decompressed size to prevent decompression bombs (4 GB).
const MAX_DECOMPRESS_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveFormat {
    Zip,
    TarGz,
    Zstd,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveResult {
    pub path: String,
    pub file_count: usize,
    pub size: u64,
}

// ── ZIP ──────────────────────────────────────────────────────────────────────

fn extract_zip(src: &Path, dest_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let file = File::open(src).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())?;
    let count = archive.len();
    for i in 0..count {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        // Zip Slip prevention: use safe_join to reject any `..` or absolute components.
        let entry_name = entry.mangled_name();
        let out_path = safe_join(dest_dir, &entry_name).ok_or_else(|| {
            format!(
                "不正なZIPエントリ（パストラバーサル検出）: {}",
                entry.name()
            )
        })?;
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else {
            if let Some(p) = out_path.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut out = File::create(&out_path).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        }
    }
    Ok(count)
}

// ── TAR.GZ ───────────────────────────────────────────────────────────────────

fn create_tar_gz(sources: &[PathBuf], dest: &Path) -> Result<(usize, u64), String> {
    let file = File::create(dest).map_err(|e| e.to_string())?;
    let enc = GzEncoder::new(BufWriter::new(file), Compression::default());
    let mut tar = tar::Builder::new(enc);
    tar.follow_symlinks(false); // リンク先（フォルダの外かもしれない）を取り込まない
    let mut count = 0usize;

    for source in sources {
        if source.is_dir() {
            let base = source.parent().unwrap_or(Path::new(""));
            let rel = source.strip_prefix(base).map_err(|e| e.to_string())?;
            tar.append_dir_all(rel, source)
                .map_err(|e| e.to_string())?;
            count += JWalkDir::new(source)
                .skip_hidden(false)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .count();
        } else {
            let name = source.file_name().ok_or("ファイル名が取得できません")?;
            let mut f = File::open(source).map_err(|e| e.to_string())?;
            tar.append_file(name, &mut f).map_err(|e| e.to_string())?;
            count += 1;
        }
    }

    tar.finish().map_err(|e| e.to_string())?;
    let size = dest.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((count, size))
}

fn extract_tar_gz(src: &Path, dest_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let file = File::open(src).map_err(|e| e.to_string())?;
    let dec = GzDecoder::new(BufReader::new(file));
    let mut archive = tar::Archive::new(dec);
    let mut count = 0usize;
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let entry_path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let out_path = safe_join(dest_dir, &entry_path).ok_or_else(|| {
            format!("不正なTARエントリ（パストラバーサル検出）: {}", entry_path.display())
        })?;
        if entry.header().entry_type().is_dir() {
            std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else {
            if let Some(p) = out_path.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut out_file = File::create(&out_path).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out_file).map_err(|e| e.to_string())?;
            count += 1;
        }
    }
    Ok(count)
}

// ── ZSTD ─────────────────────────────────────────────────────────────────────

/// 非圧縮 tar アーカイブを作成する（zstd 圧縮の前段として使用）
fn create_tar_plain(sources: &[PathBuf], dest: &Path) -> Result<(usize, u64), String> {
    let file = File::create(dest).map_err(|e| e.to_string())?;
    let mut tar = tar::Builder::new(BufWriter::new(file));
    tar.follow_symlinks(false);
    let mut count = 0usize;

    for source in sources {
        if source.is_dir() {
            let base = source.parent().unwrap_or(Path::new(""));
            let rel = source.strip_prefix(base).map_err(|e| e.to_string())?;
            tar.append_dir_all(rel, source).map_err(|e| e.to_string())?;
            count += JWalkDir::new(source)
                .skip_hidden(false)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .count();
        } else {
            let name = source.file_name().ok_or("ファイル名が取得できません")?;
            let mut f = File::open(source).map_err(|e| e.to_string())?;
            tar.append_file(name, &mut f).map_err(|e| e.to_string())?;
            count += 1;
        }
    }

    tar.finish().map_err(|e| e.to_string())?;
    let size = dest.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((count, size))
}

fn create_zstd(sources: &[PathBuf], dest: &Path) -> Result<(usize, u64), String> {
    // zstd は単一ファイルフォーマットのため、複数ファイルはまず非圧縮 tar にまとめる
    let tmp = dest.with_extension("tmp.tar");
    let (count, _) = create_tar_plain(sources, &tmp)?;

    // ストリーミングで単一 zstd フレームに圧縮（並列チャンク分割は不正な出力を生成するため使用しない）
    {
        let in_file = File::open(&tmp).map_err(|e| e.to_string())?;
        let out_file = File::create(dest).map_err(|e| e.to_string())?;
        zstd::stream::copy_encode(BufReader::new(in_file), BufWriter::new(out_file), 3)
            .map_err(|e| e.to_string())?;
    }
    std::fs::remove_file(&tmp).ok();

    let size = dest.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((count, size))
}

fn extract_zstd(src: &Path, dest_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;

    // Stream-decompress with a hard size cap to prevent decompression bombs.
    let in_file = File::open(src).map_err(|e| e.to_string())?;
    let decoder = zstd::Decoder::new(BufReader::new(in_file)).map_err(|e| e.to_string())?;
    let mut limited = std::io::Read::take(decoder, MAX_DECOMPRESS_BYTES);

    let tmp = dest_dir.join("_tmp_zstd.tar");
    {
        let mut tmp_file = File::create(&tmp).map_err(|e| e.to_string())?;
        std::io::copy(&mut limited, &mut tmp_file).map_err(|e| e.to_string())?;
    }

    let mut archive = tar::Archive::new(BufReader::new(
        File::open(&tmp).map_err(|e| e.to_string())?,
    ));
    let mut count = 0usize;
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let entry_path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let out_path = safe_join(dest_dir, &entry_path).ok_or_else(|| {
            format!("不正なTARエントリ（パストラバーサル検出）: {}", entry_path.display())
        })?;
        if entry.header().entry_type().is_dir() {
            std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else {
            if let Some(p) = out_path.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut out_file = File::create(&out_path).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out_file).map_err(|e| e.to_string())?;
            count += 1;
        }
    }
    std::fs::remove_file(&tmp).ok();
    Ok(count)
}

// ── Tauri コマンド ────────────────────────────────────────────────────────────

/// Collect file paths from sources (recursively expands directories).
fn collect_sources(sources: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for src in sources {
        if src.is_file() {
            files.push(src.clone());
        } else if src.is_dir() {
            for entry in JWalkDir::new(src)
                .skip_hidden(false)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if entry.file_type().is_file() {
                    files.push(entry.path().to_path_buf());
                }
            }
        }
    }
    files
}

// 圧縮・展開はファイル数とサイズに比例して時間がかかるため、
/// 圧縮対象が実際に読める場所にあるかを、書き始める前に確かめる。
///
/// collect_sources は「ファイルでもディレクトリでもないもの」を黙って捨てる。
/// そのため次の2つが、成功したように見えて中身の無い（または欠けた）
/// アーカイブになっていた:
///   - 端末（MTP）上のファイルを選んで圧縮した場合。mtp:// は通常の
///     ファイルシステムに存在しないので全件が捨てられ、空の zip ができる。
///   - USB やカードを圧縮の直前に抜いた場合。消えたぶんだけ黙って欠ける。
///
/// 呼び出し側（CompressDialog）は成功なら閉じるだけで件数を見ないため、
/// ここで止めないと利用者は空のアーカイブを掴んだまま元を消しかねない。
fn check_compress_sources(sources: &[String]) -> Result<(), String> {
    if sources.is_empty() {
        return Err("圧縮するファイルが指定されていません".to_string());
    }
    let mtp: Vec<&str> = sources
        .iter()
        .filter(|s| crate::mtp_commands::is_mtp_path(s))
        .map(|s| s.as_str())
        .collect();
    if !mtp.is_empty() {
        return Err(format!(
            "端末（MTP）上のファイルは直接圧縮できません。先にローカルへ取り出してください: {}",
            mtp.join(", ")
        ));
    }
    let missing: Vec<&str> = sources
        .iter()
        .filter(|s| !Path::new(s).exists())
        .map(|s| s.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "圧縮対象が見つかりません（取り外された可能性があります）: {}",
            missing.join(", ")
        ));
    }
    Ok(())
}

// メインスレッドを塞がないようバックグラウンドで実行する。
#[tauri::command(async)]
pub fn compress(
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    sources: Vec<String>,
    dest: String,
    format: ArchiveFormat,
) -> Result<ArchiveResult, String> {
    check_compress_sources(&sources)?;
    let src_paths: Vec<PathBuf> = sources.iter().map(PathBuf::from).collect();
    let dest_path = PathBuf::from(&dest);

    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let all_files = collect_sources(&src_paths);
    let total = all_files.len();
    let flag = cancel.begin();

    // Emit initial progress
    let _ = app.emit("compress-progress", ProgressPayload {
                        bytes_done: 0,
                        bytes_total: 0,
                        current:0,
        total,
        file: String::new(),
        done: false,
    });

    let (file_count, size) = match format {
        ArchiveFormat::Zip => create_zip_progress(&src_paths, &dest_path, &app, &flag, total)?,
        ArchiveFormat::TarGz => {
            // tar.gz: emit coarse progress (start/done only)
            let r = create_tar_gz(&src_paths, &dest_path)?;
            r
        }
        ArchiveFormat::Zstd => {
            let r = create_zstd(&src_paths, &dest_path)?;
            r
        }
    };

    cancel.end();
    let _ = app.emit("compress-progress", ProgressPayload {
                        bytes_done: 0,
                        bytes_total: 0,
                        current:file_count,
        total: file_count,
        file: String::new(),
        done: true,
    });

    Ok(ArchiveResult {
        path: dest,
        file_count,
        size,
    })
}

/// ZIP compression with per-file progress events.
fn create_zip_progress(
    sources: &[PathBuf],
    dest: &Path,
    app: &tauri::AppHandle,
    cancel_flag: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    total: usize,
) -> Result<(usize, u64), String> {
    let file = File::create(dest).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(BufWriter::new(file));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let mut count = 0usize;

    for source in sources {
        if source.is_dir() {
            let base = source.parent().unwrap_or(Path::new(""));
            for entry in JWalkDir::new(source)
                .sort(true)
                .skip_hidden(false)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if cancel_flag.load(Ordering::Relaxed) {
                    drop(zip);
                    let _ = std::fs::remove_file(dest);
                    return Err("キャンセルされました".to_string());
                }
                if entry.file_type().is_symlink() {
                    continue; // リンクは辿らず、取り込まない
                }
                let path = entry.path();
                let rel = path.strip_prefix(base).map_err(|e| e.to_string())?;
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    zip.add_directory(&rel_str, options).map_err(|e| e.to_string())?;
                } else {
                    let file_name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                    let _ = app.emit("compress-progress", ProgressPayload {
                        bytes_done: 0,
                        bytes_total: 0,
                        current:count,
                        total,
                        file: file_name,
                        done: false,
                    });
                    zip.start_file(&rel_str, options).map_err(|e| e.to_string())?;
                    let mut f = File::open(path).map_err(|e| e.to_string())?;
                    std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
                    count += 1;
                }
            }
        } else {
            if cancel_flag.load(Ordering::Relaxed) {
                drop(zip);
                let _ = std::fs::remove_file(dest);
                return Err("キャンセルされました".to_string());
            }
            let name = source.file_name().ok_or("ファイル名が取得できません")?.to_string_lossy();
            let _ = app.emit("compress-progress", ProgressPayload {
                        bytes_done: 0,
                        bytes_total: 0,
                        current:count,
                total,
                file: name.to_string(),
                done: false,
            });
            zip.start_file(name.as_ref(), options).map_err(|e| e.to_string())?;
            let mut f = File::open(source).map_err(|e| e.to_string())?;
            std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
            count += 1;
        }
    }

    zip.finish().map_err(|e| e.to_string())?;
    let size = dest.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((count, size))
}

#[tauri::command(async)]
pub fn decompress(src: String, dest_dir: String) -> Result<usize, String> {
    let src_path = Path::new(&src);
    let dest = Path::new(&dest_dir);
    let ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();

    if ext == "zip" {
        extract_zip(src_path, dest)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_tar_gz(src_path, dest)
    } else if ext == "zst" || ext == "zstd" {
        extract_zstd(src_path, dest)
    } else {
        Err(format!("未対応の形式です: .{}", ext))
    }
}

// ── Archive Browse（archive:// 仮想フォルダ）─────────────────────────────────
//
// 圧縮ファイルの中身を、通常のディレクトリと同じく read_dir で列挙できるようにする。
// 仮想パスの形式:
//
//   archive://<アーカイブの絶対パス>!/<アーカイブ内のパス>
//
//   - 区切りは `!/`（Java の jar URL と同じ慣習）。
//   - アーカイブの絶対パスはディスク上の表記のまま（Windows なら `\` のまま）。
//   - アーカイブ内のパスは常に `/` 区切り・先頭 `/` 無し。ルートは空文字。
//
// ネストしたアーカイブ（zip の中の zip）は扱わない。内側のアーカイブは通常ファイル。

const ARCHIVE_SCHEME: &str = "archive://";
const ARCHIVE_SEPARATOR: &str = "!/";
/// キャッシュに保持するアーカイブ数の上限。
const ARCHIVE_CACHE_CAPACITY: usize = 8;
/// extract_archive_entries が流す進捗イベント名（ペイロードは ProgressPayload）。
const EXTRACT_PROGRESS_EVENT: &str = "extract-progress";

const UNSUPPORTED_BROWSE_MSG: &str = "アーカイブ閲覧は ZIP / TAR（.tar / .tar.gz / .tgz / .tar.bz2 / .tbz2 / .tar.xz / .txz / .tar.zst / .tzst）/ 7z のみ対応";
const ENCRYPTED_7Z_MSG: &str = "暗号化された 7z は未対応です";
const ENCRYPTED_ZIP_MSG: &str = "暗号化された ZIP は未対応です";
const NO_SUCH_FOLDER_MSG: &str = "アーカイブ内にそのフォルダはありません";
const NO_SUCH_ENTRY_MSG: &str = "アーカイブ内にそのファイルはありません";

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveEntry {
    /// アーカイブ内のパス。`/` 区切り、先頭の `/` や `./` 無し、ディレクトリでも末尾 `/` 無し。
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// 最終更新時刻（UNIX 秒）。アーカイブに記録が無ければ None。
    pub modified: Option<u64>,
}

// ── 仮想パスの判定・パース ─────────────────────────────────────────────────

/// `archive://` で始まる仮想パスか。
pub fn is_archive_path(path: &str) -> bool {
    path.starts_with(ARCHIVE_SCHEME)
}

/// `archive://` 仮想パスを分解したもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLocation {
    /// ディスク上のアーカイブファイル。
    pub archive: PathBuf,
    /// アーカイブ内のパス（末尾スラッシュ無しに正規化、ルートは ""）。
    pub inner: String,
}

/// 仮想パスを (アーカイブ, 内側パス) に分解する。
///
/// アーカイブ名やその親ディレクトリ名に `!` が含まれうる（例: `/data/bar!/x.zip!/inner`
/// でディレクトリ名が `bar!`）ため、「最初の `!/` で分割」は誤る。`!/` の出現位置を
/// 左から順に試し、その手前が実在する通常ファイルになった最初の位置で分割する。
pub fn parse_archive_path(path: &str) -> Result<ArchiveLocation, String> {
    let rest = path
        .strip_prefix(ARCHIVE_SCHEME)
        .ok_or_else(|| format!("archive:// で始まるパスではありません: {path}"))?;
    if rest.contains('\0') {
        return Err("パスにNULLバイトは使用できません".to_string());
    }
    let mut from = 0;
    while let Some(found) = rest[from..].find(ARCHIVE_SEPARATOR) {
        let split = from + found;
        let candidate = Path::new(&rest[..split]);
        if candidate.is_absolute() && candidate.is_file() {
            let inner = normalize_inner(&rest[split + ARCHIVE_SEPARATOR.len()..])?;
            return Ok(ArchiveLocation {
                archive: candidate.to_path_buf(),
                inner,
            });
        }
        // `!` は 1 バイトなので、次の候補はその直後から探す。
        from = split + 1;
    }
    Err(format!("アーカイブファイルが見つかりません: {path}"))
}

/// ArchiveLocation の逆変換。ルート（inner が空）は `archive://<abs>!/`。
pub fn format_archive_path(archive: &Path, inner: &str) -> String {
    format!(
        "{ARCHIVE_SCHEME}{}{ARCHIVE_SEPARATOR}{}",
        archive.to_string_lossy(),
        inner.trim_matches('/')
    )
}

/// エントリ名を `/` 区切りのセグメントに分解して正規化する。
/// 戻り値は (空と `.` を除いて `/` で連結したもの, `..` を含んでいたか)。
/// `..` は除去せずそのまま残す（呼び出し側で拒否するため）。
fn clean_entry_name(raw: &str) -> (String, bool) {
    let replaced = raw.replace('\\', "/");
    let mut has_parent_ref = false;
    let segments: Vec<&str> = replaced
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .inspect(|s| {
            if *s == ".." {
                has_parent_ref = true;
            }
        })
        .collect();
    (segments.join("/"), has_parent_ref)
}

/// アーカイブ内のエントリ名を正規化する。`..` を含むもの（パストラバーサル）は None。
fn normalize_entry_name(raw: &str) -> Option<String> {
    match clean_entry_name(raw) {
        (_, true) => None,
        (name, false) => Some(name),
    }
}

/// 利用者（フロント）から来た内側パスを正規化する。`..` を含むものは拒否。
fn normalize_inner(raw: &str) -> Result<String, String> {
    normalize_entry_name(raw)
        .ok_or_else(|| format!("アーカイブ内のパスに .. は使用できません: {raw}"))
}

/// 内側パスの親（ルート直下なら ""）。
fn parent_of(inner: &str) -> &str {
    inner.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

/// 内側パスの末尾セグメント。
fn last_segment(inner: &str) -> &str {
    inner.rsplit_once('/').map(|(_, n)| n).unwrap_or(inner)
}

// ── 形式の振り分け ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TarCodec {
    Plain,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowseFormat {
    Zip,
    Tar(TarCodec),
    SevenZ,
}

/// ファイル名の末尾（小文字化）で形式を判定する。`.tar.gz` のような二重拡張子も末尾で見る。
fn detect_browse_format(archive: &Path) -> Result<BrowseFormat, String> {
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let ends = |suffixes: &[&str]| suffixes.iter().any(|s| name.ends_with(s));
    let format = if ends(&[".zip"]) {
        BrowseFormat::Zip
    } else if ends(&[".tar.gz", ".tgz"]) {
        BrowseFormat::Tar(TarCodec::Gzip)
    } else if ends(&[".tar.bz2", ".tbz2"]) {
        BrowseFormat::Tar(TarCodec::Bzip2)
    } else if ends(&[".tar.xz", ".txz"]) {
        BrowseFormat::Tar(TarCodec::Xz)
    } else if ends(&[".tar.zst", ".tzst"]) {
        BrowseFormat::Tar(TarCodec::Zstd)
    } else if ends(&[".tar"]) {
        BrowseFormat::Tar(TarCodec::Plain)
    } else if ends(&[".7z"]) {
        BrowseFormat::SevenZ
    } else {
        return Err(format!("{UNSUPPORTED_BROWSE_MSG}: {name}"));
    };
    Ok(format)
}

/// tar 系はデコーダを差し替えて tar::Archive に渡すだけなので、ここで共通化する。
fn open_tar(archive: &Path, codec: TarCodec) -> Result<tar::Archive<Box<dyn Read>>, String> {
    let file = BufReader::new(File::open(archive).map_err(|e| e.to_string())?);
    let reader: Box<dyn Read> = match codec {
        TarCodec::Plain => Box::new(file),
        // 連結された gzip / bzip2 / xz ストリームも最後まで読む（Multi* デコーダ）。
        TarCodec::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
        TarCodec::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        TarCodec::Xz => Box::new(xz2::read::XzDecoder::new_multi_decoder(file)),
        TarCodec::Zstd => {
            Box::new(zstd::Decoder::with_buffer(file).map_err(|e| e.to_string())?)
        }
    };
    Ok(tar::Archive::new(reader))
}

/// tar エントリの種別。Some(true)=ディレクトリ、Some(false)=ファイル扱い、None=無視。
/// シンボリックリンク・ハードリンクは（既存の展開処理と同じく）中身の無いファイル扱い。
fn tar_entry_kind(t: tar::EntryType) -> Option<bool> {
    if t.is_dir() {
        Some(true)
    } else if t.is_file()
        || t.is_contiguous()
        || t.is_gnu_sparse()
        || t.is_symlink()
        || t.is_hard_link()
    {
        Some(false)
    } else {
        None
    }
}

fn tar_entry_name(entry: &tar::Entry<'_, Box<dyn Read>>) -> String {
    // path() は OS のパス表現を経由するため、生バイト（GNU long name / PAX 反映済み）を使う。
    String::from_utf8_lossy(&entry.path_bytes()).into_owned()
}

/// ZIP の DOS 日時（タイムゾーン無し）を UNIX 秒に変換する。UTC とみなす。
fn zip_datetime_to_unix(dt: zip::DateTime) -> Option<u64> {
    let (y, m, d) = (dt.year() as i64, dt.month() as i64, dt.day() as i64);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // days_from_civil（Howard Hinnant のアルゴリズム）。
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400
        + dt.hour() as i64 * 3_600
        + dt.minute() as i64 * 60
        + dt.second() as i64;
    u64::try_from(secs).ok()
}

/// 7z の NT 時刻（1601-01-01 からの 100ns 単位）を UNIX 秒に変換する。
fn nt_time_to_unix(t: sevenz_rust2::NtTime) -> Option<u64> {
    const NT_TO_UNIX_EPOCH_SECS: u64 = 11_644_473_600;
    let ticks: u64 = t.into();
    (ticks / 10_000_000).checked_sub(NT_TO_UNIX_EPOCH_SECS)
}

fn sevenz_error(e: sevenz_rust2::Error) -> String {
    use sevenz_rust2::Error as E;
    match &e {
        E::PasswordRequired | E::MaybeBadPassword(_) => ENCRYPTED_7Z_MSG.to_string(),
        // aes256 feature を外しているので、暗号化 7z は AES のメソッド未対応として返ってくる。
        E::UnsupportedCompressionMethod(m) if m.to_uppercase().contains("AES") => {
            ENCRYPTED_7Z_MSG.to_string()
        }
        _ => format!("7z の読み込みに失敗しました: {e}"),
    }
}

fn open_7z(archive: &Path) -> Result<(BufReader<File>, sevenz_rust2::Archive), String> {
    let mut src = BufReader::new(File::open(archive).map_err(|e| e.to_string())?);
    let parsed = sevenz_rust2::Archive::read(&mut src, &sevenz_rust2::Password::empty())
        .map_err(sevenz_error)?;
    Ok((src, parsed))
}

fn sevenz_thread_count() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
}

// ── 一覧の読み取り ─────────────────────────────────────────────────────────

/// エントリを集めつつ、ディレクトリエントリを持たないアーカイブ（tar や一部の zip）の
/// ために中間ディレクトリを合成する。同じパスは 1 件にまとめる（後のものが勝つ）。
#[derive(Default)]
struct EntryCollector {
    map: HashMap<String, ArchiveEntry>,
}

impl EntryCollector {
    fn add(&mut self, raw: &str, is_dir: bool, size: u64, modified: Option<u64>) {
        // `..` を含むエントリ（パストラバーサル）は一覧に出さない。
        let Some(path) = normalize_entry_name(raw) else {
            return;
        };
        if path.is_empty() {
            return; // "./" などアーカイブのルートそのもの
        }
        let mut parent = parent_of(&path);
        while !parent.is_empty() {
            let exists_as_dir = self.map.get(parent).map(|e| e.is_dir).unwrap_or(false);
            if !exists_as_dir {
                self.map.insert(
                    parent.to_string(),
                    ArchiveEntry {
                        path: parent.to_string(),
                        name: last_segment(parent).to_string(),
                        is_dir: true,
                        size: 0,
                        modified: None,
                    },
                );
            }
            parent = parent_of(parent);
        }
        let name = last_segment(&path).to_string();
        self.map.insert(
            path.clone(),
            ArchiveEntry {
                path,
                name,
                is_dir,
                size: if is_dir { 0 } else { size },
                modified,
            },
        );
    }

    fn finish(self) -> Vec<ArchiveEntry> {
        let mut entries: Vec<ArchiveEntry> = self.map.into_values().collect();
        // セグメント単位で並べる（"a" → "a/b" → "a.txt" の順。文字列比較だと '.' < '/' で崩れる）。
        entries.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
        entries
    }
}

/// アーカイブの全エントリを形式によらず統一的に読む（キャッシュを通さない）。
fn read_archive_entries(archive: &Path) -> Result<Vec<ArchiveEntry>, String> {
    let mut collector = EntryCollector::default();
    match detect_browse_format(archive)? {
        BrowseFormat::Zip => {
            let file = File::open(archive).map_err(|e| e.to_string())?;
            let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())?;
            for i in 0..zip.len() {
                // raw で開けば展開器を初期化しない（暗号化エントリでも一覧は出せる）。
                let f = zip.by_index_raw(i).map_err(|e| e.to_string())?;
                let modified = f.last_modified().and_then(zip_datetime_to_unix);
                collector.add(f.name(), f.is_dir(), f.size(), modified);
            }
        }
        BrowseFormat::Tar(codec) => {
            let mut tar = open_tar(archive, codec)?;
            for entry in tar.entries().map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let Some(is_dir) = tar_entry_kind(entry.header().entry_type()) else {
                    continue;
                };
                let name = tar_entry_name(&entry);
                let modified = entry.header().mtime().ok();
                collector.add(&name, is_dir, entry.size(), modified);
            }
        }
        BrowseFormat::SevenZ => {
            let (_, parsed) = open_7z(archive)?;
            for f in &parsed.files {
                if f.is_anti_item() {
                    continue;
                }
                let modified = if f.has_last_modified_date {
                    nt_time_to_unix(f.last_modified_date())
                } else {
                    None
                };
                collector.add(f.name(), f.is_directory(), f.size(), modified);
            }
        }
    }
    Ok(collector.finish())
}

// ── キャッシュ ─────────────────────────────────────────────────────────────
//
// read_dir のたびにアーカイブ全体を走査すると、tar.gz や 7z では階層を 1 つ降りる
// ごとに全展開が走って遅い。一覧をアーカイブの絶対パスをキーに保持し、ファイルの
// mtime / サイズが変わっていたら読み直す。

struct CachedArchive {
    mtime: SystemTime,
    len: u64,
    entries: Arc<Vec<ArchiveEntry>>,
    /// 最終アクセスの順序（単調増加の論理時刻）。LRU の追い出しに使う。
    last_access: u64,
}

type ArchiveCache = Mutex<HashMap<PathBuf, CachedArchive>>;

static ARCHIVE_CACHE: Lazy<ArchiveCache> = Lazy::new(|| Mutex::new(HashMap::new()));
static ARCHIVE_CACHE_CLOCK: AtomicU64 = AtomicU64::new(0);

fn cache_tick() -> u64 {
    ARCHIVE_CACHE_CLOCK.fetch_add(1, Ordering::Relaxed)
}

fn lock_cache(cache: &ArchiveCache) -> std::sync::MutexGuard<'_, HashMap<PathBuf, CachedArchive>> {
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// キャッシュ経由でアーカイブの全エントリを取得する。
fn cached_entries(archive: &Path) -> Result<Arc<Vec<ArchiveEntry>>, String> {
    cached_entries_in(&ARCHIVE_CACHE, archive, read_archive_entries)
}

/// cached_entries の本体。テストで独立したキャッシュと読み取り関数を差し込めるよう分離している。
fn cached_entries_in(
    cache: &ArchiveCache,
    archive: &Path,
    load: impl FnOnce(&Path) -> Result<Vec<ArchiveEntry>, String>,
) -> Result<Arc<Vec<ArchiveEntry>>, String> {
    let meta = std::fs::metadata(archive).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("アーカイブファイルではありません: {}", archive.display()));
    }
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let len = meta.len();

    if let Some(hit) = lock_cache(cache).get_mut(archive) {
        if hit.mtime == mtime && hit.len == len {
            hit.last_access = cache_tick();
            return Ok(hit.entries.clone());
        }
    }

    // 読み取り中はロックを持たない（大きな tar.gz の走査で他のアーカイブの閲覧を止めない）。
    let entries = Arc::new(load(archive)?);

    let mut map = lock_cache(cache);
    map.insert(
        archive.to_path_buf(),
        CachedArchive {
            mtime,
            len,
            entries: entries.clone(),
            last_access: cache_tick(),
        },
    );
    while map.len() > ARCHIVE_CACHE_CAPACITY {
        let oldest = map
            .iter()
            .min_by_key(|(_, c)| c.last_access)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                map.remove(&k);
            }
            None => break,
        }
    }
    Ok(entries)
}

/// アーカイブの一覧キャッシュを捨てる（将来の書き込み対応用）。
#[allow(dead_code)]
pub fn invalidate_archive_cache(path: &Path) {
    lock_cache(&ARCHIVE_CACHE).remove(path);
}

// ── read_dir 用の列挙 ──────────────────────────────────────────────────────

/// 仮想パスの直下 1 階層を FileEntry として返す（fs_commands::read_dir から呼ばれる）。
pub fn read_dir_virtual(path: &str) -> Result<ReadDirResult, String> {
    let loc = parse_archive_path(path)?;
    let entries = cached_entries(&loc.archive)?;

    if !loc.inner.is_empty()
        && !entries
            .iter()
            .any(|e| e.is_dir && e.path == loc.inner)
    {
        return Err(format!("{NO_SUCH_FOLDER_MSG}: {}", loc.inner));
    }

    let mut children: Vec<FileEntry> = entries
        .iter()
        .filter(|e| parent_of(&e.path) == loc.inner)
        .map(|e| FileEntry {
            name: e.name.clone(),
            path: format_archive_path(&loc.archive, &e.path),
            is_dir: e.is_dir,
            is_symlink: false,
            is_hidden: e.name.starts_with('.'),
            size: e.size,
            modified: e.modified,
            extension: if e.is_dir {
                None
            } else {
                Path::new(&e.name)
                    .extension()
                    .map(|x| x.to_string_lossy().to_string())
            },
            created: None,
            permissions: None,
        })
        .collect();

    // 通常の read_dir と同じ並び（ディレクトリ優先、名前の大文字小文字を無視）。
    children.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    Ok(ReadDirResult {
        path: format_archive_path(&loc.archive, &loc.inner),
        entries: children,
    })
}

/// 仮想パスのメタデータ（fs_commands::get_file_metadata から呼ばれる）。
/// アーカイブ内は読み取り専用。ルート（inner が空）はアーカイブ自体をディレクトリとして返す。
pub fn entry_metadata(path: &str) -> Result<FileMetadata, String> {
    let loc = parse_archive_path(path)?;
    let normalized = format_archive_path(&loc.archive, &loc.inner);
    if loc.inner.is_empty() {
        let meta = std::fs::metadata(&loc.archive).map_err(|e| e.to_string())?;
        let name = loc
            .archive
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        return Ok(FileMetadata {
            path: normalized,
            is_hidden: name.starts_with('.'),
            name,
            is_dir: true,
            is_symlink: false,
            readonly: true,
            size: meta.len(),
            created: None,
            modified,
            accessed: None,
            symlink_target: None,
            permissions: None,
        });
    }
    let entries = cached_entries(&loc.archive)?;
    let entry = entries
        .iter()
        .find(|e| e.path == loc.inner)
        .ok_or_else(|| format!("{NO_SUCH_ENTRY_MSG}: {}", loc.inner))?;
    Ok(FileMetadata {
        path: normalized,
        name: entry.name.clone(),
        is_dir: entry.is_dir,
        is_symlink: false,
        is_hidden: entry.name.starts_with('.'),
        readonly: true,
        size: entry.size,
        created: None,
        modified: entry.modified,
        accessed: None,
        symlink_target: None,
        permissions: None,
    })
}

// ── エントリの内容読み出し（プレビュー用）─────────────────────────────────

/// アーカイブ内のファイルエントリ `inner` を開き、その内容を読む Reader を `f` に渡す。
/// zip は該当エントリだけ開く。tar 系は先頭から読み進めて該当エントリで止める。
/// 7z は該当エントリを含むブロックだけを展開する。
fn with_entry_reader<T>(
    archive: &Path,
    inner: &str,
    f: impl FnOnce(&mut dyn Read) -> Result<T, String>,
) -> Result<T, String> {
    let not_found = || format!("{NO_SUCH_ENTRY_MSG}: {inner}");
    match detect_browse_format(archive)? {
        BrowseFormat::Zip => {
            let file = File::open(archive).map_err(|e| e.to_string())?;
            let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())?;
            let mut index = None;
            for i in 0..zip.len() {
                let raw = zip.by_index_raw(i).map_err(|e| e.to_string())?;
                if !raw.is_dir() && normalize_entry_name(raw.name()).as_deref() == Some(inner) {
                    if raw.encrypted() {
                        return Err(ENCRYPTED_ZIP_MSG.to_string());
                    }
                    index = Some(i);
                    // 同名が複数あれば後のものを採用する（一覧の EntryCollector と揃える）。
                }
            }
            let i = index.ok_or_else(not_found)?;
            let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
            f(&mut entry)
        }
        BrowseFormat::Tar(codec) => {
            let mut tar = open_tar(archive, codec)?;
            for entry in tar.entries().map_err(|e| e.to_string())? {
                let mut entry = entry.map_err(|e| e.to_string())?;
                if tar_entry_kind(entry.header().entry_type()) == Some(false)
                    && normalize_entry_name(&tar_entry_name(&entry)).as_deref() == Some(inner)
                {
                    return f(&mut entry);
                }
            }
            Err(not_found())
        }
        BrowseFormat::SevenZ => {
            let (mut src, parsed) = open_7z(archive)?;
            let index = parsed
                .files
                .iter()
                .rposition(|e| {
                    !e.is_directory()
                        && !e.is_anti_item()
                        && normalize_entry_name(e.name()).as_deref() == Some(inner)
                })
                .ok_or_else(not_found)?;
            let Some(block) = parsed.stream_map.file_block_index[index] else {
                // データを持たないエントリ（空ファイル）。
                return f(&mut std::io::empty());
            };
            let target: *const sevenz_rust2::ArchiveEntry = &parsed.files[index];
            let password = sevenz_rust2::Password::empty();
            let mut f = Some(f);
            let mut result = None;
            sevenz_rust2::BlockDecoder::new(
                sevenz_thread_count(),
                block,
                &parsed,
                &password,
                &mut src,
            )
            .for_each_entries(&mut |entry, reader| {
                if std::ptr::eq(entry, target) {
                    if let Some(f) = f.take() {
                        result = Some(f(reader));
                    }
                    return Ok(false);
                }
                // ソリッドブロックでは後続エントリのために読み飛ばす必要がある。
                std::io::copy(reader, &mut std::io::sink())?;
                Ok(true)
            })
            .map_err(sevenz_error)?;
            result.ok_or_else(not_found)?
        }
    }
}

/// `offset` まで読み捨て、そこから最大 `limit` バイトを読む。
fn read_range(reader: &mut dyn Read, offset: u64, limit: u64) -> Result<Vec<u8>, String> {
    std::io::copy(&mut reader.take(offset), &mut std::io::sink()).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

/// 仮想パスのファイルエントリの内容を `offset` から最大 `max_len` バイト返す。
pub fn read_entry_bytes(path: &str, offset: u64, max_len: usize) -> Result<Vec<u8>, String> {
    let loc = parse_archive_path(path)?;
    if loc.inner.is_empty() {
        return Err("アーカイブのルートはファイルではありません".to_string());
    }
    let entries = cached_entries(&loc.archive)?;
    let entry = entries
        .iter()
        .find(|e| e.path == loc.inner)
        .ok_or_else(|| format!("{NO_SUCH_ENTRY_MSG}: {}", loc.inner))?;
    if entry.is_dir {
        return Err(format!("フォルダは読み取れません: {}", loc.inner));
    }
    // 展開爆弾対策: 読み捨て分も含めて MAX_DECOMPRESS_BYTES を超えて展開しない。
    let limit = (max_len as u64).min(MAX_DECOMPRESS_BYTES.saturating_sub(offset));
    with_entry_reader(&loc.archive, &loc.inner, |r| read_range(r, offset, limit))
}

// ── 取り出し ───────────────────────────────────────────────────────────────

/// 取り出し対象として指定された内側パス 1 件。
struct Selection {
    /// 正規化済みの内側パス。"" はアーカイブ全体。
    inner: String,
    /// 出力先の相対パスを作るときに取り除く接頭辞（inner の親）。
    base: String,
}

impl Selection {
    /// 正規化済みのエントリパスがこの指定に含まれるなら、出力先の相対パスを返す。
    fn relative(&self, path: &str) -> Option<String> {
        let inside = self.inner.is_empty()
            || path == self.inner
            || (path.len() > self.inner.len()
                && path.starts_with(&self.inner)
                && path.as_bytes()[self.inner.len()] == b'/');
        if !inside {
            return None;
        }
        if self.base.is_empty() {
            Some(path.to_string())
        } else {
            Some(path[self.base.len() + 1..].to_string())
        }
    }
}

enum ExtractTarget {
    Skip,
    Dir(PathBuf),
    File(PathBuf),
}

/// 取り出しの状態（AppHandle に依存しないのでテストから直接使える）。
struct Extractor<'a> {
    dest: &'a Path,
    selections: Vec<Selection>,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(ProgressPayload),
    total_files: usize,
    total_bytes: u64,
    files_done: usize,
    bytes_done: u64,
}

impl Extractor<'_> {
    fn check_cancel(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("キャンセルされました".to_string())
        } else {
            Ok(())
        }
    }

    /// 生のエントリ名から出力先を決める。選択外は Skip。
    /// 選択範囲に入るエントリが `..` を含む（Zip Slip）ならエラーで止める。
    fn target(&self, raw: &str, is_dir: bool) -> Result<ExtractTarget, String> {
        let (cleaned, has_parent_ref) = clean_entry_name(raw);
        let Some(rel) = self.selections.iter().find_map(|s| s.relative(&cleaned)) else {
            return Ok(ExtractTarget::Skip);
        };
        let traversal = || format!("不正なアーカイブエントリ（パストラバーサル検出）: {raw}");
        if has_parent_ref {
            return Err(traversal());
        }
        if rel.is_empty() {
            return Ok(ExtractTarget::Skip);
        }
        let out = safe_join(self.dest, Path::new(&rel)).ok_or_else(traversal)?;
        Ok(if is_dir {
            ExtractTarget::Dir(out)
        } else {
            ExtractTarget::File(out)
        })
    }

    fn emit(&mut self, file: String, done: bool) {
        let payload = ProgressPayload {
            current: self.files_done,
            total: self.total_files,
            file,
            done,
            bytes_done: self.bytes_done,
            bytes_total: self.total_bytes,
        };
        (self.progress)(payload);
    }

    fn make_dir(&self, out: &Path) -> Result<(), String> {
        std::fs::create_dir_all(out).map_err(|e| e.to_string())
    }

    fn write_file(&mut self, out: &Path, reader: &mut dyn Read) -> Result<(), String> {
        self.check_cancel()?;
        let name = out
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.emit(name, false);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let remaining = MAX_DECOMPRESS_BYTES.saturating_sub(self.bytes_done);
        let mut file = File::create(out).map_err(|e| e.to_string())?;
        let copied = std::io::copy(&mut reader.take(remaining.saturating_add(1)), &mut file);
        drop(file);
        let written = match copied {
            Ok(n) => n,
            Err(e) => {
                let _ = std::fs::remove_file(out);
                return Err(e.to_string());
            }
        };
        if written > remaining {
            let _ = std::fs::remove_file(out);
            return Err(format!(
                "展開後のサイズが上限（{} GB）を超えるため中止しました",
                MAX_DECOMPRESS_BYTES / (1024 * 1024 * 1024)
            ));
        }
        self.files_done += 1;
        self.bytes_done += written;
        Ok(())
    }

    fn handle(&mut self, raw: &str, is_dir: bool, reader: &mut dyn Read) -> Result<(), String> {
        match self.target(raw, is_dir)? {
            ExtractTarget::Skip => Ok(()),
            ExtractTarget::Dir(out) => self.make_dir(&out),
            ExtractTarget::File(out) => self.write_file(&out, reader),
        }
    }
}

/// extract_archive_entries の中核。AppHandle を使わないのでテストから呼べる。
/// 戻り値は取り出したファイル数。
fn extract_entries_core(
    archive: &Path,
    inner_paths: &[String],
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ProgressPayload),
) -> Result<usize, String> {
    if inner_paths.is_empty() {
        return Err("取り出すエントリが指定されていません".to_string());
    }
    let archive_str = archive.to_string_lossy();
    if is_archive_path(&archive_str) || crate::mtp_commands::is_mtp_path(&archive_str) {
        return Err(format!(
            "アーカイブはディスク上のパスで指定してください: {archive_str}"
        ));
    }
    if !archive.is_absolute() {
        return Err(format!("絶対パスを指定してください: {archive_str}"));
    }
    let dest_str = dest.to_string_lossy();
    if is_archive_path(&dest_str)
        || crate::mtp_commands::is_mtp_path(&dest_str)
        || !dest.is_absolute()
    {
        return Err(format!("取り出し先にはローカルの絶対パスを指定してください: {dest_str}"));
    }

    let listing = cached_entries(archive)?;

    let mut selections: Vec<Selection> = Vec::new();
    for raw in inner_paths {
        let inner = normalize_inner(raw)?;
        if !inner.is_empty() && !listing.iter().any(|e| e.path == inner) {
            return Err(format!("{NO_SUCH_ENTRY_MSG}: {inner}"));
        }
        let base = parent_of(&inner).to_string();
        selections.push(Selection { inner, base });
    }

    // 進捗の分母は一覧から求める。
    let (total_files, total_bytes) = listing
        .iter()
        .filter(|e| !e.is_dir && selections.iter().any(|s| s.relative(&e.path).is_some()))
        .fold((0usize, 0u64), |(n, b), e| (n + 1, b.saturating_add(e.size)));

    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;

    let mut ex = Extractor {
        dest,
        selections,
        cancel,
        progress,
        total_files,
        total_bytes,
        files_done: 0,
        bytes_done: 0,
    };
    ex.emit(String::new(), false);

    // ディレクトリ指定は、配下に何も無い（または中間ディレクトリが合成のみの）場合でも作っておく。
    for s in &ex.selections {
        let is_dir = s.inner.is_empty() || listing.iter().any(|e| e.is_dir && e.path == s.inner);
        if is_dir {
            if let Some(rel) = s.relative(&s.inner) {
                if !rel.is_empty() {
                    if let Some(out) = safe_join(dest, Path::new(&rel)) {
                        std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
                    }
                }
            }
        }
    }

    match detect_browse_format(archive)? {
        BrowseFormat::Zip => {
            let file = File::open(archive).map_err(|e| e.to_string())?;
            let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())?;
            for i in 0..zip.len() {
                ex.check_cancel()?;
                let (name, is_dir, encrypted) = {
                    let raw = zip.by_index_raw(i).map_err(|e| e.to_string())?;
                    (raw.name().to_string(), raw.is_dir(), raw.encrypted())
                };
                match ex.target(&name, is_dir)? {
                    ExtractTarget::Skip => {}
                    ExtractTarget::Dir(out) => ex.make_dir(&out)?,
                    ExtractTarget::File(out) => {
                        if encrypted {
                            return Err(ENCRYPTED_ZIP_MSG.to_string());
                        }
                        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
                        ex.write_file(&out, &mut entry)?;
                    }
                }
            }
        }
        BrowseFormat::Tar(codec) => {
            let mut tar = open_tar(archive, codec)?;
            for entry in tar.entries().map_err(|e| e.to_string())? {
                ex.check_cancel()?;
                let mut entry = entry.map_err(|e| e.to_string())?;
                let Some(is_dir) = tar_entry_kind(entry.header().entry_type()) else {
                    continue;
                };
                let name = tar_entry_name(&entry);
                ex.handle(&name, is_dir, &mut entry)?;
            }
        }
        BrowseFormat::SevenZ => {
            let (mut src, parsed) = open_7z(archive)?;
            // ディレクトリとデータを持たないエントリ（空ファイル）は先に処理し、
            // 取り出し対象を含むブロックを洗い出す。
            let mut needed_blocks = vec![false; parsed.blocks.len()];
            for (i, f) in parsed.files.iter().enumerate() {
                if f.is_anti_item() {
                    continue;
                }
                match parsed.stream_map.file_block_index[i] {
                    None => ex.handle(f.name(), f.is_directory(), &mut std::io::empty())?,
                    Some(b) => {
                        if !matches!(ex.target(f.name(), f.is_directory())?, ExtractTarget::Skip) {
                            needed_blocks[b] = true;
                        }
                    }
                }
            }
            let password = sevenz_rust2::Password::empty();
            for (block, needed) in needed_blocks.iter().enumerate() {
                if !needed {
                    continue;
                }
                let mut failure: Option<String> = None;
                sevenz_rust2::BlockDecoder::new(
                    sevenz_thread_count(),
                    block,
                    &parsed,
                    &password,
                    &mut src,
                )
                .for_each_entries(&mut |entry, reader| {
                    if entry.is_anti_item() || entry.is_directory() {
                        std::io::copy(reader, &mut std::io::sink())?;
                        return Ok(true);
                    }
                    let outcome = match ex.target(entry.name(), false) {
                        Ok(ExtractTarget::File(out)) => ex.write_file(&out, reader),
                        Ok(_) => {
                            // ソリッドブロックでは後続エントリのために読み飛ばす。
                            std::io::copy(reader, &mut std::io::sink())?;
                            Ok(())
                        }
                        Err(e) => Err(e),
                    };
                    match outcome {
                        Ok(()) => Ok(true),
                        Err(e) => {
                            failure = Some(e);
                            Ok(false)
                        }
                    }
                })
                .map_err(sevenz_error)?;
                if let Some(e) = failure {
                    return Err(e);
                }
            }
        }
    }

    Ok(ex.files_done)
}

/// アーカイブ内の指定エントリ（ディレクトリなら配下すべて）を dest_dir へ取り出す。
/// 進捗は compress と同じ ProgressPayload を `extract-progress` イベントで流し、
/// cancel_operation でキャンセルできる。戻り値は取り出したファイル数。
#[tauri::command(async)]
pub fn extract_archive_entries(
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    archive_path: String,
    inner_paths: Vec<String>,
    dest_dir: String,
) -> Result<usize, String> {
    let flag = cancel.begin();
    let mut emit = |p: ProgressPayload| {
        let _ = app.emit(EXTRACT_PROGRESS_EVENT, p);
    };
    let result = extract_entries_core(
        Path::new(&archive_path),
        &inner_paths,
        Path::new(&dest_dir),
        &flag,
        &mut emit,
    );
    // 成否にかかわらず完了を流し、進捗表示を閉じられるようにする。
    let n = result.as_ref().copied().unwrap_or(0);
    emit(ProgressPayload {
        current: n,
        total: n,
        file: String::new(),
        done: true,
        bytes_done: 0,
        bytes_total: 0,
    });
    result
}

/// アーカイブ（ディスク上のパス）の全エントリを返す。プレビューパネル・ArchiveBrowser 用。
#[tauri::command(async)]
pub fn list_archive(path: String) -> Result<Vec<ArchiveEntry>, String> {
    let entries = cached_entries(Path::new(&path))?;
    Ok(entries.as_ref().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テスト用の一時ディレクトリ。外部クレートを足さずに済ませるため自前で用意する。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-archive-{tag}-{}", std::process::id()));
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

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn accepts_sources_that_exist() {
        let tmp = TempDir::new("ok");
        let f = tmp.0.join("a.txt");
        std::fs::write(&f, b"a").unwrap();
        assert!(check_compress_sources(&s(&[f.to_str().unwrap()])).is_ok());
    }

    #[test]
    fn refuses_mtp_sources() {
        // 端末上のファイルは通常のファイルシステムに無いため collect_sources に
        // 黙って捨てられ、中身ゼロの zip が「成功」として作られていた。
        let e = check_compress_sources(&s(&["mtp://Apple iPhone/Internal Storage/a.jpg"]))
            .unwrap_err();
        assert!(e.contains("MTP"), "理由の分かるメッセージになっていない: {e}");
    }

    #[test]
    fn refuses_sources_that_disappeared() {
        // 圧縮の直前に USB を抜いた場合。欠けたまま成功するより止める。
        let tmp = TempDir::new("gone");
        let present = tmp.0.join("here.txt");
        std::fs::write(&present, b"x").unwrap();
        let gone = tmp.0.join("removed.txt");

        let e = check_compress_sources(&s(&[
            present.to_str().unwrap(),
            gone.to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(e.contains("removed.txt"), "欠けたパスを示していない: {e}");
    }

    #[test]
    fn refuses_an_empty_selection() {
        assert!(check_compress_sources(&[]).is_err());
    }

    /// 上のガードが要る理由そのもの: collect_sources は存在しないパスを
    /// エラーにせず黙って落とす。
    #[test]
    fn collect_sources_silently_drops_what_it_cannot_see() {
        let missing = vec![PathBuf::from("mtp://Apple iPhone/Internal Storage/a.jpg")];
        assert!(collect_sources(&missing).is_empty());
    }

    // ── archive:// 仮想フォルダ ──────────────────────────────────────────────

    /// 2024-05-06 07:08:10 UTC
    const T_2024: u64 = 1_714_979_290;

    fn vpath(archive: &Path, inner: &str) -> String {
        format!("archive://{}!/{}", archive.display(), inner)
    }

    /// `a.txt` と `dir/b.txt`（ディレクトリエントリ無し）を持つ zip。
    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        use std::io::Write;
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::from_date_and_time(2024, 5, 6, 7, 8, 10).unwrap());
        for (name, data) in files {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    fn sample_zip(path: &Path) {
        make_zip(path, &[("a.txt", b"hello world"), ("dir/b.txt", b"bee")]);
    }

    /// tar をコーデック別に作る。`./src/lib.rs` のような `./` 付きも混ぜる。
    fn make_tar(path: &Path, codec: TarCodec, files: &[(&str, &[u8])]) {
        let file = BufWriter::new(File::create(path).unwrap());
        let writer: Box<dyn std::io::Write> = match codec {
            TarCodec::Plain => Box::new(file),
            TarCodec::Gzip => Box::new(GzEncoder::new(file, Compression::default())),
            TarCodec::Bzip2 => Box::new(bzip2::write::BzEncoder::new(file, bzip2::Compression::default())),
            TarCodec::Xz => Box::new(xz2::write::XzEncoder::new(file, 6)),
            TarCodec::Zstd => Box::new(zstd::Encoder::new(file, 3).unwrap().auto_finish()),
        };
        let mut builder = tar::Builder::new(writer);
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(T_2024);
            header.set_entry_type(tar::EntryType::Regular);
            builder.append_data(&mut header, name, *data).unwrap();
        }
        // into_inner で tar を閉じ、デコーダ側の Drop（gzip / bzip2 / xz / zstd の終端書き出し）を走らせる。
        let w = builder.into_inner().unwrap();
        drop(w);
    }

    const TAR_FILES: &[(&str, &[u8])] = &[
        ("README.md", b"readme"),
        ("src/main.rs", b"fn main() {}"),
        ("./src/lib.rs", b"pub fn lib() {}"),
    ];

    fn names(r: &ReadDirResult) -> Vec<String> {
        r.entries.iter().map(|e| e.name.clone()).collect()
    }

    // ── parse_archive_path / format_archive_path ──

    #[test]
    fn parses_an_ordinary_archive_path() {
        let tmp = TempDir::new("parse-ok");
        let zip = tmp.0.join("a.zip");
        sample_zip(&zip);

        let loc = parse_archive_path(&vpath(&zip, "dir/sub")).unwrap();
        assert_eq!(loc.archive, zip);
        assert_eq!(loc.inner, "dir/sub");

        // 末尾スラッシュ・バックスラッシュ・重複スラッシュは正規化される。
        assert_eq!(parse_archive_path(&vpath(&zip, "dir/sub/")).unwrap().inner, "dir/sub");
        assert_eq!(parse_archive_path(&vpath(&zip, "dir\\sub")).unwrap().inner, "dir/sub");
        assert_eq!(parse_archive_path(&vpath(&zip, "dir//sub")).unwrap().inner, "dir/sub");
    }

    #[test]
    fn parses_the_archive_root() {
        let tmp = TempDir::new("parse-root");
        let zip = tmp.0.join("a.zip");
        sample_zip(&zip);
        let loc = parse_archive_path(&vpath(&zip, "")).unwrap();
        assert_eq!(loc.archive, zip);
        assert_eq!(loc.inner, "");
    }

    #[test]
    fn keeps_windows_style_archive_paths_verbatim() {
        // 形式の組み立てはファイルシステムに触れないので、どの OS でも Windows 表記で確かめられる。
        assert_eq!(
            format_archive_path(Path::new(r"C:\dl\photos.zip"), "2024"),
            r"archive://C:\dl\photos.zip!/2024"
        );
        assert_eq!(
            format_archive_path(Path::new(r"C:\dl\photos.zip"), ""),
            r"archive://C:\dl\photos.zip!/"
        );

        // アーカイブ側の `\` は置換しない（Windows では区切り、Unix ではファイル名の一部）。
        // Unix では `\` を含むファイル名を作り、そのまま選ばれることを確かめる。
        // Windows では一時ディレクトリが `C:\...` なので、通常の絶対パスで同じことを確かめる。
        let tmp = TempDir::new("parse-win");
        #[cfg(unix)]
        let zip = tmp.0.join(r"C:\dl\photos.zip");
        #[cfg(not(unix))]
        let zip = {
            std::fs::create_dir_all(tmp.0.join("dl")).unwrap();
            tmp.0.join("dl").join("photos.zip")
        };
        sample_zip(&zip);
        let loc = parse_archive_path(&format!("archive://{}!/2024\\05/", zip.display())).unwrap();
        assert_eq!(loc.archive, zip);
        assert_eq!(loc.inner, "2024/05");
    }

    #[test]
    fn splits_at_the_first_separator_that_names_a_real_file() {
        // ディレクトリ名 `bar!` の中の x.zip。最初の `!/` で切ると `<tmp>/bar` を探してしまう。
        let tmp = TempDir::new("parse-bang");
        let dir = tmp.0.join("bar!");
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("x.zip");
        sample_zip(&zip);

        let path = format!("archive://{}/bar!/x.zip!/inner", tmp.0.display());
        let loc = parse_archive_path(&path).unwrap();
        assert_eq!(loc.archive, zip);
        assert_eq!(loc.inner, "inner");

        // アーカイブ内側の名前に `!/` が含まれていても、手前で確定するのでそのまま残る。
        let loc = parse_archive_path(&format!("archive://{}!/x!/y", zip.display())).unwrap();
        assert_eq!(loc.inner, "x!/y");
    }

    #[test]
    fn rejects_a_missing_archive() {
        let tmp = TempDir::new("parse-missing");
        let missing = tmp.0.join("nope.zip");
        assert!(parse_archive_path(&vpath(&missing, "a")).is_err());
        // 区切りが無い・スキームが違うものもエラー。
        assert!(parse_archive_path(&format!("archive://{}", missing.display())).is_err());
        assert!(parse_archive_path("/tmp/a.zip!/x").is_err());
        // ディレクトリはアーカイブにならない。
        assert!(parse_archive_path(&vpath(&tmp.0, "x")).is_err());
    }

    #[test]
    fn rejects_parent_segments_in_the_inner_path() {
        let tmp = TempDir::new("parse-dotdot");
        let zip = tmp.0.join("a.zip");
        sample_zip(&zip);
        assert!(parse_archive_path(&vpath(&zip, "../evil")).is_err());
        assert!(parse_archive_path(&vpath(&zip, "dir/../../evil")).is_err());
        assert!(parse_archive_path(&vpath(&zip, "dir\\..\\evil")).is_err());
    }

    #[test]
    fn format_and_parse_round_trip() {
        let tmp = TempDir::new("roundtrip");
        let zip = tmp.0.join("a b.zip");
        sample_zip(&zip);
        for inner in ["", "dir", "dir/sub/file.txt", "x!/y"] {
            let s = format_archive_path(&zip, inner);
            let loc = parse_archive_path(&s).unwrap();
            assert_eq!(loc, ArchiveLocation { archive: zip.clone(), inner: inner.to_string() });
            assert_eq!(format_archive_path(&loc.archive, &loc.inner), s);
        }
        assert!(format_archive_path(&zip, "").ends_with("!/"));
        assert_eq!(format_archive_path(&zip, "/dir/"), format_archive_path(&zip, "dir"));
    }

    // ── read_dir_virtual ──

    #[test]
    fn lists_a_zip_with_synthesized_directories() {
        let tmp = TempDir::new("rd-zip");
        let zip = tmp.0.join("a.zip");
        sample_zip(&zip);

        let root = read_dir_virtual(&vpath(&zip, "")).unwrap();
        assert_eq!(root.path, format_archive_path(&zip, ""));
        assert_eq!(names(&root), vec!["dir", "a.txt"], "ディレクトリ優先で並ぶ");

        let dir = &root.entries[0];
        assert!(dir.is_dir, "dir はディレクトリエントリが無くても合成される");
        assert_eq!(dir.path, format_archive_path(&zip, "dir"));
        assert_eq!(dir.extension, None);
        assert!(!dir.is_symlink);

        let a = &root.entries[1];
        assert!(!a.is_dir);
        assert_eq!(a.size, 11);
        assert_eq!(a.modified, Some(T_2024));
        assert_eq!(a.extension.as_deref(), Some("txt"));
        assert_eq!(a.path, format_archive_path(&zip, "a.txt"));

        // 末尾スラッシュ付きで来ても、返す path は正規化される。
        let sub = read_dir_virtual(&vpath(&zip, "dir/")).unwrap();
        assert_eq!(sub.path, format_archive_path(&zip, "dir"));
        assert_eq!(names(&sub), vec!["b.txt"]);
        assert_eq!(sub.entries[0].modified, Some(T_2024));
        assert_eq!(sub.entries[0].path, format_archive_path(&zip, "dir/b.txt"));

        // 存在しないフォルダ・ファイルを指したらエラー。
        let e = read_dir_virtual(&vpath(&zip, "nope")).unwrap_err();
        assert!(e.contains("フォルダはありません"), "{e}");
        assert!(read_dir_virtual(&vpath(&zip, "a.txt")).is_err());
    }

    #[test]
    fn lists_hidden_entries_and_explicit_directories() {
        let tmp = TempDir::new("rd-zip-hidden");
        let zip = tmp.0.join("h.zip");
        {
            use std::io::Write;
            let mut w = zip::ZipWriter::new(File::create(&zip).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            w.add_directory("empty/", opts).unwrap();
            w.start_file(".hidden", opts).unwrap();
            w.write_all(b"x").unwrap();
            w.finish().unwrap();
        }
        let root = read_dir_virtual(&vpath(&zip, "")).unwrap();
        assert_eq!(names(&root), vec!["empty", ".hidden"]);
        assert!(root.entries[0].is_dir);
        assert!(root.entries[1].is_hidden);
        assert!(read_dir_virtual(&vpath(&zip, "empty")).unwrap().entries.is_empty());
    }

    #[test]
    fn lists_a_tar_gz() {
        let tmp = TempDir::new("rd-tgz");
        let tgz = tmp.0.join("src.tar.gz");
        make_tar(&tgz, TarCodec::Gzip, TAR_FILES);

        let root = read_dir_virtual(&vpath(&tgz, "")).unwrap();
        assert_eq!(names(&root), vec!["src", "README.md"]);
        assert!(root.entries[0].is_dir);
        assert_eq!(root.entries[1].modified, Some(T_2024));

        let src = read_dir_virtual(&vpath(&tgz, "src")).unwrap();
        assert_eq!(names(&src), vec!["lib.rs", "main.rs"], "`./` 付きのエントリも同じ階層に入る");
        assert_eq!(src.entries[1].size, 12);
        assert_eq!(src.entries[1].modified, Some(T_2024));
    }

    #[test]
    fn lists_every_tar_codec() {
        let tmp = TempDir::new("rd-codecs");
        for (name, codec) in [
            ("p.tar", TarCodec::Plain),
            ("g.tgz", TarCodec::Gzip),
            ("b.tar.bz2", TarCodec::Bzip2),
            ("b2.tbz2", TarCodec::Bzip2),
            ("x.tar.xz", TarCodec::Xz),
            ("x2.txz", TarCodec::Xz),
            ("z.tar.zst", TarCodec::Zstd),
            ("z2.TZST", TarCodec::Zstd),
        ] {
            let path = tmp.0.join(name);
            make_tar(&path, codec, TAR_FILES);
            assert_eq!(detect_browse_format(&path).unwrap(), BrowseFormat::Tar(codec), "{name}");
            let src = read_dir_virtual(&vpath(&path, "src")).unwrap();
            assert_eq!(names(&src), vec!["lib.rs", "main.rs"], "{name}");
            let bytes = read_entry_bytes(&vpath(&path, "src/main.rs"), 0, 1024).unwrap();
            assert_eq!(bytes, b"fn main() {}", "{name}");
        }
    }

    #[test]
    fn list_archive_keeps_its_shape_and_drops_trailing_slashes() {
        let tmp = TempDir::new("list-archive");
        let zip = tmp.0.join("l.zip");
        sample_zip(&zip);
        let entries = list_archive(zip.to_string_lossy().to_string()).unwrap();
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["a.txt", "dir", "dir/b.txt"]);
        assert!(entries.iter().all(|e| !e.path.ends_with('/')));
        assert!(list_archive(tmp.0.join("x.rar").to_string_lossy().to_string()).is_err());
    }

    // ── 7z ──

    fn make_7z(path: &Path, files: &[(&str, &[u8])], solid: bool) {
        use sevenz_rust2::{ArchiveEntry as SzEntry, ArchiveWriter, NtTime, SourceReader};
        let nt = NtTime::from((T_2024 + 11_644_473_600) * 10_000_000);
        let entry = |name: &str| {
            let mut e = SzEntry::new_file(name);
            e.has_last_modified_date = true;
            e.last_modified_date = nt;
            e
        };
        let mut w = ArchiveWriter::create(path).unwrap();
        if solid {
            let entries = files.iter().map(|(n, _)| entry(n)).collect();
            let readers = files.iter().map(|(_, d)| SourceReader::from(*d)).collect();
            w.push_archive_entries(entries, readers).unwrap();
        } else {
            for (n, d) in files {
                w.push_archive_entry(entry(n), Some(*d)).unwrap();
            }
        }
        w.finish().unwrap();
    }

    const SZ_FILES: &[(&str, &[u8])] = &[
        ("a.txt", b"hello world"),
        ("dir/b.txt", b"bee"),
        ("dir/sub/c.txt", b"sea"),
    ];

    #[test]
    fn lists_and_reads_7z_solid_and_non_solid() {
        let tmp = TempDir::new("sz");
        for solid in [false, true] {
            let path = tmp.0.join(format!("s{solid}.7z"));
            make_7z(&path, SZ_FILES, solid);
            let root = read_dir_virtual(&vpath(&path, "")).unwrap();
            assert_eq!(names(&root), vec!["dir", "a.txt"]);
            assert_eq!(root.entries[1].modified, Some(T_2024));
            let dir = read_dir_virtual(&vpath(&path, "dir")).unwrap();
            assert_eq!(names(&dir), vec!["sub", "b.txt"]);
            // ソリッドでは前のエントリを読み飛ばした上で目的のエントリが読める。
            assert_eq!(read_entry_bytes(&vpath(&path, "dir/sub/c.txt"), 0, 99).unwrap(), b"sea");
            assert_eq!(read_entry_bytes(&vpath(&path, "dir/b.txt"), 1, 99).unwrap(), b"ee");

            let dest = tmp.0.join(format!("out{solid}"));
            let n = extract_entries_core(&path, &["dir".into()], &dest, &AtomicBool::new(false), &mut |_| {}).unwrap();
            assert_eq!(n, 2);
            assert_eq!(std::fs::read(dest.join("dir/sub/c.txt")).unwrap(), b"sea");
            assert!(!dest.join("a.txt").exists());
        }
    }

    // ── read_entry_bytes ──

    #[test]
    fn reads_entry_bytes_with_offset_and_length() {
        let tmp = TempDir::new("bytes");
        let zip = tmp.0.join("a.zip");
        sample_zip(&zip);
        assert_eq!(read_entry_bytes(&vpath(&zip, "a.txt"), 0, 1024).unwrap(), b"hello world");
        assert_eq!(read_entry_bytes(&vpath(&zip, "a.txt"), 6, 3).unwrap(), b"wor");
        assert_eq!(read_entry_bytes(&vpath(&zip, "a.txt"), 0, 5).unwrap(), b"hello");
        assert!(read_entry_bytes(&vpath(&zip, "a.txt"), 100, 5).unwrap().is_empty());
        assert_eq!(read_entry_bytes(&vpath(&zip, "dir/b.txt"), 0, 10).unwrap(), b"bee");

        // ディレクトリ・ルート・存在しないエントリはエラー。
        assert!(read_entry_bytes(&vpath(&zip, "dir"), 0, 10).is_err());
        assert!(read_entry_bytes(&vpath(&zip, ""), 0, 10).is_err());
        assert!(read_entry_bytes(&vpath(&zip, "nope.txt"), 0, 10).is_err());
    }

    // ── キャッシュ ──

    #[test]
    fn cache_returns_the_same_listing_until_the_file_changes() {
        let tmp = TempDir::new("cache");
        let zip = tmp.0.join("c.zip");
        sample_zip(&zip);
        let cache: ArchiveCache = Mutex::new(HashMap::new());
        let loads = std::cell::Cell::new(0);
        let load = |p: &Path| {
            loads.set(loads.get() + 1);
            read_archive_entries(p)
        };

        let first = cached_entries_in(&cache, &zip, load).unwrap();
        let second = cached_entries_in(&cache, &zip, load).unwrap();
        assert_eq!(loads.get(), 1, "2 回目はキャッシュから返る");
        assert!(Arc::ptr_eq(&first, &second));

        // mtime だけ変えても読み直す。
        let f = File::options().write(true).open(&zip).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(T_2024)).unwrap();
        drop(f);
        let third = cached_entries_in(&cache, &zip, load).unwrap();
        assert_eq!(loads.get(), 2);
        assert!(!Arc::ptr_eq(&first, &third));

        // 中身（サイズ）が変われば読み直し、新しい一覧になる。
        make_zip(&zip, &[("only.txt", b"1")]);
        let fourth = cached_entries_in(&cache, &zip, load).unwrap();
        assert_eq!(loads.get(), 3);
        assert_eq!(fourth.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), vec!["only.txt"]);
    }

    #[test]
    fn cache_evicts_the_least_recently_used_archive() {
        let tmp = TempDir::new("cache-lru");
        let cache: ArchiveCache = Mutex::new(HashMap::new());
        let paths: Vec<PathBuf> = (0..=ARCHIVE_CACHE_CAPACITY)
            .map(|i| {
                let p = tmp.0.join(format!("{i}.zip"));
                sample_zip(&p);
                p
            })
            .collect();
        for p in &paths[..ARCHIVE_CACHE_CAPACITY] {
            cached_entries_in(&cache, p, read_archive_entries).unwrap();
        }
        // 0 番に触っておくと、追い出されるのは 1 番になる。
        cached_entries_in(&cache, &paths[0], read_archive_entries).unwrap();
        cached_entries_in(&cache, &paths[ARCHIVE_CACHE_CAPACITY], read_archive_entries).unwrap();
        let map = cache.lock().unwrap();
        assert_eq!(map.len(), ARCHIVE_CACHE_CAPACITY);
        assert!(map.contains_key(&paths[0]));
        assert!(!map.contains_key(&paths[1]));
    }

    // ── 取り出し ──

    #[test]
    fn extracts_selected_entries_relative_to_their_parent() {
        let tmp = TempDir::new("extract");
        let zip = tmp.0.join("e.zip");
        make_zip(&zip, &[("a.txt", b"A"), ("dir/b.txt", b"B"), ("dir/sub/c.txt", b"C")]);

        let mut events: Vec<ProgressPayload> = Vec::new();
        let dest = tmp.0.join("out");
        let n = extract_entries_core(
            &zip,
            &["dir".to_string()],
            &dest,
            &AtomicBool::new(false),
            &mut |p| events.push(p),
        )
        .unwrap();
        assert_eq!(n, 2);
        assert_eq!(std::fs::read(dest.join("dir").join("b.txt")).unwrap(), b"B");
        assert_eq!(std::fs::read(dest.join("dir").join("sub").join("c.txt")).unwrap(), b"C");
        assert!(!dest.join("a.txt").exists());
        assert!(events.iter().all(|e| e.total == 2 && e.bytes_total == 2));

        // ファイル単体は親を外した名前で取り出す。
        let dest2 = tmp.0.join("out2");
        let n = extract_entries_core(&zip, &["dir/sub/c.txt".into()], &dest2, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(n, 1);
        assert_eq!(std::fs::read(dest2.join("c.txt")).unwrap(), b"C");

        // ルート（""）はアーカイブ全体。
        let dest3 = tmp.0.join("out3");
        let n = extract_entries_core(&zip, &["".into()], &dest3, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(n, 3);
    }

    #[test]
    fn extracts_from_a_tar_gz() {
        let tmp = TempDir::new("extract-tgz");
        let tgz = tmp.0.join("t.tgz");
        make_tar(&tgz, TarCodec::Gzip, TAR_FILES);
        let dest = tmp.0.join("out");
        let n = extract_entries_core(&tgz, &["src".into(), "README.md".into()], &dest, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(n, 3);
        assert_eq!(std::fs::read(dest.join("src").join("lib.rs")).unwrap(), b"pub fn lib() {}");
        assert_eq!(std::fs::read(dest.join("README.md")).unwrap(), b"readme");
    }

    #[test]
    fn extraction_rejects_zip_slip() {
        let tmp = TempDir::new("extract-slip");
        let zip = tmp.0.join("evil.zip");
        make_zip(&zip, &[("../evil.txt", b"pwned"), ("ok.txt", b"ok")]);
        // 一覧には出さない。
        let root = read_dir_virtual(&vpath(&zip, "")).unwrap();
        assert_eq!(names(&root), vec!["ok.txt"]);

        let dest = tmp.0.join("out");
        let e = extract_entries_core(&zip, &["".into()], &dest, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert!(e.contains("パストラバーサル"), "{e}");
        assert!(!tmp.0.join("evil.txt").exists(), "dest の外に書き出してはならない");

        // 呼び出し側から `..` を渡しても拒否する。
        let e = extract_entries_core(&zip, &["../evil".into()], &dest, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert!(e.contains(".."), "{e}");
        assert!(!tmp.0.join("evil").exists());
    }

    #[test]
    fn extraction_validates_its_arguments_and_honours_cancel() {
        let tmp = TempDir::new("extract-args");
        let zip = tmp.0.join("a.zip");
        sample_zip(&zip);
        let dest = tmp.0.join("out");
        let no = AtomicBool::new(false);
        assert!(extract_entries_core(&zip, &[], &dest, &no, &mut |_| {}).is_err());
        assert!(extract_entries_core(&zip, &["missing".into()], &dest, &no, &mut |_| {}).is_err());
        let virt = PathBuf::from(vpath(&zip, ""));
        assert!(extract_entries_core(&virt, &["a.txt".into()], &dest, &no, &mut |_| {}).is_err());
        assert!(extract_entries_core(&zip, &["a.txt".into()], Path::new("relative/out"), &no, &mut |_| {}).is_err());

        let e = extract_entries_core(&zip, &["".into()], &dest, &AtomicBool::new(true), &mut |_| {}).unwrap_err();
        assert!(e.contains("キャンセル"), "{e}");
    }

    #[test]
    fn reports_metadata_for_virtual_paths() {
        let tmp = TempDir::new("meta");
        let zip = tmp.0.join("m.zip");
        sample_zip(&zip);

        let f = entry_metadata(&vpath(&zip, "a.txt")).unwrap();
        assert_eq!(f.path, format_archive_path(&zip, "a.txt"));
        assert_eq!(f.name, "a.txt");
        assert!(!f.is_dir && !f.is_symlink && !f.is_hidden);
        assert!(f.readonly);
        assert_eq!(f.size, 11);
        assert_eq!(f.modified, Some(T_2024));
        assert_eq!((f.created, f.accessed), (None, None));
        assert!(f.symlink_target.is_none() && f.permissions.is_none());

        // 合成ディレクトリ。末尾スラッシュは正規化して返す。
        let d = entry_metadata(&vpath(&zip, "dir/")).unwrap();
        assert!(d.is_dir);
        assert_eq!(d.path, format_archive_path(&zip, "dir"));

        // ルートはアーカイブ自体をディレクトリとして返す。
        let r = entry_metadata(&vpath(&zip, "")).unwrap();
        assert!(r.is_dir && r.readonly);
        assert_eq!(r.name, "m.zip");
        assert_eq!(r.path, format_archive_path(&zip, ""));
        assert_eq!(r.size, std::fs::metadata(&zip).unwrap().len());

        assert!(entry_metadata(&vpath(&zip, "nope.txt")).is_err());
    }

    #[test]
    fn rejects_unsupported_formats() {
        let tmp = TempDir::new("unsupported");
        let rar = tmp.0.join("a.rar");
        std::fs::write(&rar, b"x").unwrap();
        let e = read_dir_virtual(&vpath(&rar, "")).unwrap_err();
        assert!(e.contains("7z"), "対応形式の一覧を含む: {e}");
    }

    #[test]
    fn converts_zip_dos_time_to_unix_seconds() {
        let dt = zip::DateTime::from_date_and_time(2024, 5, 6, 7, 8, 10).unwrap();
        assert_eq!(zip_datetime_to_unix(dt), Some(T_2024));
        let dt = zip::DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(zip_datetime_to_unix(dt), Some(315_532_800));
    }
}
