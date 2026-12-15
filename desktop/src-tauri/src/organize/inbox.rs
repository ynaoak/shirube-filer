//! MCP サーバーが書き出した整理案の受け取り箱。

use crate::organize::model::{OrganizePlan, PlanSource};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxItem {
    pub id: String,
    pub created_at: u64,
    pub root: String,
    pub source: PlanSource,
}

/// 英数とハイフンのみ（パス区切りやドットを排除する）。
fn check_id(id: &str) -> Result<(), String> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Ok(())
    } else {
        Err(format!("不正な整理案 ID です: {id}"))
    }
}

/// 一時ファイルに書いてから rename する（監視側に書きかけを見せない）。
pub fn write_plan_at(dir: &Path, plan: &OrganizePlan) -> Result<(), String> {
    check_id(&plan.id)?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(plan).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{}.json.tmp", plan.id));
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir.join(format!("{}.json", plan.id))).map_err(|e| e.to_string())
}

/// 古い順（created_at、同値は id 順）。壊れた JSON は stderr に出して飛ばす。
pub fn list_plans_at(dir: &Path) -> Vec<InboxItem> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for ent in rd.flatten() {
        let path = ent.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let parsed = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<OrganizePlan>(&s).map_err(|e| e.to_string()));
        match parsed {
            Ok(p) => {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if p.id != stem || check_id(stem).is_err() {
                    eprintln!("organize inbox: skip {}: id mismatch", path.display());
                    continue;
                }
                items.push(InboxItem {
                    id: stem.to_string(),
                    created_at: p.created_at,
                    root: p.root,
                    source: p.source,
                });
            }
            Err(e) => eprintln!("organize inbox: skip {}: {e}", path.display()),
        }
    }
    items.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    items
}

/// 読むだけ（削除しない）。ユーザーが実行か破棄を決めるまで inbox に残す。
pub fn peek_plan_at(dir: &Path, id: &str) -> Result<OrganizePlan, String> {
    check_id(id)?;
    let path = dir.join(format!("{id}.json"));
    let s = std::fs::read_to_string(&path).map_err(|e| format!("{id}: {e}"))?;
    let plan: OrganizePlan = serde_json::from_str(&s).map_err(|e| format!("{id}: {e}"))?;
    if plan.id != id {
        return Err(format!("{id}: ファイル名と整理案 ID が一致しません"));
    }
    Ok(plan)
}

/// 削除する。すでに無ければ成功扱い。
pub fn discard_plan_at(dir: &Path, id: &str) -> Result<(), String> {
    check_id(id)?;
    match std::fs::remove_file(dir.join(format!("{id}.json"))) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{id}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "shirube-organize-inbox-{tag}-{}",
                std::process::id()
            ));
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

    fn plan(id: &str, created_at: u64) -> OrganizePlan {
        OrganizePlan {
            id: id.into(),
            version: 1,
            source: PlanSource::Mcp {
                client: "test".into(),
            },
            root: "/r".into(),
            request: "req".into(),
            created_at,
            root_fingerprint: "fp".into(),
            ops: vec![],
        }
    }

    #[test]
    fn inbox_order_peek_discard_and_corrupt() {
        let t = TempDir::new("all");
        write_plan_at(&t.0, &plan("c-3", 300)).unwrap();
        write_plan_at(&t.0, &plan("a-1", 100)).unwrap();
        write_plan_at(&t.0, &plan("b-2", 200)).unwrap();
        std::fs::write(t.0.join("bad.json"), "{nope").unwrap();
        std::fs::write(t.0.join("note.txt"), "x").unwrap();

        let ids: Vec<String> = list_plans_at(&t.0).into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["a-1", "b-2", "c-3"]);
        // tmp ファイルは残らない
        assert!(!t.0.join("a-1.json.tmp").exists());

        // peek は読むだけで消さない
        let got = peek_plan_at(&t.0, "b-2").unwrap();
        assert_eq!(got, plan("b-2", 200));
        assert!(t.0.join("b-2.json").exists());
        assert_eq!(list_plans_at(&t.0).len(), 3);
        // discard で消える。もう無くても成功
        discard_plan_at(&t.0, "b-2").unwrap();
        assert!(!t.0.join("b-2.json").exists());
        discard_plan_at(&t.0, "b-2").unwrap();
        assert!(peek_plan_at(&t.0, "b-2").is_err());
        assert_eq!(list_plans_at(&t.0).len(), 2);

        assert!(peek_plan_at(&t.0, "../a-1").is_err());
        assert!(peek_plan_at(&t.0, "").is_err());
        assert!(discard_plan_at(&t.0, "../a-1").is_err());
        assert!(discard_plan_at(&t.0, "").is_err());
        assert!(t.0.join("a-1.json").exists());
        assert!(write_plan_at(&t.0, &plan("../x", 1)).is_err());
        assert!(list_plans_at(&t.0.join("nonexistent")).is_empty());
    }

    #[test]
    fn id_mismatch_is_not_listed_and_not_peeked() {
        let t = TempDir::new("mismatch");
        let json = serde_json::to_string(&plan("real-id", 1)).unwrap();
        std::fs::write(t.0.join("other-name.json"), json).unwrap();
        assert!(list_plans_at(&t.0).is_empty());
        assert!(peek_plan_at(&t.0, "other-name").is_err());
        assert!(t.0.join("other-name.json").exists());
    }
}
