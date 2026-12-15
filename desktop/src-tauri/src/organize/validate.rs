//! 整理案の名前・行き先の検証。ファイルは一切変更しない。

use super::model::{fingerprint, join_rel, Entry, OrganizePlan, PlanOp, RejectReason, RejectedOp, ValidatedPlan};
use std::collections::HashSet;

const MAX_DEPTH: usize = 2;
const MAX_NAME_BYTES: usize = 255;

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let up = stem.to_ascii_uppercase();
    if matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    for p in ["COM", "LPT"] {
        if let Some(d) = up.strip_prefix(p) {
            if d.len() == 1 && matches!(d.as_bytes()[0], b'1'..=b'9') {
                return true;
            }
        }
    }
    false
}

pub fn validate_file_name(name: &str) -> Result<(), RejectReason> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(RejectReason::InvalidName);
    }
    if name
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err(RejectReason::InvalidName);
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(RejectReason::InvalidName);
    }
    if is_reserved(name) {
        return Err(RejectReason::ReservedName);
    }
    Ok(())
}

/// `/` または `\` 区切りの相対フォルダ。0〜2 区画。
pub fn validate_rel_dest(rel: &str) -> Result<Vec<String>, RejectReason> {
    if rel.is_empty() {
        return Ok(Vec::new());
    }
    let norm = rel.replace('\\', "/");
    let segs: Vec<&str> = norm.split('/').collect();
    let b = norm.as_bytes();
    // 絶対パス・ドライブ指定
    if norm.starts_with('/') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
        return Err(RejectReason::OutsideRoot);
    }
    if segs.iter().any(|s| *s == "..") {
        return Err(RejectReason::OutsideRoot);
    }
    if segs.len() > MAX_DEPTH {
        return Err(RejectReason::TooDeep);
    }
    for s in &segs {
        if s.is_empty() || *s == "." {
            return Err(RejectReason::InvalidName);
        }
        validate_file_name(s)?;
    }
    Ok(segs.into_iter().map(String::from).collect())
}

/// `root` からの相対セグメント。`root` 配下でなければ None。
pub(super) fn rel_segments(root: &str, path: &str) -> Option<Vec<String>> {
    let root = root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let path = path.replace('\\', "/");
    let rest = path.strip_prefix(root)?.strip_prefix('/')?;
    Some(rest.split('/').map(String::from).collect())
}

fn ext_lower(name: &str) -> Option<String> {
    std::path::Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
}

struct Checked {
    from_name: String,
    dirs: Vec<String>,
    file: String,
}

/// 名前・行き先の静的検査（ディスクは見ない）。
fn check_move(plan: &OrganizePlan, current: &[Entry], from: &str, to: &str) -> Result<Checked, RejectReason> {
    let from_segs = rel_segments(&plan.root, from).ok_or(RejectReason::OutsideRoot)?;
    if from_segs.len() != 1 {
        return Err(RejectReason::SourceMissing);
    }
    let from_name = from_segs.into_iter().next().unwrap();
    match current.iter().find(|e| e.name == from_name) {
        None => return Err(RejectReason::SourceMissing),
        Some(e) if e.is_dir => return Err(RejectReason::SourceNotFile),
        Some(_) => {}
    }
    let segs = rel_segments(&plan.root, to).ok_or(RejectReason::OutsideRoot)?;
    if segs.iter().any(|s| s == "..") {
        return Err(RejectReason::OutsideRoot);
    }
    if segs.iter().any(|s| s.is_empty()) {
        return Err(RejectReason::InvalidName);
    }
    let (file, dirs) = segs.split_last().unwrap();
    let dirs = validate_rel_dest(&dirs.join("/"))?;
    validate_file_name(file)?;
    Ok(Checked { from_name, dirs, file: file.clone() })
}

pub(super) fn is_link_like(m: &std::fs::Metadata) -> bool {
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return true; // FILE_ATTRIBUTE_REPARSE_POINT（ジャンクション等）
        }
    }
    false
}

/// 圧縮するフォルダの中を走査するときの上限（項目数）。
pub(super) const MAX_COMPRESS_ENTRIES: usize = 50_000;

/// フォルダの中身を走査した結果。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TreeScan {
    Ok,
    /// 中にリンク（シンボリックリンク・ジャンクション）がある
    HasLink,
    /// 項目が上限を超える
    TooMany,
}

/// `dir` の中をリンクを辿らずに走査し、リンクの有無と項目数の上限を調べる。読めない項目は無視する。
pub(super) fn scan_tree_for_links(dir: &std::path::Path, cap: usize) -> TreeScan {
    let mut stack = vec![dir.to_path_buf()];
    let mut count = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for item in rd.flatten() {
            count += 1;
            if count > cap {
                return TreeScan::TooMany;
            }
            let Ok(m) = std::fs::symlink_metadata(item.path()) else { continue };
            if is_link_like(&m) {
                return TreeScan::HasLink;
            }
            if m.is_dir() {
                stack.push(item.path());
            }
        }
    }
    TreeScan::Ok
}

/// 行き先の既存状態をディスクで確認する。root 直下から順に各接頭辞を `symlink_metadata` で調べ、
/// リンク（root 外への脱出）は OutsideRoot、ファイルの区画や既存の行き先は WouldOverwrite。
fn check_dest_on_disk(root: &str, dirs: &[String], file: &str) -> Result<(), RejectReason> {
    let mut p = std::path::PathBuf::from(root);
    for d in dirs {
        p.push(d);
        match std::fs::symlink_metadata(&p) {
            Err(_) => return Ok(()), // 以降は存在しない
            Ok(m) if is_link_like(&m) => return Err(RejectReason::OutsideRoot),
            Ok(m) if !m.is_dir() => return Err(RejectReason::WouldOverwrite),
            Ok(_) => {}
        }
    }
    p.push(file);
    match std::fs::symlink_metadata(&p) {
        Ok(_) => Err(RejectReason::WouldOverwrite),
        Err(_) => Ok(()),
    }
}

/// 整理の対象にしない名前（隠しファイル、OS の管理ファイル、ダウンロード途中のファイル）。
pub(super) fn is_ignored(name: &str) -> bool {
    let lower = name.to_lowercase();
    name.starts_with('.')
        || lower == "desktop.ini"
        || lower == "thumbs.db"
        || matches!(
            ext_lower(name).as_deref(),
            Some("crdownload" | "part" | "download" | "tmp")
        )
}

