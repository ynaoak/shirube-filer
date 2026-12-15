use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jwalk::WalkDir as JWalkDir;
use memchr::memmem;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use rayon::prelude::*;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

/// Directories skipped while building the index.
const EXCLUDE_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    ".cache",
    "__pycache__",
    "$RECYCLE.BIN",
    "System Volume Information",
];

/// Below this entry count, a single-threaded scan with early-out is faster than
/// paying for rayon's fan-out. Above it, parallel scanning wins.
const PARALLEL_SEARCH_THRESHOLD: usize = 30_000;

// ── 永続化 ──────────────────────────────────────────────────────────────
const INDEX_MAGIC: &[u8; 8] = b"SHRBIDX1";
const INDEX_VERSION: u8 = 1;
const INDEX_ZSTD_LEVEL: i32 = 3;
/// 破損ファイルの長さフィールドを信じて巨大なバッファを確保しないための上限。
const MAX_STR_LEN: u32 = 1 << 20;
const MAX_ROOTS: u32 = 4096;
/// 件数フィールドを信じて先に確保する容量の上限（足りなければ Vec が伸びる）。
const MAX_PREALLOC_ENTRIES: u64 = 1 << 22;

// ── 増分更新（notify） ───────────────────────────────────────────────────
/// イベントがこの時間途切れたら、溜めた path を 1 バッチとして反映する。
const WATCH_QUIET: Duration = Duration::from_millis(500);
/// バッチ内の最初のイベントからこの時間が経ったら、静穏を待たずに確定する
/// （常時書き込まれるファイルがあっても反映・保存が止まらないように）。
const WATCH_MAX_WAIT: Duration = Duration::from_secs(3);
/// 1 バッチの path 数がこれを超えたら 1 件ずつの照合をやめて破棄し、stale にする
/// （git checkout や大量コピーの直後に固まるのを防ぐ）。
const WATCH_BATCH_LIMIT: usize = 50_000;
/// 新しく現れた（または変更された）ディレクトリの配下を列挙する上限。超えたら stale。
const DIR_ENUM_LIMIT: usize = 20_000;
/// 最後の増分更新からこの時間後に 1 回だけディスクへ保存する。
const SAVE_DEBOUNCE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub struct IndexEntry {
    pub name: String,
    pub name_lower: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<u64>,
    pub extension: Option<String>,
}

#[derive(Default)]
pub struct IndexData {
    pub entries: Vec<IndexEntry>,
    pub roots: Vec<String>,
    pub indexed_at: Option<u64>,
    pub building: bool,
    /// path → `entries` の添字。増分更新の upsert / remove を O(1) にするためだけに
    /// 使う（検索は従来どおり `entries` を走査する）。
    pub path_index: HashMap<String, usize>,
    /// 起動時にディスクのキャッシュから復元した index か。
    pub loaded_from_cache: bool,
    /// ルートの watcher が 1 本以上動いているか。
    pub watching: bool,
    /// 取りこぼし（大量変更の破棄・列挙上限超え・イベント欠落）があり、再構築を勧める状態。
    pub stale: bool,
    /// 最後に増分更新を反映した時刻（UNIX 秒）。
    pub last_updated: Option<u64>,
    /// 中身が入れ替わる（build / 起動時ロード / clear）たびに増える世代番号。
    /// 古い watcher の受信スレッドや遅れて走る保存が、入れ替わった後の index を
    /// 書き換え・保存しないよう、反映・保存の直前にこれを照合する。
    generation: u64,
}

impl IndexData {
    /// `entries` から `path_index` を作り直す（build / load 後）。
    fn rebuild_map(&mut self) {
        let mut map = HashMap::with_capacity(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            map.insert(e.path.clone(), i);
        }
        self.path_index = map;
    }

    /// 同じ path があれば置換、無ければ末尾に追加する。
    fn upsert(&mut self, entry: IndexEntry) {
        if let Some(&i) = self.path_index.get(&entry.path) {
            self.entries[i] = entry;
        } else {
            self.path_index.insert(entry.path.clone(), self.entries.len());
            self.entries.push(entry);
        }
    }

    /// path の entry を消す。swap_remove で末尾の要素を空いた位置へ移し、
    /// その要素の添字だけを付け替えるので O(1)。
    fn remove_path(&mut self, path: &str) -> bool {
        let Some(i) = self.path_index.remove(path) else {
            return false;
        };
        self.entries.swap_remove(i);
        if i < self.entries.len() {
            if let Some(slot) = self.path_index.get_mut(&self.entries[i].path) {
                *slot = i;
            }
        }
        true
    }

    /// `path` が index にディレクトリとして入っているか。
    fn is_known_dir(&self, path: &str) -> bool {
        self.path_index
            .get(path)
            .is_some_and(|&i| self.entries[i].is_dir)
    }

    /// `dir + sep` で始まる entry をすべて消す（`dir` 自身は消さない）。
    /// O(n) の全走査なので、ディレクトリが消えたときだけ呼ぶ。
    fn remove_prefix(&mut self, dir: &str) -> usize {
        let mut removed = 0;
        let mut i = 0;
        while i < self.entries.len() {
            if is_under(&self.entries[i].path, dir) {
                let gone = self.entries.swap_remove(i);
                self.path_index.remove(&gone.path);
                if i < self.entries.len() {
                    if let Some(slot) = self.path_index.get_mut(&self.entries[i].path) {
                        *slot = i;
                    }
                }
                removed += 1;
                // 末尾から移ってきた要素も対象かもしれないので i は進めない。
            } else {
                i += 1;
            }
        }
        removed
    }
}

#[inline]
fn is_sep_byte(b: u8) -> bool {
    if cfg!(windows) {
        b == b'\\' || b == b'/'
    } else {
        b == b'/'
    }
}

/// `path` が `dir` の配下（`dir + sep` で始まる）か。`dir2` のような前方一致の
/// 別ディレクトリは配下とみなさない。
fn is_under(path: &str, dir: &str) -> bool {
    if dir.is_empty() || !path.starts_with(dir) || path.len() <= dir.len() {
        return false;
    }
    if dir.as_bytes().last().is_some_and(|&b| is_sep_byte(b)) {
        // ルート（"/" や "C:\"）のように末尾が区切り文字のとき
        return true;
    }
    is_sep_byte(path.as_bytes()[dir.len()])
}

/// Shared, in-memory file-name index. Built on demand, scanned per keystroke.
pub struct IndexState(pub RwLock<IndexData>);

impl Default for IndexState {
    fn default() -> Self {
        IndexState(RwLock::new(IndexData::default()))
    }
}

/// インデックスのルートを監視している watcher。捨てる（drop する）と監視が止まり、
/// 受信スレッドも送信側を失って終了する。
pub struct IndexWatchers(Mutex<Vec<notify::RecommendedWatcher>>);

