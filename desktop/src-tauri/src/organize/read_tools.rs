//! MCP の「調べる道具」（読み取りのみ）。すべて許可フォルダの配下に閉じる。
//!
//! 入力パスは [`resolve_within_allowed`] で正規化・判定し、結果に含まれるパス（検索・タグ・
//! ゴミ箱・重複）も許可フォルダの配下のものだけに絞る。ファイルは一切変更しない。
//! タグ・ラベル・ゴミ箱・インデックスは「読み込み済みデータ + 設定」を受け取る内部関数に分け、
//! 公開関数はファイルを読んでそれを呼ぶ。AI に返るエラーは英語。

use super::settings::{allowed_roots, resolve_within_allowed, AiSettings};
use crate::exif_commands::ExifData;
use crate::fs_commands::{CompareDirEntry, DiskEntry, DuplicateGroup};
use crate::index_commands::{IndexData, IndexHit};
use crate::trash_commands::TrashEntry;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// 一覧・検索系の既定件数と上限。
pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_LIMIT: usize = 500;
/// 重複検出・比較・容量集計・一覧の走査で扱うファイル数の上限。超えたら `truncated: true`。
pub const MAX_SCAN_FILES: usize = 50_000;
/// `list_dir` の深さの上限。
pub const MAX_DEPTH: u8 = 3;

pub const INDEX_NOT_BUILT: &str = "Index is not built yet. Open shirube-filer and build the index \
     (\"Fast search (index)\" in the activity bar > Build).";
const NOT_A_FOLDER: &str = "This path is not a folder.";

