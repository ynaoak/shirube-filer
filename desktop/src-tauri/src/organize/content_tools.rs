//! MCP の「中身を読む道具」（grep / テキスト・PDF の読み取り）。
//!
//! ファイルの中身は個人情報を含みうるため、`mcp_allow_content`（設定の別スイッチ）が
//! 有効なときだけ動く。パスは [`resolve_within_allowed`] で判定し、下位のエラー文言
//! （許可フォルダ外のパスを含みうる）は AI に返さず固定の英文にする。

use super::read_tools::opaque_err;
use super::settings::{allowed_roots, resolve_within_allowed, AiSettings};
use super::validate::is_ignored;
use crate::fs_commands::{grep_core_skipping, GrepMatch};
use crate::preview_commands::read_text_file_sniffed;
use serde::Serialize;

pub const CONTENT_DISABLED: &str =
    "Reading file contents is disabled in shirube-filer settings (Settings > AI).";
const NOT_TEXT: &str = "Not a text file.";
const NOT_A_FILE: &str = "This path is not a file.";
const NOT_A_FOLDER: &str = "This path is not a folder.";
pub const EXCLUDED: &str = "This file is excluded from AI access.";

pub const DEFAULT_GREP_MAX: usize = 200;
pub const MAX_GREP_MAX: usize = 1000;
pub const DEFAULT_MAX_CHARS: usize = 20_000;
pub const MAX_MAX_CHARS: usize = 100_000;
/// これを超える PDF は読まない。
const MAX_PDF_BYTES: u64 = 50 * 1024 * 1024;
/// テキストとして読む上限（`read_text_file_sniffed` 側の上限と同じ 10MB）。
const MAX_TEXT_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextResult {
    pub text: String,
    pub truncated: bool,
    pub total_chars: usize,
    /// "text" | "pdf"
    pub kind: String,
}

fn require_content(s: &AiSettings) -> Result<(), String> {
    if s.mcp_allow_content {
        Ok(())
    } else {
        Err(CONTENT_DISABLED.to_string())
    }
}

/// 許可フォルダからの相対パスに、整理の対象外の名前（隠し・システムファイル、ダウンロード途中）を含む。
fn is_excluded(s: &AiSettings, p: &std::path::Path) -> bool {
    allowed_roots(s)
        .iter()
        .filter_map(|r| p.strip_prefix(r).ok())
        .min_by_key(|rel| rel.components().count())
        .is_some_and(|rel| rel.components().any(|c| is_ignored(&c.as_os_str().to_string_lossy())))
}

/// 許可フォルダ配下の大小無視の部分一致検索。`max` が 0 なら既定 200、上限 1000。
pub fn grep(s: &AiSettings, path: &str, pattern: &str, max: usize) -> Result<Vec<GrepMatch>, String> {
    require_content(s)?;
    let root = resolve_within_allowed(s, path)?;
    if !root.is_dir() {
        return Err(NOT_A_FOLDER.to_string());
    }
    if is_excluded(s, &root) {
        return Ok(Vec::new());
    }
    let max = if max == 0 { DEFAULT_GREP_MAX } else { max.min(MAX_GREP_MAX) };
    // 隠し・システムファイル、ダウンロード途中のファイルは中身を探さない。
    let found = grep_core_skipping(&root, pattern, max, &|| false, &is_ignored)
        .map_err(opaque_err("Search failed."))?;
    // grep_core は symlink を辿らないが、念のため結果も許可範囲に絞る。
    let roots = allowed_roots(s);
    Ok(found
        .into_iter()
        .filter(|m| {
            std::fs::canonicalize(&m.path)
                .map(|c| roots.iter().any(|r| c.starts_with(r)))
                .unwrap_or(false)
        })
        .collect())
}

/// 先頭から `max_chars` 文字（既定 20000、上限 100000）を返す。切り詰めは文字単位。
pub fn read_text(s: &AiSettings, path: &str, max_chars: usize) -> Result<TextResult, String> {
    require_content(s)?;
    let p = resolve_within_allowed(s, path)?;
    if is_excluded(s, &p) {
        return Err(EXCLUDED.to_string());
    }
    let max_chars = if max_chars == 0 { DEFAULT_MAX_CHARS } else { max_chars.min(MAX_MAX_CHARS) };

    let is_pdf = p
        .extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("pdf"))
        .unwrap_or(false);
    let (full, kind) = if is_pdf {
        (extract_pdf(&p)?, "pdf")
    } else {
        let sniff = read_text_file_sniffed(p.to_string_lossy().into_owned(), MAX_TEXT_BYTES)
            .map_err(opaque_err("Could not read the file."))?;
        if !sniff.is_text {
            return Err(NOT_TEXT.to_string());
        }
        (sniff.content, "text")
    };
    Ok(truncate_chars(full, max_chars, kind))
}