impl Default for IndexWatchers {
    fn default() -> Self {
        IndexWatchers(Mutex::new(Vec::new()))
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    pub building: bool,
    pub count: usize,
    pub indexed_at: Option<u64>,
    pub roots: Vec<String>,
    pub loaded_from_cache: bool,
    pub watching: bool,
    pub stale: bool,
    pub last_updated: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexHit {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<u64>,
    pub extension: Option<String>,
}

fn now_secs() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

impl IndexEntry {
    #[inline]
    fn to_hit(&self) -> IndexHit {
        IndexHit {
            name: self.name.clone(),
            path: self.path.clone(),
            is_dir: self.is_dir,
            size: self.size,
            modified: self.modified,
            extension: self.extension.clone(),
        }
    }
}

// ── entry の導出（build / load / 増分更新で共通） ────────────────────────

/// `path` から `name` / `name_lower` / `extension` を導出して entry を作る。
/// build・load・増分更新のすべてがこれを通るので、導出結果は常に一致する。
fn derive_entry(path: String, is_dir: bool, size: u64, modified: Option<u64>) -> IndexEntry {
    let (name, extension) = {
        let p = Path::new(&path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let extension = p.extension().map(|x| x.to_string_lossy().into_owned());
        (name, extension)
    };
    IndexEntry {
        name_lower: name.to_lowercase(),
        name,
        path,
        is_dir,
        size,
        modified,
        extension,
    }
}

fn modified_secs(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

/// symlink_metadata（リンクを辿らない）から entry を作る。jwalk の
/// `follow_links(false)` で build したときと同じ値になる。
fn entry_from_metadata(path: &Path, meta: &fs::Metadata) -> IndexEntry {
    let ft = meta.file_type();
    let size = if ft.is_file() { meta.len() } else { 0 };
    derive_entry(
        path.to_string_lossy().into_owned(),
        ft.is_dir(),
        size,
        modified_secs(meta),
    )
}

fn entry_from_jwalk(entry: &jwalk::DirEntry<((), ())>) -> IndexEntry {
    let ft = entry.file_type();
    let meta = entry.metadata().ok();
    let modified = meta.as_ref().and_then(modified_secs);
    let size = if ft.is_file() {
        meta.as_ref().map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    derive_entry(
        entry.path().to_string_lossy().into_owned(),
        ft.is_dir(),
        size,
        modified,
    )
}

/// `EXCLUDE_DIRS` を刈り込む jwalk（build と増分更新のディレクトリ列挙で共通）。
fn index_walker(root: &Path) -> JWalkDir {
    JWalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .process_read_dir(|_depth, _path, _state, children| {
            children.retain(|res| {
                res.as_ref()
                    .map(|e| {
                        if e.file_type().is_dir() {
                            let name = e.file_name.to_string_lossy();
                            !EXCLUDE_DIRS.contains(&&*name)
                        } else {
                            true
                        }
                    })
                    .unwrap_or(true)
            });
        })
}

// ── 永続化 ──────────────────────────────────────────────────────────────

fn index_file_path_in(cache_dir: &Path) -> PathBuf {
    cache_dir.join("index").join("index.bin.zst")
}

fn index_file_path() -> PathBuf {
    index_file_path_in(&crate::config::cache_dir())
}

fn tmp_path_for(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

/// index をディスクへ保存する（一時ファイルに書いてから rename するのでアトミック）。
fn save_index(data: &IndexData) -> Result<(), String> {
    save_index_to(&index_file_path(), data)
}

/// 保存済みの index を読み込む。ファイルが無い・形式が違う・途中で切れている
/// ときは `Ok(None)`（呼び出し側は再構築を促すだけ）。I/O エラーだけ `Err`。
fn load_index() -> Result<Option<IndexData>, String> {
    load_index_from(&index_file_path())
}

/// 保存済み index を読み込む（Tauri 非依存。MCP サーバーのプロセスから呼ぶ）。
pub fn load_index_snapshot() -> Result<Option<IndexData>, String> {
    load_index()
}

fn save_index_to(path: &Path, data: &IndexData) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| "インデックスの保存先が不正です".to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("インデックスの保存先を作れません: {e}"))?;
    let tmp = tmp_path_for(path);
    let written = (|| -> io::Result<()> {
        let file = File::create(&tmp)?;
        let encoder = zstd::stream::write::Encoder::new(file, INDEX_ZSTD_LEVEL)?;
        let mut w = BufWriter::with_capacity(1 << 16, encoder);
        write_index(&mut w, data)?;
        let encoder = w.into_inner().map_err(|e| e.into_error())?;
        let file = encoder.finish()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("インデックスを保存できません: {e}"));
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("インデックスを保存できません: {e}")
    })
}

fn load_index_from(path: &Path) -> Result<Option<IndexData>, String> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("インデックスを読み込めません: {e}")),
    };
    let decoder = zstd::stream::read::Decoder::new(file)
        .map_err(|e| format!("インデックスを読み込めません: {e}"))?;
    let mut r = BufReader::with_capacity(1 << 16, decoder);
    match read_index(&mut r) {
        Ok(v) => Ok(v),
        // 途中で切れた（UnexpectedEof）・中身が壊れている（InvalidData / zstd の
        // 復号エラーは Other）→ 捨てて再構築に任せる。
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData | io::ErrorKind::Other
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(format!("インデックスを読み込めません: {e}")),
    }
}

fn write_u32<W: Write>(w: &mut W, v: u32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_u64<W: Write>(w: &mut W, v: u64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_str<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    let len = u32::try_from(s.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "string too long"))?;
    write_u32(w, len)?;
    w.write_all(s.as_bytes())
}

fn write_index<W: Write>(w: &mut W, data: &IndexData) -> io::Result<()> {
    w.write_all(INDEX_MAGIC)?;
    w.write_all(&[INDEX_VERSION])?;
    let roots = u32::try_from(data.roots.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many roots"))?;
    write_u32(w, roots)?;
    for root in &data.roots {
        write_str(w, root)?;
    }
    write_u64(w, data.indexed_at.unwrap_or(0))?;
    write_u64(w, data.entries.len() as u64)?;
    for e in &data.entries {
        write_str(w, &e.path)?;
        w.write_all(&[e.is_dir as u8])?;
        write_u64(w, e.size)?;
        match e.modified {
            Some(m) => {
                w.write_all(&[1])?;
                write_u64(w, m)?;
            }
            None => {
                w.write_all(&[0])?;
                write_u64(w, 0)?;
            }
        }
    }
    Ok(())
}

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn read_u8<R: Read>(r: &mut R) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u32<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64<R: Read>(r: &mut R) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_bool<R: Read>(r: &mut R) -> io::Result<bool> {
    match read_u8(r)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid("bad bool")),
    }
}

fn read_str<R: Read>(r: &mut R) -> io::Result<String> {
    let len = read_u32(r)?;
    if len > MAX_STR_LEN {
        return Err(invalid("string too long"));
    }
    let mut buf = Vec::with_capacity(len as usize);
    r.by_ref().take(u64::from(len)).read_to_end(&mut buf)?;
    if buf.len() != len as usize {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated string"));
    }
    String::from_utf8(buf).map_err(|_| invalid("bad utf-8"))
}

/// magic / version が合わなければ `Ok(None)`。
fn read_index<R: Read>(r: &mut R) -> io::Result<Option<IndexData>> {
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != INDEX_MAGIC {
        return Ok(None);
    }
    if read_u8(r)? != INDEX_VERSION {
        return Ok(None);
    }
    let root_count = read_u32(r)?;
    if root_count > MAX_ROOTS {
        return Err(invalid("too many roots"));
    }
    let mut roots = Vec::with_capacity(root_count as usize);
    for _ in 0..root_count {
        roots.push(read_str(r)?);
    }
    let indexed_at = match read_u64(r)? {
        0 => None,
        t => Some(t),
    };
    let count = read_u64(r)?;
    let mut raw: Vec<(String, bool, u64, Option<u64>)> =
        Vec::with_capacity(count.min(MAX_PREALLOC_ENTRIES) as usize);
    for _ in 0..count {
        let path = read_str(r)?;
        let is_dir = read_bool(r)?;
        let size = read_u64(r)?;
        let has_modified = read_bool(r)?;
        let modified = read_u64(r)?;
        raw.push((path, is_dir, size, has_modified.then_some(modified)));
    }
    // name / name_lower / extension は保存していないので path から並列に復元する。
    let entries: Vec<IndexEntry> = raw
        .into_par_iter()
        .map(|(path, is_dir, size, modified)| derive_entry(path, is_dir, size, modified))
        .collect();
    let mut data = IndexData {
        entries,
        roots,
        indexed_at,
        ..IndexData::default()
    };
    data.rebuild_map();
    Ok(Some(data))
}

