//! MCP の道具の層（rmcp に依存しない）。stdio のグルーは `mcp_server.rs`。
//! 道具はファイルを動かさない。整理案は受け取り箱に置かれ、利用者がアプリで確認して実行する。

use super::content_tools;
use super::inbox::write_plan_at;
use super::dispatch::{call_organize_tool, organize_tool_schemas, ORGANIZE_TOOLS};
use super::model::{read_entries, PlanSource};
use super::read_tools;
use super::session::PlanSession;
use super::settings::{load_ai_settings_at, resolve_allowed, AiSettings};
use super::validate::validate_plan;
use super::INBOX_DIR;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DISABLED: &str = "MCP is disabled in shirube-filer settings (Settings > AI).";
const SUBMITTED: &str = "Sent to shirube-filer. The user will review and apply it there. \
                         If the app is not running, the review opens on next launch.";
/// 全道具の説明に付ける注意書き。
const NO_MOVE: &str = " This tool never moves or changes files: the user reviews the plan in shirube-filer and applies it there.";
/// 変更案の道具の説明に付ける注意書き。
const AFTER_APPROVAL: &str = " The change only happens after the user approves in shirube-filer.";
/// `read_text` の待ち時間の上限（壊れた PDF で抽出が止まることがある）。
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TOO_LONG: &str = "Reading this file took too long.";

pub struct ToolSpec {
    pub name: &'static str,
    /// 英語。末尾に [`NO_MOVE`] が付く。
    pub description: String,
    /// JSON Schema（type: object）
    pub input_schema: Value,
}