/// 圧縮形式 → 作るアーカイブの拡張子（小文字）。
pub(super) fn archive_ext_for(format: &str) -> Option<&'static str> {
    match format {
        "zip" => Some(".zip"),
        "targz" => Some(".tar.gz"),
        "zstd" => Some(".tar.zst"),
        _ => None,
    }
}

/// 展開できるアーカイブなら、その拡張子（小文字。`.tar.gz` は複合のまま）。
pub(super) fn extractable_ext(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    [".tar.gz", ".tgz", ".zip", ".zstd", ".zst"]
        .into_iter()
        .find(|x| lower.len() > x.len() && lower.ends_with(x))
}

/// `^#[0-9a-fA-F]{6}$`
pub(super) fn is_valid_color(c: &str) -> bool {
    let b = c.as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_hexdigit)
}

/// タグ名: 1〜255 バイト、前後に空白なし、制御文字なし。
pub(super) fn is_valid_tag(t: &str) -> bool {
    !t.is_empty() && t.len() <= MAX_NAME_BYTES && t.trim() == t && !t.chars().any(char::is_control)
}

fn rel_key(segs: &[String]) -> String {
    segs.join("/").to_lowercase()
}

/// `a` が `b` 自身かその配下（小文字の相対キー同士）。
fn is_within(a: &str, b: &str) -> bool {
    a == b || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
}

/// 既存の項目を指すパス（root 配下・任意の深さ）の区画。除外対象の名前を含むものは InvalidName。
fn source_segments(root: &str, path: &str) -> Result<Vec<String>, RejectReason> {
    let segs = rel_segments(root, path).ok_or(RejectReason::OutsideRoot)?;
    if segs.iter().any(|s| s == "..") {
        return Err(RejectReason::OutsideRoot);
    }
    if segs.iter().any(|s| s.is_empty() || s == "." || is_ignored(s)) {
        return Err(RejectReason::InvalidName);
    }
    Ok(segs)
}

/// 区画ごとに `symlink_metadata`（リンクは辿らない）で存在を確かめ、フォルダかどうかを返す。
/// 途中も末尾もリンクなら OutsideRoot（root 外への脱出・リンク先の読み出しを防ぐ）。
fn source_on_disk(root: &str, segs: &[String]) -> Result<bool, RejectReason> {
    let mut p = std::path::PathBuf::from(root);
    let mut is_dir = true;
    for s in segs {
        if !is_dir {
            return Err(RejectReason::SourceMissing);
        }
        p.push(s);
        let m = std::fs::symlink_metadata(&p).map_err(|_| RejectReason::SourceMissing)?;
        if is_link_like(&m) {
            return Err(RejectReason::OutsideRoot);
        }
        is_dir = m.is_dir();
    }
    Ok(is_dir)
}

/// 新しく作るパス（root 配下・任意の深さ）の区画。各区画は有効なファイル名で、除外対象の名前ではない。
fn dest_segments(root: &str, path: &str) -> Result<Vec<String>, RejectReason> {
    let segs = rel_segments(root, path).ok_or(RejectReason::OutsideRoot)?;
    if segs.iter().any(|s| s == "..") {
        return Err(RejectReason::OutsideRoot);
    }
    for s in &segs {
        validate_file_name(s)?;
        if is_ignored(s) {
            return Err(RejectReason::InvalidName);
        }
    }
    Ok(segs)
}

/// `parent` 直下で `seg` に一致する項目（完全一致を優先、なければ大小無視）。リンクは辿らない。
fn find_child_ci(parent: &std::path::Path, seg: &str) -> Option<(std::path::PathBuf, std::fs::Metadata)> {
    let exact = parent.join(seg);
    if let Ok(m) = std::fs::symlink_metadata(&exact) {
        return Some((exact, m));
    }
    let lower = seg.to_lowercase();
    let item = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .find(|d| d.file_name().to_string_lossy().to_lowercase() == lower)?;
    let m = std::fs::symlink_metadata(item.path()).ok()?;
    Some((item.path(), m))
}

/// 新しく作るパスがディスク上の何とも重ならない（大小無視）ことを確かめる。
/// 途中の区画がリンクなら OutsideRoot、ファイルなら WouldOverwrite、末尾が既存なら WouldOverwrite。
fn dest_on_disk(root: &str, segs: &[String]) -> Result<(), RejectReason> {
    let mut p = std::path::PathBuf::from(root);
    for (i, s) in segs.iter().enumerate() {
        let Some((found, m)) = find_child_ci(&p, s) else { return Ok(()) };
        if is_link_like(&m) {
            return Err(RejectReason::OutsideRoot);
        }
        if i + 1 == segs.len() || !m.is_dir() {
            return Err(RejectReason::WouldOverwrite);
        }
        p = found;
    }
    Ok(())
}

/// 案の中で行き先として使う相対パス（小文字）。`files` は新しく作られる項目、`dirs` はその親。
#[derive(Default)]
struct Claims {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

impl Claims {
    /// 先行 op の行き先と同一、または一方が他方の親（ファイルをフォルダ扱いにする）になる衝突は WouldOverwrite。
    fn claim(&mut self, segs: &[String]) -> Result<(), RejectReason> {
        let parts: Vec<String> = segs.iter().map(|s| s.to_lowercase()).collect();
        let key = parts.join("/");
        let prefixes: Vec<String> = (1..parts.len()).map(|n| parts[..n].join("/")).collect();
        if self.files.contains(&key) || self.dirs.contains(&key) || prefixes.iter().any(|p| self.files.contains(p)) {
            return Err(RejectReason::WouldOverwrite);
        }
        self.files.insert(key);
        self.dirs.extend(prefixes);
        Ok(())
    }

    /// `key` 自身かその配下に、いずれかの op が書き込む。
    fn writes_within(&self, key: &str) -> bool {
        self.files.iter().chain(self.dirs.iter()).any(|k| is_within(k, key))
    }
}

/// フェーズ3の操作（Copy 以降）の検証で共有する状態。
struct ExtraCheck<'a> {
    root: &'a str,
    /// 同じ案の Move の移動元（小文字の相対キー）
    move_froms: HashSet<String>,
    claims: Claims,
    tag_paths: HashSet<String>,
    label_paths: HashSet<String>,
    trash_keys: Vec<String>,
}