/// 世代が変わっていない（clear / 再構築で入れ替わっていない）ときだけ保存する。
fn save_if_current(state: &IndexState, generation: u64) {
    let Ok(data) = state.0.read() else { return };
    // 構築中は build 完了時に保存し直すので、古い中身を書く意味が無い。
    if data.generation != generation || data.building {
        return;
    }
    if let Err(e) = save_index(&data) {
        eprintln!("[index] {e}");
    }
}

// ── 増分更新: 「stat して照合」 ──────────────────────────────────────────

/// 1 バッチ分の照合結果。stat / jwalk はロックの外で行い、これを作ってから
/// 書き込みロックを取って `apply_collected` で反映する。
#[derive(Default)]
struct CollectedBatch {
    upserts: Vec<IndexEntry>,
    removes: Vec<String>,
    stale: bool,
    discarded: bool,
}

impl CollectedBatch {
    fn discarded() -> Self {
        CollectedBatch {
            stale: true,
            discarded: true,
            ..CollectedBatch::default()
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ApplyOutcome {
    /// upsert した entry 数（置換を含む）。
    upserted: usize,
    /// 削除した entry 数（ディレクトリ配下を含む）。
    removed: usize,
    /// このバッチで stale になった（破棄・列挙上限超え・イベント欠落）。
    stale: bool,
    /// バッチが大きすぎて照合せずに破棄した。
    discarded: bool,
}

/// `path` をどれかのルートからの相対パスにする（ルート外なら None、ルート自身は空）。
fn rel_under_roots<'a>(path: &'a Path, roots: &[String]) -> Option<&'a Path> {
    roots
        .iter()
        .find_map(|root| path.strip_prefix(Path::new(root)).ok())
}

fn is_excluded_name(c: Component<'_>) -> bool {
    match c {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            EXCLUDE_DIRS.contains(&&*name)
        }
        _ => false,
    }
}

/// 末尾を除くコンポーネントに `EXCLUDE_DIRS` があるか（= 除外ディレクトリの配下か）。
fn has_excluded_ancestor(rel: &Path) -> bool {
    let mut comps = rel.components().peekable();
    while let Some(c) = comps.next() {
        if comps.peek().is_none() {
            break;
        }
        if is_excluded_name(c) {
            return true;
        }
    }
    false
}

/// 照合する価値のある path か（ルート配下で、除外ディレクトリの中ではない）。
fn is_relevant_path(path: &Path, roots: &[String]) -> bool {
    rel_under_roots(path, roots).is_some_and(|rel| !has_excluded_ancestor(rel))
}

/// ディレクトリ配下を列挙する。`limit` を超えたら打ち切って `true` を返す。
fn enumerate_dir(dir: &Path, limit: usize) -> (Vec<IndexEntry>, bool) {
    let mut out = Vec::new();
    for entry in index_walker(dir) {
        let Ok(entry) = entry else { continue };
        if entry.depth() == 0 {
            continue;
        }
        if out.len() >= limit {
            return (out, true);
        }
        out.push(entry_from_jwalk(&entry));
    }
    (out, false)
}

/// 変更のあった path を stat して、index に反映すべき内容を集める（stat / jwalk は
/// ロック不要）。イベント種別には依存しない: 存在すれば upsert、無ければ remove。
///
/// ディレクトリは `is_known_dir`（index に既にディレクトリとしてあるか）で分ける:
/// - 既にある → 自分の entry（mtime 等）だけ更新し、配下は列挙しない。Windows の
///   ReadDirectoryChangesW は子が変わると親にも Modified を出すため、毎回列挙し直すと
///   重いうえに大きな親で stale になる。子自身の変更は子のイベントで反映される。
/// - 無い（新規作成・リネームで入ってきた）→ 配下を列挙する（上限 `dir_limit`）。
fn collect_updates(
    paths: &[PathBuf],
    roots: &[String],
    dir_limit: usize,
    is_known_dir: impl Fn(&str) -> bool,
) -> CollectedBatch {
    let mut batch = CollectedBatch::default();
    for path in paths {
        let Some(rel) = rel_under_roots(path, roots) else {
            continue;
        };
        if has_excluded_ancestor(rel) {
            continue;
        }
        let is_root = rel.as_os_str().is_empty();
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                // ルート自身は build でも index に入れていない。
                if is_root {
                    continue;
                }
                let is_dir = meta.file_type().is_dir();
                // 除外ディレクトリそのもの（build でも刈っている）。
                if is_dir && rel.components().next_back().is_some_and(is_excluded_name) {
                    continue;
                }
                let entry = entry_from_metadata(path, &meta);
                let enumerate = is_dir && !is_known_dir(&entry.path);
                batch.upserts.push(entry);
                if enumerate {
                    let (children, overflow) = enumerate_dir(path, dir_limit);
                    batch.upserts.extend(children);
                    if overflow {
                        batch.stale = true;
                    }
                }
            }
            Err(_) => batch.removes.push(path.to_string_lossy().into_owned()),
        }
    }
    batch
}

/// 集めた内容を index に反映する（呼び出し側が書き込みロックを持つ）。
fn apply_collected(data: &mut IndexData, batch: CollectedBatch) -> ApplyOutcome {
    let mut out = ApplyOutcome {
        stale: batch.stale,
        discarded: batch.discarded,
        ..ApplyOutcome::default()
    };
    if batch.stale {
        data.stale = true;
    }
    // 親が子より先に来るよう並べる。親ディレクトリの remove_prefix で子が先に
    // 消えるので、ツリーごと消えたときも O(n) の走査は親の 1 回で済む。
    let mut removes = batch.removes;
    removes.sort_unstable();
    removes.dedup();
    for path in &removes {
        let was_dir = data
            .path_index
            .get(path.as_str())
            .map(|&i| data.entries[i].is_dir)
            .unwrap_or(false)
            || data.roots.iter().any(|r| r == path);
        if data.remove_path(path) {
            out.removed += 1;
        }
        if was_dir {
            out.removed += data.remove_prefix(path);
        }
    }
    for entry in batch.upserts {
        data.upsert(entry);
        out.upserted += 1;
    }
    out
}

/// `apply_paths` の閾値を引数にした版（テストで小さい値を使う）。
/// 本番の受信スレッドは同じ処理を「ロック外で `collect_updates`」→
/// 「書き込みロック内で `apply_collected`」の 2 段に分けて行う。
#[cfg(test)]
fn apply_paths_with_limits(
    data: &mut IndexData,
    paths: &[PathBuf],
    batch_limit: usize,
    dir_limit: usize,
) -> ApplyOutcome {
    let roots = data.roots.clone();
    let relevant = paths.iter().filter(|p| is_relevant_path(p, &roots)).count();
    let batch = if relevant > batch_limit {
        CollectedBatch::discarded()
    } else {
        collect_updates(paths, &roots, dir_limit, |p| data.is_known_dir(p))
    };
    apply_collected(data, batch)
}

/// 変更のあった path を stat して照合し、index に反映する。
#[cfg(test)]
fn apply_paths(data: &mut IndexData, paths: &[PathBuf]) -> ApplyOutcome {
    apply_paths_with_limits(data, paths, WATCH_BATCH_LIMIT, DIR_ENUM_LIMIT)
}

// ── 監視 ────────────────────────────────────────────────────────────────

