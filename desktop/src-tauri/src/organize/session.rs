//! 整理セッション（道具の本体）。MCP とローカル LLM の両方がこれを呼んで整理案を組み立てる。
//! ファイルは一切変更しない（読むのは対象フォルダ直下と、行き先・対象のパスの存在と名前一覧だけ）。
//! 移動・リネーム（フェーズ2）は直下のファイルだけ。コピー・タグ・ラベル・圧縮・展開・ゴミ箱（MCP 用）は
//! root 配下の任意の深さを指せる。

use super::model::{fingerprint, join_rel, read_entries, Entry, OrganizePlan, PlanOp, PlanSource, RejectReason, RejectedOp};
use super::rules::{expand_template, rule_matches, Rule, RuleCond};
use super::validate::{
    archive_ext_for, extractable_ext, is_ignored, is_valid_color, is_valid_tag, op_rank, rel_segments,
    scan_tree_for_links, validate_file_name, validate_plan, validate_rel_dest, TreeScan, MAX_COMPRESS_ENTRIES,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_PAGE: usize = 500;
const TOP_EXTENSIONS: usize = 30;
const NAME_SAMPLES: usize = 20;
const RULE_EXAMPLES: usize = 5;

/// 1 つの対象フォルダに対する整理案の下書き。`open` 時点の直下の一覧を持ち、規則と個別指定を積み上げる。
pub struct PlanSession {
    root: PathBuf,
    /// 整理対象にする直下の項目（`is_ignored` を除く、名前順）
    entries: Vec<Entry>,
    /// 直下の全項目（衝突確認・検証用）
    all_entries: Vec<Entry>,
    /// 直下の全項目の指紋（除外した項目も含む）
    root_fingerprint: String,
    rules: Vec<Rule>,
    /// キーはファイル名（直下）
    assignments: HashMap<String, Assignment>,
    next_rule: u32,
    /// コピー・タグ・ラベル・圧縮・展開・ゴミ箱。`op_rank` 順（同じ種類は追加順）に保つ。
    /// 衝突回避は追加時に済ませてあり、`preview` の番号は 1 始まりのこの並び。
    extras: Vec<PlanOp>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// 個別指定。`dest` が None なら直下に残す（名前だけ変える／何もしない）。
pub struct Assignment {
    pub dest: Option<String>,
    pub new_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub root: String,
    pub file_count: usize,
    pub by_extension: Vec<(String, usize)>,
    pub subfolders: Vec<String>,
    pub oldest: Option<u64>,
    pub newest: Option<u64>,
    pub name_samples: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileFilter {
    pub unassigned_only: bool,
    pub extension: Option<String>,
    pub contains: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePage {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<FileRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRow {
    pub name: String,
    pub size: u64,
    pub modified: Option<u64>,
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleResult {
    pub rule_id: String,
    pub matched: usize,
    pub examples: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub folders: Vec<(String, usize)>,
    pub unassigned: usize,
    pub rejected: Vec<RejectedOp>,
    pub op_count: usize,
    /// 追加操作の種類ごとの件数（実行順。0 件の種類は出さない）
    pub extra_counts: Vec<(String, usize)>,
    /// 追加操作の一覧。`index` を `remove_extra` に渡すと取り消せる
    pub extras: Vec<ExtraRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraRow {
    /// 1 始まり
    pub index: usize,
    /// "copy" | "compress" | "extract" | "tag" | "label" | "trash"
    pub kind: String,
    /// root 相対パスで書いた英語の説明
    pub summary: String,
}

impl PlanSession {
    /// `root` 直下を読み込んでセッションを始める（以後のディスク変化は追わない）。
    pub fn open(root: &Path) -> Result<Self, String> {
        let meta = std::fs::metadata(root).map_err(|e| format!("{}: {e}", root.display()))?;
        if !meta.is_dir() {
            return Err(format!("{} is not a folder", root.display()));
        }
        let mut all_entries = read_entries(root)?;
        all_entries.sort_by(|a, b| a.name.cmp(&b.name));
        let entries = all_entries.iter().filter(|e| !is_ignored(&e.name)).cloned().collect();
        Ok(PlanSession {
            root: root.to_path_buf(),
            entries,
            root_fingerprint: fingerprint(&all_entries),
            all_entries,
            rules: Vec::new(),
            assignments: HashMap::new(),
            next_rule: 1,
            extras: Vec::new(),
        })
    }

    pub fn summarize(&self) -> Summary {
        let files: Vec<&Entry> = self.files().collect();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for e in &files {
            *counts.entry(ext_key(e)).or_default() += 1;
        }
        let mut by_extension: Vec<(String, usize)> = counts.into_iter().collect();
        by_extension.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        by_extension.truncate(TOP_EXTENSIONS);
        // 名前順に等間隔で min(件数, 20) 件拾う（先頭に偏らないように）
        let n = files.len().min(NAME_SAMPLES);
        let name_samples = (0..n).map(|i| files[i * files.len() / n].name.clone()).collect();
        Summary {
            root: self.root_str(),
            file_count: files.len(),
            by_extension,
            subfolders: self.entries.iter().filter(|e| e.is_dir).map(|e| e.name.clone()).collect(),
            oldest: files.iter().filter_map(|e| e.modified).min(),
            newest: files.iter().filter_map(|e| e.modified).max(),
            name_samples,
        }
    }

    /// 名前順。`limit` は 1..=500 に丸める。
    pub fn list_files(&self, f: &FileFilter, offset: usize, limit: usize) -> FilePage {
        let want_ext = f.extension.as_ref().map(|x| x.trim().trim_start_matches('.').to_lowercase());
        let want_sub = f.contains.as_ref().map(|x| x.to_lowercase());
        let rows: Vec<FileRow> = self
            .files()
            .zip(self.resolve_all())
            .filter(|(e, t)| {
                !(f.unassigned_only && t.is_some())
                    && want_ext.as_ref().is_none_or(|x| ext_key(e) == *x)
                    && want_sub.as_ref().is_none_or(|x| e.name.to_lowercase().contains(x))
            })
            .map(|(e, t)| FileRow {
                name: e.name.clone(),
                size: e.size,
                modified: e.modified,
                target: t.map(|t| t.rel_path()),
            })
            .collect();
        FilePage {
            total: rows.len(),
            offset,
            items: rows.into_iter().skip(offset).take(limit.clamp(1, MAX_PAGE)).collect(),
        }
    }

    /// 規則を末尾に追加する（先に追加された規則が優先）。条件・行き先・リネームはここで検証する。
    pub fn add_rule(&mut self, cond: RuleCond, dest: &str, rename: Option<String>) -> Result<RuleResult, String> {
        let mut cond = cond;
        cond.extensions = cond
            .extensions
            .iter()
            .map(|x| x.trim().trim_start_matches('.').to_lowercase())
            .filter(|x| !x.is_empty())
            .collect();
        if let Some(re) = &cond.name_regex {
            regex::Regex::new(re).map_err(|e| {
                format!(
                    "name_regex {re:?} is not a valid regular expression ({e}). \
                     Use Rust regex syntax, e.g. \"(?i)^invoice_\\d+\"."
                )
            })?;
        }
        let dirs = self.check_dest(dest)?;
        let rule = Rule {
            id: format!("r{}", self.next_rule),
            cond,
            dest: dirs.join("/"),
            rename: rename.filter(|t| !t.is_empty()),
        };
        let matched: Vec<&Entry> = self.files().filter(|e| rule_matches(&rule, e)).collect();
        if let Some(tpl) = &rule.rename {
            let sample = matched.first().map(|e| (*e).clone()).unwrap_or_else(sample_entry);
            let out = expand_template(tpl, &sample, 1).map_err(|_| {
                format!(
                    "rename template {tpl:?} cannot be expanded for {:?} (unknown placeholder, unclosed '{{', \
                     or the file has no modified time). Supported placeholders: {{name}}, {{ext}}, {{n}}, \
                     {{modified:YYYY-MM-DD}} (YYYY MM DD hh mm).",
                    sample.name
                )
            })?;
            validate_file_name(&out).map_err(|r| {
                format!("rename template {tpl:?} produces the invalid file name {out:?}: {}", name_problem(r))
            })?;
        }
        let result = RuleResult {
            rule_id: rule.id.clone(),
            matched: matched.len(),
            examples: matched.iter().take(RULE_EXAMPLES).map(|e| e.name.clone()).collect(),
        };
        self.next_rule += 1;
        self.rules.push(rule);
        Ok(result)
    }

    /// 個別指定（規則より優先）。`dest` が None なら直下に残す。すべて検証してから反映する。
    pub fn assign(&mut self, names: &[String], dest: Option<String>, new_name: Option<String>) -> Result<usize, String> {
        let dest = match dest.as_deref() {
            Some(d) if !d.is_empty() => Some(self.check_dest(d)?.join("/")).filter(|d| !d.is_empty()),
            _ => None,
        };
        if let Some(n) = &new_name {
            validate_file_name(n)
                .map_err(|r| format!("new_name {n:?} is not a valid file name: {}", name_problem(r)))?;
            if is_ignored(n) {
                return Err(format!("new_name {n:?} {IGNORED_NAME}; choose a different name."));
            }
        }
        for name in names {
            match self.entries.iter().find(|e| e.name == *name) {
                None => {
                    return Err(format!(
                        "{name:?} is not a file directly inside the folder; use list_files to get exact names."
                    ))
                }
                Some(e) if e.is_dir => {
                    return Err(format!("{name:?} is a folder; only files can be organized."))
                }
                Some(_) => {}
            }
            if let Some(n) = &new_name {
                if ext_lower(n) != ext_lower(name) {
                    return Err(format!(
                        "new_name {n:?} would change the extension of {name:?}; \
                         a rename must keep the original extension ({}).",
                        ext_lower(name).map_or("none".to_string(), |x| format!(".{x}"))
                    ));
                }
            }
        }
        let mut changed = HashSet::new();
        for name in names {
            self.assignments
                .insert(name.clone(), Assignment { dest: dest.clone(), new_name: new_name.clone() });
            changed.insert(name);
        }
        Ok(changed.len())
    }

    pub fn remove_rule(&mut self, rule_id: &str) -> bool {
        let before = self.rules.len();
        self.rules.retain(|r| r.id != rule_id);
        self.rules.len() != before
    }

    pub fn unassign(&mut self, names: &[String]) -> usize {
        names.iter().filter(|n| self.assignments.remove(n.as_str()).is_some()).count()
    }

    /// いまの規則・個別指定で作る案を検証した結果の要約。`folders` は (行き先フォルダの相対パス, 件数)、直下は ""。
    pub fn preview(&self) -> Preview {
        let plan = self.make_plan(self.all_ops(), PlanSource::Mcp { client: "preview".into() }, "");
        let root = plan.root.clone();
        let v = validate_plan(plan, &self.all_entries);
        let mut counts: HashMap<String, usize> = HashMap::new();
        for op in &v.ok {
            if let PlanOp::Move { to, .. } = op {
                let mut segs = rel_segments(&root, to).unwrap_or_default();
                segs.pop();
                *counts.entry(segs.join("/")).or_default() += 1;
            }
        }
        let mut folders: Vec<(String, usize)> = counts.into_iter().collect();
        folders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut extra_counts: Vec<(String, usize)> = Vec::new();
        for op in &self.extras {
            let kind = op_kind(op);
            match extra_counts.last_mut() {
                Some((k, n)) if k == kind => *n += 1,
                _ => extra_counts.push((kind.to_string(), 1)),
            }
        }
        let extras = self
            .extras
            .iter()
            .enumerate()
            .map(|(i, op)| ExtraRow { index: i + 1, kind: op_kind(op).to_string(), summary: self.describe(op) })
            .collect();
        Preview {
            folders,
            unassigned: self.resolve_all().iter().filter(|t| t.is_none()).count(),
            rejected: v.rejected,
            op_count: v.ok.len(),
            extra_counts,
            extras,
        }
    }

    /// Mkdir → Move → Copy → Compress → Extract → Tag → Label → Trash の順。
    pub fn build_plan(&self, source: PlanSource, request: &str) -> OrganizePlan {
        self.make_plan(self.all_ops(), source, request)
    }

}

/// MCP 用の追加操作（コピー・タグ・ラベル・圧縮・展開・ゴミ箱）。
impl PlanSession {
    /// `from`（ファイルかフォルダ）を `to_dir_rel` へコピーする案を積む。名前が衝突すれば ` (2)` 等を付け、最終パスを返す。
    pub fn plan_copy(&mut self, from: &str, to_dir_rel: &str, new_name: Option<String>) -> Result<String, String> {
        let (fs, from_is_dir) = self.source(from, "from")?;
        let dirs = self.dest_dir(&self.resolve_path(to_dir_rel, "to_dir")?, to_dir_rel)?;
        let name = new_name.filter(|n| !n.is_empty()).unwrap_or_else(|| fs[fs.len() - 1].clone());
        check_new_name(&name, "new_name")?;
        if !from_is_dir && ext_lower(&name) != ext_lower(&fs[fs.len() - 1]) {
            return Err(format!(
                "new_name {name:?} would change the extension of {from:?}; a copy must keep the original extension ({}).",
                ext_lower(&fs[fs.len() - 1]).map_or("none".to_string(), |x| format!(".{x}"))
            ));
        }
        if from_is_dir && is_within(&rel_key_of(&dirs), &rel_key_of(&fs)) {
            return Err(format!("cannot copy the folder {from:?} into itself ({to_dir_rel:?}); choose a destination outside it."));
        }
        let file = self.pick_name(&dirs, |k| match k {
            1 => name.clone(),
            _ if from_is_dir => format!("{name} ({k})"),
            _ => with_suffix(&name, k),
        });
        let to = self.abs(&[dirs, vec![file]].concat());
        self.insert_extra(PlanOp::Copy { from: self.abs(&fs), to: to.clone() });
        Ok(to)
    }

    /// タグの付け外しを積む。同じパスへの指定は 1 つにまとめ、後の指定を優先する。対象のパス数を返す。
    pub fn plan_tag(&mut self, paths: &[String], add: Vec<String>, remove: Vec<String>) -> Result<usize, String> {
        let add = clean_tags(add)?;
        let remove = clean_tags(remove)?;
        if add.is_empty() && remove.is_empty() {
            return Err("add or remove must list at least one tag.".into());
        }
        if let Some(t) = add.iter().find(|t| remove.contains(t)) {
            return Err(format!("tag {t:?} is listed in both add and remove; list it in only one."));
        }
        let targets = self.sources(paths)?;
        for segs in &targets {
            let path = self.abs(segs);
            if let Some(PlanOp::Tag { add: a, remove: r, .. }) =
                self.extras.iter_mut().find(|op| matches!(op, PlanOp::Tag { path: p, .. } if *p == path))
            {
                for t in &add {
                    r.retain(|x| x != t);
                    if !a.contains(t) {
                        a.push(t.clone());
                    }
                }
                for t in &remove {
                    a.retain(|x| x != t);
                    if !r.contains(t) {
                        r.push(t.clone());
                    }
                }
            } else {
                self.insert_extra(PlanOp::Tag { path, add: add.clone(), remove: remove.clone() });
            }
        }
        Ok(targets.len())
    }

    /// カラーラベルの設定（"#rrggbb"）・解除（None）を積む。同じパスへの指定は後のもので置き換える。
    pub fn plan_label(&mut self, paths: &[String], color: Option<String>) -> Result<usize, String> {
        if let Some(c) = color.as_deref().filter(|c| !is_valid_color(c)) {
            return Err(format!("color {c:?} must be \"#rrggbb\" (e.g. \"#ff0000\"), or null to clear the label."));
        }
        let targets = self.sources(paths)?;
        for segs in &targets {
            let path = self.abs(segs);
            self.extras.retain(|op| !matches!(op, PlanOp::Label { path: p, .. } if *p == path));
            self.insert_extra(PlanOp::Label { path, color: color.clone() });
        }
        Ok(targets.len())
    }

    /// `sources` を 1 つのアーカイブ `to_rel` に圧縮する案を積む。拡張子が無ければ形式のものを付ける。最終パスを返す。
    pub fn plan_compress(&mut self, sources: &[String], to_rel: &str, format: &str) -> Result<String, String> {
        let ext = archive_ext_for(format).ok_or_else(|| {
            format!("format {format:?} is not supported; use \"zip\" (.zip), \"targz\" (.tar.gz) or \"zstd\" (.tar.zst).")
        })?;
        if sources.is_empty() {
            return Err("at least one source path is required.".into());
        }
        let srcs = self.sources(sources)?;
        for s in &srcs {
            let dir = self.root.join(s.iter().collect::<PathBuf>());
            if dir.is_dir() {
                match scan_tree_for_links(&dir, MAX_COMPRESS_ENTRIES) {
                    TreeScan::Ok => {}
                    TreeScan::HasLink => {
                        return Err("This folder contains a symbolic link or junction, which cannot be compressed safely.".into())
                    }
                    TreeScan::TooMany => return Err("Too many files to compress safely.".into()),
                }
            }
        }
        for (i, a) in srcs.iter().enumerate() {
            if let Some(b) = srcs[..i].iter().find(|b| is_within(&rel_key_of(a), &rel_key_of(b)) || is_within(&rel_key_of(b), &rel_key_of(a))) {
                return Err(format!(
                    "sources {:?} and {:?} overlap; list each file or folder only once.",
                    b.join("/"),
                    a.join("/")
                ));
            }
        }
        let segs = self.resolve_path(to_rel, "to")?;
        let Some((file, dirs)) = segs.split_last() else {
            return Err(format!("to {to_rel:?} must name the archive file to create, e.g. \"backup{ext}\"."));
        };
        let lower = file.to_lowercase();
        let base = if lower.len() > ext.len() && lower.ends_with(ext) {
            file[..file.len() - ext.len()].to_string()
        } else if extractable_ext(file).is_some() || lower.ends_with(".tar") {
            return Err(format!(
                "to {to_rel:?} has a different archive extension; for format {format:?} the name must end with {ext} (or omit the extension)."
            ));
        } else {
            file.clone()
        };
        check_new_name(&format!("{base}{ext}"), "to")?;
        let dirs = self.dest_dir(dirs, to_rel)?;
        let target_key = rel_key_of(&[dirs.clone(), vec![format!("{base}{ext}")]].concat());
        if let Some(s) = srcs.iter().find(|s| is_within(&target_key, &rel_key_of(s))) {
            return Err(format!(
                "to {to_rel:?} is inside the source {:?}; put the archive outside the items being compressed.",
                s.join("/")
            ));
        }
        let file = self.pick_name(&dirs, |k| if k == 1 { format!("{base}{ext}") } else { format!("{base} ({k}){ext}") });
        let to = self.abs(&[dirs, vec![file]].concat());
        let sources = srcs.iter().map(|s| self.abs(s)).collect();
        self.insert_extra(PlanOp::Compress { sources, to: to.clone(), format: format.to_string() });
        Ok(to)
    }

    /// アーカイブを新しいフォルダへ展開する案を積む。`to_dir_rel` 省略時はアーカイブと同じ場所の、拡張子を除いた名前のフォルダ。
    pub fn plan_extract(&mut self, archive: &str, to_dir_rel: Option<String>) -> Result<String, String> {
        let (a, is_dir) = self.source(archive, "archive")?;
        if is_dir {
            return Err(format!("archive {archive:?} is a folder, not an archive file."));
        }
        let name = &a[a.len() - 1];
        let ext = extractable_ext(name).ok_or_else(|| {
            format!("archive {archive:?} is not a supported archive; supported extensions are .zip, .tar.gz, .tgz, .zst and .zstd.")
        })?;
        let (dirs, base) = match to_dir_rel.filter(|d| !d.is_empty()) {
            None => (a[..a.len() - 1].to_vec(), name[..name.len() - ext.len()].to_string()),
            Some(rel) => {
                let segs = self.resolve_path(&rel, "to_dir")?;
                let Some((last, parent)) = segs.split_last() else {
                    return Err(format!("to_dir {rel:?} is the target folder itself; name a new folder to extract into."));
                };
                (self.dest_dir(parent, &rel)?, last.clone())
            }
        };
        check_new_name(&base, "to_dir")?;
        let folder = self.pick_name(&dirs, |k| if k == 1 { base.clone() } else { format!("{base} ({k})") });
        let to_dir = self.abs(&[dirs, vec![folder]].concat());
        self.insert_extra(PlanOp::Extract { archive: self.abs(&a), to_dir: to_dir.clone() });
        Ok(to_dir)
    }

    /// ゴミ箱へ送る案を積む（完全削除はしない）。既に積んであるパスは数えない。新しく積んだ件数を返す。
    pub fn plan_trash(&mut self, paths: &[String]) -> Result<usize, String> {
        let targets = self.sources(paths)?;
        let writes = self.claimed_keys();
        let mut planned: Vec<String> = self
            .extras
            .iter()
            .filter_map(|op| match op {
                PlanOp::Trash { path } => rel_segments(&self.root_str(), path).map(|s| rel_key_of(&s)),
                _ => None,
            })
            .collect();
        let mut fresh: Vec<Vec<String>> = Vec::new();
        for segs in targets {
            let k = rel_key_of(&segs);
            if planned.contains(&k) {
                continue;
            }
            if let Some(o) = planned.iter().find(|o| is_within(&k, o) || is_within(o, &k)) {
                return Err(format!(
                    "{:?} overlaps {o:?}, which is already planned for the trash; trash either the folder or the items inside it.",
                    segs.join("/")
                ));
            }
            if writes.iter().any(|w| is_within(w, &k)) {
                return Err(format!(
                    "{:?} receives files from other planned operations; it cannot also be sent to the trash.",
                    segs.join("/")
                ));
            }
            planned.push(k);
            fresh.push(segs);
        }
        let n = fresh.len();
        for segs in fresh {
            self.insert_extra(PlanOp::Trash { path: self.abs(&segs) });
        }
        Ok(n)
    }

    /// `preview` の `extras[].index`（1 始まり）で追加操作を取り消す。
    pub fn remove_extra(&mut self, index: usize) -> bool {
        if index == 0 || index > self.extras.len() {
            return false;
        }
        self.extras.remove(index - 1);
        true
    }

    // ── 追加操作の内部 ──

    /// 道具の引数のパス（root 相対、または root 配下の絶対パス）を root からの区画にする。root 自身は空。
    fn resolve_path(&self, arg: &str, what: &str) -> Result<Vec<String>, String> {
        let root = self.root_str().replace('\\', "/");
        let root = root.trim_end_matches('/');
        let norm = arg.replace('\\', "/");
        let norm = norm.trim_end_matches('/');
        let outside = || {
            format!(
                "{what} {arg:?} is outside the target folder {root:?}; use a path relative to it \
                 (e.g. \"Documents/report.pdf\") or an absolute path inside it."
            )
        };
        let b = arg.as_bytes();
        let absolute = arg.starts_with('/') || arg.starts_with('\\') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':');
        let segs: Vec<String> = if absolute {
            if norm == root {
                return Ok(Vec::new());
            }
            rel_segments(root, norm).ok_or_else(outside)?
        } else if norm.is_empty() {
            return Ok(Vec::new());
        } else {
            norm.split('/').map(String::from).collect()
        };
        if segs.iter().any(|s| s == "..") {
            return Err(outside());
        }
        if segs.iter().any(|s| s.is_empty() || s == ".") {
            return Err(format!(
                "{what} {arg:?} contains an empty or '.' path segment; use a clean path such as \"Documents/report.pdf\"."
            ));
        }
        Ok(segs)
    }

    /// 既存の項目（ファイルかフォルダ）を指す引数を検証し、(区画, フォルダか) を返す。
    /// 除外対象の名前・リンク経由・移動予定の項目は拒否する。
    fn source(&self, arg: &str, what: &str) -> Result<(Vec<String>, bool), String> {
        let segs = self.resolve_path(arg, what)?;
        if segs.is_empty() {
            return Err(format!("{what} {arg:?} is the target folder itself; name a file or folder inside it."));
        }
        if let Some(s) = segs.iter().find(|s| is_ignored(s)) {
            return Err(format!("{what} {arg:?}: {s:?} {IGNORED_NAME}, so it cannot be changed."));
        }
        let mut p = self.root.clone();
        let mut is_dir = true;
        for s in &segs {
            p.push(s);
            let missing = || format!("{what} {arg:?} does not exist in the target folder; use list_dir to get exact paths.");
            if !is_dir {
                return Err(missing());
            }
            let m = std::fs::symlink_metadata(&p).map_err(|_| missing())?;
            if m.file_type().is_symlink() {
                return Err(format!("{what} {arg:?} goes through the symbolic link {s:?}; symbolic links cannot be used."));
            }
            is_dir = m.is_dir();
        }
        let key = rel_key_of(&segs);
        let moved = self.plan_ops().iter().any(|op| matches!(op, PlanOp::Move { from, .. } if rel_key_of(&self.rel(from)) == key));
        if moved {
            return Err(format!(
                "{what} {arg:?} is already planned to be moved by a rule or assignment; \
                 remove that first (unassign / remove_rule) or choose another item."
            ));
        }
        Ok((segs, is_dir))
    }

    /// 複数の既存項目。1 件でも不正ならエラー（何も積まない）。同じパスの重複は 1 つにまとめる。
    fn sources(&self, paths: &[String]) -> Result<Vec<Vec<String>>, String> {
        let mut out: Vec<Vec<String>> = Vec::new();
        for p in paths {
            let (segs, _) = self.source(p, "path")?;
            if !out.iter().any(|o| rel_key_of(o) == rel_key_of(&segs)) {
                out.push(segs);
            }
        }
        if out.is_empty() {
            return Err("paths must list at least one file or folder.".into());
        }
        Ok(out)
    }

    /// 新しく作るものを置くフォルダ（任意の深さ）を検証する。既存フォルダは大小無視でディスク上の綴りに合わせる。
    fn dest_dir(&self, segs: &[String], arg: &str) -> Result<Vec<String>, String> {
        let mut out: Vec<String> = Vec::new();
        let mut parent = Some(self.root.clone());
        for seg in segs {
            check_new_name(seg, "folder")?;
            let found = parent.as_ref().and_then(|p| find_child(p, seg));
            match found {
                None => {
                    parent = None;
                    out.push(seg.clone());
                }
                Some((name, ChildKind::Dir)) => {
                    parent = parent.map(|p| p.join(&name));
                    out.push(name);
                }
                Some((name, ChildKind::Link)) => {
                    return Err(format!(
                        "{arg:?} goes through {name:?}, which is a symbolic link; choose a different folder."
                    ))
                }
                Some((name, ChildKind::File)) => {
                    return Err(format!(
                        "{arg:?} conflicts with the existing file {name:?}; choose a different folder name."
                    ))
                }
            }
        }
        Ok(out)
    }

    /// 同じ案で書き込む相対パス（小文字。行き先とその親すべて）。
    fn claimed_keys(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        let mut add = |segs: Vec<String>| {
            for n in 1..=segs.len() {
                out.insert(rel_key_of(&segs[..n]));
            }
        };
        for op in self.plan_ops() {
            match op {
                PlanOp::Move { to, .. } => add(self.rel(&to)),
                PlanOp::Mkdir { path } => add(self.rel(&path)),
                _ => {}
            }
        }
        for op in &self.extras {
            if let Some(d) = dest_of(op) {
                add(self.rel(d));
            }
        }
        out
    }

    /// `dirs` の中で、ディスク上の名前とも同じ案の行き先とも重ならない（大小無視）最初の候補。
    fn pick_name(&self, dirs: &[String], candidate: impl Fn(usize) -> String) -> String {
        let on_disk = self.existing_names(dirs);
        let claimed = self.claimed_keys();
        (1..)
            .map(candidate)
            .find(|c| {
                !on_disk.contains(&c.to_lowercase()) && !claimed.contains(&rel_key_of(&[dirs.to_vec(), vec![c.clone()]].concat()))
            })
            .expect("unbounded suffix search")
    }

    /// 種類の順（同じ種類は追加順）を保って追加操作を入れる。
    fn insert_extra(&mut self, op: PlanOp) {
        let rank = op_rank(&op);
        let at = self.extras.iter().position(|o| op_rank(o) > rank).unwrap_or(self.extras.len());
        self.extras.insert(at, op);
    }

}

impl PlanSession {
    // ── 内部 ──

    fn root_str(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    fn abs(&self, segs: &[String]) -> String {
        join_rel(&self.root_str(), segs)
    }

    fn rel(&self, path: &str) -> Vec<String> {
        rel_segments(&self.root_str(), path).unwrap_or_default()
    }

    /// フェーズ2の Mkdir・Move に、追加操作とその未作成の親フォルダの Mkdir を合わせた全体。
    fn all_ops(&self) -> Vec<PlanOp> {
        let mut ops = self.plan_ops();
        let split = ops.iter().position(|o| !matches!(o, PlanOp::Mkdir { .. })).unwrap_or(ops.len());
        let mut mkdir_keys: HashSet<String> = ops[..split]
            .iter()
            .filter_map(|o| match o {
                PlanOp::Mkdir { path } => Some(rel_key_of(&self.rel(path))),
                _ => None,
            })
            .collect();
        let mut extra_mkdirs: Vec<PlanOp> = Vec::new();
        for op in &self.extras {
            let Some(dest) = dest_of(op) else { continue };
            let segs = self.rel(dest);
            for n in 1..segs.len() {
                let path = self.abs(&segs[..n]);
                if std::fs::symlink_metadata(&path).is_err() && mkdir_keys.insert(rel_key_of(&segs[..n])) {
                    extra_mkdirs.push(PlanOp::Mkdir { path });
                }
            }
        }
        ops.splice(split..split, extra_mkdirs);
        ops.extend(self.extras.iter().cloned());
        ops
    }

    /// `preview` 用の英語の説明（root 相対パス）。
    fn describe(&self, op: &PlanOp) -> String {
        let r = |p: &str| self.rel(p).join("/");
        match op {
            PlanOp::Copy { from, to } => format!("copy {} -> {}", r(from), r(to)),
            PlanOp::Compress { sources, to, format } => format!(
                "compress {} -> {} ({format})",
                sources.iter().map(|s| r(s)).collect::<Vec<_>>().join(", "),
                r(to)
            ),
            PlanOp::Extract { archive, to_dir } => format!("extract {} -> {}/", r(archive), r(to_dir)),
            PlanOp::Tag { path, add, remove } => {
                format!("tag {}: add [{}], remove [{}]", r(path), add.join(", "), remove.join(", "))
            }
            PlanOp::Label { path, color } => {
                format!("label {}: {}", r(path), color.as_deref().unwrap_or("clear"))
            }
            PlanOp::Trash { path } => format!("trash {} (to the system trash, not deleted)", r(path)),
            PlanOp::Mkdir { path } => format!("create folder {}", r(path)),
            PlanOp::Move { from, to } => format!("move {} -> {}", r(from), r(to)),
        }
    }

    /// 直下のファイル（名前順）。
    fn files(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| !e.is_dir)
    }

    /// `files()` と同じ順に、各ファイルの行き先（衝突回避の前）。個別指定 > 先の規則。
    fn resolve_all(&self) -> Vec<Option<Target>> {
        let mut counters = vec![0usize; self.rules.len()];
        self.files()
            .map(|e| {
                if let Some(a) = self.assignments.get(&e.name) {
                    return Some(Target {
                        dirs: split_rel(a.dest.as_deref().unwrap_or("")),
                        name: a.new_name.clone().unwrap_or_else(|| e.name.clone()),
                    });
                }
                let i = self.rules.iter().position(|r| rule_matches(r, e))?;
                counters[i] += 1;
                let rule = &self.rules[i];
                let name = rule
                    .rename
                    .as_ref()
                    .and_then(|t| expand_template(t, e, counters[i]).ok())
                    .filter(|n| validate_file_name(n).is_ok())
                    .unwrap_or_else(|| e.name.clone());
                Some(Target { dirs: split_rel(&rule.dest), name })
            })
            .collect()
    }

    /// 行き先フォルダを検証する（静的検査と、既存ファイル・リンクとの衝突）。正規化した区画を返す。
    fn check_dest(&self, dest: &str) -> Result<Vec<String>, String> {
        let dirs = validate_rel_dest(dest).map_err(|r| dest_problem(dest, r))?;
        if let Some(s) = dirs.iter().find(|s| is_ignored(s)) {
            return Err(format!("dest {dest:?}: {s:?} {IGNORED_NAME}; choose a different folder name."));
        }
        let mut parent = Some(self.root.clone());
        for seg in &dirs {
            let Some(p) = parent.take() else { break };
            match find_child(&p, seg) {
                None => {}
                Some((name, ChildKind::Dir)) => parent = Some(p.join(name)),
                Some((name, ChildKind::Link)) => {
                    return Err(format!(
                        "dest {dest:?} goes through {name:?}, which is a symbolic link; choose a different folder name."
                    ))
                }
                Some((name, ChildKind::File)) => {
                    return Err(format!(
                        "dest {dest:?} conflicts with the existing file {name:?}; choose a different folder name."
                    ))
                }
            }
        }
        Ok(dirs)
    }

    /// 既存フォルダは大小無視でディスク上の綴りに合わせる（同じ案の中でも最初の綴りに揃える）。
    fn canonical_dirs(&self, dirs: &[String], canon: &mut HashMap<String, String>, on_disk: &mut HashSet<String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut parent = Some(self.root.clone());
        for seg in dirs {
            let key = rel_key(&out, seg);
            let spelled = match canon.get(&key) {
                Some(s) => s.rsplit('/').next().unwrap_or(seg).to_string(),
                None => match parent.as_ref().and_then(|p| find_child(p, seg)) {
                    Some((name, ChildKind::Dir)) => {
                        on_disk.insert(key.clone());
                        name
                    }
                    _ => seg.clone(),
                },
            };
            out.push(spelled);
            canon.insert(key.clone(), out.join("/"));
            parent = on_disk.contains(&key).then(|| PathBuf::from(join_rel(&self.root_str(), &out)));
        }
        out
    }

    /// 行き先フォルダにいま在る名前（小文字）。直下は `open` 時点の一覧。
    fn existing_names(&self, dirs: &[String]) -> HashSet<String> {
        if dirs.is_empty() {
            return self.all_entries.iter().map(|e| e.name.to_lowercase()).collect();
        }
        std::fs::read_dir(join_rel(&self.root_str(), dirs))
            .map(|rd| rd.flatten().map(|d| d.file_name().to_string_lossy().to_lowercase()).collect())
            .unwrap_or_default()
    }

    /// Mkdir（親から順・未作成のものだけ）→ Move。上書きしないよう衝突は ` (2)` 等で避ける。
    fn plan_ops(&self) -> Vec<PlanOp> {
        let root = self.root_str();
        let mut canon = HashMap::new();
        let mut on_disk = HashSet::new();
        let resolved: Vec<(&Entry, Vec<String>, String)> = self
            .files()
            .zip(self.resolve_all())
            .filter_map(|(e, t)| {
                let t = t?;
                Some((e, self.canonical_dirs(&t.dirs, &mut canon, &mut on_disk), t.name))
            })
            .collect();
        // フォルダとして使う相対パス（ファイルの行き先と重ねない）
        // 追加操作の行き先（とその親）とも重ねない
        let mut claimed_dirs: HashSet<String> = resolved
            .iter()
            .flat_map(|(_, dirs, _)| (1..=dirs.len()).map(|n| dirs[..n].join("/").to_lowercase()))
            .collect();
        for op in &self.extras {
            if let Some(d) = dest_of(op) {
                let segs = self.rel(d);
                claimed_dirs.extend((1..=segs.len()).map(|n| rel_key_of(&segs[..n])));
            }
        }

        let mut taken: HashMap<String, HashSet<String>> = HashMap::new();
        let mut mkdirs: Vec<String> = Vec::new();
        let mut mkdir_keys: HashSet<String> = HashSet::new();
        let mut moves: Vec<PlanOp> = Vec::new();
        for (e, dirs, name) in resolved {
            if dirs.is_empty() && name == e.name {
                continue; // 元と同じ場所
            }
            let dir_key = dirs.join("/").to_lowercase();
            let names = taken.entry(dir_key.clone()).or_insert_with(|| self.existing_names(&dirs));
            let file = (1..)
                .map(|k| if k == 1 { name.clone() } else { with_suffix(&name, k) })
                .find(|cand| {
                    let lower = cand.to_lowercase();
                    let full = if dir_key.is_empty() { lower.clone() } else { format!("{dir_key}/{lower}") };
                    !names.contains(&lower) && !claimed_dirs.contains(&full)
                })
                .expect("unbounded suffix search");
            names.insert(file.to_lowercase());
            for n in 1..=dirs.len() {
                let key = dirs[..n].join("/").to_lowercase();
                if !on_disk.contains(&key) && mkdir_keys.insert(key) {
                    mkdirs.push(dirs[..n].join("/"));
                }
            }
            let mut segs = dirs.clone();
            segs.push(file);
            moves.push(PlanOp::Move { from: e.path.clone(), to: join_rel(&root, &segs) });
        }
        let mut ops: Vec<PlanOp> = mkdirs
            .into_iter()
            .map(|rel| PlanOp::Mkdir { path: join_rel(&root, &rel.split('/').collect::<Vec<_>>()) })
            .collect();
        ops.extend(moves);
        ops
    }

    fn make_plan(&self, ops: Vec<PlanOp>, source: PlanSource, request: &str) -> OrganizePlan {
        OrganizePlan {
            id: new_plan_id(),
            version: 1,
            source,
            root: self.root_str(),
            request: request.to_string(),
            created_at: now_secs(),
            root_fingerprint: self.root_fingerprint.clone(),
            ops,
        }
    }
}

/// 解決済みの行き先（衝突回避の前）。
struct Target {
    dirs: Vec<String>,
    name: String,
}

impl Target {
    fn rel_path(&self) -> String {
        if self.dirs.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.dirs.join("/"), self.name)
        }
    }
}

enum ChildKind {
    Dir,
    File,
    Link,
}

/// `parent` 直下で `seg` に一致する項目（完全一致を優先、なければ大小無視）。
fn find_child(parent: &Path, seg: &str) -> Option<(String, ChildKind)> {
    let names: Vec<String> = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|d| d.file_name().to_string_lossy().into_owned())
        .collect();
    let lower = seg.to_lowercase();
    let name = names
        .iter()
        .find(|n| *n == seg)
        .or_else(|| names.iter().find(|n| n.to_lowercase() == lower))?
        .clone();
    let meta = std::fs::symlink_metadata(parent.join(&name)).ok()?;
    let kind = if meta.file_type().is_symlink() {
        ChildKind::Link
    } else if meta.is_dir() {
        ChildKind::Dir
    } else {
        ChildKind::File
    };
    Some((name, kind))
}

const IGNORED_NAME: &str = "is an ignored name (hidden names starting with '.', desktop.ini, Thumbs.db, \
     or unfinished downloads ending in .crdownload/.part/.download/.tmp)";

fn op_kind(op: &PlanOp) -> &'static str {
    match op {
        PlanOp::Mkdir { .. } => "mkdir",
        PlanOp::Move { .. } => "move",
        PlanOp::Copy { .. } => "copy",
        PlanOp::Compress { .. } => "compress",
        PlanOp::Extract { .. } => "extract",
        PlanOp::Tag { .. } => "tag",
        PlanOp::Label { .. } => "label",
        PlanOp::Trash { .. } => "trash",
    }
}

/// 追加操作が新しく作るパス。
fn dest_of(op: &PlanOp) -> Option<&str> {
    match op {
        PlanOp::Copy { to, .. } | PlanOp::Compress { to, .. } => Some(to),
        PlanOp::Extract { to_dir, .. } => Some(to_dir),
        _ => None,
    }
}

fn rel_key_of(segs: &[String]) -> String {
    segs.join("/").to_lowercase()
}

/// `a` が `b` 自身かその配下（小文字の相対キー同士）。
fn is_within(a: &str, b: &str) -> bool {
    a == b || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
}

/// 新しく作るファイル・フォルダの名前。
fn check_new_name(name: &str, what: &str) -> Result<(), String> {
    validate_file_name(name).map_err(|r| format!("{what} {name:?} is not a valid name: {}", name_problem(r)))?;
    if is_ignored(name) {
        return Err(format!("{what} {name:?} {IGNORED_NAME}; choose a different name."));
    }
    Ok(())
}

/// 前後の空白を除き、重複をまとめる。空や制御文字を含むタグはエラー。
fn clean_tags(tags: Vec<String>) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim().to_string();
        if !is_valid_tag(&t) {
            return Err(format!("tag {t:?} is not valid; tags must be 1-255 bytes without control characters."));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

fn split_rel(rel: &str) -> Vec<String> {
    if rel.is_empty() {
        Vec::new()
    } else {
        rel.split('/').map(String::from).collect()
    }
}

fn rel_key(prefix: &[String], seg: &str) -> String {
    let mut parts = prefix.to_vec();
    parts.push(seg.to_string());
    parts.join("/").to_lowercase()
}

/// 集計・絞り込み用の拡張子キー（小文字、拡張子なしは ""）。
fn ext_key(e: &Entry) -> String {
    e.extension.as_deref().unwrap_or("").to_lowercase()
}

fn ext_lower(name: &str) -> Option<String> {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase())
}

/// `x.pdf` → `x (2).pdf`、拡張子なしは末尾に付ける。
fn with_suffix(name: &str, k: usize) -> String {
    match Path::new(name).extension().map(|e| e.to_string_lossy().into_owned()) {
        Some(ext) => {
            let stem = &name[..name.len() - ext.len() - 1];
            format!("{stem} ({k}).{ext}")
        }
        None => format!("{name} ({k})"),
    }
}

/// リネーム・テンプレートの試し展開に使う見本（一致するファイルが無いとき）。
fn sample_entry() -> Entry {
    Entry {
        name: "example.txt".into(),
        path: String::new(),
        is_dir: false,
        size: 0,
        modified: Some(now_secs()),
        extension: Some("txt".into()),
    }
}

fn name_problem(r: RejectReason) -> &'static str {
    match r {
        RejectReason::ReservedName => {
            "it is a reserved Windows name (CON, PRN, AUX, NUL, COM1-9, LPT1-9), even with an extension"
        }
        _ => {
            "names must be 1-255 bytes, must not contain / \\ : * ? \" < > | or control characters, \
             and must not end with a dot or a space"
        }
    }
}

fn dest_problem(dest: &str, r: RejectReason) -> String {
    match r {
        RejectReason::OutsideRoot => format!(
            "dest {dest:?} points outside the target folder; use a relative folder path such as \
             \"Documents/Invoices\" without '..', a leading '/', or a drive letter."
        ),
        RejectReason::TooDeep => format!(
            "dest {dest:?} is too deep; at most 2 folder levels are allowed (e.g. \"Documents/Invoices\")."
        ),
        RejectReason::ReservedName => format!(
            "dest {dest:?} contains a reserved Windows name (CON, PRN, AUX, NUL, COM1-9, LPT1-9); choose another folder name."
        ),
        _ => format!(
            "dest {dest:?} contains an empty or invalid folder name: segments must not be empty or '.', {}.",
            name_problem(RejectReason::InvalidName)
        ),
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `[0-9a-f]` 32 文字の一意な ID。乱数が取れない環境では時刻とプロセス内連番で作る。
fn new_plan_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut b = [0u8; 16];
    if getrandom::getrandom(&mut b).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        b[..8].copy_from_slice(&nanos.to_le_bytes());
        b[8..].copy_from_slice(&SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::model::{read_entries, PlanOp};
    use crate::organize::validate::validate_plan;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-organize-session-{tag}-{}", std::process::id()));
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

    fn touch(root: &Path, names: &[&str]) {
        for n in names {
            std::fs::write(root.join(n), n.as_bytes()).unwrap();
        }
    }

    fn src() -> PlanSource {
        PlanSource::Mcp { client: "test".into() }
    }

    fn abs(root: &Path, rel: &str) -> String {
        join_rel(&root.to_string_lossy(), &rel.split('/').collect::<Vec<_>>())
    }

    fn mv(root: &Path, from: &str, to: &str) -> PlanOp {
        PlanOp::Move { from: root.join(from).to_string_lossy().into(), to: abs(root, to) }
    }

    fn mkdir(root: &Path, rel: &str) -> PlanOp {
        PlanOp::Mkdir { path: abs(root, rel) }
    }

    fn ext(list: &[&str]) -> RuleCond {
        RuleCond { extensions: list.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    fn glob(g: &str) -> RuleCond {
        RuleCond { name_glob: Some(g.into()), ..Default::default() }
    }

    #[test]
    fn rule_then_assign_priority_and_plan() {
        let tmp = TempDir::new("priority");
        let root = tmp.path();
        touch(root, &["a.dmg", "b.exe", "invoice_1.pdf", "memo.txt"]);
        let mut s = PlanSession::open(root).unwrap();

        let r1 = s.add_rule(ext(&["dmg", "exe"]), "installers", None).unwrap();
        assert_eq!(r1.matched, 2);
        assert_eq!(r1.examples, vec!["a.dmg", "b.exe"]);
        let r2 = s.add_rule(glob("invoice*"), "書類/請求書", None).unwrap();
        assert_eq!(r2.matched, 1);
        assert_ne!(r1.rule_id, r2.rule_id);
        // 個別指定は規則より優先（memo.txt を規則でも拾わせておく）
        s.add_rule(ext(&["txt"]), "テキスト", None).unwrap();
        let n = s
            .assign(&["memo.txt".into()], Some("メモ".into()), Some("買い物メモ.txt".into()))
            .unwrap();
        assert_eq!(n, 1);

        let plan = s.build_plan(src(), "整理して");
        assert_eq!(plan.version, 1);
        assert_eq!(plan.request, "整理して");
        assert_eq!(plan.root, root.to_string_lossy());
        assert!(!plan.id.is_empty());
        assert!(plan.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        assert!(plan.created_at > 0);
        assert_eq!(
            plan.ops,
            vec![
                mkdir(root, "installers"),
                mkdir(root, "書類"),
                mkdir(root, "書類/請求書"),
                mkdir(root, "メモ"),
                mv(root, "a.dmg", "installers/a.dmg"),
                mv(root, "b.exe", "installers/b.exe"),
                mv(root, "invoice_1.pdf", "書類/請求書/invoice_1.pdf"),
                mv(root, "memo.txt", "メモ/買い物メモ.txt"),
            ]
        );
        let cur = read_entries(root).unwrap();
        let v = validate_plan(plan, &cur);
        assert!(v.rejected.is_empty(), "{:?}", v.rejected);
        assert!(!v.stale);
        assert_eq!(v.ok.len(), 8);

        // 規則を外すと未割り当てに戻る
        assert!(s.remove_rule(&r1.rule_id));
        assert!(!s.remove_rule(&r1.rule_id));
        assert_eq!(s.preview().unassigned, 2);
        assert_eq!(s.unassign(&["memo.txt".into(), "nope".into()]), 1);
    }

    #[test]
    fn ignored_files_are_not_organized_but_count_in_fingerprint() {
        let tmp = TempDir::new("ignored");
        let root = tmp.path();
        touch(
            root,
            &[
                ".DS_Store", "desktop.ini", "Thumbs.db", "THUMBS.DB.txt", "big.iso.crdownload",
                "x.part", "y.download", "z.TMP", "keep.pdf",
            ],
        );
        std::fs::create_dir(root.join(".git")).unwrap();
        let mut s = PlanSession::open(root).unwrap();
        let sum = s.summarize();
        assert_eq!(sum.file_count, 2, "{:?}", sum.name_samples);
        assert_eq!(sum.name_samples, vec!["THUMBS.DB.txt", "keep.pdf"]);
        assert!(sum.subfolders.is_empty());
        let page = s.list_files(&FileFilter::default(), 0, 100);
        assert_eq!(page.total, 2);
        // 規則にも個別指定にも乗らない
        assert_eq!(s.add_rule(glob("*"), "all", None).unwrap().matched, 2);
        assert!(s.assign(&["desktop.ini".into()], Some("x".into()), None).is_err());
        // 指紋は除外した項目も含む直下全体のもの
        let plan = s.build_plan(src(), "");
        assert_eq!(plan.root_fingerprint, fingerprint(&read_entries(root).unwrap()));
        assert_eq!(plan.ops.iter().filter(|o| matches!(o, PlanOp::Move { .. })).count(), 2);
    }

    #[test]
    fn name_samples_are_evenly_spaced_up_to_20() {
        let tmp = TempDir::new("samples");
        let root = tmp.path();
        let names: Vec<String> = (0..21).map(|i| format!("f{i:02}.txt")).collect();
        touch(root, &names.iter().map(String::as_str).collect::<Vec<_>>());
        let sum = PlanSession::open(root).unwrap().summarize();
        assert_eq!(sum.name_samples.len(), 20);
        assert_eq!(sum.name_samples[0], "f00.txt");
        let few = TempDir::new("samples-few");
        touch(few.path(), &["a.txt", "b.txt", "c.txt"]);
        assert_eq!(PlanSession::open(few.path()).unwrap().summarize().name_samples, vec!["a.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn rename_template_numbers_per_rule_in_name_order() {
        let tmp = TempDir::new("template");
        let root = tmp.path();
        touch(root, &["b.pdf", "a.pdf", "c.txt"]);
        let mut s = PlanSession::open(root).unwrap();
        s.add_rule(ext(&["pdf"]), "pdf", Some("doc_{n}".into())).unwrap();
        let plan = s.build_plan(src(), "");
        assert_eq!(
            plan.ops,
            vec![mkdir(root, "pdf"), mv(root, "a.pdf", "pdf/doc_1.pdf"), mv(root, "b.pdf", "pdf/doc_2.pdf")]
        );
        let page = s.list_files(&FileFilter::default(), 0, 10);
        let targets: Vec<_> = page.items.iter().map(|r| r.target.clone()).collect();
        assert_eq!(
            targets,
            vec![Some("pdf/doc_1.pdf".into()), Some("pdf/doc_2.pdf".into()), None]
        );
    }

    #[test]
    fn collision_gets_suffix() {
        let tmp = TempDir::new("collision");
        let root = tmp.path();
        touch(root, &["x.pdf", "X.pdf"]);
        let mut s = PlanSession::open(root).unwrap();
        s.add_rule(glob("x.pdf"), "docs", None).unwrap();
        s.add_rule(ext(&["pdf"]), "docs", None).unwrap();
        let plan = s.build_plan(src(), "");
        assert_eq!(
            plan.ops,
            vec![mkdir(root, "docs"), mv(root, "X.pdf", "docs/X.pdf"), mv(root, "x.pdf", "docs/x (2).pdf")]
        );
        // validate_plan は移動元を大小無視で比べるため、大小違いの 2 ファイル目は DuplicateSource になる
        // （大小を区別しない FS 前提の Task 1 の仕様）。行き先の衝突自体は起きていない。
        let cur = read_entries(root).unwrap();
        let v = validate_plan(plan, &cur);
        let reasons: Vec<_> = v.rejected.iter().map(|r| r.reason).collect();
        assert_eq!(reasons, vec![crate::organize::model::RejectReason::DuplicateSource]);
    }

    #[test]
    fn collision_with_existing_files_and_in_place_rename() {
        let tmp = TempDir::new("collision-existing");
        let root = tmp.path();
        touch(root, &["a.txt", "b.txt", "keep.txt"]);
        std::fs::create_dir(root.join("Docs")).unwrap();
        std::fs::write(root.join("Docs").join("A.txt"), b"old").unwrap();
        let mut s = PlanSession::open(root).unwrap();
        // 既存サブフォルダ内の同名（大小違い）→ (2)。既存フォルダの綴りに合わせ Mkdir は出さない
        s.assign(&["a.txt".into()], Some("docs".into()), None).unwrap();
        // 直下で別の既存ファイル名へ（移動で空く名前も再利用しない）→ (2)
        s.assign(&["b.txt".into()], None, Some("a.txt".into())).unwrap();
        // 元と同じパス → op なし
        s.assign(&["keep.txt".into()], None, None).unwrap();
        let plan = s.build_plan(src(), "");
        assert_eq!(
            plan.ops,
            vec![mv(root, "a.txt", "Docs/a (2).txt"), mv(root, "b.txt", "a (2).txt")]
        );
        let cur = read_entries(root).unwrap();
        let v = validate_plan(plan, &cur);
        assert!(v.rejected.is_empty(), "{:?}", v.rejected);
    }

    #[test]
    fn list_files_pages_and_filters() {
        let tmp = TempDir::new("paging");
        let root = tmp.path();
        for i in 0..1200 {
            let ext = if i % 3 == 0 { "jpg" } else { "txt" };
            std::fs::write(root.join(format!("f{i:04}.{ext}")), b"").unwrap();
        }
        std::fs::create_dir(root.join("sub")).unwrap();
        let mut s = PlanSession::open(root).unwrap();

        let all = s.list_files(&FileFilter::default(), 0, 9999);
        assert_eq!(all.total, 1200);
        assert_eq!(all.items.len(), 500);
        assert_eq!(all.items[0].name, "f0000.jpg");
        let tail = s.list_files(&FileFilter::default(), 1100, 9999);
        assert_eq!((tail.offset, tail.items.len()), (1100, 100));
        assert_eq!(s.list_files(&FileFilter::default(), 5000, 10).items.len(), 0);
        assert_eq!(s.list_files(&FileFilter::default(), 0, 0).items.len(), 1);

        s.add_rule(ext(&["jpg"]), "photos", None).unwrap();
        let un = s.list_files(&FileFilter { unassigned_only: true, ..Default::default() }, 0, 500);
        assert_eq!(un.total, 800);
        assert!(un.items.iter().all(|r| r.target.is_none() && r.name.ends_with(".txt")));
        let jpg = s.list_files(
            &FileFilter { extension: Some(".JPG".into()), contains: Some("F00".into()), ..Default::default() },
            0,
            500,
        );
        assert_eq!(jpg.total, 34); // f0000..f0099 のうち 3 の倍数
        assert_eq!(jpg.items[0].target.as_deref(), Some("photos/f0000.jpg"));

        let sum = s.summarize();
        assert_eq!(sum.file_count, 1200);
        assert_eq!(sum.by_extension, vec![("txt".into(), 800), ("jpg".into(), 400)]);
        assert_eq!(sum.subfolders, vec!["sub"]);
        assert_eq!(sum.name_samples.len(), 20);
        assert!(sum.oldest.is_some() && sum.oldest <= sum.newest);
    }

    #[test]
    fn bad_dest_is_error_text() {
        let tmp = TempDir::new("bad");
        let root = tmp.path();
        touch(root, &["a.pdf", "notes"]);
        let mut s = PlanSession::open(root).unwrap();
        let c = ext(&["pdf"]);
        assert!(s.add_rule(c.clone(), "../x", None).unwrap_err().contains("outside"));
        assert!(s.add_rule(c.clone(), "a/b/c", None).unwrap_err().contains("2 folder levels"));
        assert!(s.add_rule(c.clone(), "a//b", None).is_err());
        assert!(s.add_rule(c.clone(), "CON", None).unwrap_err().contains("reserved"));
        assert!(s.add_rule(c.clone(), "notes", None).unwrap_err().contains("existing file"));
        let bad_re = RuleCond { name_regex: Some("(".into()), ..Default::default() };
        assert!(s.add_rule(bad_re, "x", None).unwrap_err().contains("name_regex"));
        assert!(s.add_rule(c.clone(), "x", Some("{bogus}".into())).unwrap_err().contains("rename"));
        assert!(s.add_rule(c.clone(), "x", Some("a/b".into())).unwrap_err().contains("rename"));
        assert!(s.assign(&["a.pdf".into()], None, Some("a.txt".into())).unwrap_err().contains("extension"));
        assert!(s.assign(&["missing.pdf".into()], Some("x".into()), None).unwrap_err().contains("missing.pdf"));
        assert!(s.assign(&["a.pdf".into()], Some("/abs".into()), None).unwrap_err().contains("outside"));
        // 失敗した呼び出しは何も残さない
        assert_eq!(s.preview().unassigned, 2);
        assert!(s.build_plan(src(), "").ops.is_empty());
    }

    fn kind(op: &PlanOp) -> &'static str {
        match op {
            PlanOp::Mkdir { .. } => "mkdir",
            PlanOp::Move { .. } => "move",
            PlanOp::Copy { .. } => "copy",
            PlanOp::Tag { .. } => "tag",
            PlanOp::Label { .. } => "label",
            PlanOp::Compress { .. } => "compress",
            PlanOp::Extract { .. } => "extract",
            PlanOp::Trash { .. } => "trash",
        }
    }

    /// docs/a.pdf, docs/sub/b.txt, backup/a.pdf, arch.zip, notes.txt, photo.jpg
    fn extras_fixture(tag: &str) -> TempDir {
        let tmp = TempDir::new(tag);
        let root = tmp.path();
        std::fs::create_dir_all(root.join("docs/sub")).unwrap();
        std::fs::create_dir(root.join("backup")).unwrap();
        touch(root, &["arch.zip", "notes.txt", "photo.jpg", "docs/a.pdf", "docs/sub/b.txt", "backup/a.pdf"]);
        tmp
    }

    #[test]
    fn plan_copy_resolves_collisions_with_suffix() {
        let tmp = extras_fixture("copy");
        let root = tmp.path();
        let mut s = PlanSession::open(root).unwrap();
        // 既存（大小無視）→ (2)、同じ案の先行コピー → (3)
        assert_eq!(s.plan_copy("docs/a.pdf", "Backup", None).unwrap(), abs(root, "backup/a (2).pdf"));
        let absolute = abs(root, "docs/a.pdf");
        assert_eq!(s.plan_copy(&absolute, "backup", None).unwrap(), abs(root, "backup/a (3).pdf"));
        // 新しい名前・まだ無いフォルダ（Mkdir を出す）・フォルダのコピー
        assert_eq!(s.plan_copy("notes.txt", "new/deep", Some("memo.txt".into())).unwrap(), abs(root, "new/deep/memo.txt"));
        assert_eq!(s.plan_copy("docs", "", None).unwrap(), abs(root, "docs (2)"));
        assert_eq!(s.plan_copy("docs\\sub\\b.txt", "docs/sub", None).unwrap(), abs(root, "docs/sub/b (2).txt"));
        let plan = s.build_plan(src(), "");
        assert_eq!(
            plan.ops,
            vec![
                mkdir(root, "new"),
                mkdir(root, "new/deep"),
                PlanOp::Copy { from: abs(root, "docs/a.pdf"), to: abs(root, "backup/a (2).pdf") },
                PlanOp::Copy { from: abs(root, "docs/a.pdf"), to: abs(root, "backup/a (3).pdf") },
                PlanOp::Copy { from: abs(root, "notes.txt"), to: abs(root, "new/deep/memo.txt") },
                PlanOp::Copy { from: abs(root, "docs"), to: abs(root, "docs (2)") },
                PlanOp::Copy { from: abs(root, "docs/sub/b.txt"), to: abs(root, "docs/sub/b (2).txt") },
            ]
        );
        let v = validate_plan(plan, &read_entries(root).unwrap());
        assert!(v.rejected.is_empty(), "{:?}", v.rejected);
        assert_eq!(v.ok.len(), 7);
    }

    #[test]
    fn build_plan_orders_ops_by_kind() {
        let tmp = extras_fixture("order");
        let root = tmp.path();
        let mut s = PlanSession::open(root).unwrap();
        assert_eq!(s.plan_trash(&["docs/sub/b.txt".into()]).unwrap(), 1);
        assert_eq!(s.plan_label(&["notes.txt".into(), "docs".into()], Some("#00ff00".into())).unwrap(), 2);
        assert_eq!(s.plan_tag(&["docs/a.pdf".into()], vec!["work".into()], vec![]).unwrap(), 1);
        assert_eq!(s.plan_extract("arch.zip", None).unwrap(), abs(root, "arch"));
        assert_eq!(s.plan_compress(&["docs/sub".into()], "out/sub", "zip").unwrap(), abs(root, "out/sub.zip"));
        assert_eq!(s.plan_copy("docs/a.pdf", "backup", None).unwrap(), abs(root, "backup/a (2).pdf"));
        s.add_rule(ext(&["jpg"]), "photos", None).unwrap();
        let plan = s.build_plan(src(), "");
        let kinds: Vec<&str> = plan.ops.iter().map(kind).collect();
        assert_eq!(
            kinds,
            vec!["mkdir", "mkdir", "move", "copy", "compress", "extract", "tag", "label", "label", "trash"]
        );
        assert_eq!(plan.ops[0], mkdir(root, "photos"));
        assert_eq!(plan.ops[1], mkdir(root, "out"));
        let v = validate_plan(plan.clone(), &read_entries(root).unwrap());
        assert!(v.rejected.is_empty(), "{:?}", v.rejected);
        assert_eq!(v.ok, plan.ops);

        // preview は種類ごとの件数と番号付き一覧を返し、番号で取り消せる
        let pv = s.preview();
        assert_eq!(pv.op_count, 10);
        assert_eq!(
            pv.extra_counts,
            vec![
                ("copy".to_string(), 1),
                ("compress".to_string(), 1),
                ("extract".to_string(), 1),
                ("tag".to_string(), 1),
                ("label".to_string(), 2),
                ("trash".to_string(), 1),
            ]
        );
        let idx: Vec<usize> = pv.extras.iter().map(|r| r.index).collect();
        assert_eq!(idx, vec![1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(pv.extras[0].kind, "copy");
        assert_eq!(pv.extras[6].kind, "trash");
        assert!(pv.extras[6].summary.contains("docs/sub/b.txt"), "{}", pv.extras[6].summary);
        assert!(s.remove_extra(7));
        assert!(!s.remove_extra(7));
        assert!(!s.remove_extra(0));
        assert!(s.remove_extra(1));
        let kinds: Vec<&str> = s.build_plan(src(), "").ops.iter().map(kind).collect();
        assert_eq!(kinds, vec!["mkdir", "mkdir", "move", "compress", "extract", "tag", "label", "label"]);
    }

    #[test]
    fn compress_extract_names_and_suffixes() {
        let tmp = extras_fixture("archive");
        let root = tmp.path();
        touch(root, &["out.tar.gz", "pack.tar.zst"]);
        std::fs::create_dir(root.join("Arch")).unwrap();
        let mut s = PlanSession::open(root).unwrap();
        assert_eq!(s.plan_compress(&["notes.txt".into()], "out.tar.gz", "targz").unwrap(), abs(root, "out (2).tar.gz"));
        assert_eq!(s.plan_compress(&["notes.txt".into()], "OUT", "targz").unwrap(), abs(root, "OUT (3).tar.gz"));
        assert_eq!(s.plan_compress(&["docs".into(), "notes.txt".into()], "pack", "zstd").unwrap(), abs(root, "pack (2).tar.zst"));
        assert!(s.plan_compress(&["notes.txt".into()], "a.zip", "targz").unwrap_err().contains(".tar.gz"));
        assert!(s.plan_compress(&["notes.txt".into()], "a", "rar").unwrap_err().contains("zip"));
        assert!(s.plan_compress(&[], "a", "zip").unwrap_err().contains("source"));
        assert!(s.plan_compress(&["docs".into()], "docs/d", "zip").unwrap_err().contains("inside"));
        // 展開先の既定はアーカイブ名のフォルダ。既存（大小無視）なら (2)
        assert_eq!(s.plan_extract("arch.zip", None).unwrap(), abs(root, "arch (2)"));
        assert_eq!(s.plan_extract("out.tar.gz", Some("docs/x".into())).unwrap(), abs(root, "docs/x"));
        assert_eq!(s.plan_extract("out.tar.gz", Some("docs/x".into())).unwrap(), abs(root, "docs/x (2)"));
        assert!(s.plan_extract("notes.txt", None).unwrap_err().contains(".zip"));
        let root_abs = root.to_string_lossy().into_owned();
        assert!(s.plan_extract("arch.zip", Some(root_abs)).unwrap_err().contains("folder itself"));
        let v = validate_plan(s.build_plan(src(), ""), &read_entries(root).unwrap());
        assert!(v.rejected.is_empty(), "{:?}", v.rejected);
    }

    #[cfg(unix)]
    #[test]
    fn compress_rejects_folder_with_nested_symlink() {
        let tmp = extras_fixture("compress-link");
        let outside = TempDir::new("compress-link-outside");
        let root = tmp.path();
        touch(outside.path(), &["secret.txt"]);
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.join("docs/sub/ln.txt")).unwrap();
        let mut s = PlanSession::open(root).unwrap();
        let e = s.plan_compress(&["docs".into()], "d", "zip").unwrap_err();
        assert!(e.contains("symbolic link or junction"), "{e}");
        assert!(s.plan_compress(&["notes.txt".into()], "n", "zip").is_ok());
    }

    #[test]
    fn extra_tools_reject_bad_input_with_english_errors() {
        let tmp = extras_fixture("extras-bad");
        let outside = TempDir::new("extras-bad-outside");
        let root = tmp.path();
        touch(root, &[".DS_Store", "dl.part", "x.rar"]);
        touch(outside.path(), &["o.txt"]);
        let mut s = PlanSession::open(root).unwrap();
        s.assign(&["photo.jpg".into()], Some("pics".into()), None).unwrap();
        let o = outside.path().join("o.txt").to_string_lossy().into_owned();
        assert!(s.plan_copy(&o, "", None).unwrap_err().contains("outside"));
        assert!(s.plan_copy("../x", "", None).unwrap_err().contains("outside"));
        assert!(s.plan_copy("notes.txt", "../x", None).unwrap_err().contains("outside"));
        assert!(s.plan_copy("missing.txt", "", None).unwrap_err().contains("does not exist"));
        assert!(s.plan_copy("notes.txt", "", Some("n.pdf".into())).unwrap_err().contains("extension"));
        assert!(s.plan_copy("notes.txt", "photo.jpg", None).unwrap_err().contains("existing file"));
        assert!(s.plan_copy("photo.jpg", "", None).unwrap_err().contains("moved"));
        assert!(s.plan_trash(&[".DS_Store".into()]).unwrap_err().contains("ignored"));
        assert!(s.plan_tag(&["dl.part".into()], vec!["t".into()], vec![]).unwrap_err().contains("ignored"));
        assert!(s.plan_copy("notes.txt", ".hidden", None).unwrap_err().contains("ignored"));
        assert!(s.plan_label(&["notes.txt".into()], Some("red".into())).unwrap_err().contains("#rrggbb"));
        assert!(s.plan_tag(&["notes.txt".into()], vec![], vec![]).unwrap_err().contains("add"));
        assert!(s.plan_extract("x.rar", None).unwrap_err().contains(".zip"));
        assert!(s.plan_trash(&["photo.jpg".into()]).unwrap_err().contains("moved"));
        assert!(s.plan_trash(&[String::new()]).unwrap_err().contains("folder itself"));
        // 1 件でも不正なら何も積まない
        assert!(s.plan_trash(&["notes.txt".into(), "missing".into()]).is_err());
        assert_eq!(s.build_plan(src(), "").ops.len(), 2); // Mkdir pics + Move だけ
        // ゴミ箱の重複・入れ子
        assert_eq!(s.plan_trash(&["docs/sub".into(), "docs/sub".into()]).unwrap(), 1);
        assert_eq!(s.plan_trash(&["docs/sub".into()]).unwrap(), 0);
        assert!(s.plan_trash(&["docs".into()]).unwrap_err().contains("already"));
    }

    #[test]
    fn tag_and_label_merge_per_path() {
        let tmp = extras_fixture("tags");
        let root = tmp.path();
        let mut s = PlanSession::open(root).unwrap();
        s.plan_tag(&["notes.txt".into()], vec![" a ".into(), "b".into()], vec!["c".into()]).unwrap();
        s.plan_tag(&[abs(root, "notes.txt")], vec!["c".into()], vec!["b".into()]).unwrap();
        s.plan_label(&["notes.txt".into()], Some("#123456".into())).unwrap();
        s.plan_label(&["notes.txt".into()], None).unwrap();
        let plan = s.build_plan(src(), "");
        assert_eq!(
            plan.ops,
            vec![
                PlanOp::Tag { path: abs(root, "notes.txt"), add: vec!["a".into(), "c".into()], remove: vec!["b".into()] },
                PlanOp::Label { path: abs(root, "notes.txt"), color: None },
            ]
        );
    }

    fn snapshot(root: &Path) -> Vec<(String, u64, Vec<u8>)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                if p.is_dir() {
                    out.push((rel, 0, Vec::new()));
                    stack.push(p);
                } else {
                    out.push((rel, p.metadata().unwrap().len(), std::fs::read(&p).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn session_never_touches_files() {
        let tmp = TempDir::new("untouched");
        let root = tmp.path();
        touch(root, &["a.pdf", "b.jpg", "c.txt"]);
        std::fs::create_dir(root.join("写真")).unwrap();
        touch(&root.join("写真"), &["b.jpg"]);
        let before = snapshot(root);

        let mut s = PlanSession::open(root).unwrap();
        s.summarize();
        s.list_files(&FileFilter::default(), 0, 100);
        let r = s.add_rule(ext(&["jpg"]), "写真", None).unwrap();
        s.add_rule(ext(&["pdf"]), "書類/新規", Some("{name}_{n}".into())).unwrap();
        s.assign(&["c.txt".into()], Some("メモ".into()), Some("memo.txt".into())).unwrap();
        s.preview();
        let plan = s.build_plan(src(), "");
        assert!(!plan.ops.is_empty());
        s.unassign(&["c.txt".into()]);
        s.remove_rule(&r.rule_id);
        s.plan_copy("写真/b.jpg", "写真/backup", None).unwrap();
        s.plan_tag(&["写真/b.jpg".into()], vec!["t".into()], vec![]).unwrap();
        s.plan_label(&["写真".into()], Some("#abcdef".into())).unwrap();
        s.plan_compress(&["写真".into()], "写真", "zip").unwrap();
        s.plan_trash(&["c.txt".into()]).unwrap();
        s.preview();
        s.build_plan(src(), "");
        s.remove_extra(1);

        assert_eq!(snapshot(root), before);
    }
}