fn truncate_chars(full: String, max_chars: usize, kind: &str) -> TextResult {
    let total_chars = full.chars().count();
    let (text, truncated) = if total_chars > max_chars {
        let end = full.char_indices().nth(max_chars).map(|(i, _)| i).unwrap_or(full.len());
        (full[..end].to_string(), true)
    } else {
        (full, false)
    };
    TextResult { text, truncated, total_chars, kind: kind.to_string() }
}

fn extract_pdf(p: &std::path::Path) -> Result<String, String> {
    let meta = std::fs::metadata(p).map_err(|e| opaque_err("Could not read the file.")(e.to_string()))?;
    if !meta.is_file() {
        return Err(NOT_A_FILE.to_string());
    }
    if meta.len() > MAX_PDF_BYTES {
        return Err("PDF is too large to read (over 50MB).".to_string());
    }
    // 壊れた PDF でパニックしうるため、境界で捕まえる。
    let path = p.to_path_buf();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text(&path)
    }));
    match res {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(e)) => Err(opaque_err("Could not extract text from this PDF.")(e.to_string())),
        Err(_) => Err(opaque_err("Could not extract text from this PDF.")("panic".to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-content-tools-{tag}-{}", std::process::id()));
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

    fn settings(dir: &Path, allow: bool) -> AiSettings {
        AiSettings {
            mcp_enabled: true,
            allowed_folders: vec![dir.to_string_lossy().into_owned()],
            mcp_allow_content: allow,
            ..Default::default()
        }
    }

    fn s_of(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn disabled_switch_rejects_both() {
        let t = TempDir::new("off");
        let f = t.0.join("a.txt");
        std::fs::write(&f, "hello").unwrap();
        let s = settings(&t.0, false);
        assert_eq!(grep(&s, &s_of(&t.0), "hello", 0).unwrap_err(), CONTENT_DISABLED);
        assert_eq!(read_text(&s, &s_of(&f), 0).unwrap_err(), CONTENT_DISABLED);
    }

    #[test]
    fn outside_allowed_is_rejected() {
        let t = TempDir::new("outside");
        let allowed = t.0.join("allowed");
        let other = t.0.join("other");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let f = other.join("secret.txt");
        std::fs::write(&f, "hello").unwrap();
        let s = settings(&allowed, true);
        assert_eq!(read_text(&s, &s_of(&f), 0).unwrap_err(), crate::organize::settings::OUTSIDE_ALLOWED);
        assert_eq!(grep(&s, &s_of(&other), "hello", 0).unwrap_err(), crate::organize::settings::OUTSIDE_ALLOWED);
    }

    #[test]
    fn grep_finds_matches_inside_allowed() {
        let t = TempDir::new("grep");
        std::fs::write(t.0.join("a.txt"), "one\nNeedle here\nthree").unwrap();
        std::fs::write(t.0.join("b.txt"), "nothing").unwrap();
        let s = settings(&t.0, true);
        let r = grep(&s, &s_of(&t.0), "needle", 0).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].line_number, 2);
    }

    #[test]
    fn grep_rejects_a_file_path() {
        let t = TempDir::new("grep-file");
        let f = t.0.join("a.txt");
        std::fs::write(&f, "needle").unwrap();
        let s = settings(&t.0, true);
        assert_eq!(grep(&s, &s_of(&f), "needle", 0).unwrap_err(), NOT_A_FOLDER);
    }

    #[cfg(unix)]
    #[test]
    fn grep_does_not_leak_through_symlink() {
        let t = TempDir::new("grep-link");
        let allowed = t.0.join("allowed");
        let other = t.0.join("other");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("x.txt"), "needle").unwrap();
        std::os::unix::fs::symlink(&other, allowed.join("link")).unwrap();
        std::os::unix::fs::symlink(other.join("x.txt"), allowed.join("y.txt")).unwrap();
        let s = settings(&allowed, true);
        assert!(grep(&s, &s_of(&allowed), "needle", 0).unwrap().is_empty());
    }

    #[test]
    fn hidden_and_partial_files_are_not_read() {
        let t = TempDir::new("hidden");
        std::fs::create_dir_all(t.0.join(".secret")).unwrap();
        std::fs::write(t.0.join(".env.txt"), "needle").unwrap();
        std::fs::write(t.0.join(".secret/a.txt"), "needle").unwrap();
        std::fs::write(t.0.join("dl.txt.part"), "needle").unwrap();
        std::fs::write(t.0.join("ok.txt"), "needle").unwrap();
        let s = settings(&t.0, true);
        let r = grep(&s, &s_of(&t.0), "needle", 0).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].path.ends_with("ok.txt"));
        assert!(grep(&s, &s_of(&t.0.join(".secret")), "needle", 0).unwrap().is_empty());
        assert_eq!(read_text(&s, &s_of(&t.0.join(".env.txt")), 0).unwrap_err(), EXCLUDED);
        assert_eq!(read_text(&s, &s_of(&t.0.join(".secret/a.txt")), 0).unwrap_err(), EXCLUDED);
        assert_eq!(read_text(&s, &s_of(&t.0.join("dl.txt.part")), 0).unwrap_err(), EXCLUDED);
        assert!(read_text(&s, &s_of(&t.0.join("ok.txt")), 0).is_ok());
    }

    #[test]
    fn read_text_truncates_by_chars() {
        let t = TempDir::new("trunc");
        let f = t.0.join("jp.txt");
        std::fs::write(&f, "あいうえおかきくけこ").unwrap();
        let s = settings(&t.0, true);
        let r = read_text(&s, &s_of(&f), 3).unwrap();
        assert_eq!(r.text, "あいう");
        assert!(r.truncated);
        assert_eq!(r.total_chars, 10);
        assert_eq!(r.kind, "text");
        let r = read_text(&s, &s_of(&f), 100).unwrap();
        assert!(!r.truncated);
        assert_eq!(r.text.chars().count(), 10);
    }

    #[test]
    fn read_text_caps_max_chars() {
        let t = TempDir::new("cap");
        let f = t.0.join("big.txt");
        std::fs::write(&f, "a".repeat(150_000)).unwrap();
        let s = settings(&t.0, true);
        let r = read_text(&s, &s_of(&f), 10_000_000).unwrap();
        assert_eq!(r.text.chars().count(), MAX_MAX_CHARS);
        assert!(r.truncated);
        assert_eq!(r.total_chars, 150_000);
        assert_eq!(read_text(&s, &s_of(&f), 0).unwrap().text.len(), DEFAULT_MAX_CHARS);
    }

    #[test]
    fn binary_is_not_text() {
        let t = TempDir::new("bin");
        let f = t.0.join("blob.dat");
        std::fs::write(&f, [0u8, 1, 2, 0, 255, 254, 0, 0, 7, 0]).unwrap();
        let s = settings(&t.0, true);
        assert_eq!(read_text(&s, &s_of(&f), 0).unwrap_err(), NOT_TEXT);
    }

    #[test]
    fn corrupt_pdf_errors_without_panic() {
        let t = TempDir::new("badpdf");
        let s = settings(&t.0, true);
        let random: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let f1 = t.0.join("random.pdf");
        std::fs::write(&f1, &random).unwrap();
        let f2 = t.0.join("fake.pdf");
        std::fs::write(&f2, b"%PDF-1.4\nthis is not really a pdf\n%%EOF").unwrap();
        let f3 = t.0.join("empty.pdf");
        std::fs::write(&f3, b"").unwrap();
        for f in [f1, f2, f3] {
            let e = read_text(&s, &s_of(&f), 0).unwrap_err();
            assert_eq!(e, "Could not extract text from this PDF.");
        }
    }

    #[test]
    fn reads_minimal_pdf() {
        let t = TempDir::new("pdf");
        let f = t.0.join("hello.pdf");
        std::fs::write(&f, minimal_pdf("Hello PDF")).unwrap();
        let s = settings(&t.0, true);
        let r = read_text(&s, &s_of(&f), 0).unwrap();
        assert_eq!(r.kind, "pdf");
        assert!(r.text.contains("Hello PDF"), "got: {:?}", r.text);
    }

    fn minimal_pdf(text: &str) -> Vec<u8> {
        let content = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![];
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).into_bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).into_bytes());
        for off in offsets {
            out.extend(format!("{off:010} 00000 n \n").into_bytes());
        }
        out.extend(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1)
                .into_bytes(),
        );
        out
    }
}