impl ExtraCheck<'_> {
    fn source(&self, path: &str) -> Result<Vec<String>, RejectReason> {
        let segs = source_segments(self.root, path)?;
        if self.move_froms.contains(&rel_key(&segs)) {
            return Err(RejectReason::ConflictsWithMove);
        }
        Ok(segs)
    }

    /// ok なら、行き先の親フォルダ（未作成なら Mkdir を補う対象）を返す。
    fn check(&mut self, op: &PlanOp) -> Result<Vec<String>, RejectReason> {
        let root = self.root;
        match op {
            PlanOp::Copy { from, to } => {
                let fs = self.source(from)?;
                let ts = dest_segments(root, to)?;
                let from_is_dir = source_on_disk(root, &fs)?;
                dest_on_disk(root, &ts)?;
                if !from_is_dir && ext_lower(&fs[fs.len() - 1]) != ext_lower(&ts[ts.len() - 1]) {
                    return Err(RejectReason::ExtensionChanged);
                }
                if is_within(&rel_key(&ts), &rel_key(&fs)) {
                    return Err(RejectReason::WouldOverwrite); // フォルダを自分の中へコピー
                }
                self.claims.claim(&ts)?;
                Ok(ts[..ts.len() - 1].to_vec())
            }
            PlanOp::Compress { sources, to, format } => {
                let ext = archive_ext_for(format).ok_or(RejectReason::UnsupportedArchive)?;
                if sources.is_empty() {
                    return Err(RejectReason::SourceMissing);
                }
                let ts = dest_segments(root, to)?;
                let file = ts[ts.len() - 1].to_lowercase();
                if file.len() <= ext.len() || !file.ends_with(ext) {
                    return Err(RejectReason::UnsupportedArchive);
                }
                let mut keys: Vec<String> = Vec::new();
                for src in sources {
                    let ss = self.source(src)?;
                    let k = rel_key(&ss);
                    if keys.iter().any(|o| is_within(&k, o) || is_within(o, &k)) {
                        return Err(RejectReason::DuplicateSource);
                    }
                    if source_on_disk(root, &ss)? {
                        let dir: std::path::PathBuf = std::iter::once(root.to_string()).chain(ss.iter().cloned()).collect();
                        match scan_tree_for_links(&dir, MAX_COMPRESS_ENTRIES) {
                            TreeScan::Ok => {}
                            TreeScan::HasLink => return Err(RejectReason::OutsideRoot),
                            TreeScan::TooMany => return Err(RejectReason::TooManyFiles),
                        }
                    }
                    keys.push(k);
                }
                dest_on_disk(root, &ts)?;
                let tk = rel_key(&ts);
                if keys.iter().any(|k| is_within(&tk, k)) {
                    return Err(RejectReason::WouldOverwrite); // 圧縮中のフォルダの中に書き込む
                }
                self.claims.claim(&ts)?;
                Ok(ts[..ts.len() - 1].to_vec())
            }
            PlanOp::Extract { archive, to_dir } => {
                let a = self.source(archive)?;
                let ds = dest_segments(root, to_dir)?;
                if source_on_disk(root, &a)? {
                    return Err(RejectReason::SourceNotFile);
                }
                extractable_ext(&a[a.len() - 1]).ok_or(RejectReason::UnsupportedArchive)?;
                dest_on_disk(root, &ds)?;
                self.claims.claim(&ds)?; // 展開先フォルダの中へ他の op が書き込むのも拒否される
                Ok(ds[..ds.len() - 1].to_vec())
            }
            PlanOp::Tag { path, add, remove } => {
                let ps = self.source(path)?;
                if (add.is_empty() && remove.is_empty())
                    || !add.iter().chain(remove.iter()).all(|t| is_valid_tag(t))
                    || add.iter().any(|t| remove.contains(t))
                {
                    return Err(RejectReason::InvalidName);
                }
                let k = rel_key(&ps);
                if self.tag_paths.contains(&k) {
                    return Err(RejectReason::DuplicateSource);
                }
                source_on_disk(root, &ps)?;
                self.tag_paths.insert(k);
                Ok(Vec::new())
            }
            PlanOp::Label { path, color } => {
                if color.as_deref().is_some_and(|c| !is_valid_color(c)) {
                    return Err(RejectReason::InvalidColor);
                }
                let ps = self.source(path)?;
                let k = rel_key(&ps);
                if self.label_paths.contains(&k) {
                    return Err(RejectReason::DuplicateSource);
                }
                source_on_disk(root, &ps)?;
                self.label_paths.insert(k);
                Ok(Vec::new())
            }
            PlanOp::Trash { path } => {
                let ps = self.source(path)?;
                let k = rel_key(&ps);
                if self.trash_keys.iter().any(|o| is_within(&k, o) || is_within(o, &k)) {
                    return Err(RejectReason::DuplicateSource);
                }
                source_on_disk(root, &ps)?;
                if self.claims.writes_within(&k) {
                    return Err(RejectReason::ConflictsWithMove); // 同じ案で書き込む場所をゴミ箱へ送る
                }
                self.trash_keys.push(k);
                Ok(Vec::new())
            }
            PlanOp::Mkdir { .. } | PlanOp::Move { .. } => unreachable!("handled by validate_plan"),
        }
    }
}

/// 実行順。Mkdir → Move → Copy → Compress → Extract → Tag → Label → Trash。
pub(super) fn op_rank(op: &PlanOp) -> u8 {
    match op {
        PlanOp::Mkdir { .. } => 0,
        PlanOp::Move { .. } => 1,
        PlanOp::Copy { .. } => 2,
        PlanOp::Compress { .. } => 3,
        PlanOp::Extract { .. } => 4,
        PlanOp::Tag { .. } => 5,
        PlanOp::Label { .. } => 6,
        PlanOp::Trash { .. } => 7,
    }
}