pub struct McpCore {
    config_dir: PathBuf,
    client_name: String,
    sessions: HashMap<PathBuf, PlanSession>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SubmitArgs {
    folder: String,
    request: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PathArgs {
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageArgs {
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListDirArgs {
    path: String,
    depth: Option<u8>,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchNamesArgs {
    query: String,
    #[serde(default)]
    dirs_only: bool,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchTagsArgs {
    tags: Vec<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompareArgs {
    left: String,
    right: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GrepArgs {
    path: String,
    pattern: String,
    max_results: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadTextArgs {
    path: String,
    max_chars: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanCopyArgs {
    folder: String,
    from: String,
    to_dir: String,
    new_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanTagArgs {
    folder: String,
    paths: Vec<String>,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanUntagArgs {
    folder: String,
    paths: Vec<String>,
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanLabelArgs {
    folder: String,
    paths: Vec<String>,
    /// null（または省略）で解除
    color: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanCompressArgs {
    folder: String,
    sources: Vec<String>,
    to: String,
    format: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanExtractArgs {
    folder: String,
    archive: String,
    to_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanPathsArgs {
    folder: String,
    paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemovePlannedArgs {
    folder: String,
    index: usize,
}

fn parse<T: DeserializeOwned>(tool: &str, args: Value) -> Result<T, String> {
    // 引数なしの呼び出し（null）は空のオブジェクトとして扱う
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).map_err(|e| format!("invalid arguments for {tool}: {e}"))
}

/// 引数のオブジェクトから `folder` を取り出す（残りはそのまま返す）。
fn take_folder(tool: &str, args: Value) -> Result<(String, Value), String> {
    let mut args = if args.is_null() { json!({}) } else { args };
    let folder = match args.as_object_mut().and_then(|o| o.remove("folder")) {
        Some(Value::String(f)) => f,
        Some(_) => return Err(format!("invalid arguments for {tool}: invalid type for `folder`, expected a string")),
        None => return Err(format!("invalid arguments for {tool}: missing field `folder`")),
    };
    Ok((folder, args))
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

/// `f` を別スレッドで動かし、`limit` を過ぎたら待つのをやめる（止まったスレッドは放っておく）。
fn with_timeout<T: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(limit) {
        Ok(r) => r,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(READ_TOO_LONG.into()),
        // 送らずに終わった = panic
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("Could not read the file.".into()),
    }
}

impl McpCore {
    pub fn new(config_dir: PathBuf) -> Self {
        McpCore { config_dir, client_name: String::new(), sessions: HashMap::new() }
    }

    /// initialize の clientInfo.name。整理案の `source.client` になる。
    pub fn set_client_name(&mut self, name: String) {
        self.client_name = name;
    }

    /// 道具を 1 回呼ぶ。毎回設定を読み直し、無効なら何もしない。
    pub fn call(&mut self, tool: &str, args: Value) -> Result<Value, String> {
        let settings = load_ai_settings_at(&self.config_dir);
        if !settings.mcp_enabled {
            return Err(DISABLED.into());
        }
        let resolve = |folder: &str| resolve_allowed(&settings, folder);
        match tool {
            "list_allowed_folders" => {
                parse::<serde::de::IgnoredAny>(tool, args)?;
                Ok(json!({ "folders": settings.allowed_folders }))
            }
            t if ORGANIZE_TOOLS.contains(&t) => {
                // `folder` でセッションを決め、残りの引数をディスパッチャに渡す
                let (folder, rest) = take_folder(tool, args)?;
                let session = self.session(&resolve(&folder)?)?;
                call_organize_tool(session, tool, rest)
            }
            "submit_plan" => {
                let a: SubmitArgs = parse(tool, args)?;
                self.submit(&resolve(&a.folder)?, &a.request)
            }
            // ── 調べる（許可フォルダの配下ならどこでも） ──
            "list_dir" => {
                let a: ListDirArgs = parse(tool, args)?;
                let depth = a.depth.unwrap_or(1);
                to_json(&read_tools::list_dir(&settings, &a.path, depth, a.offset.unwrap_or(0), a.limit.unwrap_or(0))?)
            }
            "get_info" => {
                let a: PathArgs = parse(tool, args)?;
                to_json(&read_tools::get_info(&settings, &a.path)?)
            }
            "search_names" => {
                let a: SearchNamesArgs = parse(tool, args)?;
                let page = read_tools::search_names(
                    &settings,
                    &a.query,
                    a.dirs_only,
                    a.offset.unwrap_or(0),
                    a.limit.unwrap_or(0),
                )?;
                to_json(&page)
            }
            "search_tags" => {
                let a: SearchTagsArgs = parse(tool, args)?;
                to_json(&read_tools::search_tags(&settings, &a.tags, a.offset.unwrap_or(0), a.limit.unwrap_or(0))?)
            }
            "find_duplicates" => {
                let a: PathArgs = parse(tool, args)?;
                to_json(&read_tools::find_duplicates_in(&settings, &a.path)?)
            }
            "compare_folders" => {
                let a: CompareArgs = parse(tool, args)?;
                let page = read_tools::compare_folders(
                    &settings,
                    &a.left,
                    &a.right,
                    a.offset.unwrap_or(0),
                    a.limit.unwrap_or(0),
                )?;
                to_json(&page)
            }
            "folder_sizes" => {
                let a: PathArgs = parse(tool, args)?;
                to_json(&read_tools::folder_sizes(&settings, &a.path)?)
            }
            "get_exif" => {
                let a: PathArgs = parse(tool, args)?;
                to_json(&read_tools::get_exif(&settings, &a.path)?)
            }
            "list_trash" => {
                let a: PageArgs = parse(tool, args)?;
                to_json(&read_tools::list_trash(&settings, a.offset.unwrap_or(0), a.limit.unwrap_or(0))?)
            }
            // ── 中身（設定のスイッチは各関数が呼び出しごとに確かめる） ──
            "grep" => {
                let a: GrepArgs = parse(tool, args)?;
                to_json(&content_tools::grep(&settings, &a.path, &a.pattern, a.max_results.unwrap_or(0))?)
            }
            "read_text" => {
                let a: ReadTextArgs = parse(tool, args)?;
                let s = settings.clone();
                let text = with_timeout(READ_TIMEOUT, move || {
                    content_tools::read_text(&s, &a.path, a.max_chars.unwrap_or(0))
                })?;
                to_json(&text)
            }
            // ── 変更案（folder ごとの下書きに積み、submit_plan で一緒に送る） ──
            "plan_copy" => {
                let a: PlanCopyArgs = parse(tool, args)?;
                let to = self.session(&resolve(&a.folder)?)?.plan_copy(&a.from, &a.to_dir, a.new_name)?;
                Ok(json!({ "to": to }))
            }
            "plan_tag" => {
                let a: PlanTagArgs = parse(tool, args)?;
                let n = self.session(&resolve(&a.folder)?)?.plan_tag(&a.paths, a.add, a.remove)?;
                Ok(json!({ "paths": n }))
            }
            "plan_untag" => {
                let a: PlanUntagArgs = parse(tool, args)?;
                let n = self.session(&resolve(&a.folder)?)?.plan_tag(&a.paths, Vec::new(), a.tags)?;
                Ok(json!({ "paths": n }))
            }
            "plan_label" => {
                let a: PlanLabelArgs = parse(tool, args)?;
                let n = self.session(&resolve(&a.folder)?)?.plan_label(&a.paths, a.color)?;
                Ok(json!({ "paths": n }))
            }
            "plan_compress" => {
                let a: PlanCompressArgs = parse(tool, args)?;
                let to = self.session(&resolve(&a.folder)?)?.plan_compress(&a.sources, &a.to, &a.format)?;
                Ok(json!({ "to": to }))
            }
            "plan_extract" => {
                let a: PlanExtractArgs = parse(tool, args)?;
                let to_dir = self.session(&resolve(&a.folder)?)?.plan_extract(&a.archive, a.to_dir)?;
                Ok(json!({ "toDir": to_dir }))
            }
            "plan_trash" => {
                let a: PlanPathsArgs = parse(tool, args)?;
                let n = self.session(&resolve(&a.folder)?)?.plan_trash(&a.paths)?;
                Ok(json!({ "planned": n }))
            }
            "remove_planned" => {
                let a: RemovePlannedArgs = parse(tool, args)?;
                let removed = self.session(&resolve(&a.folder)?)?.remove_extra(a.index);
                Ok(json!({ "removed": removed }))
            }
            _ => Err(format!("unknown tool: {tool}")),
        }
    }

    /// folder ごとのセッション。初回呼び出しで開く。
    fn session(&mut self, root: &Path) -> Result<&mut PlanSession, String> {
        if !self.sessions.contains_key(root) {
            let s = PlanSession::open(root)?;
            self.sessions.insert(root.to_path_buf(), s);
        }
        Ok(self.sessions.get_mut(root).expect("session just inserted"))
    }

    fn submit(&mut self, root: &Path, request: &str) -> Result<Value, String> {
        let client = if self.client_name.is_empty() { "unknown".to_string() } else { self.client_name.clone() };
        let plan = self.session(root)?.build_plan(PlanSource::Mcp { client }, request);
        let current = read_entries(root)?;
        let v = validate_plan(plan.clone(), &current);
        if v.ok.is_empty() {
            return Err(format!(
                "The plan has no valid operations ({} rejected). Add rules, assignments or plan_* \
                 operations, check them with preview, then submit again.",
                v.rejected.len()
            ));
        }
        write_plan_at(&self.config_dir.join(INBOX_DIR), &plan)?;
        self.sessions.remove(root);
        Ok(json!({ "planId": plan.id, "opCount": v.ok.len(), "message": SUBMITTED }))
    }

    /// 道具の一覧。中身を読む道具（grep / read_text）は `mcp_allow_content` が on のときだけ含める。
    pub fn tool_specs(settings: &AiSettings) -> Vec<ToolSpec> {
        let folder = json!({
            "type": "string",
            "description": "Absolute path of a folder the user allowed (see list_allowed_folders)."
        });
        let spec = |name: &'static str, description: &str, properties: Value, required: &[&str]| ToolSpec {
            name,
            description: format!("{description}{NO_MOVE}"),
            input_schema: json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            }),
        };
        let mut tools = vec![
            spec(
                "list_allowed_folders",
                "List the folders the user allowed AI assistants to organize. Start here.",
                json!({}),
                &[],
            ),
            spec(
                "submit_plan",
                "Send the draft plan to the shirube-filer app for the user to review and apply, \
                 then discard the draft. request is the user's original instruction, shown with the plan.",
                json!({
                    "folder": folder,
                    "request": { "type": "string", "description": "What the user asked for, in their words." }
                }),
                &["folder", "request"],
            ),
        ];
        // 整理用の道具の説明とスキーマは dispatch が持つ。ここでは `folder` を足すだけ。
        let organize: Vec<ToolSpec> = organize_tool_schemas()
            .into_iter()
            .map(|(name, description, mut schema)| {
                schema["properties"]["folder"] = folder.clone();
                schema["required"].as_array_mut().expect("required is an array").insert(0, json!("folder"));
                ToolSpec {
                    name: ORGANIZE_TOOLS.iter().copied().find(|n| *n == name).expect("known organize tool"),
                    description: format!("{description}{NO_MOVE}"),
                    input_schema: schema,
                }
            })
            .collect();
        tools.splice(1..1, organize);
        let path = |what: &str| json!({ "type": "string", "description": format!("Absolute path of {what} inside an allowed folder.") });
        let offset = json!({ "type": "integer", "minimum": 0, "description": "Default 0." });
        let limit = json!({ "type": "integer", "minimum": 0, "maximum": 500, "description": "Default 100 (0 also means 100)." });
        tools.extend([
            spec(
                "list_dir",
                "List a folder inside an allowed folder, depth-first in name order (a folder's contents follow it). \
                 Symlinks are not followed. Paged.",
                json!({
                    "path": path("a folder"),
                    "depth": { "type": "integer", "minimum": 1, "maximum": 3, "description": "1-3. Default 1 (direct children only)." },
                    "offset": offset,
                    "limit": limit
                }),
                &["path"],
            ),
            spec(
                "get_info",
                "Get size, modified/created time (Unix seconds), tags and color label of a file or folder.",
                json!({ "path": path("a file or folder") }),
                &["path"],
            ),
            spec(
                "search_names",
                "Search file and folder names with the shirube-filer index (must be built in the app). \
                 Only results inside allowed folders are returned. Paged.",
                json!({
                    "query": { "type": "string", "description": "Text in the name (case-insensitive)." },
                    "dirsOnly": { "type": "boolean", "description": "Only folders." },
                    "offset": offset,
                    "limit": limit
                }),
                &["query"],
            ),
            spec(
                "search_tags",
                "Find files that have all the given tags (an empty list returns every tagged file). \
                 Only paths inside allowed folders are returned. Paged.",
                json!({
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "offset": offset,
                    "limit": limit
                }),
                &["tags"],
            ),
            spec(
                "find_duplicates",
                "Find groups of files with identical content inside a folder (recursive). \
                 truncated is true when the folder has too many files to check.",
                json!({ "path": path("a folder") }),
                &["path"],
            ),
            spec(
                "compare_folders",
                "Compare two folders recursively: files only on the left, only on the right, or different. Paged.",
                json!({
                    "left": path("the first folder"),
                    "right": path("the second folder"),
                    "offset": offset,
                    "limit": limit
                }),
                &["left", "right"],
            ),
            spec(
                "folder_sizes",
                "Show the direct children of a folder with their total (recursive) sizes, largest first.",
                json!({ "path": path("a folder") }),
                &["path"],
            ),
            spec(
                "get_exif",
                "Read EXIF metadata of a photo (camera, date taken, exposure and so on). GPS location, artist and \
                 copyright are returned only when file-content access is turned on; otherwise they are null.",
                json!({ "path": path("an image file") }),
                &["path"],
            ),
            spec(
                "list_trash",
                "List items in the OS trash whose original location is inside an allowed folder, newest first. Paged.",
                json!({ "offset": offset, "limit": limit }),
                &[],
            ),
        ]);
        if settings.mcp_allow_content {
            tools.extend([
                spec(
                    "grep",
                    "Case-insensitive plain-text search (not a regex) over common text file types up to 1 MB each \
                     in a folder, recursively. Hidden and system files are skipped. Returns matching lines with \
                     file path and line number, at most 200 results.",
                    json!({
                        "path": path("a folder"),
                        "pattern": { "type": "string", "description": "Text to find (not a regex)." },
                        "maxResults": { "type": "integer", "minimum": 0, "maximum": 1000, "description": "Default 200." }
                    }),
                    &["path", "pattern"],
                ),
                spec(
                    "read_text",
                    "Read the beginning of a text file or the extracted text of a PDF.",
                    json!({
                        "path": path("a text or PDF file"),
                        "maxChars": { "type": "integer", "minimum": 0, "maximum": 100000, "description": "Default 20000." }
                    }),
                    &["path"],
                ),
            ]);
        }
        let rel = "Path relative to folder (or absolute inside it).";
        let paths = json!({ "type": "array", "items": { "type": "string" }, "description": format!("Files or folders. {rel}") });
        let plan = |name: &'static str, description: &str, properties: Value, required: &[&str]| {
            spec(name, &format!("{description}{AFTER_APPROVAL}"), properties, required)
        };
        tools.extend([
            plan(
                "plan_copy",
                "Add a copy of a file or folder to the draft plan. A name clash gets \" (2)\" etc. Returns the final path.",
                json!({
                    "folder": folder,
                    "from": { "type": "string", "description": rel },
                    "toDir": { "type": "string", "description": format!("Destination folder. {rel} Empty means folder itself; missing folders are created.") },
                    "newName": { "type": "string", "description": "Optional new name (a file must keep its extension)." }
                }),
                &["folder", "from", "toDir"],
            ),
            plan(
                "plan_tag",
                "Add tag changes to the draft plan: tags to add and/or remove on each path.",
                json!({
                    "folder": folder,
                    "paths": paths,
                    "add": { "type": "array", "items": { "type": "string" } },
                    "remove": { "type": "array", "items": { "type": "string" } }
                }),
                &["folder", "paths"],
            ),
            plan(
                "plan_untag",
                "Add tag removals to the draft plan (same as plan_tag with remove).",
                json!({
                    "folder": folder,
                    "paths": paths,
                    "tags": { "type": "array", "items": { "type": "string" } }
                }),
                &["folder", "paths", "tags"],
            ),
            plan(
                "plan_label",
                "Add a color label change to the draft plan. color is \"#rrggbb\", or null to clear the label.",
                json!({
                    "folder": folder,
                    "paths": paths,
                    "color": { "type": ["string", "null"], "description": "\"#rrggbb\" or null." }
                }),
                &["folder", "paths", "color"],
            ),
            plan(
                "plan_compress",
                "Add compressing files and folders into one new archive to the draft plan. Returns the final archive path.",
                json!({
                    "folder": folder,
                    "sources": paths,
                    "to": { "type": "string", "description": format!("Archive file to create. {rel} The extension is added if omitted.") },
                    "format": { "type": "string", "enum": ["zip", "targz", "zstd"] }
                }),
                &["folder", "sources", "to", "format"],
            ),
            plan(
                "plan_extract",
                "Add extracting an archive (.zip, .tar.gz, .tgz, .zst) into a new folder to the draft plan. Returns the folder path.",
                json!({
                    "folder": folder,
                    "archive": { "type": "string", "description": rel },
                    "toDir": { "type": "string", "description": format!("New folder to extract into. {rel} Default: next to the archive, named after it.") }
                }),
                &["folder", "archive"],
            ),
            spec(
                "plan_trash",
                "Add sending files or folders to the trash to the draft plan. \
                 Moves to the OS trash after the user approves in shirube-filer. Never deletes permanently.",
                json!({ "folder": folder, "paths": paths }),
                &["folder", "paths"],
            ),
            spec(
                "remove_planned",
                "Remove a planned copy/compress/extract/tag/label/trash operation from the draft plan \
                 by its index from preview (extras[].index, starting at 1).",
                json!({ "folder": folder, "index": { "type": "integer", "minimum": 1 } }),
                &["folder", "index"],
            ),
        ]);
        tools
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::settings::{save_ai_settings_at, AiSettings};
    use crate::organize::INBOX_DIR;
    use serde_json::json;
    use std::path::Path;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-organize-mcp-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).expect("create temp dir");
            TempDir(base)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// config/ と allowed/（許可フォルダ）を作り、MCP を有効にした設定を書く。
    fn setup(tag: &str, enabled: bool) -> (TempDir, PathBuf, PathBuf) {
        let t = TempDir::new(tag);
        let config = t.path().join("config");
        let allowed = t.path().join("allowed");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        let s = AiSettings {
            mcp_enabled: enabled,
            allowed_folders: vec![allowed.to_string_lossy().into_owned()],
            ..Default::default()
        };
        save_ai_settings_at(&config, &s).unwrap();
        (t, config, allowed)
    }

    fn settings_with(content: bool) -> AiSettings {
        AiSettings { mcp_enabled: true, mcp_allow_content: content, ..Default::default() }
    }

    #[test]
    fn disabled_blocks_every_tool() {
        let t = TempDir::new("disabled");
        let folder = t.path().to_string_lossy().into_owned();
        // ai.json 無し
        let mut core = McpCore::new(t.path().join("config"));
        for spec in McpCore::tool_specs(&settings_with(true)) {
            let err = core.call(spec.name, json!({ "folder": folder })).unwrap_err();
            assert!(err.contains("disabled"), "{}: {err}", spec.name);
        }
        let err = core.call("summarize", json!({ "folder": folder })).unwrap_err();
        assert!(err.contains("disabled"), "{err}");
        // 設定で無効にしていても同じ（中身のスイッチが on でも）
        let (_t2, config, allowed) = setup("disabled-off", false);
        let mut s = load_ai_settings_at(&config);
        s.mcp_allow_content = true;
        save_ai_settings_at(&config, &s).unwrap();
        let mut core = McpCore::new(config);
        for spec in McpCore::tool_specs(&settings_with(true)) {
            let err = core.call(spec.name, json!({ "path": allowed })).unwrap_err();
            assert!(err.contains("disabled"), "{}: {err}", spec.name);
        }
    }

    #[test]
    fn not_allowed_folder_is_error() {
        let (t, config, allowed) = setup("not-allowed", true);
        let other = t.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let mut core = McpCore::new(config);
        assert!(core.call("summarize", json!({ "folder": allowed })).is_ok());
        assert!(core.call("summarize", json!({ "folder": other })).is_err());
        assert!(core.call("list_files", json!({ "folder": other })).is_err());
        assert!(core.call("summarize", json!({})).is_err());
        let listed = core.call("list_allowed_folders", json!({})).unwrap();
        assert_eq!(listed["folders"], json!([allowed.to_string_lossy()]));
    }

    #[test]
    fn full_flow_writes_inbox() {
        let (_t, config, allowed) = setup("flow", true);
        std::fs::write(allowed.join("a.dmg"), b"a").unwrap();
        std::fs::write(allowed.join("b.pdf"), b"b").unwrap();
        let mut core = McpCore::new(config.clone());
        core.set_client_name("claude-ai".into());
        let folder = allowed.to_string_lossy().into_owned();

        let s = core.call("summarize", json!({ "folder": folder })).unwrap();
        assert_eq!(s["fileCount"], 2);
        let r = core
            .call("add_rule", json!({ "folder": folder, "extensions": ["dmg"], "dest": "installers" }))
            .unwrap();
        assert_eq!(r["matched"], 1);
        let p = core.call("preview", json!({ "folder": folder })).unwrap();
        assert_eq!(p["opCount"], 2); // mkdir installers + move a.dmg
        let page = core.call("list_files", json!({ "folder": folder, "unassignedOnly": true })).unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["name"], "b.pdf");

        let out = core.call("submit_plan", json!({ "folder": folder, "request": "tidy up" })).unwrap();
        assert_eq!(out["opCount"], 2);
        assert!(out["message"].as_str().unwrap().contains("Sent to shirube-filer"));

        let inbox: Vec<_> = std::fs::read_dir(config.join(INBOX_DIR)).unwrap().flatten().collect();
        assert_eq!(inbox.len(), 1);
        let plan: Value = serde_json::from_str(&std::fs::read_to_string(inbox[0].path()).unwrap()).unwrap();
        assert_eq!(plan["source"]["kind"], "mcp");
        assert_eq!(plan["source"]["client"], "claude-ai");
        assert_eq!(plan["id"], out["planId"]);
        assert_eq!(plan["request"], "tidy up");
        // 元ファイルは動いていない
        assert!(allowed.join("a.dmg").exists());
        assert!(allowed.join("b.pdf").exists());
        assert!(!allowed.join("installers").exists());

        // submit 後はセッションが破棄され、規則は残っていない
        let p = core.call("preview", json!({ "folder": folder })).unwrap();
        assert_eq!(p["opCount"], 0);
        // 何も割り当てなければ submit は失敗し、inbox は増えない
        assert!(core.call("submit_plan", json!({ "folder": folder, "request": "x" })).is_err());
        assert_eq!(std::fs::read_dir(config.join(INBOX_DIR)).unwrap().count(), 1);
    }

    #[test]
    fn tool_specs_cover_all_tools() {
        let names: Vec<&str> = McpCore::tool_specs(&settings_with(false)).iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            [
                "list_allowed_folders",
                "summarize",
                "list_files",
                "add_rule",
                "assign",
                "remove_rule",
                "unassign",
                "preview",
                "submit_plan",
                "list_dir",
                "get_info",
                "search_names",
                "search_tags",
                "find_duplicates",
                "compare_folders",
                "folder_sizes",
                "get_exif",
                "list_trash",
                "plan_copy",
                "plan_tag",
                "plan_untag",
                "plan_label",
                "plan_compress",
                "plan_extract",
                "plan_trash",
                "remove_planned",
            ]
        );
        assert_eq!(names.len(), 26);
        let on: Vec<&str> = McpCore::tool_specs(&settings_with(true)).iter().map(|s| s.name).collect();
        assert_eq!(on.len(), 28);
        assert!(on.contains(&"grep") && on.contains(&"read_text"));
        assert!(!names.contains(&"grep") && !names.contains(&"read_text"));
        for s in McpCore::tool_specs(&settings_with(true)) {
            assert_eq!(s.input_schema["type"], "object", "{}", s.name);
            assert!(s.input_schema["properties"].is_object(), "{}", s.name);
            assert_eq!(s.input_schema["additionalProperties"], false, "{}", s.name);
            assert!(!s.description.is_empty(), "{}", s.name);
            if s.name.starts_with("plan_") {
                assert!(s.description.contains("after the user approves in shirube-filer"), "{}", s.name);
            }
        }
        let trash = McpCore::tool_specs(&settings_with(false)).into_iter().find(|s| s.name == "plan_trash").unwrap();
        assert!(trash
            .description
            .contains("Moves to the OS trash after the user approves in shirube-filer. Never deletes permanently."));
    }

    #[test]
    fn read_tools_stay_inside_allowed_folders() {
        let (t, config, allowed) = setup("read", true);
        std::fs::create_dir_all(allowed.join("sub")).unwrap();
        std::fs::write(allowed.join("sub").join("a.txt"), b"hello").unwrap();
        let other = t.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("secret.txt"), b"x").unwrap();
        let mut core = McpCore::new(config);

        // limit / offset / depth 省略は既定値
        let page = core.call("list_dir", json!({ "path": allowed })).unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["name"], "sub");
        let page = core.call("list_dir", json!({ "path": allowed, "depth": 2, "limit": 1 })).unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        let info = core.call("get_info", json!({ "path": allowed.join("sub").join("a.txt") })).unwrap();
        assert_eq!(info["size"], 5);
        let sizes = core.call("folder_sizes", json!({ "path": allowed })).unwrap();
        assert_eq!(sizes["truncated"], false);
        let dups = core.call("find_duplicates", json!({ "path": allowed })).unwrap();
        assert_eq!(dups["groups"], json!([]));
        let cmp = core.call("compare_folders", json!({ "left": allowed, "right": allowed.join("sub") })).unwrap();
        assert!(cmp["items"].is_array());

        // 許可外パスは Err
        for (tool, args) in [
            ("list_dir", json!({ "path": other })),
            ("get_info", json!({ "path": other.join("secret.txt") })),
            ("find_duplicates", json!({ "path": other })),
            ("compare_folders", json!({ "left": allowed, "right": other })),
            ("folder_sizes", json!({ "path": other })),
            ("get_exif", json!({ "path": other.join("secret.txt") })),
        ] {
            let err = core.call(tool, args).unwrap_err();
            assert!(err.contains("not inside an allowed folder"), "{tool}: {err}");
        }
        // 未知の引数は Err
        assert!(core.call("list_dir", json!({ "path": allowed, "bogus": 1 })).is_err());
    }

    #[test]
    fn content_tools_follow_the_switch_at_call_time() {
        let (_t, config, allowed) = setup("content", true);
        let file = allowed.join("note.txt");
        std::fs::write(&file, "needle here").unwrap();
        let mut core = McpCore::new(config.clone());
        let err = core.call("read_text", json!({ "path": file })).unwrap_err();
        assert!(err.contains("Reading file contents is disabled"), "{err}");
        assert!(core.call("grep", json!({ "path": allowed, "pattern": "needle" })).is_err());

        // 設定を変えると次の呼び出しから使える（読み直し）
        let mut s = load_ai_settings_at(&config);
        s.mcp_allow_content = true;
        save_ai_settings_at(&config, &s).unwrap();
        let r = core.call("read_text", json!({ "path": file })).unwrap();
        assert_eq!(r["text"], "needle here");
        assert_eq!(r["kind"], "text");
        let r = core.call("read_text", json!({ "path": file, "maxChars": 6 })).unwrap();
        assert_eq!(r["text"], "needle");
        assert_eq!(r["truncated"], true);
        let g = core.call("grep", json!({ "path": allowed, "pattern": "needle" })).unwrap();
        assert_eq!(g.as_array().unwrap().len(), 1);
        let err = core.call("grep", json!({ "path": file, "pattern": "needle" })).unwrap_err();
        assert_eq!(err, "This path is not a folder.");
    }

    #[test]
    fn timeout_gives_up_on_a_stuck_reader() {
        let slow = with_timeout(std::time::Duration::from_millis(50), || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            Ok::<_, String>(1)
        });
        assert_eq!(slow.unwrap_err(), READ_TOO_LONG);
        let fast = with_timeout(std::time::Duration::from_secs(5), || Ok::<_, String>(7));
        assert_eq!(fast.unwrap(), 7);
        let failed = with_timeout(std::time::Duration::from_secs(5), || Err::<i32, _>("boom".to_string()));
        assert_eq!(failed.unwrap_err(), "boom");
    }

    #[test]
    fn plan_trash_goes_to_inbox_without_touching_files() {
        let (_t, config, allowed) = setup("plan-trash", true);
        std::fs::write(allowed.join("old.log"), b"x").unwrap();
        std::fs::write(allowed.join("keep.txt"), b"y").unwrap();
        let mut core = McpCore::new(config.clone());
        let folder = allowed.to_string_lossy().into_owned();

        let r = core.call("plan_trash", json!({ "folder": folder, "paths": ["old.log"] })).unwrap();
        assert_eq!(r["planned"], 1);
        let r = core.call("plan_tag", json!({ "folder": folder, "paths": ["keep.txt"], "add": ["work"] })).unwrap();
        assert_eq!(r["paths"], 1);
        core.call("plan_untag", json!({ "folder": folder, "paths": ["keep.txt"], "tags": ["old"] })).unwrap();
        core.call("plan_label", json!({ "folder": folder, "paths": ["keep.txt"], "color": null })).unwrap();
        let c = core.call("plan_copy", json!({ "folder": folder, "from": "keep.txt", "toDir": "" })).unwrap();
        assert!(c["to"].as_str().unwrap().ends_with("keep (2).txt"), "{c}");
        let p = core.call("preview", json!({ "folder": folder })).unwrap();
        let extras = p["extras"].as_array().unwrap();
        let copy_index = extras.iter().find(|e| e["kind"] == "copy").unwrap()["index"].clone();
        let r = core.call("remove_planned", json!({ "folder": folder, "index": copy_index })).unwrap();
        assert_eq!(r["removed"], true);
        let r = core.call("remove_planned", json!({ "folder": folder, "index": 99 })).unwrap();
        assert_eq!(r["removed"], false);
        // 許可外の folder は Err
        assert!(core.call("plan_trash", json!({ "folder": "/", "paths": ["etc"] })).is_err());
        // folder の外を指すパスは Err
        assert!(core.call("plan_trash", json!({ "folder": folder, "paths": ["../x"] })).is_err());

        let out = core.call("submit_plan", json!({ "folder": folder, "request": "clean logs" })).unwrap();
        assert!(out["opCount"].as_u64().unwrap() >= 1);
        let inbox: Vec<_> = std::fs::read_dir(config.join(INBOX_DIR)).unwrap().flatten().collect();
        assert_eq!(inbox.len(), 1);
        let plan: Value = serde_json::from_str(&std::fs::read_to_string(inbox[0].path()).unwrap()).unwrap();
        let ops = plan["ops"].as_array().unwrap();
        let trash = ops.iter().find(|o| o["kind"] == "trash").expect("trash op");
        assert!(trash["path"].as_str().unwrap().ends_with("old.log"));
        assert!(ops.iter().any(|o| o["kind"] == "tag"));
        assert!(!ops.iter().any(|o| o["kind"] == "copy"));
        // 元ファイルは残っている
        assert!(allowed.join("old.log").exists());
        assert!(allowed.join("keep.txt").exists());
    }
}
