//! 整理案のデータ型と、対象フォルダ直下の列挙・指紋。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    /// UNIX 秒
    pub modified: Option<u64>,
    pub extension: Option<String>,
}

/// すべてのパスは `OrganizePlan::root` 配下の絶対パス文字列。
/// Mkdir / Move はフェーズ2（Move は直下のファイルのみ）。それ以外は root 配下の任意の深さを指せる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum PlanOp {
    Mkdir { path: String },
    Move { from: String, to: String },
    /// `to` は存在しない新しいパス（上書きしない）。
    Copy { from: String, to: String },
    Tag { path: String, add: Vec<String>, remove: Vec<String> },
    /// `color` は "#rrggbb"、None は解除。
    Label { path: String, color: Option<String> },
    /// `format` は "zip" | "targz" | "zstd"。`to` の拡張子は順に .zip / .tar.gz / .tar.zst。
    Compress { sources: Vec<String>, to: String, format: String },
    /// `to_dir` は存在しない新しいフォルダ（実行側が作ってから展開する）。
    Extract { archive: String, to_dir: String },
    /// ゴミ箱へ送る（完全削除はしない）。
    Trash { path: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PlanSource {
    Local { model: String },
    Mcp { client: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizePlan {
    pub id: String,
    /// 現在は 1
    pub version: u32,
    pub source: PlanSource,
    pub root: String,
    pub request: String,
    pub created_at: u64,
    pub root_fingerprint: String,
    pub ops: Vec<PlanOp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RejectReason {
    InvalidName,
    ReservedName,
    OutsideRoot,
    TooDeep,
    ExtensionChanged,
    SourceMissing,
    SourceNotFile,
    DuplicateSource,
    WouldOverwrite,
    /// 同じ案の Move の移動元を、別の操作が参照している（またはゴミ箱行きのフォルダに書き込む）
    ConflictsWithMove,
    /// カラーラベルが "#rrggbb" ではない
    InvalidColor,
    /// 対応していない圧縮形式・アーカイブの拡張子
    UnsupportedArchive,
    /// 圧縮するフォルダの中の項目が多すぎる
    TooManyFiles,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedOp {
    pub op: PlanOp,
    pub reason: RejectReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedPlan {
    pub plan: OrganizePlan,
    pub ok: Vec<PlanOp>,
    pub rejected: Vec<RejectedOp>,
    /// `root_fingerprint` が現在のフォルダ内容と一致しない
    pub stale: bool,
}

/// `root` 直下のみを列挙する（隠しファイルも含む）。
/// symlink は `is_dir=false` のまま扱う（リンク先は辿らない）。
pub fn read_entries(root: &Path) -> Result<Vec<Entry>, String> {
    let rd = std::fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let mut out = Vec::new();
    for item in rd {
        let item = item.map_err(|e| e.to_string())?;
        let meta = std::fs::symlink_metadata(item.path()).map_err(|e| e.to_string())?;
        let name = item.file_name().to_string_lossy().into_owned();
        let is_dir = meta.file_type().is_dir();
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let extension = if is_dir {
            None
        } else {
            Path::new(&name)
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
        };
        out.push(Entry {
            path: root.join(&name).to_string_lossy().into_owned(),
            name,
            is_dir,
            size: meta.len(),
            modified,
            extension,
        });
    }
    Ok(out)
}

/// `root` に相対区画をネイティブの区切りで連結した絶対パス文字列。
pub fn join_rel<S: AsRef<str>>(root: &str, segs: &[S]) -> String {
    let mut p = std::path::PathBuf::from(root);
    for s in segs {
        p.push(s.as_ref());
    }
    p.to_string_lossy().into_owned()
}

/// (name, size, modified) を名前順に並べた sha256 の hex。
pub fn fingerprint(entries: &[Entry]) -> String {
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut h = Sha256::new();
    for e in sorted {
        h.update(e.name.as_bytes());
        h.update([0u8]);
        h.update(e.size.to_le_bytes());
        h.update([0u8]);
        match e.modified {
            Some(m) => {
                h.update([1u8]);
                h.update(m.to_le_bytes());
            }
            None => h.update([0u8]),
        }
        h.update(b"\n");
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