pub fn validate_plan(plan: OrganizePlan, current: &[Entry]) -> ValidatedPlan {
    let stale = plan.root_fingerprint != fingerprint(current);
    let existing: HashSet<String> = current.iter().map(|e| e.name.to_lowercase()).collect();

    // 上書き禁止: 行き先は、いま存在するどのパス（別の Move の移動元でも）とも、先行 op の行き先とも
    // 一致させない（大小無視）。移動で空く名前は再利用しない（入れ替えや連鎖も拒否）。
    let mut seen_from: HashSet<String> = HashSet::new();
    let mut claims = Claims::default();
    let mut ok_moves: Vec<(PlanOp, Vec<String>)> = Vec::new();
    let mut rejected: Vec<RejectedOp> = Vec::new();

    for op in &plan.ops {
        let PlanOp::Move { from, to } = op else { continue };
        let verdict = (|| -> Result<Option<Vec<String>>, RejectReason> {
            let c = check_move(&plan, current, from, to)?;
            if is_ignored(&c.from_name) || is_ignored(&c.file) || c.dirs.iter().any(|d| is_ignored(d)) {
                return Err(RejectReason::InvalidName);
            }
            if !seen_from.insert(c.from_name.to_lowercase()) {
                return Err(RejectReason::DuplicateSource);
            }
            if c.dirs.is_empty() && c.file == c.from_name {
                return Ok(None); // 同じ場所への移動は何もしない
            }
            if c.dirs.is_empty() && existing.contains(&c.file.to_lowercase()) {
                return Err(RejectReason::WouldOverwrite);
            }
            check_dest_on_disk(&plan.root, &c.dirs, &c.file)?;
            if ext_lower(&c.from_name) != ext_lower(&c.file) {
                return Err(RejectReason::ExtensionChanged);
            }
            let mut segs = c.dirs.clone();
            segs.push(c.file.clone());
            claims.claim(&segs)?;
            Ok(Some(c.dirs))
        })();
        match verdict {
            Ok(Some(dirs)) => ok_moves.push((op.clone(), dirs)),
            Ok(None) => {}
            Err(reason) => rejected.push(RejectedOp { op: op.clone(), reason }),
        }
    }

    // フェーズ3の操作は種類ごとに実行順で検証する（ゴミ箱は他の op の行き先がそろってから）。
    let mut extra = ExtraCheck {
        root: &plan.root,
        move_froms: plan
            .ops
            .iter()
            .filter_map(|op| match op {
                PlanOp::Move { from, .. } => rel_segments(&plan.root, from).map(|s| rel_key(&s)),
                _ => None,
            })
            .collect(),
        claims,
        tag_paths: HashSet::new(),
        label_paths: HashSet::new(),
        trash_keys: Vec::new(),
    };
    let mut ok_extras: Vec<(PlanOp, Vec<String>)> = Vec::new();
    for rank in 2..=7 {
        for op in plan.ops.iter().filter(|op| op_rank(op) == rank) {
            match extra.check(op) {
                Ok(dirs) => ok_extras.push((op.clone(), dirs)),
                Err(reason) => rejected.push(RejectedOp { op: op.clone(), reason }),
            }
        }
    }

    // Mkdir: ok な op が必要とするものだけ残す（大小無視）。計画に無いが必要な未作成の親は
    // ここで補って `ok` に入れる（実行側が親の有無を気にしなくて済むよう、親を先に並べる）。
    let mut needed: Vec<(String, String)> = Vec::new(); // (小文字キー, 元の綴りの相対パス)
    for (_, dirs) in ok_moves.iter().chain(ok_extras.iter()) {
        for n in 1..=dirs.len() {
            let key = dirs[..n].join("/").to_lowercase();
            if !needed.iter().any(|(k, _)| *k == key) {
                needed.push((key, dirs[..n].join("/")));
            }
        }
    }
    let mut mkdirs: Vec<(usize, PlanOp)> = Vec::new();
    let mut kept: HashSet<String> = HashSet::new();
    for op in &plan.ops {
        if let PlanOp::Mkdir { path } = op {
            if let Some(segs) = rel_segments(&plan.root, path) {
                let key = segs.join("/").to_lowercase();
                if needed.iter().any(|(k, _)| *k == key) && kept.insert(key) {
                    mkdirs.push((segs.len(), op.clone()));
                }
            }
        }
    }
    for (key, rel) in &needed {
        let segs: Vec<&str> = rel.split('/').collect();
        let path = join_rel(&plan.root, &segs);
        let on_disk = std::fs::symlink_metadata(&path).is_ok();
        if !on_disk && kept.insert(key.clone()) {
            mkdirs.push((segs.len(), PlanOp::Mkdir { path }));
        }
    }
    mkdirs.sort_by_key(|(depth, _)| *depth); // 安定ソート: 親が先

    let mut ok: Vec<PlanOp> = mkdirs.into_iter().map(|(_, op)| op).collect();
    ok.extend(ok_moves.into_iter().map(|(op, _)| op));
    ok.extend(ok_extras.into_iter().map(|(op, _)| op));
    ValidatedPlan { plan, ok, rejected, stale }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::model::{read_entries, PlanSource};
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-organize-{tag}-{}", std::process::id()));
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

    #[test]
    fn rejects_bad_names() {
        for n in ["", "a/b", "a:b", "x.", "x ", "CON", "con.txt", "LPT9.log", "a\u{0007}"] {
            assert!(validate_file_name(n).is_err(), "{n:?}");
        }
        assert_eq!(validate_file_name("con.txt"), Err(RejectReason::ReservedName));
        assert!(validate_file_name(&"a".repeat(256)).is_err());
        assert!(validate_file_name(&"a".repeat(255)).is_ok());
        assert!(validate_file_name("請求書 2026年11月 📄.pdf").is_ok());
    }

    #[test]
    fn rel_dest_limits() {
        assert_eq!(validate_rel_dest("書類/請求書").unwrap(), vec!["書類", "請求書"]);
        assert_eq!(validate_rel_dest("書類\\請求書").unwrap(), vec!["書類", "請求書"]);
        assert_eq!(validate_rel_dest("").unwrap(), Vec::<String>::new());
        for bad in ["a/b/c", "../x", "/abs", "C:\\x", "a//b", "a/./b"] {
            assert!(validate_rel_dest(bad).is_err(), "{bad:?}");
        }
    }

    fn plan_for(root: &Path, current: &[Entry], ops: Vec<PlanOp>) -> OrganizePlan {
        OrganizePlan {
            id: "p".into(),
            version: 1,
            source: PlanSource::Local { model: "m".into() },
            root: root.to_string_lossy().into(),
            request: String::new(),
            created_at: 0,
            root_fingerprint: fingerprint(current),
            ops,
        }
    }

    fn mv(root: &Path, from: &str, to: &str) -> PlanOp {
        PlanOp::Move {
            from: root.join(from).to_string_lossy().into(),
            to: format!("{}/{to}", root.to_string_lossy()),
        }
    }

    #[test]
    fn plan_rules() {
        let tmp = TempDir::new("rules");
        let root = tmp.path();
        for f in ["a.pdf", "b.pdf", "c.txt"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
        let cur = read_entries(root).unwrap();
        let mkdir = |p: &str| PlanOp::Mkdir {
            path: format!("{}/{p}", root.to_string_lossy()),
        };
        let ops = vec![
            mkdir("書類"),
            mv(root, "a.pdf", "書類/a.pdf"),
            mv(root, "b.pdf", "../b.pdf"),
            mv(root, "c.txt", "c.md"),
            mv(root, "a.pdf", "x/a.pdf"),
            mv(root, "b.pdf", "c.txt"),
            mv(root, "missing.pdf", "m.pdf"),
            mkdir("未使用"),
        ];
        let v = validate_plan(plan_for(root, &cur, ops.clone()), &cur);
        assert!(!v.stale);
        assert_eq!(v.ok, vec![ops[0].clone(), ops[1].clone()]);
        let reasons: Vec<_> = v.rejected.iter().map(|r| r.reason).collect();
        assert_eq!(
            reasons,
            vec![
                RejectReason::OutsideRoot,
                RejectReason::ExtensionChanged,
                RejectReason::DuplicateSource,
                RejectReason::WouldOverwrite,
                RejectReason::SourceMissing,
            ]
        );
    }

    fn reasons(v: &ValidatedPlan) -> Vec<RejectReason> {
        v.rejected.iter().map(|r| r.reason).collect()
    }

    #[test]
    fn overwrite_rules() {
        let tmp = TempDir::new("overwrite");
        let root = tmp.path();
        for f in ["a.pdf", "b.pdf", "c.pdf"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
        std::fs::create_dir(root.join("d")).unwrap();
        std::fs::write(root.join("d/a.pdf"), b"x").unwrap();
        std::fs::write(root.join("d/b.pdf"), b"x").unwrap();
        let cur = read_entries(root).unwrap();
        let ops = vec![
            mv(root, "a.pdf", "d/a.pdf"), // 既存ファイル
            mv(root, "b.pdf", "d/b.pdf"), // 既存ファイル
            mv(root, "c.pdf", "b.pdf"),   // b.pdf は動く予定でも今は存在する
        ];
        let v = validate_plan(plan_for(root, &cur, ops), &cur);
        assert!(v.ok.is_empty());
        assert_eq!(reasons(&v), vec![RejectReason::WouldOverwrite; 3]);

        // 入れ替えは両方拒否
        let ops = vec![mv(root, "a.pdf", "b.pdf"), mv(root, "b.pdf", "a.pdf")];
        let v = validate_plan(plan_for(root, &cur, ops), &cur);
        assert!(v.ok.is_empty());
        assert_eq!(reasons(&v), vec![RejectReason::WouldOverwrite; 2]);

        // 先行 op の `to` との衝突
        let ops = vec![mv(root, "a.pdf", "n/z.pdf"), mv(root, "b.pdf", "n/z.pdf")];
        let v = validate_plan(plan_for(root, &cur, ops), &cur);
        assert_eq!(v.ok.len(), 2); // 必要な Mkdir n と Move 1 件
        assert_eq!(reasons(&v), vec![RejectReason::WouldOverwrite]);
    }

    #[test]
    fn prefix_collision_and_mkdir_synthesis() {
        let tmp = TempDir::new("prefix");
        let root = tmp.path();
        for f in ["a.pdf", "b.pdf", "c.pdf", "same.pdf"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
        std::fs::write(root.join("file.d"), b"x").unwrap();
        let cur = read_entries(root).unwrap();
        let r = root.to_string_lossy().to_string();
        let ops = vec![
            mv(root, "a.pdf", "x.pdf/a.pdf"), // x.pdf は後続の Move の `to`（ファイル）
            mv(root, "b.pdf", "x.pdf"),       // 先行 op の親ディレクトリと衝突
            mv(root, "c.pdf", "file.d/c.pdf"), // 既存ファイルが区画名
            mv(root, "same.pdf", "same.pdf"), // no-op は黙って落とす
        ];
        let v = validate_plan(plan_for(root, &cur, ops), &cur);
        assert_eq!(reasons(&v), vec![RejectReason::WouldOverwrite; 2]);
        // Mkdir は計画に無くても補われ、Move の前に並ぶ
        assert_eq!(
            v.ok,
            vec![
                PlanOp::Mkdir { path: format!("{r}/x.pdf") },
                mv(root, "a.pdf", "x.pdf/a.pdf"),
            ]
        );

        // 大文字小文字違いの Mkdir も必要なものとして残り、重複して補われない
        let ops = vec![
            PlanOp::Mkdir { path: format!("{r}/Docs") },
            mv(root, "a.pdf", "docs/a.pdf"),
        ];
        let v = validate_plan(plan_for(root, &cur, ops), &cur);
        assert_eq!(v.ok.len(), 2);
        assert!(matches!(&v.ok[0], PlanOp::Mkdir { path } if path.ends_with("/Docs")));
    }

    #[test]
    fn source_and_name_cases() {
        let tmp = TempDir::new("cases");
        let root = tmp.path();
        for f in ["IMG.JPG", "x.pdf", "請求書\u{3000}2026 📄.pdf"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
        std::fs::create_dir(root.join("dir")).unwrap();
        let cur = read_entries(root).unwrap();
        let ops = vec![
            mv(root, "IMG.JPG", "photo.jpg"), // 拡張子の大小のみの違いは許可
            mv(root, "dir", "dir2"),          // フォルダは移動元にできない
            mv(root, "x.pdf", "a/b/c/x.pdf"), // 深すぎる
            mv(root, "請求書\u{3000}2026 📄.pdf", "書類/請求書\u{3000}2026 📄.pdf"),
        ];
        let v = validate_plan(plan_for(root, &cur, ops.clone()), &cur);
        assert_eq!(reasons(&v), vec![RejectReason::SourceNotFile, RejectReason::TooDeep]);
        assert!(v.ok.contains(&ops[0]) && v.ok.contains(&ops[3]));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_rules() {
        let tmp = TempDir::new("symlink");
        let outside = TempDir::new("symlink-outside");
        let root = tmp.path();
        std::fs::write(root.join("a.pdf"), b"x").unwrap();
        std::fs::write(root.join("real.pdf"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("real.pdf"), root.join("ln.pdf")).unwrap();
        std::fs::create_dir(root.join("existingDir")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("existingDir/link")).unwrap();
        let cur = read_entries(root).unwrap();
        let r = root.to_string_lossy().to_string();

        // symlink は is_dir=false のファイル扱いで、移動元にできる
        let ln = cur.iter().find(|e| e.name == "ln.pdf").unwrap();
        assert!(!ln.is_dir);

        let ops = vec![
            PlanOp::Mkdir { path: format!("{r}/existingDir/link/sub") },
            mv(root, "a.pdf", "existingDir/link/a.pdf"),
            mv(root, "ln.pdf", "moved.pdf"),
        ];
        let v = validate_plan(plan_for(root, &cur, ops.clone()), &cur);
        assert_eq!(reasons(&v), vec![RejectReason::OutsideRoot]);
        assert_eq!(v.ok, vec![ops[2].clone()]); // link 配下の Mkdir は残らない
    }

    fn p(root: &Path, rel: &str) -> String {
        join_rel(&root.to_string_lossy(), &rel.split('/').collect::<Vec<_>>())
    }

    /// 深い階層も含む見本: docs/a.pdf, docs/sub/b.txt, notes.txt, arch.zip, photos/
    fn deep_fixture(tag: &str) -> TempDir {
        let tmp = TempDir::new(tag);
        let root = tmp.path();
        std::fs::create_dir_all(root.join("docs/sub")).unwrap();
        std::fs::create_dir(root.join("photos")).unwrap();
        std::fs::write(root.join("docs/a.pdf"), b"x").unwrap();
        std::fs::write(root.join("docs/sub/b.txt"), b"x").unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        std::fs::write(root.join("arch.zip"), b"x").unwrap();
        tmp
    }

    #[test]
    fn plan_op_serde_shape() {
        let op = PlanOp::Extract { archive: "/r/a.zip".into(), to_dir: "/r/a".into() };
        let v = serde_json::to_value(&op).unwrap();
        assert_eq!(v, serde_json::json!({ "kind": "extract", "archive": "/r/a.zip", "toDir": "/r/a" }));
        let op = PlanOp::Label { path: "/r/x".into(), color: None };
        assert_eq!(serde_json::to_value(&op).unwrap(), serde_json::json!({ "kind": "label", "path": "/r/x", "color": null }));
        let back: PlanOp = serde_json::from_value(serde_json::json!({
            "kind": "compress", "sources": ["/r/a"], "to": "/r/a.zip", "format": "zip"
        }))
        .unwrap();
        assert!(matches!(back, PlanOp::Compress { .. }));
        assert_eq!(serde_json::to_value(RejectReason::ConflictsWithMove).unwrap(), "conflictsWithMove");
    }

    #[test]
    fn new_ops_pass_validation() {
        let tmp = deep_fixture("newops-ok");
        let root = tmp.path();
        let cur = read_entries(root).unwrap();
        let ops = vec![
            PlanOp::Trash { path: p(root, "docs/sub/b.txt") },
            PlanOp::Label { path: p(root, "photos"), color: None },
            PlanOp::Label { path: p(root, "notes.txt"), color: Some("#Ff00a0".into()) },
            PlanOp::Tag { path: p(root, "docs/a.pdf"), add: vec!["仕事".into()], remove: vec!["old".into()] },
            PlanOp::Extract { archive: p(root, "arch.zip"), to_dir: p(root, "photos/arch") },
            PlanOp::Compress {
                sources: vec![p(root, "docs/sub"), p(root, "notes.txt")],
                to: p(root, "out.tar.gz"),
                format: "targz".into(),
            },
            PlanOp::Compress { sources: vec![p(root, "photos")], to: p(root, "photos.ZIP"), format: "zip".into() },
            PlanOp::Compress { sources: vec![p(root, "notes.txt")], to: p(root, "n.tar.zst"), format: "zstd".into() },
            PlanOp::Copy { from: p(root, "docs/a.pdf"), to: p(root, "backup/2026/a.pdf") },
            PlanOp::Copy { from: p(root, "docs"), to: p(root, "docs copy") },
        ];
        let v = validate_plan(plan_for(root, &cur, ops.clone()), &cur);
        assert!(v.rejected.is_empty(), "{:?}", v.rejected);
        // 足りない親は Mkdir で補い、Mkdir → Copy → Compress → Extract → Tag → Label → Trash の順に並ぶ
        let mut want = vec![
            PlanOp::Mkdir { path: p(root, "backup") },
            PlanOp::Mkdir { path: p(root, "backup/2026") },
            ops[8].clone(),
            ops[9].clone(),
            ops[5].clone(),
            ops[6].clone(),
            ops[7].clone(),
            ops[4].clone(),
            ops[3].clone(),
            ops[1].clone(),
            ops[2].clone(),
            ops[0].clone(),
        ];
        assert_eq!(v.ok, want);
        // 既存の .tgz / .zst / .zstd も展開できる
        for name in ["a.tgz", "b.tar.gz", "c.zst", "d.ZSTD"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let cur = read_entries(root).unwrap();
        let ops: Vec<PlanOp> = ["a.tgz", "b.tar.gz", "c.zst", "d.ZSTD"]
            .iter()
            .enumerate()
            .map(|(i, n)| PlanOp::Extract { archive: p(root, n), to_dir: p(root, &format!("x{i}")) })
            .collect();
        let v = validate_plan(plan_for(root, &cur, ops.clone()), &cur);
        assert!(v.rejected.is_empty(), "{:?}", v.rejected);
        want = ops;
        assert_eq!(v.ok, want);
    }

    #[test]
    fn new_ops_rejections() {
        let tmp = deep_fixture("newops-bad");
        let outside = TempDir::new("newops-outside");
        let root = tmp.path();
        std::fs::write(outside.path().join("o.pdf"), b"x").unwrap();
        std::fs::write(root.join("a.pdf"), b"x").unwrap();
        std::fs::write(root.join("x.rar"), b"x").unwrap();
        std::fs::write(root.join(".DS_Store"), b"x").unwrap();
        std::fs::write(root.join("dl.crdownload"), b"x").unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), b"x").unwrap();
        let cur = read_entries(root).unwrap();
        let o = |rel: &str| outside.path().join(rel).to_string_lossy().into_owned();
        let cases: Vec<(PlanOp, RejectReason)> = vec![
            // root の外
            (PlanOp::Copy { from: o("o.pdf"), to: p(root, "o.pdf") }, RejectReason::OutsideRoot),
            (PlanOp::Copy { from: p(root, "a.pdf"), to: format!("{}/../a.pdf", root.to_string_lossy()) }, RejectReason::OutsideRoot),
            (PlanOp::Trash { path: format!("{}/docs/../../x", root.to_string_lossy()) }, RejectReason::OutsideRoot),
            (PlanOp::Trash { path: root.to_string_lossy().into_owned() }, RejectReason::OutsideRoot),
            // 上書き（大小無視）
            (PlanOp::Copy { from: p(root, "a.pdf"), to: p(root, "DOCS/A.pdf") }, RejectReason::WouldOverwrite),
            (PlanOp::Copy { from: p(root, "a.pdf"), to: p(root, "notes.txt/a.pdf") }, RejectReason::WouldOverwrite),
            (PlanOp::Copy { from: p(root, "docs"), to: p(root, "docs/sub/docs") }, RejectReason::WouldOverwrite),
            (PlanOp::Compress { sources: vec![p(root, "a.pdf")], to: p(root, "Arch.zip"), format: "zip".into() }, RejectReason::WouldOverwrite),
            (PlanOp::Compress { sources: vec![p(root, "docs")], to: p(root, "docs/d.zip"), format: "zip".into() }, RejectReason::WouldOverwrite),
            (PlanOp::Extract { archive: p(root, "arch.zip"), to_dir: p(root, "Photos") }, RejectReason::WouldOverwrite),
            // 拡張子・形式
            (PlanOp::Copy { from: p(root, "a.pdf"), to: p(root, "a.txt") }, RejectReason::ExtensionChanged),
            (PlanOp::Extract { archive: p(root, "x.rar"), to_dir: p(root, "x") }, RejectReason::UnsupportedArchive),
            (PlanOp::Compress { sources: vec![p(root, "a.pdf")], to: p(root, "a.7z"), format: "7z".into() }, RejectReason::UnsupportedArchive),
            (PlanOp::Compress { sources: vec![p(root, "a.pdf")], to: p(root, "a.tar.gz"), format: "zip".into() }, RejectReason::UnsupportedArchive),
            (PlanOp::Compress { sources: vec![p(root, "a.pdf")], to: p(root, "a.zst"), format: "zstd".into() }, RejectReason::UnsupportedArchive),
            // 色
            (PlanOp::Label { path: p(root, "a.pdf"), color: Some("red".into()) }, RejectReason::InvalidColor),
            (PlanOp::Label { path: p(root, "a.pdf"), color: Some("#12345".into()) }, RejectReason::InvalidColor),
            (PlanOp::Label { path: p(root, "a.pdf"), color: Some("#GG0000".into()) }, RejectReason::InvalidColor),
            (PlanOp::Label { path: p(root, "a.pdf"), color: Some("#1234567".into()) }, RejectReason::InvalidColor),
            // 存在しない・不正
            (PlanOp::Tag { path: p(root, "missing.pdf"), add: vec!["t".into()], remove: vec![] }, RejectReason::SourceMissing),
            (PlanOp::Tag { path: p(root, "docs/a.pdf"), add: vec![], remove: vec![] }, RejectReason::InvalidName),
            (PlanOp::Tag { path: p(root, "docs/a.pdf"), add: vec![" ".into()], remove: vec![] }, RejectReason::InvalidName),
            (PlanOp::Extract { archive: p(root, "docs"), to_dir: p(root, "y") }, RejectReason::SourceNotFile),
            (PlanOp::Compress { sources: vec![], to: p(root, "e.zip"), format: "zip".into() }, RejectReason::SourceMissing),
            (PlanOp::Copy { from: p(root, "a.pdf"), to: p(root, "CON.pdf") }, RejectReason::ReservedName),
            // 除外対象（隠し・ダウンロード途中）は対象にも行き先にもできない
            (PlanOp::Trash { path: p(root, ".DS_Store") }, RejectReason::InvalidName),
            (PlanOp::Trash { path: p(root, ".git/config") }, RejectReason::InvalidName),
            (PlanOp::Copy { from: p(root, "dl.crdownload"), to: p(root, "dl2.crdownload") }, RejectReason::InvalidName),
            (PlanOp::Copy { from: p(root, "a.pdf"), to: p(root, ".hidden/a.pdf") }, RejectReason::InvalidName),
        ];
        for (op, want) in cases {
            let v = validate_plan(plan_for(root, &cur, vec![op.clone()]), &cur);
            assert!(v.ok.iter().all(|o| matches!(o, PlanOp::Mkdir { .. })), "{op:?} → ok {:?}", v.ok);
            assert_eq!(reasons(&v), vec![want], "{op:?}");
        }
    }

    #[test]
    fn new_ops_conflicts_within_plan() {
        let tmp = deep_fixture("newops-conflict");
        let root = tmp.path();
        std::fs::write(root.join("a.pdf"), b"x").unwrap();
        std::fs::write(root.join("b.pdf"), b"x").unwrap();
        std::fs::write(root.join(".DS_Store"), b"x").unwrap();
        std::fs::write(root.join("part.tmp"), b"x").unwrap();
        let cur = read_entries(root).unwrap();
        let ops = vec![
            mv(root, "a.pdf", "moved/a.pdf"),
            mv(root, ".DS_Store", "x/.DS_Store"), // フェーズ2の Move も除外対象は拒否
            mv(root, "part.tmp", "x/part.tmp"),
            mv(root, "b.pdf", ".b.pdf"), // 隠しファイルへのリネームも拒否
            PlanOp::Tag { path: p(root, "A.PDF"), add: vec!["t".into()], remove: vec![] },
            PlanOp::Copy { from: p(root, "a.pdf"), to: p(root, "c.pdf") },
            PlanOp::Copy { from: p(root, "notes.txt"), to: p(root, "n.txt") },
            PlanOp::Copy { from: p(root, "notes.txt"), to: p(root, "N.TXT") }, // 先行 op の行き先
            PlanOp::Compress { sources: vec![p(root, "docs"), p(root, "docs/a.pdf")], to: p(root, "d.zip"), format: "zip".into() },
            PlanOp::Extract { archive: p(root, "arch.zip"), to_dir: p(root, "moved") }, // Move の行き先フォルダ
            PlanOp::Label { path: p(root, "notes.txt"), color: None },
            PlanOp::Label { path: p(root, "notes.txt"), color: Some("#000000".into()) },
            PlanOp::Trash { path: p(root, "photos") },
            PlanOp::Trash { path: p(root, "Photos") },
            PlanOp::Trash { path: p(root, "docs/sub") },
            PlanOp::Trash { path: p(root, "docs") }, // 先行のゴミ箱行きを含む
            PlanOp::Trash { path: p(root, "a.pdf") }, // Move の移動元
        ];
        let v = validate_plan(plan_for(root, &cur, ops.clone()), &cur);
        let got: Vec<(PlanOp, RejectReason)> = v.rejected.iter().map(|r| (r.op.clone(), r.reason)).collect();
        assert_eq!(
            got,
            vec![
                (ops[1].clone(), RejectReason::InvalidName),
                (ops[2].clone(), RejectReason::InvalidName),
                (ops[3].clone(), RejectReason::InvalidName),
                (ops[5].clone(), RejectReason::ConflictsWithMove),
                (ops[7].clone(), RejectReason::WouldOverwrite),
                (ops[8].clone(), RejectReason::DuplicateSource),
                (ops[9].clone(), RejectReason::WouldOverwrite),
                (ops[4].clone(), RejectReason::ConflictsWithMove),
                (ops[11].clone(), RejectReason::DuplicateSource),
                (ops[13].clone(), RejectReason::DuplicateSource),
                (ops[15].clone(), RejectReason::DuplicateSource),
                (ops[16].clone(), RejectReason::ConflictsWithMove),
            ]
        );
        assert_eq!(
            v.ok,
            vec![
                PlanOp::Mkdir { path: p(root, "moved") },
                ops[0].clone(),
                ops[6].clone(),
                ops[10].clone(),
                ops[12].clone(),
                ops[14].clone(),
            ]
        );

        // ゴミ箱行きのフォルダの中へ書き込む操作があればゴミ箱側を拒否
        let ops = vec![
            mv(root, "b.pdf", "photos/b.pdf"),
            PlanOp::Copy { from: p(root, "notes.txt"), to: p(root, "docs/sub/n.txt") },
            PlanOp::Trash { path: p(root, "photos") },
            PlanOp::Trash { path: p(root, "docs") },
        ];
        let v = validate_plan(plan_for(root, &cur, ops.clone()), &cur);
        assert_eq!(reasons(&v), vec![RejectReason::ConflictsWithMove; 2]);
        assert_eq!(v.ok, vec![ops[0].clone(), ops[1].clone()]);
    }

    #[cfg(unix)]
    #[test]
    fn new_ops_reject_symlinks_in_chain() {
        let tmp = deep_fixture("newops-symlink");
        let outside = TempDir::new("newops-symlink-outside");
        let root = tmp.path();
        std::fs::write(outside.path().join("secret.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.join("ln.txt")).unwrap();
        let cur = read_entries(root).unwrap();
        for op in [
            PlanOp::Copy { from: p(root, "out/secret.txt"), to: p(root, "s.txt") },
            PlanOp::Copy { from: p(root, "ln.txt"), to: p(root, "s.txt") },
            PlanOp::Copy { from: p(root, "notes.txt"), to: p(root, "out/n.txt") },
            PlanOp::Tag { path: p(root, "out/secret.txt"), add: vec!["t".into()], remove: vec![] },
            PlanOp::Trash { path: p(root, "out") },
            PlanOp::Compress { sources: vec![p(root, "ln.txt")], to: p(root, "l.zip"), format: "zip".into() },
            PlanOp::Extract { archive: p(root, "arch.zip"), to_dir: p(root, "out/arch") },
        ] {
            let v = validate_plan(plan_for(root, &cur, vec![op.clone()]), &cur);
            assert_eq!(reasons(&v), vec![RejectReason::OutsideRoot], "{op:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn compress_rejects_nested_symlink_in_folder_source() {
        let tmp = deep_fixture("compress-nested-link");
        let outside = TempDir::new("compress-nested-link-outside");
        let root = tmp.path();
        std::fs::write(outside.path().join("secret.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("docs/out")).unwrap();
        let cur = read_entries(root).unwrap();
        let op = PlanOp::Compress { sources: vec![p(root, "docs")], to: p(root, "d.zip"), format: "zip".into() };
        let v = validate_plan(plan_for(root, &cur, vec![op]), &cur);
        assert_eq!(reasons(&v), vec![RejectReason::OutsideRoot]);
    }

    #[test]
    fn tree_scan_caps_entry_count() {
        let tmp = TempDir::new("tree-scan-cap");
        let root = tmp.path();
        std::fs::create_dir(root.join("d")).unwrap();
        for i in 0..5 {
            std::fs::write(root.join("d").join(format!("{i}.txt")), b"").unwrap();
        }
        assert_eq!(scan_tree_for_links(root, 6), TreeScan::Ok);
        assert_eq!(scan_tree_for_links(root, 5), TreeScan::TooMany);
    }

    #[test]
    fn fingerprint_changes_when_file_changes() {
        let tmp = TempDir::new("fp");
        let root = tmp.path();
        std::fs::write(root.join("a.txt"), b"x").unwrap();
        let e1 = read_entries(root).unwrap();
        assert_eq!(fingerprint(&e1), fingerprint(&e1));
        std::fs::write(root.join("a.txt"), b"xyz").unwrap();
        let e2 = read_entries(root).unwrap();
        assert_ne!(fingerprint(&e1), fingerprint(&e2));
        std::fs::write(root.join("b.txt"), b"").unwrap();
        let e3 = read_entries(root).unwrap();
        assert_ne!(fingerprint(&e2), fingerprint(&e3));
        let v = validate_plan(plan_for(root, &e1, vec![]), &e3);
        assert!(v.stale);
    }
}
