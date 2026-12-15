//! 整理用の道具（summarize / list_files / add_rule / assign / remove_rule / unassign / preview）の
//! 共通ディスパッチャ。MCP とローカル LLM が同じ道具を PlanSession に対して呼ぶ。
//! 引数の形は MCP と同じ（camelCase、未知の引数は拒否）。ただしセッションは 1 つなので `folder` は無い。
//! MCP 側は `folder` を取り除いてから渡す。

use super::rules::RuleCond;
use super::session::{FileFilter, PlanSession};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

const DEFAULT_PAGE: usize = 100;

/// このディスパッチャが扱う道具の名前（MCP の一覧での並び順）。
pub const ORGANIZE_TOOLS: &[&str] =
    &["summarize", "list_files", "add_rule", "assign", "remove_rule", "unassign", "preview"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListFilesArgs {
    #[serde(default)]
    unassigned_only: bool,
    extension: Option<String>,
    contains: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddRuleArgs {
    #[serde(default)]
    extensions: Vec<String>,
    name_glob: Option<String>,
    name_regex: Option<String>,
    modified_after: Option<u64>,
    modified_before: Option<u64>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    dest: String,
    rename: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AssignArgs {
    names: Vec<String>,
    dest: Option<String>,
    new_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveRuleArgs {
    rule_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UnassignArgs {
    names: Vec<String>,
}

fn parse<T: DeserializeOwned>(tool: &str, args: Value) -> Result<T, String> {
    // 引数なしの呼び出し（null）は空のオブジェクトとして扱う
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).map_err(|e| format!("invalid arguments for {tool}: {e}"))
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

/// 整理用の道具を 1 回呼び、結果を JSON で返す。
pub fn call_organize_tool(session: &mut PlanSession, tool: &str, args: Value) -> Result<Value, String> {
    match tool {
        "summarize" => {
            parse::<NoArgs>(tool, args)?;
            to_json(&session.summarize())
        }
        "list_files" => {
            let a: ListFilesArgs = parse(tool, args)?;
            let filter = FileFilter { unassigned_only: a.unassigned_only, extension: a.extension, contains: a.contains };
            to_json(&session.list_files(&filter, a.offset.unwrap_or(0), a.limit.unwrap_or(DEFAULT_PAGE)))
        }
        "add_rule" => {
            let a: AddRuleArgs = parse(tool, args)?;
            let cond = RuleCond {
                extensions: a.extensions,
                name_glob: a.name_glob,
                name_regex: a.name_regex,
                modified_after: a.modified_after,
                modified_before: a.modified_before,
                min_size: a.min_size,
                max_size: a.max_size,
            };
            to_json(&session.add_rule(cond, &a.dest, a.rename)?)
        }
        "assign" => {
            let a: AssignArgs = parse(tool, args)?;
            let n = session.assign(&a.names, a.dest, a.new_name)?;
            Ok(json!({ "assigned": n }))
        }
        "remove_rule" => {
            let a: RemoveRuleArgs = parse(tool, args)?;
            Ok(json!({ "removed": session.remove_rule(&a.rule_id) }))
        }
        "unassign" => {
            let a: UnassignArgs = parse(tool, args)?;
            Ok(json!({ "unassigned": session.unassign(&a.names) }))
        }
        "preview" => {
            parse::<NoArgs>(tool, args)?;
            to_json(&session.preview())
        }
        _ => Err(format!("unknown tool: {tool}")),
    }
}

/// 各道具の（名前, 英語の説明, JSON Schema）。`folder` は含まない。MCP はこれに `folder` を足して使う。
pub fn organize_tool_schemas() -> Vec<(String, String, Value)> {
    let names = json!({
        "type": "array",
        "items": { "type": "string" },
        "description": "Exact file names directly inside the folder (from list_files)."
    });
    let spec = |name: &str, description: &str, properties: Value, required: &[&str]| {
        (
            name.to_string(),
            description.to_string(),
            json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            }),
        )
    };
    vec![
        spec(
            "summarize",
            "Summarize the files directly inside the folder: file count, most common \
             extensions, existing subfolders, oldest/newest modified time (Unix seconds) and sample names.",
            json!({}),
            &[],
        ),
        spec(
            "list_files",
            "List files directly inside the folder in name order, with their planned destination \
             (target) if any. Paged: up to 500 per call.",
            json!({
                "unassignedOnly": { "type": "boolean", "description": "Only files no rule or assignment covers yet." },
                "extension": { "type": "string", "description": "Only this extension (e.g. \"pdf\")." },
                "contains": { "type": "string", "description": "Only names containing this text (case-insensitive)." },
                "offset": { "type": "integer", "minimum": 0, "description": "Default 0." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Default 100." }
            }),
            &[],
        ),
        spec(
            "add_rule",
            "Add a sorting rule to the draft plan: files matching all given conditions go to \
             dest (a relative subfolder path, created when applied). Earlier rules win; individual \
             assignments win over rules. Returns the rule id, match count and examples.",
            json!({
                "extensions": { "type": "array", "items": { "type": "string" }, "description": "Extensions without dot, e.g. [\"jpg\", \"png\"]." },
                "nameGlob": { "type": "string", "description": "Name pattern with * and ? (case-insensitive)." },
                "nameRegex": { "type": "string", "description": "Rust regex on the name; use (?i) for case-insensitive." },
                "modifiedAfter": { "type": "integer", "description": "Unix seconds (inclusive)." },
                "modifiedBefore": { "type": "integer", "description": "Unix seconds (inclusive)." },
                "minSize": { "type": "integer", "minimum": 0, "description": "Bytes." },
                "maxSize": { "type": "integer", "minimum": 0, "description": "Bytes." },
                "dest": { "type": "string", "description": "Relative destination folder, e.g. \"Images/2024\". Empty keeps files in place." },
                "rename": { "type": "string", "description": "Optional rename template: {name}, {ext}, {n}, {modified:YYYY-MM-DD}." }
            }),
            &["dest"],
        ),
        spec(
            "assign",
            "Assign specific files to a destination and/or a new name in the draft plan. \
             Overrides rules. Omit dest to keep the files in place; a new name must keep the extension.",
            json!({
                "names": names,
                "dest": { "type": "string", "description": "Relative destination folder." },
                "newName": { "type": "string", "description": "New file name (same extension)." }
            }),
            &["names"],
        ),
        spec(
            "remove_rule",
            "Remove a rule from the draft plan by its id (e.g. \"r1\").",
            json!({ "ruleId": { "type": "string" } }),
            &["ruleId"],
        ),
        spec(
            "unassign",
            "Remove individual assignments from the draft plan, so rules apply again.",
            json!({ "names": names }),
            &["names"],
        ),
        spec(
            "preview",
            "Check the draft plan: files per destination folder, files left unassigned, \
             rejected operations with reasons, the number of valid operations, and the planned \
             copy/compress/extract/tag/label/trash operations with the index remove_planned takes.",
            json!({}),
            &[],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("shirube-organize-dispatch-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session(tag: &str) -> (TempDir, PlanSession) {
        let t = TempDir::new(tag);
        for n in ["a.jpg", "b.jpg", "c.pdf"] {
            std::fs::write(t.0.join(n), b"x").unwrap();
        }
        let s = PlanSession::open(&t.0).unwrap();
        (t, s)
    }

    #[test]
    fn tools_apply_to_the_session() {
        let (_t, mut s) = session("apply");
        let sum = call_organize_tool(&mut s, "summarize", json!({})).unwrap();
        assert_eq!(sum["fileCount"], 3);

        let r = call_organize_tool(&mut s, "add_rule", json!({ "extensions": ["jpg"], "dest": "Images" })).unwrap();
        assert_eq!(r["matched"], 2);
        let rule_id = r["ruleId"].as_str().unwrap().to_string();

        let a = call_organize_tool(&mut s, "assign", json!({ "names": ["c.pdf"], "dest": "Docs" })).unwrap();
        assert_eq!(a["assigned"], 1);
        let list = call_organize_tool(&mut s, "list_files", json!({ "unassignedOnly": true })).unwrap();
        assert_eq!(list["total"], 0);

        let p = call_organize_tool(&mut s, "preview", Value::Null).unwrap();
        assert!(p["opCount"].as_u64().unwrap() >= 3, "{p}");

        assert_eq!(call_organize_tool(&mut s, "unassign", json!({ "names": ["c.pdf"] })).unwrap()["unassigned"], 1);
        assert_eq!(call_organize_tool(&mut s, "remove_rule", json!({ "ruleId": rule_id })).unwrap()["removed"], true);
        let p = call_organize_tool(&mut s, "preview", json!({})).unwrap();
        assert_eq!(p["opCount"], 0);
    }

    #[test]
    fn unknown_tool_and_arguments_are_english_errors() {
        let (_t, mut s) = session("errors");
        let e = call_organize_tool(&mut s, "nope", json!({})).unwrap_err();
        assert_eq!(e, "unknown tool: nope");
        let e = call_organize_tool(&mut s, "summarize", json!({ "folder": "/x" })).unwrap_err();
        assert!(e.starts_with("invalid arguments for summarize:"), "{e}");
        let e = call_organize_tool(&mut s, "assign", json!({ "names": ["a.jpg"], "bogus": 1 })).unwrap_err();
        assert!(e.contains("unknown field"), "{e}");
    }

    #[test]
    fn schemas_cover_all_tools_without_folder() {
        let schemas = organize_tool_schemas();
        let names: Vec<&str> = schemas.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, ORGANIZE_TOOLS);
        for (name, desc, schema) in &schemas {
            assert!(!desc.is_empty(), "{name}");
            assert_eq!(schema["type"], "object", "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name}");
            assert!(schema["properties"].get("folder").is_none(), "{name}");
            assert!(!schema["required"].as_array().unwrap().iter().any(|r| r == "folder"), "{name}");
        }
    }
}