/// 下位の関数のエラー文言は AI にそのまま返さない。OS・クレートのエラーには許可フォルダ外の
/// パス（ホーム・マウント先など）や日本語の文言が混ざりうるため、詳細は stderr にだけ出し、
/// AI には固定の英文を返す。
pub(super) fn opaque_err(public: &str) -> impl FnOnce(String) -> String + '_ {
    move |detail| {
        eprintln!("[shirube-filer mcp] {public} ({detail})");
        public.to_string()
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    /// 絞り込み後の全件数（`truncated` のときは走査を打ち切った時点の件数）。
    pub total: usize,
    pub offset: usize,
    pub items: Vec<T>,
    /// 件数が多すぎて走査を打ち切った（`total` は下限）。
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirRow {
    pub path: String,
    pub name: String,
    /// symlink は辿らないので、フォルダへの symlink も false。
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<u64>,
    pub hidden: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoRow {
    #[serde(flatten)]
    pub row: DirRow,
    pub created: Option<u64>,
    pub tags: Vec<String>,
    pub label: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagHit {
    pub path: String,
    pub tags: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DupResult {
    pub groups: Vec<DuplicateGroup>,
    pub truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SizesResult {
    /// 直下の子と再帰サイズ（大きい順）。`truncated` のときは空。
    pub entries: Vec<DiskEntry>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashRow {
    pub name: String,
    /// 削除前の場所。
    pub original_location: String,
    pub deleted_at: i64,
    pub size: u64,
    pub is_dir: bool,
}

type TagMap = HashMap<String, Vec<String>>;
type LabelMap = HashMap<String, String>;

// ── 共通 ─────────────────────────────────────────────────────────────

/// 0 は既定（100）、上限は 500。
pub fn clamp_limit(limit: usize) -> usize {
    match limit {
        0 => DEFAULT_LIMIT,
        n => n.min(MAX_LIMIT),
    }
}

pub fn page<T>(all: Vec<T>, offset: usize, limit: usize, truncated: bool) -> Page<T> {
    let total = all.len();
    let items = all
        .into_iter()
        .skip(offset)
        .take(clamp_limit(limit))
        .collect();
    Page {
        total,
        offset,
        items,
        truncated,
    }
}

fn within(roots: &[PathBuf], canonical: &Path) -> bool {
    roots.iter().any(|r| canonical.starts_with(r))
}

fn resolve_dir(s: &AiSettings, path: &str) -> Result<PathBuf, String> {
    let p = resolve_within_allowed(s, path)?;
    if p.is_dir() {
        Ok(p)
    } else {
        Err(NOT_A_FOLDER.to_string())
    }
}

fn secs(t: std::io::Result<std::time::SystemTime>) -> Option<u64> {
    t.ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn is_hidden(name: &str, meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        let _ = name;
        meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        name.starts_with('.')
    }
}

/// symlink を辿らないメタデータから行を作る。
fn dir_row(path: &Path, meta: &std::fs::Metadata) -> DirRow {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    DirRow {
        path: path.to_string_lossy().into_owned(),
        hidden: is_hidden(&name, meta),
        name,
        is_dir: meta.is_dir(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        modified: secs(meta.modified()),
    }
}

/// `roots` 配下のファイル数（symlink は辿らない）が `limit` を超えるか。超えた時点で走査をやめる。
pub fn files_exceed(roots: &[&Path], limit: usize) -> bool {
    let mut n = 0usize;
    for root in roots {
        for e in jwalk::WalkDir::new(root)
            .skip_hidden(false)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            if e.file_type().is_file() {
                n += 1;
                if n > limit {
                    return true;
                }
            }
        }
    }
    false
}

/// 存在しないパスも含めて正規化する（ゴミ箱の元の場所など）。存在する最も近い祖先を
/// canonicalize し、残りの区画を足す。残りに `..` などが含まれるものは判定できないので None。
fn canonicalize_lenient(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            let mut out = super::settings::simplify_verbatim(c);
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        match cur.components().next_back() {
            Some(Component::Normal(name)) => rest.push(name.to_os_string()),
            _ => return None,
        }
        cur = cur.parent()?;
    }
}

// ── list_dir / get_info ─────────────────────────────────────────────

/// フォルダの中身を深さ優先（各階層は名前順、フォルダの中身はその直後）で返す。
/// `depth` は 1..=3（範囲外は丸める）。symlink の先には入らない。
pub fn list_dir(
    s: &AiSettings,
    path: &str,
    depth: u8,
    offset: usize,
    limit: usize,
) -> Result<Page<DirRow>, String> {
    let root = resolve_dir(s, path)?;
    let depth = depth.clamp(1, MAX_DEPTH);
    let mut rows = Vec::new();
    let truncated = walk_rows(&root, depth, &mut rows);
    Ok(page(rows, offset, limit, truncated))
}

/// 打ち切ったら true。
fn walk_rows(dir: &Path, depth: u8, rows: &mut Vec<DirRow>) -> bool {
    let Ok(read) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut children: Vec<(PathBuf, std::fs::Metadata)> = read
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            std::fs::symlink_metadata(&p).ok().map(|m| (p, m))
        })
        .collect();
    children.sort_by(|a, b| a.0.file_name().cmp(&b.0.file_name()));
    for (p, meta) in children {
        if rows.len() >= MAX_SCAN_FILES {
            return true;
        }
        rows.push(dir_row(&p, &meta));
        if depth > 1 && meta.is_dir() && walk_rows(&p, depth - 1, rows) {
            return true;
        }
    }
    false
}

pub fn get_info(s: &AiSettings, path: &str) -> Result<InfoRow, String> {
    // タグ・ラベルのファイルが読めなくても情報自体は返す。
    let tags = crate::tag_commands::load_tags().unwrap_or_default();
    let labels = crate::color_label_commands::load_color_labels().unwrap_or_default();
    info_with(s, path, &tags, &labels)
}

fn info_with(
    s: &AiSettings,
    path: &str,
    tags: &TagMap,
    labels: &LabelMap,
) -> Result<InfoRow, String> {
    let p = resolve_within_allowed(s, path)?;
    let meta = std::fs::symlink_metadata(&p)
        .map_err(|e| opaque_err("Could not read this path.")(e.to_string()))?;
    let row = dir_row(&p, &meta);
    // アプリはパスを文字列キーで保存する。正規化後と、渡されたままの両方で引く。
    let keys = [row.path.as_str(), path];
    let found_tags = keys
        .iter()
        .find_map(|k| tags.get(*k))
        .cloned()
        .unwrap_or_default();
    let label = keys.iter().find_map(|k| labels.get(*k)).cloned();
    Ok(InfoRow {
        row,
        created: secs(meta.created()),
        tags: found_tags,
        label,
    })
}

// ── search_names / search_tags ──────────────────────────────────────

pub fn search_names(
    s: &AiSettings,
    query: &str,
    dirs_only: bool,
    offset: usize,
    limit: usize,
) -> Result<Page<IndexHit>, String> {
    // 読めない（I/O エラー）・壊れている・無い は同じ案内にする。
    let data = crate::index_commands::load_index_snapshot().ok().flatten();
    search_names_in(s, data, query, dirs_only, offset, limit)
}

fn search_names_in(
    s: &AiSettings,
    data: Option<IndexData>,
    query: &str,
    dirs_only: bool,
    offset: usize,
    limit: usize,
) -> Result<Page<IndexHit>, String> {
    let data = match data {
        Some(d) if d.indexed_at.is_some() || !d.entries.is_empty() => d,
        _ => return Err(INDEX_NOT_BUILT.to_string()),
    };
    let roots = allowed_roots(s);
    // 全件を照合してから許可フォルダで絞る（総数を返すため）。
    let hits = crate::index_commands::search_entries(&data, query, usize::MAX, dirs_only);
    // 親フォルダの正規化をキャッシュする（同じフォルダのヒットが多い）。
    let mut parents: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    // 返すパスは判定に通った正規化パスに置き換える（どの結果も文字どおり許可フォルダ配下）。
    let filtered: Vec<IndexHit> = hits
        .into_iter()
        .filter_map(|mut h| {
            let p = Path::new(&h.path);
            let (parent, name) = (p.parent()?, p.file_name()?.to_os_string());
            let canon_parent = parents
                .entry(parent.to_path_buf())
                .or_insert_with(|| {
                    std::fs::canonicalize(parent)
                        .ok()
                        .map(super::settings::simplify_verbatim)
                })
                .clone()?;
            let canon = canon_parent.join(name);
            if !within(&roots, &canon) {
                return None;
            }
            h.path = canon.to_string_lossy().into_owned();
            Some(h)
        })
        .collect();
    Ok(page(filtered, offset, limit, false))
}

/// `tags` をすべて持つ（AND）ファイル。空なら、タグの付いたファイルすべて。
pub fn search_tags(
    s: &AiSettings,
    tags: &[String],
    offset: usize,
    limit: usize,
) -> Result<Page<TagHit>, String> {
    let map = crate::tag_commands::load_tags()
        .map_err(|_| "Could not read the tag data of shirube-filer.".to_string())?;
    Ok(search_tags_in(s, &map, tags, offset, limit))
}

fn search_tags_in(
    s: &AiSettings,
    map: &TagMap,
    tags: &[String],
    offset: usize,
    limit: usize,
) -> Page<TagHit> {
    let roots = allowed_roots(s);
    let mut hits: Vec<TagHit> = map
        .iter()
        .filter(|(_, have)| !have.is_empty() && tags.iter().all(|t| have.contains(t)))
        .filter_map(|(path, have)| {
            // 存在し、正規化後（symlink・`..` を解いた後）も許可フォルダ配下のものだけ。
            // 返すのはその正規化パス。
            if !Path::new(path.as_str()).is_absolute() {
                return None;
            }
            let canon = super::settings::simplify_verbatim(std::fs::canonicalize(path).ok()?);
            within(&roots, &canon).then(|| TagHit {
                path: canon.to_string_lossy().into_owned(),
                tags: have.clone(),
            })
        })
        .collect();
    hits.sort_by(|a, b| a.path.cmp(&b.path));
    page(hits, offset, limit, false)
}

// ── 重複・比較・容量・EXIF ──────────────────────────────────────────

/// ファイル数が上限を超えるときは処理せず `groups: []`, `truncated: true`。
pub fn find_duplicates_in(s: &AiSettings, path: &str) -> Result<DupResult, String> {
    let root = resolve_dir(s, path)?;
    if files_exceed(&[&root], MAX_SCAN_FILES) {
        return Ok(DupResult {
            groups: vec![],
            truncated: true,
        });
    }
    let groups = crate::fs_commands::find_duplicates(vec![root.to_string_lossy().into_owned()])
        .map_err(opaque_err("Could not search for duplicates."))?
        .into_iter()
        .filter_map(|mut g| {
            // symlink は辿らないので常に配下だが、念のため絞る。
            g.paths.retain(|p| Path::new(p).starts_with(&root));
            (g.paths.len() >= 2).then_some(g)
        })
        .collect();
    Ok(DupResult {
        groups,
        truncated: false,
    })
}

/// 左右合わせたファイル数が上限を超えるときは比較せず空の `truncated: true`。
pub fn compare_folders(
    s: &AiSettings,
    left: &str,
    right: &str,
    offset: usize,
    limit: usize,
) -> Result<Page<CompareDirEntry>, String> {
    let l = resolve_dir(s, left)?;
    let r = resolve_dir(s, right)?;
    if files_exceed(&[&l, &r], MAX_SCAN_FILES) {
        return Ok(page(vec![], offset, limit, true));
    }
    let entries = crate::fs_commands::compare_dirs_core(&l, &r, &|_, _| {})
        .map_err(opaque_err("Could not compare the folders."))?;
    Ok(page(entries, offset, limit, false))
}

/// ファイル数が上限を超えるときは集計せず空の `truncated: true`。
pub fn folder_sizes(s: &AiSettings, path: &str) -> Result<SizesResult, String> {
    let root = resolve_dir(s, path)?;
    if files_exceed(&[&root], MAX_SCAN_FILES) {
        return Ok(SizesResult {
            entries: vec![],
            truncated: true,
        });
    }
    let entries = crate::fs_commands::disk_usage_core(&root, &|| false)
        .map_err(opaque_err("Could not measure the folder sizes."))?;
    Ok(SizesResult {
        entries,
        truncated: false,
    })
}

pub fn get_exif(s: &AiSettings, path: &str) -> Result<ExifData, String> {
    let p = resolve_within_allowed(s, path)?;
    if !p.is_file() {
        return Err("This path is not a file.".to_string());
    }
    let mut data = crate::exif_commands::get_exif_data(p.to_string_lossy().into_owned())
        .map_err(opaque_err("No EXIF data could be read."))?;
    redact_private_exif(&mut data, s.mcp_allow_content);
    Ok(data)
}

/// 撮影場所（GPS）・撮影者・著作権表記は個人情報になりうるため、中身を渡すスイッチが off なら空にする。
fn redact_private_exif(data: &mut ExifData, allow_content: bool) {
    if allow_content {
        return;
    }
    data.gps_latitude = None;
    data.gps_longitude = None;
    data.gps_altitude = None;
    data.artist = None;
    data.copyright = None;
}

// ── ゴミ箱 ───────────────────────────────────────────────────────────

/// 元の場所が許可フォルダ配下の項目だけを新しい順に返す。
pub fn list_trash(s: &AiSettings, offset: usize, limit: usize) -> Result<Page<TrashRow>, String> {
    let entries = crate::trash_commands::list_trash_items()
        .map_err(opaque_err("Could not list the trash."))?;
    Ok(trash_rows_in(
        s,
        entries,
        cfg!(target_os = "macos"),
        offset,
        limit,
    ))
}

/// `macos_layout`: macOS では `original_path` がゴミ箱内の実パスで、元の場所は `id`
/// （記録が無ければ空）。それ以外では `original_path` が元の場所。
fn trash_rows_in(
    s: &AiSettings,
    entries: Vec<TrashEntry>,
    macos_layout: bool,
    offset: usize,
    limit: usize,
) -> Page<TrashRow> {
    let roots = allowed_roots(s);
    let mut rows: Vec<TrashRow> = entries
        .into_iter()
        .filter_map(|e| {
            let original = if macos_layout { e.id } else { e.original_path };
            if original.is_empty() {
                return None; // 元の場所が分からないものは許可範囲か判定できない
            }
            let canon = canonicalize_lenient(Path::new(&original))?;
            within(&roots, &canon).then_some(TrashRow {
                name: e.name,
                original_location: original,
                deleted_at: e.deleted_at,
                size: e.size,
                is_dir: e.is_dir,
            })
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.deleted_at));
    page(rows, offset, limit, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::settings::{resolve_within_allowed, AiSettings, OUTSIDE_ALLOWED};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-read-tools-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).unwrap();
            // macOS の /var → /private/var などを解いておく
            TempDir(std::fs::canonicalize(&base).unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn settings(folders: &[&Path]) -> AiSettings {
        AiSettings {
            mcp_enabled: true,
            allowed_folders: folders
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            ..Default::default()
        }
    }

    /// Debug を持たない型の Result からエラー文言を取り出す。
    fn err<T>(r: Result<T, String>) -> String {
        match r {
            Err(e) => e,
            Ok(_) => panic!("expected an error"),
        }
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn within_allowed_is_segment_based() {
        let t = TempDir::new("within");
        let dl = t.0.join("Downloads");
        std::fs::create_dir_all(dl.join("a/b")).unwrap();
        std::fs::create_dir_all(t.0.join("Downloads2")).unwrap();
        std::fs::create_dir_all(t.0.join("x")).unwrap();
        let st = settings(&[&dl]);

        assert_eq!(resolve_within_allowed(&st, &s(&dl)).unwrap(), dl);
        assert_eq!(
            resolve_within_allowed(&st, &s(&dl.join("a/b"))).unwrap(),
            dl.join("a/b")
        );
        assert_eq!(
            resolve_within_allowed(&st, &s(&t.0.join("Downloads2"))).unwrap_err(),
            OUTSIDE_ALLOWED
        );
        assert_eq!(
            resolve_within_allowed(&st, &s(&dl.join("..").join("x"))).unwrap_err(),
            OUTSIDE_ALLOWED
        );
        // 存在しないパス（外でも中でも）も同じ文言
        assert_eq!(
            resolve_within_allowed(&st, &s(&t.0.join("Nope"))).unwrap_err(),
            OUTSIDE_ALLOWED
        );
        assert_eq!(
            resolve_within_allowed(&st, &s(&dl.join("nope"))).unwrap_err(),
            OUTSIDE_ALLOWED
        );
        // 相対パスは受け付けない
        assert_eq!(
            resolve_within_allowed(&st, "Downloads").unwrap_err(),
            OUTSIDE_ALLOWED
        );
        // 許可フォルダが空なら何も通らない
        assert_eq!(
            resolve_within_allowed(&settings(&[]), &s(&dl)).unwrap_err(),
            OUTSIDE_ALLOWED
        );
        #[cfg(unix)]
        {
            let link = dl.join("link");
            std::os::unix::fs::symlink(t.0.join("x"), &link).unwrap();
            assert_eq!(
                resolve_within_allowed(&st, &s(&link)).unwrap_err(),
                OUTSIDE_ALLOWED
            );
            // 外から許可フォルダの中へ向く symlink は、実体が中なので通る
            let inbound = t.0.join("inbound");
            std::os::unix::fs::symlink(dl.join("a"), &inbound).unwrap();
            assert_eq!(
                resolve_within_allowed(&st, &s(&inbound)).unwrap(),
                dl.join("a")
            );
        }
    }

    #[test]
    fn list_dir_depth_and_paging() {
        let t = TempDir::new("list");
        let root = t.0.join("root");
        std::fs::create_dir_all(root.join("d1/d2/d3/d4")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join(".hidden"), b"").unwrap();
        std::fs::write(root.join("d1/b.txt"), b"x").unwrap();
        std::fs::write(root.join("d1/d2/c.txt"), b"x").unwrap();
        std::fs::write(root.join("d1/d2/d3/e.txt"), b"x").unwrap();
        let st = settings(&[&root]);

        let p = list_dir(&st, &s(&root), 1, 0, 0).unwrap();
        let names: Vec<_> = p.items.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec![".hidden", "a.txt", "d1"]);
        assert_eq!(p.total, 3);
        assert!(!p.truncated);
        let a = &p.items[1];
        assert_eq!(a.size, 5);
        assert!(!a.is_dir);
        assert_eq!(a.path, s(&root.join("a.txt")));
        #[cfg(not(windows))]
        assert!(p.items[0].hidden);
        assert!(p.items[2].is_dir);

        // 深さ 2: d1 の中身が d1 の直後に並ぶ
        let p = list_dir(&st, &s(&root), 2, 0, 0).unwrap();
        let names: Vec<_> = p.items.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec![".hidden", "a.txt", "d1", "b.txt", "d2"]);

        // 深さは 3 まで（d4 と e.txt は深さ 4）
        let p = list_dir(&st, &s(&root), 9, 0, 0).unwrap();
        let names: Vec<_> = p.items.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec![".hidden", "a.txt", "d1", "b.txt", "d2", "c.txt", "d3"]
        );

        // ページング
        let p = list_dir(&st, &s(&root), 3, 2, 3).unwrap();
        let names: Vec<_> = p.items.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["d1", "b.txt", "d2"]);
        assert_eq!(p.total, 7);
        assert_eq!(p.offset, 2);
        let p = list_dir(&st, &s(&root), 3, 100, 3).unwrap();
        assert!(p.items.is_empty());
        assert_eq!(p.total, 7);

        // 許可外・ファイル
        assert_eq!(
            list_dir(&st, &s(&t.0), 1, 0, 0).unwrap_err(),
            OUTSIDE_ALLOWED
        );
        assert!(list_dir(&st, &s(&root.join("a.txt")), 1, 0, 0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn list_dir_does_not_descend_symlinks() {
        let t = TempDir::new("listlink");
        let root = t.0.join("root");
        let outside = t.0.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let st = settings(&[&root]);
        let p = list_dir(&st, &s(&root), 3, 0, 0).unwrap();
        let names: Vec<_> = p.items.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["link"]);
        assert!(!p.items[0].is_dir);
    }

    #[test]
    fn page_limits() {
        assert_eq!(clamp_limit(0), 100);
        assert_eq!(clamp_limit(7), 7);
        assert_eq!(clamp_limit(10_000), 500);
        let p = page((0..1000).collect::<Vec<_>>(), 0, 10_000, false);
        assert_eq!(p.items.len(), 500);
        assert_eq!(p.total, 1000);
    }

    #[test]
    fn get_info_includes_tags_and_label() {
        let t = TempDir::new("info");
        let root = t.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let f = root.join("a.txt");
        std::fs::write(&f, b"abc").unwrap();
        let st = settings(&[&root]);
        let mut tags = HashMap::new();
        tags.insert(s(&f), vec!["work".to_string(), "2026".to_string()]);
        let mut labels = HashMap::new();
        labels.insert(s(&f), "red".to_string());

        let info = info_with(&st, &s(&f), &tags, &labels).unwrap();
        assert_eq!(info.row.name, "a.txt");
        assert_eq!(info.row.size, 3);
        assert_eq!(info.tags, vec!["work", "2026"]);
        assert_eq!(info.label.as_deref(), Some("red"));

        let info = info_with(&st, &s(&root), &tags, &labels).unwrap();
        assert!(info.row.is_dir);
        assert!(info.tags.is_empty());
        assert_eq!(info.label, None);

        assert_eq!(
            info_with(&st, &s(&t.0), &tags, &labels).unwrap_err(),
            OUTSIDE_ALLOWED
        );
    }

    #[test]
    fn search_tags_filters_outside_allowed() {
        let t = TempDir::new("tags");
        let root = t.0.join("root");
        let other = t.0.join("other");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let a = root.join("a.txt");
        let b = root.join("sub/b.txt");
        let o = other.join("o.txt");
        for p in [&a, &b, &o] {
            std::fs::write(p, b"x").unwrap();
        }
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        map.insert(s(&a), vec!["work".into(), "urgent".into()]);
        map.insert(s(&b), vec!["work".into()]);
        map.insert(s(&o), vec!["work".into(), "urgent".into()]);
        // 中に留まる ".." 付きのキーは正規化パスで返る
        let c = root.join("c.txt");
        std::fs::write(&c, b"x").unwrap();
        map.insert(
            s(&root.join("sub").join("..").join("c.txt")),
            vec!["norm".into()],
        );
        // 消えたファイル・".." で外へ出るキーも外す
        map.insert(s(&root.join("gone.txt")), vec!["work".into()]);
        map.insert(
            s(&root.join("..").join("other").join("o.txt")),
            vec!["work".into()],
        );
        let st = settings(&[&root]);

        let p = search_tags_in(&st, &map, &["work".to_string()], 0, 0);
        let paths: Vec<_> = p.items.iter().map(|h| h.path.clone()).collect();
        assert_eq!(paths, vec![s(&a), s(&b)]);
        assert_eq!(p.total, 2);

        let p = search_tags_in(&st, &map, &["norm".to_string()], 0, 0);
        assert_eq!(p.items[0].path, s(&c));

        let p = search_tags_in(&st, &map, &["work".to_string(), "urgent".to_string()], 0, 0);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].path, s(&a));
        assert_eq!(p.items[0].tags, vec!["work", "urgent"]);

        let p = search_tags_in(&st, &map, &["work".to_string()], 1, 1);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].path, s(&b));
    }

    #[test]
    fn list_trash_filters_outside_allowed() {
        let t = TempDir::new("trash");
        let root = t.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let st = settings(&[&root]);
        let entry =
            |id: &str, name: &str, original: &str, at: i64| crate::trash_commands::TrashEntry {
                id: id.into(),
                name: name.into(),
                original_path: original.into(),
                deleted_at: at,
                size: 1,
                is_dir: false,
            };

        // Windows / Linux: original_path が元の場所（もう存在しない）
        let inside = s(&root.join("gone/deeper/a.txt"));
        let outside = s(&t.0.join("elsewhere/b.txt"));
        let sneaky = s(&root.join("..").join("elsewhere").join("c.txt"));
        let sibling = format!("{}2/d.txt", s(&root));
        let rows = trash_rows_in(
            &st,
            vec![
                entry("1", "a.txt", &inside, 10),
                entry("2", "b.txt", &outside, 20),
                entry("3", "c.txt", &sneaky, 30),
                entry("4", "d.txt", &sibling, 40),
                entry("5", "e.txt", &s(&root.join("e.txt")), 50),
            ],
            false,
            0,
            0,
        );
        let names: Vec<_> = rows.items.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["e.txt", "a.txt"]); // 新しい順
        assert_eq!(rows.items[1].original_location, inside);
        assert_eq!(rows.total, 2);

        // macOS: original_path はゴミ箱内、id が元の場所（空 = 不明）
        let trash_dir = s(&root.join(".Trash/x.txt")); // ゴミ箱内パスが中でも元の場所で判定する
        let rows = trash_rows_in(
            &st,
            vec![
                entry(&inside, "a.txt", "/Users/u/.Trash/a.txt", 10),
                entry(&outside, "b.txt", &s(&root.join("b.txt")), 20),
                entry("", "x.txt", &trash_dir, 30),
            ],
            true,
            0,
            0,
        );
        let names: Vec<_> = rows.items.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["a.txt"]);
        assert_eq!(rows.items[0].original_location, inside);
    }

    fn index_with(items: &[(String, bool)]) -> crate::index_commands::IndexData {
        let mut data = crate::index_commands::IndexData::default();
        for (path, is_dir) in items {
            let name = Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            data.entries.push(crate::index_commands::IndexEntry {
                name_lower: name.to_lowercase(),
                name,
                path: path.clone(),
                is_dir: *is_dir,
                size: 0,
                modified: None,
                extension: None,
            });
        }
        data.indexed_at = Some(1);
        data
    }

    #[test]
    fn search_names_without_index_is_friendly_error() {
        let t = TempDir::new("names");
        let st = settings(&[&t.0]);
        assert_eq!(
            err(search_names_in(&st, None, "a", false, 0, 0)),
            INDEX_NOT_BUILT
        );
    }

    #[test]
    fn search_names_filters_outside_allowed() {
        let t = TempDir::new("names2");
        let root = t.0.join("root");
        let other = t.0.join("root2");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let st = settings(&[&root]);
        let data = index_with(&[
            (s(&root.join("report.txt")), false),
            (s(&root.join("sub/report2.txt")), false),
            (s(&other.join("report3.txt")), false),
            (s(&root.join("gone/report4.txt")), false),
            (s(&root.join("sub")), true),
        ]);
        let p = search_names_in(&st, Some(data), "report", false, 0, 0).unwrap();
        let paths: Vec<_> = p.items.iter().map(|h| h.path.clone()).collect();
        assert_eq!(
            paths,
            vec![
                s(&root.join("report.txt")),
                s(&root.join("sub/report2.txt"))
            ]
        );
        assert_eq!(p.total, 2);

        // 索引のパスが ".." を含んでも、返すのは判定に通った正規化パス
        std::fs::write(root.join("norm.txt"), b"x").unwrap();
        let data = index_with(&[(s(&root.join("sub").join("..").join("norm.txt")), false)]);
        let p = search_names_in(&st, Some(data), "norm", false, 0, 0).unwrap();
        assert_eq!(p.items[0].path, s(&root.join("norm.txt")));
    }

    #[test]
    fn duplicates_compare_sizes_exif_stay_inside() {
        let t = TempDir::new("dups");
        let root = t.0.join("root");
        std::fs::create_dir_all(root.join("l")).unwrap();
        std::fs::create_dir_all(root.join("r")).unwrap();
        std::fs::write(root.join("l/a.txt"), b"same").unwrap();
        std::fs::write(root.join("r/a.txt"), b"same").unwrap();
        std::fs::write(root.join("r/only.txt"), b"zz").unwrap();
        std::fs::write(t.0.join("outside.txt"), b"same").unwrap();
        let st = settings(&[&root]);

        let d = find_duplicates_in(&st, &s(&root)).unwrap();
        assert!(!d.truncated);
        assert_eq!(d.groups.len(), 1);
        assert_eq!(d.groups[0].paths.len(), 2);
        assert!(d.groups[0]
            .paths
            .iter()
            .all(|p| Path::new(p).starts_with(&root)));

        let c = compare_folders(&st, &s(&root.join("l")), &s(&root.join("r")), 0, 0).unwrap();
        assert_eq!(c.total, 2);
        assert!(c
            .items
            .iter()
            .any(|e| e.relative_path == "only.txt" && e.status == "right_only"));

        let z = folder_sizes(&st, &s(&root)).unwrap();
        assert!(!z.truncated);
        assert_eq!(z.entries.len(), 2);
        assert_eq!(z.entries[0].size, 6); // r = 4 + 2

        assert_eq!(err(find_duplicates_in(&st, &s(&t.0))), OUTSIDE_ALLOWED);
        assert_eq!(
            err(compare_folders(&st, &s(&root), &s(&t.0), 0, 0)),
            OUTSIDE_ALLOWED
        );
        assert_eq!(err(folder_sizes(&st, &s(&t.0))), OUTSIDE_ALLOWED);
        assert_eq!(
            get_exif(&st, &s(&t.0.join("outside.txt"))).unwrap_err(),
            OUTSIDE_ALLOWED
        );
        // 画像でないファイルはエラー（パニックしない）
        // 下位の詳細は返さず固定文言
        assert_eq!(
            err(get_exif(&st, &s(&root.join("l/a.txt")))),
            "No EXIF data could be read."
        );
    }

    #[test]
    fn exif_private_fields_need_content_switch() {
        let sample = || ExifData {
            make: Some("Cam".into()),
            datetime_original: Some("2024:01:02 03:04:05".into()),
            artist: Some("Me".into()),
            copyright: Some("(c) Me".into()),
            gps_latitude: Some(35.0),
            gps_longitude: Some(139.0),
            gps_altitude: Some(10.0),
            ..Default::default()
        };
        let mut off = sample();
        redact_private_exif(&mut off, false);
        assert_eq!(off.make.as_deref(), Some("Cam"));
        assert!(off.datetime_original.is_some());
        assert!(off.artist.is_none() && off.copyright.is_none());
        assert!(off.gps_latitude.is_none() && off.gps_longitude.is_none() && off.gps_altitude.is_none());
        let v = serde_json::to_value(&off).unwrap();
        assert!(v["gpsLatitude"].is_null() && v["artist"].is_null());
        let mut on = sample();
        redact_private_exif(&mut on, true);
        assert_eq!(on.gps_latitude, Some(35.0));
        assert_eq!(on.artist.as_deref(), Some("Me"));
        assert_eq!(on.copyright.as_deref(), Some("(c) Me"));
    }

    #[test]
    fn file_count_limit() {
        let t = TempDir::new("count");
        for i in 0..5 {
            std::fs::write(t.0.join(format!("{i}.txt")), b"x").unwrap();
        }
        std::fs::create_dir_all(t.0.join("d")).unwrap();
        std::fs::write(t.0.join("d/x.txt"), b"x").unwrap();
        assert!(!files_exceed(&[&t.0], 6));
        assert!(files_exceed(&[&t.0], 5));
        assert!(files_exceed(&[&t.0, &t.0], 11));
    }
}