/// 既存の watcher を全部捨て、root ごとに再帰 watcher を張る。イベントは 1 本の
/// チャネルに集め、1 本の受信スレッドがバッチにまとめて反映する。
///
/// Linux の inotify は watch 時にツリー全体を辿るため数秒かかることがある。
/// UI スレッドからは呼ばないこと。
fn start_watching(app: &AppHandle, roots: &[String]) {
    let state = app.state::<IndexState>();
    // 呼ぶまでの間に別の build / clear で中身が入れ替わっていたら何もしない。
    let generation = match state.0.read() {
        Ok(d) if !roots.is_empty() && d.roots == roots => d.generation,
        _ => return,
    };

    let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut created = Vec::new();
    for root in roots {
        let tx = tx.clone();
        let mut watcher = match RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            notify::Config::default(),
        ) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("[index] 監視を開始できません ({root}): {e}");
                continue;
            }
        };
        match watcher.watch(Path::new(root), RecursiveMode::Recursive) {
            Ok(()) => created.push(watcher),
            Err(e) => eprintln!("[index] 監視を開始できません ({root}): {e}"),
        }
    }
    drop(tx);

    // ロック順は watchers → data（clear_index と同じ）。
    let watchers = app.state::<IndexWatchers>();
    let Ok(mut slot) = watchers.0.lock() else { return };
    let Ok(mut data) = state.0.write() else { return };
    if data.generation != generation {
        // 監視を張っている間に入れ替わった。新しい側が自分の watcher を張る。
        drop(data);
        drop(slot);
        drop(created);
        return;
    }
    let old = std::mem::replace(&mut *slot, created);
    let watching = !slot.is_empty();
    data.watching = watching;
    drop(data);
    drop(slot);
    drop(old);

    if watching {
        let app = app.clone();
        let roots = roots.to_vec();
        let _ = std::thread::Builder::new()
            .name("index-watch".into())
            .spawn(move || run_watch_loop(app, generation, roots, rx));
    }
}

fn is_current(state: &IndexState, generation: u64) -> bool {
    state
        .0
        .read()
        .map(|d| d.generation == generation)
        .unwrap_or(false)
}

/// 溜めているバッチを確定してよいか。最後のイベントから `WATCH_QUIET` 静穏が
/// 続いたか、最初のイベントから `WATCH_MAX_WAIT` 経ったら確定する。
fn batch_ready(first_at: Instant, last_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_at) >= WATCH_QUIET
        || now.saturating_duration_since(first_at) >= WATCH_MAX_WAIT
}

/// 次の `recv_timeout` の待ち時間。バッチが無ければ `WATCH_QUIET`、あれば
/// 最大待ちの残りと `WATCH_QUIET` の小さい方。
fn next_wait(first_at: Option<Instant>, now: Instant) -> Duration {
    match first_at {
        Some(first) => (first + WATCH_MAX_WAIT)
            .saturating_duration_since(now)
            .min(WATCH_QUIET),
        None => WATCH_QUIET,
    }
}

/// 確定したバッチを照合して反映し、イベントを送る。世代が変わっていたら `None`
/// （受信スレッドを終える）。反映したら `Some(true)`（保存を予約する）。
fn flush_batch(
    app: &AppHandle,
    state: &IndexState,
    generation: u64,
    roots: &[String],
    paths: Vec<PathBuf>,
    overflow: bool,
    lost: bool,
) -> Option<bool> {
    let mut batch = if overflow {
        CollectedBatch::discarded()
    } else {
        // stat / jwalk はロックの外で。既知ディレクトリかの問い合わせだけ一瞬読み取りロックを取る。
        collect_updates(&paths, roots, DIR_ENUM_LIMIT, |p| {
            state.0.read().map(|d| d.is_known_dir(p)).unwrap_or(false)
        })
    };
    if lost {
        batch.stale = true;
    }

    let (outcome, count) = {
        let mut data = state.0.write().ok()?;
        if data.generation != generation {
            return None;
        }
        let outcome = apply_collected(&mut data, batch);
        if !outcome.discarded {
            data.last_updated = now_secs();
        }
        (outcome, data.entries.len())
    };

    if !outcome.discarded {
        let _ = app.emit("index:updated", count);
    }
    if outcome.stale {
        let _ = app.emit("index:stale", count);
    }
    Some(!outcome.discarded)
}

