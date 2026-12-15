use serde::Serialize;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_PREVIEW_BYTES: usize = 10 * 1024 * 1024; // 10 MB

/// バイト列の先頭サンプルからテキストファイルらしいかを推定する。
/// git 同様に NUL バイトを含めばバイナリ、加えて制御文字の比率が高ければ
/// バイナリとみなす。UTF-8 か否かは問わない（Shift_JIS 等も表示可能とする）。
fn looks_like_text(sample: &[u8]) -> bool {
    if sample.is_empty() {
        return true;
    }
    if sample.contains(&0) {
        return false;
    }
    // タブ/改行/復帰/フォームフィード以外の制御文字を「怪しい」とカウント。
    let suspicious = sample
        .iter()
        .filter(|&&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0c))
        .count();
    // 怪しいバイトが 10% 未満ならテキストとみなす。
    suspicious.saturating_mul(100) / sample.len() < 10
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSniff {
    /// テキストとして表示可能と判定されたか。
    pub is_text: bool,
    /// テキストと判定された場合の内容（バイナリなら空文字）。
    pub content: String,
}

/// ファイルの内容を読み、テキストとして表示可能かを判定して返す。
/// 拡張子に依らず「表示できると判定できたもの」はテキストとして扱えるようにする。
#[tauri::command(async)]
pub fn read_text_file_sniffed(path: String, max_bytes: usize) -> Result<TextSniff, String> {
    let buf = read_head(&path, max_bytes.min(MAX_PREVIEW_BYTES), PREVIEW_ONLY_REGULAR)?;

    // 判定は先頭 8KB のサンプルで行う。
    let sample_len = buf.len().min(8192);
    if !looks_like_text(&buf[..sample_len]) {
        return Ok(TextSniff { is_text: false, content: String::new() });
    }
    Ok(TextSniff { is_text: true, content: bytes_to_string(buf) })
}

const PREVIEW_ONLY_REGULAR: &str = "通常ファイルのみプレビュー可能です";
const READ_ONLY_REGULAR: &str = "通常ファイルのみ読み取り可能です";
/// read_file_as_data_url が扱う上限（20 MB）。
const MAX_DATA_URL_BYTES: u64 = 20 * 1024 * 1024;

/// 通常ファイルを開く。デバイスファイル・名前付きパイプ・ソケット等は `not_regular` で拒否する。
fn open_regular_file(path: &str, not_regular: &str) -> Result<(std::fs::File, std::fs::Metadata), String> {
    validate_path(path)?;
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(not_regular.to_string());
    }
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    Ok((file, meta))
}

/// ファイル先頭から最大 `capped` バイトを読む。`archive://` 仮想パスならアーカイブ内の
/// エントリから読む。
fn read_head(path: &str, capped: usize, not_regular: &str) -> Result<Vec<u8>, String> {
    if crate::archive_commands::is_archive_path(path) {
        return crate::archive_commands::read_entry_bytes(path, 0, capped);
    }
    let (mut file, _) = open_regular_file(path, not_regular)?;
    let mut buf = vec![0u8; capped];
    let n = file.read(&mut buf[..capped]).map_err(|e| e.to_string())?;
    buf.truncate(n);
    Ok(buf)
}

/// UTF-8 として不正なバイトは置換文字にして文字列化する。
fn bytes_to_string(buf: Vec<u8>) -> String {
    String::from_utf8(buf).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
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

#[tauri::command(async)]
pub fn read_text_file(path: String, max_bytes: usize) -> Result<String, String> {
    // Reject device files, named pipes, sockets, etc. — only regular files.
    let buf = read_head(&path, max_bytes.min(MAX_PREVIEW_BYTES), PREVIEW_ONLY_REGULAR)?;
    Ok(bytes_to_string(buf))
}

/// Write text content to a file (used by the built-in editor).
#[tauri::command(async)]
pub fn write_text_file(path: String, content: String) -> Result<(), String> {
    if crate::archive_commands::is_archive_path(&path) {
        return Err("アーカイブ内のファイルは編集できません".to_string());
    }
    validate_path(&path)?;
    let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("通常ファイルのみ書き込み可能です".to_string());
    }
    std::fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())
}

/// Read a file and return it as a base64 data URL (for image preview).
#[tauri::command(async)]
pub fn read_file_as_data_url(path: String, mime_type: String) -> Result<String, String> {
    let too_large = || "ファイルが大きすぎます（20MB 超）".to_string();
    let bytes = if crate::archive_commands::is_archive_path(&path) {
        // 上限 + 1 バイトまで読み、超えていれば大きすぎると判定する。
        let bytes = crate::archive_commands::read_entry_bytes(
            &path,
            0,
            (MAX_DATA_URL_BYTES + 1) as usize,
        )?;
        if bytes.len() as u64 > MAX_DATA_URL_BYTES {
            return Err(too_large());
        }
        bytes
    } else {
        let (mut file, meta) = open_regular_file(&path, READ_ONLY_REGULAR)?;
        if meta.len() > MAX_DATA_URL_BYTES {
            return Err(too_large());
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        bytes
    };
    use base64::engine::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{};base64,{}", mime_type, b64))
}

/// Read raw bytes from a file for hex viewing. Returns base64-encoded bytes.
#[tauri::command(async)]
pub fn read_file_bytes(path: String, offset: u64, length: usize) -> Result<Vec<u8>, String> {
    let capped = length.min(65536); // max 64 KB per call
    if crate::archive_commands::is_archive_path(&path) {
        return crate::archive_commands::read_entry_bytes(&path, offset, capped);
    }
    let (mut file, _) = open_regular_file(&path, READ_ONLY_REGULAR)?;
    file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; capped];
    let n = file.read(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(n);
    Ok(buf)
}
