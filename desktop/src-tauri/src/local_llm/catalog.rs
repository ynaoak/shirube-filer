//! 固定のモデルカタログ（GGUF）と、搭載 RAM に応じたおすすめ判定。

use serde::Serialize;
use std::path::{Path, PathBuf};

pub struct ModelInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    pub min_ram_gb: u32,
    pub license: &'static str,
}

/// 大きい順（おすすめ判定はこの順で最初に RAM 条件を満たすものを選ぶ）。
/// URL はリポジトリのコミット（`resolve/<sha>`）に固定する。`main` だとファイルが差し替わったとき
/// 途中まで取った `.part` と食い違い、SHA-256 の不一致で失敗するため。コミットを上げるときは
/// HEAD で `x-linked-size` と `x-linked-etag`（= SHA-256）が size / sha256 と一致することを確かめる。
static CATALOG: [ModelInfo; 3] = [
    ModelInfo {
        id: "qwen3.6-35b-a3b",
        name: "Qwen3.6-35B-A3B",
        url: "https://huggingface.co/ggml-org/Qwen3.6-35B-A3B-GGUF/resolve/52f9f9b8052fb9c8b69bba4a95eda0f319ac3d2a/Qwen3.6-35B-A3B-Q4_K_M.gguf",
        size: 20_542_732_576,
        sha256: "f4ffe03c9139e6a905a5d346f77d9fabdd179367c3280dfd005d1e75ca5ed8c8",
        min_ram_gb: 32,
        license: "Apache-2.0",
    },
    ModelInfo {
        id: "gemma-4-26b-a4b",
        name: "Gemma 4 26B-A4B",
        url: "https://huggingface.co/ggml-org/gemma-4-26B-A4B-it-GGUF/resolve/1ca99aae748b4b01f609fa51eb23682ee5f00b85/gemma-4-26B-A4B-it-Q4_0.gguf",
        size: 14_618_145_824,
        sha256: "d208665ab1cd3a69f7a9a4bc59430e8448c8093d9b06334f566ac59d6d504a03",
        min_ram_gb: 24,
        license: "Apache-2.0",
    },
    ModelInfo {
        id: "gpt-oss-20b",
        name: "gpt-oss-20b",
        url: "https://huggingface.co/ggml-org/gpt-oss-20b-GGUF/resolve/41e8a94d15d62070b36cf4553a0250717ecf46b8/gpt-oss-20b-MXFP4.gguf",
        size: 12_109_566_624,
        sha256: "27cd6c432c7672cb812a92f611cf3ba7bbc35928262bb1e1253ff4ee6ae35901",
        min_ram_gb: 16,
        license: "Apache-2.0 (gpt-oss usage policy applies)",
    },
];

pub fn catalog() -> &'static [ModelInfo] {
    &CATALOG
}

pub fn find(id: &str) -> Option<&'static ModelInfo> {
    catalog().iter().find(|m| m.id == id)
}

/// 搭載 RAM（バイト）が `min_ram_gb` を満たすか。OS 予約分で表示より少なく報告される
/// （32GB 搭載 PC が 31.x GiB 等）ので、GiB ではなく 10^9 バイト単位で比べる。
fn ram_ok(total_ram: u64, min_ram_gb: u32) -> bool {
    total_ram / 1_000_000_000 >= u64::from(min_ram_gb)
}

/// RAM 条件を満たす最大のモデル。どれも満たさなければ None。
pub fn recommended_id(total_ram: u64) -> Option<&'static str> {
    catalog()
        .iter()
        .filter(|m| ram_ok(total_ram, m.min_ram_gb))
        .max_by_key(|m| m.size)
        .map(|m| m.id)
}

pub fn model_file(models_dir: &Path, id: &str) -> PathBuf {
    models_dir.join(format!("{id}.gguf"))
}

pub fn part_file(models_dir: &Path, id: &str) -> PathBuf {
    models_dir.join(format!("{id}.gguf.part"))
}

/// カタログ外の id は None（パス組み立てに任意文字列を使わせない）。
pub fn model_path(models_dir: &Path, id: &str) -> Option<PathBuf> {
    find(id).map(|m| model_file(models_dir, m.id))
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub min_ram_gb: u32,
    pub license: String,
    pub installed: bool,
    pub partial_bytes: u64,
    pub recommended: bool,
    pub ram_ok: bool,
    pub active: bool,
}

pub fn statuses(models_dir: &Path, total_ram: u64, active: Option<&str>) -> Vec<ModelStatus> {
    let rec = recommended_id(total_ram);
    catalog()
        .iter()
        .map(|m| {
            let installed = model_file(models_dir, m.id).is_file();
            let partial_bytes = if installed {
                0
            } else {
                std::fs::metadata(part_file(models_dir, m.id)).map(|md| md.len()).unwrap_or(0)
            };
            ModelStatus {
                id: m.id.into(),
                name: m.name.into(),
                size: m.size,
                min_ram_gb: m.min_ram_gb,
                license: m.license.into(),
                installed,
                partial_bytes,
                recommended: rec == Some(m.id),
                ram_ok: ram_ok(total_ram, m.min_ram_gb),
                active: active == Some(m.id),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shirube-catalog-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn recommended_by_ram() {
        assert_eq!(recommended_id(8 * GIB), None);
        assert_eq!(recommended_id(16 * GIB), Some("gpt-oss-20b"));
        assert_eq!(recommended_id(24 * GIB), Some("gemma-4-26b-a4b"));
        assert_eq!(recommended_id(32 * GIB), Some("qwen3.6-35b-a3b"));
        assert_eq!(recommended_id(64 * GIB), Some("qwen3.6-35b-a3b"));
        // OS 予約で 31.8 GiB と報告される 32GB 搭載機
        assert_eq!(recommended_id(34_144_000_000), Some("qwen3.6-35b-a3b"));
    }

    #[test]
    fn statuses_reflect_files_and_active() {
        let d = tmp("st");
        std::fs::write(model_file(&d, "gpt-oss-20b"), b"x").unwrap();
        std::fs::write(part_file(&d, "gemma-4-26b-a4b"), b"12345").unwrap();
        let s = statuses(&d, 16 * GIB, Some("gpt-oss-20b"));
        assert_eq!(s.len(), 3);
        let gpt = s.iter().find(|m| m.id == "gpt-oss-20b").unwrap();
        assert!(gpt.installed && gpt.active && gpt.recommended && gpt.ram_ok);
        assert_eq!(gpt.partial_bytes, 0);
        let gemma = s.iter().find(|m| m.id == "gemma-4-26b-a4b").unwrap();
        assert!(!gemma.installed && !gemma.active && !gemma.ram_ok && !gemma.recommended);
        assert_eq!(gemma.partial_bytes, 5);
        let qwen = s.iter().find(|m| m.id == "qwen3.6-35b-a3b").unwrap();
        assert!(!qwen.ram_ok && qwen.partial_bytes == 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn urls_are_pinned_to_a_commit() {
        for m in &CATALOG {
            let rev = m.url.split("/resolve/").nth(1).and_then(|r| r.split('/').next()).unwrap_or("");
            assert!(rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()), "{}: {}", m.id, m.url);
            assert!(m.url.starts_with("https://huggingface.co/ggml-org/"), "{}", m.url);
        }
    }

    #[test]
    fn model_path_rejects_unknown_ids() {
        let d = Path::new("/m");
        assert_eq!(model_path(d, "gpt-oss-20b"), Some(d.join("gpt-oss-20b.gguf")));
        assert_eq!(model_path(d, "../evil"), None);
        assert_eq!(model_path(d, "nope"), None);
    }
}