/// 受信スレッド: 500ms 静穏（または最初のイベントから最大 3 秒）でバッチを確定し、
/// 照合して反映する。反映後 5 秒変更が無ければ 1 回保存する。
fn run_watch_loop(
    app: AppHandle,
    generation: u64,
    roots: Vec<String>,
    rx: mpsc::Receiver<notify::Result<notify::Event>>,
) {
    let state = app.state::<IndexState>();
    let mut pending: HashSet<PathBuf> = HashSet::new();
    // バッチ上限を超えた（このバッチは破棄する）
    let mut overflow = false;
    // OS 側でイベントが欠落した（inotify の queue overflow / FSEvents の再走査要求など）
    let mut lost = false;
    // 溜めているバッチの最初・最後のイベント時刻（バッチが無ければ None）
    let mut first_at: Option<Instant> = None;
    let mut last_at = Instant::now();
    let mut save_at: Option<Instant> = None;

    loop {
        let received = rx.recv_timeout(next_wait(first_at, Instant::now()));
        let mut touched = false;
        match received {
            Ok(Ok(event)) => {
                if event.need_rescan() {
                    lost = true;
                    touched = true;
                }
                if !overflow {
                    for path in event.paths {
                        // 除外ディレクトリ（target/ や .git/ 等）の大量イベントで
                        // バッチ上限に達して stale にならないよう、溜める前に捨てる。
                        if is_relevant_path(&path, &roots) {
                            pending.insert(path);
                            touched = true;
                        }
                    }
                    if pending.len() > WATCH_BATCH_LIMIT {
                        overflow = true;
                        pending = HashSet::new();
                    }
                } else {
                    // 破棄が決まったバッチでも、静穏・最大待ちの判定には数える
                    touched = event.paths.iter().any(|p| is_relevant_path(p, &roots));
                }
            }
            Ok(Err(_)) => {
                lost = true;
                touched = true;
            }
            Err(RecvTimeoutError::Timeout) => {
                if !is_current(&state, generation) {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }

        let now = Instant::now();
        if touched {
            first_at.get_or_insert(now);
            last_at = now;
        }

        // イベントが途切れなくても、最大待ちを過ぎればここで確定する。
        if let Some(first) = first_at {
            if batch_ready(first, last_at, now) {
                let paths: Vec<PathBuf> = std::mem::take(&mut pending).into_iter().collect();
                let flushed = flush_batch(&app, &state, generation, &roots, paths, overflow, lost);
                overflow = false;
                lost = false;
                first_at = None;
                match flushed {
                    None => break,
                    Some(true) => save_at = Some(Instant::now() + SAVE_DEBOUNCE),
                    Some(false) => {}
                }
            }
        } else if save_at.is_some_and(|t| now >= t) {
            save_at = None;
            save_if_current(&state, generation);
        }
    }
}

/// 起動時に保存済みの index を読み込み、ルートの監視を始める。
/// 読み込みに数秒かかることがあるので、呼び出し側でバックグラウンドスレッドから呼ぶ。
pub fn restore_index(app: &AppHandle) {
    let loaded = match load_index() {
        Ok(Some(d)) => d,
        Ok(None) => return,
        Err(e) => {
            eprintln!("[index] {e}");
            return;
        }
    };
    let state = app.state::<IndexState>();
    let (count, roots) = {
        let Ok(mut data) = state.0.write() else { return };
        // 読み込み中にユーザーが構築を始めた / 終えた場合はそちらを優先する。
        if data.building || !data.entries.is_empty() || data.indexed_at.is_some() {
            return;
        }
        let generation = data.generation + 1;
        *data = IndexData {
            loaded_from_cache: true,
            generation,
            ..loaded
        };
        (data.entries.len(), data.roots.clone())
    };
    let _ = app.emit("index:loaded", count);
    start_watching(app, &roots);
}

/// Build (or rebuild) the in-memory file-name index for the given roots.
/// Emits `index:progress` (current entry count) periodically and
/// `index:done` (final count) on completion.
///
/// Traversal is two-phase: a jwalk-parallel enumeration (directory reads are
/// fanned out across the rayon pool), followed by a rayon-parallel build of the
/// per-entry records (lowercasing, path/extension string work, metadata).
///
/// 完了後はバックグラウンドでディスクへ保存し、ルートの監視を始める。
#[tauri::command]
pub async fn build_index(
    app: AppHandle,
    state: State<'_, IndexState>,
    roots: Vec<String>,
) -> Result<usize, String> {
    // Mark as building (reject concurrent builds). Guard dropped before await.
    {
        let mut data = state.0.write().map_err(|e| e.to_string())?;
        if data.building {
            return Err("インデックスを作成中です".to_string());
        }
        data.building = true;
    }

    let roots_for_walk = roots.clone();
    let app_for_walk = app.clone();

    let joined = tokio::task::spawn_blocking(move || {
        // Phase 1: enumerate the tree. jwalk fans the directory reads out across
        // the rayon pool internally, so this scales with cores. Excluded
        // directories are pruned in `process_read_dir` so we never descend into
        // them. Type of `raw` is inferred (jwalk::DirEntry<((), ())>).
        let mut raw = Vec::new();
        for root in &roots_for_walk {
            for entry in index_walker(Path::new(root)) {
                let entry = match entry {
                    Ok(e) => e,
                    Err(_) => continue,
                };
                if entry.depth() == 0 {
                    continue;
                }
                raw.push(entry);
                if raw.len() % 5000 == 0 {
                    let _ = app_for_walk.emit("index:progress", raw.len());
                }
            }
        }

        // Phase 2: build records in parallel across all cores.
        raw.into_par_iter()
            .map(|entry| entry_from_jwalk(&entry))
            .collect::<Vec<IndexEntry>>()
    })
    .await;

    let entries = match joined {
        Ok(v) => v,
        Err(e) => {
            // Reset building flag so the user can retry.
            if let Ok(mut data) = state.0.write() {
                data.building = false;
            }
            return Err(e.to_string());
        }
    };

    let count = entries.len();
    let generation = {
        let mut data = state.0.write().map_err(|e| e.to_string())?;
        data.entries = entries;
        data.rebuild_map();
        data.roots = roots.clone();
        data.indexed_at = now_secs();
        data.building = false;
        data.loaded_from_cache = false;
        data.stale = false;
        data.last_updated = None;
        // 古い watcher の受信スレッドが新しい中身を書き換えないよう世代を進める。
        data.generation += 1;
        data.generation
    };

    let _ = app.emit("index:done", count);

    // 保存（数百 ms〜秒）と監視の開始（Linux はツリーを辿るので秒単位）は待たない。
    let app_for_save = app.clone();
    std::thread::spawn(move || {
        save_if_current(&app_for_save.state::<IndexState>(), generation);
    });
    let app_for_watch = app.clone();
    std::thread::spawn(move || start_watching(&app_for_watch, &roots));

    Ok(count)
}

/// Search the in-memory index. Space-separated terms are AND-matched
/// against the lowercased file name (substring match).
///
/// Matching uses `memchr::memmem::Finder` (needles compiled once and reused
/// across every entry — far faster than `str::contains` per call). Large
/// indexes are scanned with rayon; small ones use a single-threaded early-out.
// インデックス全体の走査は CPU バウンドで、入力のたびに呼ばれる。
// メインスレッドで実行すると打鍵中に UI が固まるためバックグラウンド実行にする。
#[tauri::command(async)]
pub fn search_index(
    state: State<'_, IndexState>,
    query: String,
    max_results: usize,
    dirs_only: bool,
) -> Result<Vec<IndexHit>, String> {
    let data = state.0.read().map_err(|e| e.to_string())?;
    Ok(search_entries(&data, &query, max_results, dirs_only))
}

/// index の照合部（Tauri 非依存）。スペース区切りの語を、小文字化した名前に対して
/// AND の部分一致で照合する。`max == 0` は 500 件。
pub fn search_entries(
    data: &IndexData,
    query: &str,
    max: usize,
    dirs_only: bool,
) -> Vec<IndexHit> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return vec![];
    }
    let finders: Vec<memmem::Finder> = q
        .split_whitespace()
        .map(|t| memmem::Finder::new(t.as_bytes()))
        .collect();
    let max = if max == 0 { 500 } else { max };

    let matches = |e: &IndexEntry| -> bool {
        if dirs_only && !e.is_dir {
            return false;
        }
        let hay = e.name_lower.as_bytes();
        finders.iter().all(|f| f.find(hay).is_some())
    };

    if data.entries.len() >= PARALLEL_SEARCH_THRESHOLD {
        // Parallel filter collects only matching references (cheap pointers),
        // truncates to the cap, then clones at most `max` records.
        let mut refs: Vec<&IndexEntry> =
            data.entries.par_iter().filter(|e| matches(e)).collect();
        refs.truncate(max);
        refs.iter().map(|e| e.to_hit()).collect()
    } else {
        // Single-threaded with early-out — fastest for small indexes.
        let mut v: Vec<IndexHit> = Vec::new();
        for e in data.entries.iter() {
            if matches(e) {
                v.push(e.to_hit());
                if v.len() >= max {
                    break;
                }
            }
        }
        v
    }
}

/// Return current index status (building flag, entry count, timestamp, roots,
/// cache / watch state).
#[tauri::command]
pub fn index_status(state: State<'_, IndexState>) -> Result<IndexStatus, String> {
    let data = state.0.read().map_err(|e| e.to_string())?;
    Ok(IndexStatus {
        building: data.building,
        count: data.entries.len(),
        indexed_at: data.indexed_at,
        roots: data.roots.clone(),
        loaded_from_cache: data.loaded_from_cache,
        watching: data.watching,
        stale: data.stale,
        last_updated: data.last_updated,
    })
}

/// Drop the in-memory index, freeing memory. 監視を止め、保存ファイルも削除する。
// watcher の破棄（inotify の watch 解除）に時間がかかることがあるのでバックグラウンド実行。
#[tauri::command(async)]
pub fn clear_index(
    state: State<'_, IndexState>,
    watchers: State<'_, IndexWatchers>,
) -> Result<(), String> {
    // ロック順は watchers → data（start_watching と同じ）。
    let old = {
        let mut slot = watchers.0.lock().map_err(|e| e.to_string())?;
        std::mem::take(&mut *slot)
    };
    {
        let mut data = state.0.write().map_err(|e| e.to_string())?;
        // 世代を進めて、受信スレッドの反映や遅延保存を無効にする。
        data.generation += 1;
        data.entries = Vec::new();
        data.path_index = HashMap::new();
        data.roots.clear();
        data.indexed_at = None;
        data.loaded_from_cache = false;
        data.watching = false;
        data.stale = false;
        data.last_updated = None;
        // 保存は読み取りロックを持って行うので、ここ（書き込みロック中）で消せば
        // 走っている保存の後になり、以降の保存は世代の照合で止まる。
        let path = index_file_path();
        for p in [tmp_path_for(&path), path] {
            match fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("インデックスを削除できません: {e}")),
            }
        }
    }
    drop(old);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-index-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).expect("create temp dir");
            TempDir(base)
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sep() -> char {
        std::path::MAIN_SEPARATOR
    }

    fn p(parts: &[&str]) -> String {
        let s = sep().to_string();
        format!("{s}{}", parts.join(&s))
    }

    fn entry(path: &str, is_dir: bool) -> IndexEntry {
        derive_entry(path.to_string(), is_dir, if is_dir { 0 } else { 42 }, Some(1_700_000_000))
    }

    fn data_with(paths: &[(&str, bool)]) -> IndexData {
        let mut d = IndexData {
            entries: paths.iter().map(|(p, d)| entry(p, *d)).collect(),
            ..IndexData::default()
        };
        d.rebuild_map();
        d
    }

    /// `path_index` が `entries` を過不足なく正しい添字で指しているか全件照合する。
    fn assert_map_consistent(d: &IndexData) {
        assert_eq!(d.path_index.len(), d.entries.len(), "path_index の件数が entries と違う");
        for (i, e) in d.entries.iter().enumerate() {
            assert_eq!(d.path_index.get(&e.path), Some(&i), "{} の添字が違う", e.path);
        }
    }

    fn paths_of(d: &IndexData) -> Vec<String> {
        let mut v: Vec<String> = d.entries.iter().map(|e| e.path.clone()).collect();
        v.sort();
        v
    }

    fn data_rooted(root: &Path) -> IndexData {
        IndexData {
            roots: vec![root.to_string_lossy().into_owned()],
            ..IndexData::default()
        }
    }

    fn has(d: &IndexData, path: &Path) -> bool {
        d.path_index.contains_key(path.to_string_lossy().as_ref())
    }

    // ── 永続化 ──────────────────────────────────────────────────────────

    #[test]
    fn save_then_load_roundtrips() {
        let tmp = TempDir::new("roundtrip");
        let file = index_file_path_in(&tmp.0);
        let mut src = data_with(&[
            (&p(&["home", "u", "Docs"]), true),
            (&p(&["home", "u", "Docs", "Report.PDF"]), false),
            (&p(&["home", "u", "Docs", "写真 2024.jpeg"]), false),
            (&p(&["home", "u", "Makefile"]), false),
            (&p(&["home", "u", ".bashrc"]), false),
        ]);
        src.entries[3].modified = None;
        src.entries[1].size = u64::MAX;
        src.roots = vec![p(&["home", "u"]), p(&["mnt", "データ"])];
        src.indexed_at = Some(1_712_345_678);

        save_index_to(&file, &src).expect("save");
        assert!(file.exists());
        assert!(!tmp_path_for(&file).exists(), "一時ファイルが残っている");

        let loaded = load_index_from(&file).expect("load").expect("Some");
        assert_eq!(loaded.entries, src.entries, "導出フィールドを含めて一致すること");
        assert_eq!(loaded.roots, src.roots);
        assert_eq!(loaded.indexed_at, src.indexed_at);
        assert_map_consistent(&loaded);
        // 導出が実際に効いているか（name / name_lower / extension）
        let pdf = &loaded.entries[1];
        assert_eq!(pdf.name, "Report.PDF");
        assert_eq!(pdf.name_lower, "report.pdf");
        assert_eq!(pdf.extension.as_deref(), Some("PDF"));
        assert_eq!(loaded.entries[3].extension, None);
    }

    #[test]
    fn roundtrip_keeps_none_indexed_at_and_empty_entries() {
        let tmp = TempDir::new("empty");
        let file = index_file_path_in(&tmp.0);
        let src = IndexData {
            roots: vec![p(&["r"])],
            ..IndexData::default()
        };
        save_index_to(&file, &src).unwrap();
        let loaded = load_index_from(&file).unwrap().unwrap();
        assert!(loaded.entries.is_empty());
        assert_eq!(loaded.indexed_at, None);
        assert_eq!(loaded.roots, src.roots);
    }

    #[test]
    fn save_overwrites_previous_file() {
        let tmp = TempDir::new("overwrite");
        let file = index_file_path_in(&tmp.0);
        save_index_to(&file, &data_with(&[(&p(&["a"]), false)])).unwrap();
        save_index_to(&file, &data_with(&[(&p(&["b"]), false), (&p(&["c"]), false)])).unwrap();
        let loaded = load_index_from(&file).unwrap().unwrap();
        assert_eq!(paths_of(&loaded), vec![p(&["b"]), p(&["c"])]);
    }

    #[test]
    fn missing_file_loads_as_none() {
        let tmp = TempDir::new("missing");
        assert!(load_index_from(&index_file_path_in(&tmp.0)).unwrap().is_none());
    }

    #[test]
    fn wrong_magic_loads_as_none() {
        let tmp = TempDir::new("magic");
        let file = index_file_path_in(&tmp.0);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // zstd としては正しいが magic が違う
        let mut body = b"NOTANIDX".to_vec();
        body.extend_from_slice(&[1, 0, 0, 0, 0]);
        std::fs::write(&file, zstd::encode_all(&body[..], 3).unwrap()).unwrap();
        assert!(load_index_from(&file).unwrap().is_none());
        // そもそも zstd ではない
        std::fs::write(&file, b"garbage, not zstd at all").unwrap();
        assert!(load_index_from(&file).unwrap().is_none());
    }

    #[test]
    fn wrong_version_loads_as_none() {
        let tmp = TempDir::new("version");
        let file = index_file_path_in(&tmp.0);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut body = INDEX_MAGIC.to_vec();
        body.push(INDEX_VERSION + 1);
        std::fs::write(&file, zstd::encode_all(&body[..], 3).unwrap()).unwrap();
        assert!(load_index_from(&file).unwrap().is_none());
    }

    #[test]
    fn truncated_file_loads_as_none() {
        let tmp = TempDir::new("truncated");
        let file = index_file_path_in(&tmp.0);
        let paths: Vec<String> = (0..2000).map(|i| p(&["root", &format!("file-{i}.txt")])).collect();
        let src = data_with(&paths.iter().map(|s| (s.as_str(), false)).collect::<Vec<_>>());
        save_index_to(&file, &src).unwrap();
        let full = std::fs::read(&file).unwrap();

        // 圧縮ストリームの途中で切れた
        std::fs::write(&file, &full[..full.len() / 2]).unwrap();
        assert!(load_index_from(&file).unwrap().is_none());

        // zstd としては完結しているが、中身（entries）が途中で終わっている
        let mut raw = Vec::new();
        write_index(&mut raw, &src).unwrap();
        raw.truncate(raw.len() - 7);
        std::fs::write(&file, zstd::encode_all(&raw[..], 3).unwrap()).unwrap();
        assert!(load_index_from(&file).unwrap().is_none());
    }

    // ── IndexData の操作 ───────────────────────────────────────────────

    #[test]
    fn upsert_replaces_and_appends() {
        let mut d = data_with(&[(&p(&["a"]), false), (&p(&["b"]), false)]);
        let mut replaced = entry(&p(&["a"]), false);
        replaced.size = 999;
        d.upsert(replaced);
        assert_eq!(d.entries.len(), 2, "置換で件数が増えた");
        assert_eq!(d.entries[d.path_index[&p(&["a"])]].size, 999);

        d.upsert(entry(&p(&["c"]), false));
        assert_eq!(d.entries.len(), 3);
        assert_eq!(d.entries[d.path_index[&p(&["c"])]].name, "c");
        assert_map_consistent(&d);
    }

    #[test]
    fn remove_path_keeps_map_consistent_after_swap_remove() {
        let paths: Vec<String> = (0..50).map(|i| p(&["r", &format!("f{i}")])).collect();
        let mut d = data_with(&paths.iter().map(|s| (s.as_str(), false)).collect::<Vec<_>>());
        // 先頭・中間・末尾・存在しないもの
        assert!(d.remove_path(&paths[0]));
        assert_map_consistent(&d);
        assert!(d.remove_path(&paths[25]));
        assert_map_consistent(&d);
        let last = d.entries.last().unwrap().path.clone();
        assert!(d.remove_path(&last));
        assert_map_consistent(&d);
        assert!(!d.remove_path(&p(&["r", "nope"])));
        assert!(!d.remove_path(&paths[0]), "二重削除できてしまう");
        assert_eq!(d.entries.len(), 47);
        // 残りを交互に全部消しても常に整合している
        for (i, path) in paths.iter().enumerate() {
            if i % 2 == 1 {
                d.remove_path(path);
                assert_map_consistent(&d);
            }
        }
        assert!(!d.path_index.contains_key(&paths[1]));
    }

    #[test]
    fn remove_prefix_only_removes_children_of_that_dir() {
        let mut d = data_with(&[
            (&p(&["r", "dir"]), true),
            (&p(&["r", "dir", "a.txt"]), false),
            (&p(&["r", "dir", "sub"]), true),
            (&p(&["r", "dir", "sub", "b.txt"]), false),
            (&p(&["r", "dir2"]), true),
            (&p(&["r", "dir2", "c.txt"]), false),
            (&p(&["r", "dir.txt"]), false),
            (&p(&["r", "other"]), false),
        ]);
        let removed = d.remove_prefix(&p(&["r", "dir"]));
        assert_eq!(removed, 3);
        assert_map_consistent(&d);
        assert_eq!(
            paths_of(&d),
            {
                let mut v = vec![
                    p(&["r", "dir"]),
                    p(&["r", "dir.txt"]),
                    p(&["r", "dir2"]),
                    p(&["r", "dir2", "c.txt"]),
                    p(&["r", "other"]),
                ];
                v.sort();
                v
            },
            "dir 自身と dir2 / dir.txt は残ること"
        );
    }

    #[test]
    fn is_under_respects_separator_boundary() {
        assert!(is_under(&p(&["a", "b"]), &p(&["a"])));
        assert!(!is_under(&p(&["a2", "b"]), &p(&["a"])));
        assert!(!is_under(&p(&["a"]), &p(&["a"])));
        let root = sep().to_string();
        assert!(is_under(&p(&["a"]), &root));
    }

    // ── 照合ロジック ───────────────────────────────────────────────────

    #[test]
    fn apply_paths_adds_new_file() {
        let tmp = TempDir::new("apply-add");
        let mut d = data_rooted(&tmp.0);
        let f = tmp.path("hello.TXT");
        std::fs::write(&f, b"12345").unwrap();

        let out = apply_paths(&mut d, std::slice::from_ref(&f));
        assert_eq!(out.upserted, 1);
        assert!(!out.stale);
        let e = &d.entries[d.path_index[f.to_string_lossy().as_ref()]];
        assert_eq!(e.name, "hello.TXT");
        assert_eq!(e.name_lower, "hello.txt");
        assert_eq!(e.extension.as_deref(), Some("TXT"));
        assert_eq!(e.size, 5);
        assert!(!e.is_dir);
        assert!(e.modified.is_some());

        // 同じ path をもう一度照合しても重複しない（置換になる）
        std::fs::write(&f, b"1234567890").unwrap();
        apply_paths(&mut d, std::slice::from_ref(&f));
        assert_eq!(d.entries.len(), 1);
        assert_eq!(d.entries[0].size, 10);
        assert_map_consistent(&d);
    }

    #[test]
    fn apply_paths_removes_deleted_file() {
        let tmp = TempDir::new("apply-rm");
        let mut d = data_rooted(&tmp.0);
        let keep = tmp.path("keep.txt");
        let gone = tmp.path("gone.txt");
        std::fs::write(&keep, b"k").unwrap();
        std::fs::write(&gone, b"g").unwrap();
        apply_paths(&mut d, &[keep.clone(), gone.clone()]);
        assert_eq!(d.entries.len(), 2);

        std::fs::remove_file(&gone).unwrap();
        let out = apply_paths(&mut d, std::slice::from_ref(&gone));
        assert_eq!(out.removed, 1);
        assert!(!has(&d, &gone));
        assert!(has(&d, &keep));
        assert_map_consistent(&d);
    }

    #[test]
    fn apply_paths_enumerates_new_dir_and_removes_deleted_dir_tree() {
        let tmp = TempDir::new("apply-dir");
        let mut d = data_rooted(&tmp.0);
        let dir = tmp.path("proj");
        std::fs::create_dir_all(dir.join("src").join("deep")).unwrap();
        std::fs::write(dir.join("README.md"), b"r").unwrap();
        std::fs::write(dir.join("src").join("main.rs"), b"m").unwrap();
        std::fs::write(dir.join("src").join("deep").join("x.rs"), b"x").unwrap();
        // 前方一致の別ディレクトリ（消えてはいけない）
        let sibling = tmp.path("proj2");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("keep.txt"), b"k").unwrap();

        // ディレクトリ 1 件のイベントで配下も入る（移動で入ってきた場合など）
        apply_paths(&mut d, &[dir.clone(), sibling.clone()]);
        for rel in ["proj", "proj/README.md", "proj/src", "proj/src/main.rs", "proj/src/deep", "proj/src/deep/x.rs", "proj2", "proj2/keep.txt"] {
            let path = tmp.0.join(rel.replace('/', &sep().to_string()));
            assert!(has(&d, &path), "{rel} が入っていない");
        }
        assert_eq!(d.entries.len(), 8);

        std::fs::remove_dir_all(&dir).unwrap();
        let out = apply_paths(&mut d, std::slice::from_ref(&dir));
        assert_eq!(out.removed, 6);
        assert_eq!(
            paths_of(&d),
            vec![sibling.to_string_lossy().into_owned(), sibling.join("keep.txt").to_string_lossy().into_owned()]
        );
        assert_map_consistent(&d);
    }

    #[test]
    fn apply_paths_handles_tree_removal_events_in_any_order() {
        // 子ディレクトリのイベントが親より先に来ても全部消える
        let tmp = TempDir::new("apply-order");
        let mut d = data_rooted(&tmp.0);
        let top = tmp.path("t");
        std::fs::create_dir_all(top.join("a").join("b")).unwrap();
        std::fs::write(top.join("a").join("b").join("f"), b"f").unwrap();
        apply_paths(&mut d, std::slice::from_ref(&top));
        assert_eq!(d.entries.len(), 4);
        std::fs::remove_dir_all(&top).unwrap();
        apply_paths(&mut d, &[top.join("a").join("b"), top.join("a").join("b").join("f"), top.clone(), top.join("a")]);
        assert!(d.entries.is_empty());
        assert_map_consistent(&d);
    }

    #[test]
    fn apply_paths_ignores_excluded_dirs() {
        let tmp = TempDir::new("apply-excl");
        let mut d = data_rooted(&tmp.0);
        let nm = tmp.path("node_modules");
        std::fs::create_dir_all(nm.join("pkg")).unwrap();
        std::fs::write(nm.join("pkg").join("index.js"), b"x").unwrap();
        let git_obj = tmp.path("repo").join(".git").join("objects");
        std::fs::create_dir_all(&git_obj).unwrap();
        std::fs::write(git_obj.join("abc"), b"x").unwrap();
        let ok = tmp.path("repo").join("main.c");
        std::fs::write(&ok, b"x").unwrap();

        let out = apply_paths(
            &mut d,
            &[nm.clone(), nm.join("pkg"), nm.join("pkg").join("index.js"), git_obj.join("abc"), tmp.path("repo").join(".git"), ok.clone()],
        );
        assert_eq!(out.upserted, 1);
        assert_eq!(paths_of(&d), vec![ok.to_string_lossy().into_owned()]);

        // 除外ディレクトリを含む新しいディレクトリを列挙しても中には入らない
        let fresh = tmp.path("fresh");
        std::fs::create_dir_all(fresh.join("target").join("debug")).unwrap();
        std::fs::write(fresh.join("target").join("debug").join("bin"), b"x").unwrap();
        std::fs::write(fresh.join("lib.rs"), b"x").unwrap();
        apply_paths(&mut d, std::slice::from_ref(&fresh));
        assert!(has(&d, &fresh.join("lib.rs")));
        assert!(!has(&d, &fresh.join("target")));
        assert!(!has(&d, &fresh.join("target").join("debug").join("bin")));
    }

    #[test]
    fn apply_paths_ignores_paths_outside_roots_and_the_root_itself() {
        let tmp = TempDir::new("apply-outside");
        let root = tmp.path("root");
        std::fs::create_dir_all(&root).unwrap();
        let outside = tmp.path("outside.txt");
        std::fs::write(&outside, b"x").unwrap();
        let mut d = data_rooted(&root);
        let out = apply_paths(&mut d, &[outside, root.clone()]);
        assert_eq!(out, ApplyOutcome::default());
        assert!(d.entries.is_empty());
    }

    #[test]
    fn burst_over_limit_is_discarded_and_marks_stale() {
        let tmp = TempDir::new("apply-burst");
        let mut d = data_rooted(&tmp.0);
        let files: Vec<PathBuf> = (0..5).map(|i| tmp.path(&format!("f{i}"))).collect();
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        let out = apply_paths_with_limits(&mut d, &files, 4, DIR_ENUM_LIMIT);
        assert!(out.discarded);
        assert!(out.stale);
        assert!(d.stale);
        assert!(d.entries.is_empty(), "破棄したバッチを反映してしまった");

        // 上限以内なら反映され、stale は（再構築まで）立ったまま
        let out = apply_paths_with_limits(&mut d, &files[..4], 4, DIR_ENUM_LIMIT);
        assert!(!out.discarded);
        assert_eq!(d.entries.len(), 4);
        assert!(d.stale);
    }

    #[test]
    fn dir_enumeration_over_limit_marks_stale() {
        let tmp = TempDir::new("apply-dirlimit");
        let mut d = data_rooted(&tmp.0);
        let dir = tmp.path("big");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..10 {
            std::fs::write(dir.join(format!("f{i}")), b"x").unwrap();
        }
        let out = apply_paths_with_limits(&mut d, std::slice::from_ref(&dir), WATCH_BATCH_LIMIT, 3);
        assert!(out.stale);
        assert!(!out.discarded);
        assert!(d.stale);
        // dir 自身 + 上限 3 件
        assert_eq!(d.entries.len(), 4);
        assert_map_consistent(&d);
    }

    // ── 既存ディレクトリは再列挙しない ─────────────────────────────────

    /// build_index と同じ走査・導出で index を作る。
    fn built_index(root: &Path) -> IndexData {
        let (entries, overflow) = enumerate_dir(root, usize::MAX);
        assert!(!overflow);
        let mut d = data_rooted(root);
        d.entries = entries;
        d.rebuild_map();
        d
    }

    #[test]
    fn known_dir_event_does_not_reenumerate_children() {
        let tmp = TempDir::new("known-dir");
        let docs = tmp.path("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("old.txt"), b"o").unwrap();
        let mut d = built_index(&tmp.0);
        assert!(has(&d, &docs) && has(&d, &docs.join("old.txt")));
        assert_eq!(d.entries.len(), 2);

        // 直下にファイルを足し、親ディレクトリの path だけを渡す
        // （Windows が子の変更に対して親の Modified を出したときの状況）
        let added = docs.join("new.txt");
        std::fs::write(&added, b"n").unwrap();
        let out = apply_paths(&mut d, std::slice::from_ref(&docs));
        assert_eq!(out.upserted, 1, "親自身の entry だけ更新されること");
        assert!(!has(&d, &added), "既存ディレクトリの配下を列挙してしまった");
        assert_eq!(d.entries.len(), 2);
        assert!(!d.stale);
        assert_map_consistent(&d);

        // 子ファイル自身の path を渡せば追加される
        let out = apply_paths(&mut d, std::slice::from_ref(&added));
        assert_eq!(out.upserted, 1);
        assert!(has(&d, &added));
        assert_eq!(d.entries.len(), 3);
        assert_map_consistent(&d);
    }

    #[test]
    fn known_dir_event_updates_its_own_entry() {
        let tmp = TempDir::new("known-dir-self");
        let docs = tmp.path("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let mut d = built_index(&tmp.0);
        let i = d.path_index[docs.to_string_lossy().as_ref()];
        d.entries[i].modified = Some(1);
        apply_paths(&mut d, std::slice::from_ref(&docs));
        let i = d.path_index[docs.to_string_lossy().as_ref()];
        assert!(d.entries[i].is_dir);
        assert_ne!(d.entries[i].modified, Some(1), "mtime が更新されていない");
    }

    #[test]
    fn new_dir_in_built_index_is_enumerated() {
        let tmp = TempDir::new("new-dir");
        std::fs::write(tmp.path("a.txt"), b"a").unwrap();
        let mut d = built_index(&tmp.0);
        assert_eq!(d.entries.len(), 1);

        // 新規作成・リネームで入ってきたディレクトリ（index に無い）
        let moved = tmp.path("moved_in");
        std::fs::create_dir_all(moved.join("sub")).unwrap();
        std::fs::write(moved.join("x.txt"), b"x").unwrap();
        std::fs::write(moved.join("sub").join("y.txt"), b"y").unwrap();
        let out = apply_paths(&mut d, std::slice::from_ref(&moved));
        assert_eq!(out.upserted, 4);
        for p in [moved.clone(), moved.join("x.txt"), moved.join("sub"), moved.join("sub").join("y.txt")] {
            assert!(has(&d, &p), "{} が列挙されていない", p.display());
        }
        assert_map_consistent(&d);
    }

    #[test]
    fn path_that_was_a_file_and_became_a_dir_is_enumerated() {
        let tmp = TempDir::new("file-to-dir");
        let p = tmp.path("thing");
        std::fs::write(&p, b"f").unwrap();
        let mut d = built_index(&tmp.0);
        std::fs::remove_file(&p).unwrap();
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("inner.txt"), b"i").unwrap();
        apply_paths(&mut d, std::slice::from_ref(&p));
        assert!(d.entries[d.path_index[p.to_string_lossy().as_ref()]].is_dir);
        assert!(has(&d, &p.join("inner.txt")));
    }

    // ── バッチ判定 ─────────────────────────────────────────────────────

    #[test]
    fn batch_ready_after_quiet_period() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        // 最後のイベントから 500ms 未満は待つ
        assert!(!batch_ready(t0, t0, t0));
        assert!(!batch_ready(t0, t0, t0 + ms(499)));
        // 500ms 静穏で確定
        assert!(batch_ready(t0, t0, t0 + ms(500)));
        // イベントが続いていれば（最後から 500ms 未満）まだ待つ
        assert!(!batch_ready(t0, t0 + ms(1000), t0 + ms(1400)));
        assert!(batch_ready(t0, t0 + ms(1000), t0 + ms(1500)));
    }

    #[test]
    fn batch_ready_after_max_wait_even_without_quiet() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        // 100ms ごとにイベントが来続けても、最初から 3 秒で確定する
        assert!(!batch_ready(t0, t0 + ms(2900), t0 + ms(2999)));
        assert!(batch_ready(t0, t0 + ms(2950), t0 + ms(3000)));
        assert!(batch_ready(t0, t0 + ms(5000), t0 + ms(5001)));
    }

    #[test]
    fn next_wait_is_capped_by_remaining_max_wait() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(next_wait(None, t0), WATCH_QUIET);
        assert_eq!(next_wait(Some(t0), t0), WATCH_QUIET);
        assert_eq!(next_wait(Some(t0), t0 + ms(2800)), ms(200));
        assert_eq!(next_wait(Some(t0), t0 + ms(3500)), Duration::ZERO);
    }

    #[test]
    fn search_entries_and_match_case_insensitive_dirs_only_and_max() {
        let d = data_with(&[
            ("/r/Report_2024.txt", false),
            ("/r/report-final", true),
            ("/r/notes.txt", false),
            ("/r/final_REPORT.md", false),
        ]);
        let names = |h: Vec<IndexHit>| -> Vec<String> { h.into_iter().map(|x| x.name).collect() };
        // AND・大小無視
        assert_eq!(
            names(search_entries(&d, "REPORT final", 10, false)),
            vec!["report-final", "final_REPORT.md"]
        );
        // 部分一致
        assert_eq!(names(search_entries(&d, "ort_20", 10, false)), vec!["Report_2024.txt"]);
        // dirs_only
        assert_eq!(names(search_entries(&d, "report", 10, true)), vec!["report-final"]);
        // max
        assert_eq!(search_entries(&d, "report", 2, false).len(), 2);
        // 空クエリ
        assert!(search_entries(&d, "   ", 10, false).is_empty());
    }
}
