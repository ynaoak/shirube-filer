//! モデルの再開可能ダウンロード。`<id>.gguf.part` に追記し、SHA-256 検証後に `<id>.gguf` へ rename する。

use super::catalog::{find, model_file, part_file, ModelInfo};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// キャンセルで中断したときの `Err` 文言（`.part` は残り、次回再開できる）。
pub const CANCELLED: &str = "cancelled";
/// ダウンロードに必要な空き容量の余裕分（残りサイズに加える）。
const DISK_MARGIN: u64 = 1 << 30;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);
/// 無通信がこの時間続いたら失敗にする（`.part` は残る）。
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// データ待ちの間にキャンセルを確かめる間隔。
const CANCEL_TICK: Duration = Duration::from_millis(200);

/// ダウンロードの段階。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DownloadPhase {
    Downloading,
    /// 取得し終えて SHA-256 を確かめている（数十 GB だと数十秒かかる）。
    Verifying,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub id: String,
    pub downloaded: u64,
    pub total: u64,
    pub phase: DownloadPhase,
}

pub fn download_model(
    models_dir: &Path,
    info: &ModelInfo,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DownloadProgress),
) -> Result<PathBuf, String> {
    download_inner(models_dir, info, cancel, on_progress, DISK_MARGIN)
}

/// `.gguf` と `.part` を消す。カタログ外 id は Err。
pub fn delete_model(models_dir: &Path, id: &str) -> Result<(), String> {
    let info = find(id).ok_or_else(|| format!("unknown model: {id}"))?;
    for p in [model_file(models_dir, info.id), part_file(models_dir, info.id)] {
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn client() -> Result<reqwest::Client, String> {
    // 全体タイムアウトは付けない（数十 GB を流すため）。無通信は read ごとの timeout で検出する。
    // プロキシは reqwest 既定（環境変数 / システム設定）に従う。
    reqwest::Client::builder()
        .connect_timeout(crate::http_client::CONNECT_TIMEOUT)
        .user_agent(concat!("shirube-filer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// 保存先を含むディスク（マウントポイントが最長一致）の空き容量。判定できなければ None。
pub(super) fn free_space(dir: &Path) -> Option<u64> {
    let dir = disk_lookup_path(std::fs::canonicalize(dir).ok()?);
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let mounts: Vec<(&Path, u64)> = disks.list().iter().map(|d| (d.mount_point(), d.available_space())).collect();
    pick_disk(&dir, &mounts)
}

/// マウントポイントと突き合わせる形にする。Windows の canonicalize は `\\?\C:\…` を返すが、
/// マウントポイントは `C:\` なので、拡張長パス表記を外さないとどれにも一致しない。
fn disk_lookup_path(canonical: PathBuf) -> PathBuf {
    crate::organize::settings::simplify_verbatim(canonical)
}

/// `dir` を含むマウントポイント（最長一致）の空き容量。
fn pick_disk(dir: &Path, mounts: &[(&Path, u64)]) -> Option<u64> {
    mounts
        .iter()
        .filter(|(m, _)| dir.starts_with(m))
        .max_by_key(|(m, _)| m.as_os_str().len())
        .map(|&(_, free)| free)
}

fn download_inner(
    models_dir: &Path,
    info: &ModelInfo,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DownloadProgress),
    disk_margin: u64,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(models_dir).map_err(|e| e.to_string())?;
    let final_path = model_file(models_dir, info.id);
    if final_path.is_file() {
        return Ok(final_path);
    }
    let part = part_file(models_dir, info.id);
    let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if have > info.size {
        let _ = std::fs::remove_file(&part);
        have = 0;
    }

    let need = info.size - have + disk_margin;
    if let Some(free) = free_space(models_dir) {
        if free < need {
            return Err(format!(
                "not enough disk space: {} MB free, {} MB needed",
                free / 1_000_000,
                need / 1_000_000
            ));
        }
    }

    if have < info.size {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(fetch(info, &part, have, cancel, on_progress))?;
    }

    let len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if len != info.size {
        return Err(format!("incomplete download: {len} of {} bytes", info.size));
    }
    on_progress(DownloadProgress {
        id: info.id.into(),
        downloaded: len,
        total: info.size,
        phase: DownloadPhase::Verifying,
    });
    let digest = sha256_file(&part, cancel)?;
    if !digest.eq_ignore_ascii_case(info.sha256) {
        let _ = std::fs::remove_file(&part);
        return Err(format!("checksum mismatch (expected {}, got {digest})", info.sha256));
    }
    std::fs::rename(&part, &final_path).map_err(|e| e.to_string())?;
    Ok(final_path)
}

/// `.part` を `start` バイト目から続けて取得する。サーバーが Range を無視（200）したら最初からやり直す。
/// 206 でも Content-Range の開始位置が `start` と違えば、続きとして書けないので最初から取り直す。
async fn fetch(
    info: &ModelInfo,
    part: &Path,
    start: u64,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DownloadProgress),
) -> Result<(), String> {
    let client = client()?;
    let mut start = start;
    let mut resp = send(&client, info, start, cancel).await?;
    if start > 0 && resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        // .part が不整合（サーバー側のファイルが変わった等）。捨てて最初から。
        let _ = std::fs::remove_file(part);
        start = 0;
        resp = send(&client, info, 0, cancel).await?;
    }
    if start > 0
        && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
        && content_range_start(resp.headers()) != Some(start)
    {
        drop(resp);
        let _ = std::fs::remove_file(part);
        start = 0;
        resp = send(&client, info, 0, cancel).await?;
    }
    let status = resp.status();
    let resumed = status == reqwest::StatusCode::PARTIAL_CONTENT;
    if !(resumed || status == reqwest::StatusCode::OK) {
        return Err(format!("download failed: HTTP {status}"));
    }
    let mut file = if resumed && start > 0 {
        let mut f = std::fs::OpenOptions::new().write(true).open(part).map_err(|e| e.to_string())?;
        f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
        f
    } else {
        start = 0;
        std::fs::File::create(part).map_err(|e| e.to_string())?
    };

    let mut downloaded = start;
    let report = |downloaded: u64| {
        on_progress(DownloadProgress {
            id: info.id.into(),
            downloaded,
            total: info.size,
            phase: DownloadPhase::Downloading,
        })
    };
    report(downloaded);
    let mut last_report = Instant::now();
    let mut last_pct = downloaded * 100 / info.size;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let chunk = wait_data(resp.chunk(), cancel).await?;
        let Some(chunk) = chunk else { break };
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        downloaded += chunk.len() as u64;
        let pct = downloaded * 100 / info.size;
        if pct > last_pct || last_report.elapsed() >= PROGRESS_INTERVAL {
            last_pct = pct;
            last_report = Instant::now();
            report(downloaded);
        }
        if downloaded > info.size {
            break; // 想定より大きい。検証で不一致として扱う
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    report(downloaded);
    Ok(())
}

/// 次のデータを待つ。待っている間も [`CANCEL_TICK`] ごとにキャンセルを確かめ、
/// [`STALL_TIMEOUT`] の間何も来なければ失敗にする。
async fn wait_data<T>(
    fut: impl std::future::Future<Output = reqwest::Result<T>>,
    cancel: &AtomicBool,
) -> Result<T, String> {
    let deadline = Instant::now() + STALL_TIMEOUT;
    let mut chunk = std::pin::pin!(fut);
    loop {
        if let Ok(r) = tokio::time::timeout(CANCEL_TICK, &mut chunk).await {
            return r.map_err(|e| format!("download failed: {e}"));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        if Instant::now() >= deadline {
            return Err("download stalled (no data for 60 seconds)".to_string());
        }
    }
}

/// `Content-Range: bytes START-END/TOTAL` の START。
fn content_range_start(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let v = headers.get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    let range = v.trim().strip_prefix("bytes")?.trim_start();
    range.split('-').next()?.trim().parse().ok()
}

/// 要求を送り、応答ヘッダーを待つ。待つ間もキャンセルと無通信の上限を確かめる（[`wait_data`]）。
async fn send(
    client: &reqwest::Client,
    info: &ModelInfo,
    start: u64,
    cancel: &AtomicBool,
) -> Result<reqwest::Response, String> {
    let mut req = client.get(info.url);
    if start > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={start}-"));
    }
    wait_data(req.send(), cancel).await
}

fn sha256_file(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    struct TestServer {
        url: String,
        ranges: Arc<Mutex<Vec<Option<String>>>>,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        /// Range（bytes=N-）に 206 で続きを返す。
        Range,
        /// Range を無視して常に 200 で全体を返す。
        NoRange,
        /// Range には 206 で応えるが、続きではなく先頭から返す（Content-Range も 0 から）。
        WrongRange,
        /// ヘッダーと先頭 64KB だけ送って止まる。
        Stall,
        /// 要求を読んだあと何も返さない（ヘッダー待ちで止まる）。
        NoHeaders,
    }

    /// 本体 `data` を返すローカル HTTP サーバー。`support_range` なら Range（bytes=N-）に 206 で応え、
    /// そうでなければ Range を無視して常に 200 で全体を返す。
    fn serve(data: Vec<u8>, support_range: bool) -> TestServer {
        serve_with(data, if support_range { Mode::Range } else { Mode::NoRange })
    }

    fn serve_with(data: Vec<u8>, mode: Mode) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/m.gguf", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let seen = ranges.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut range = None;
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("range:") {
                        range = Some(v.trim().to_string());
                    }
                }
                seen.lock().unwrap().push(range.clone());
                if mode == Mode::NoHeaders {
                    std::thread::sleep(Duration::from_secs(30));
                    continue;
                }
                let start = match (&range, mode) {
                    (Some(r), Mode::Range) => r.trim_start_matches("bytes=").trim_end_matches('-').parse::<usize>().unwrap(),
                    _ => 0,
                };
                let body = &data[start..];
                let head = if start > 0 || (mode == Mode::WrongRange && range.is_some()) {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\nConnection: close\r\n\r\n",
                        body.len(),
                        data.len() - 1,
                        data.len()
                    )
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                };
                let _ = stream.write_all(head.as_bytes());
                if mode == Mode::Stall {
                    let _ = stream.write_all(&body[..65536]);
                    let _ = stream.flush();
                    std::thread::sleep(Duration::from_secs(30));
                    continue;
                }
                for c in body.chunks(8192) {
                    if stream.write_all(c).is_err() {
                        break;
                    }
                }
            }
        });
        TestServer { url, ranges }
    }

    fn sha_hex(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn info(server: &TestServer, data: &[u8], sha: &str) -> ModelInfo {
        ModelInfo {
            id: "t-model",
            name: "t",
            url: Box::leak(server.url.clone().into_boxed_str()),
            size: data.len() as u64,
            sha256: Box::leak(sha.to_string().into_boxed_str()),
            min_ram_gb: 1,
            license: "x",
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("shirube-dl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn payload() -> Vec<u8> {
        (0..1_000_000u32).map(|i| (i % 251) as u8).collect()
    }

    /// 25% を超えたらキャンセルして .part を残す。
    fn cancel_midway(dir: &Path, info: &ModelInfo) -> u64 {
        let cancel = AtomicBool::new(false);
        let r = download_inner(dir, info, &cancel, &|p| {
            if p.downloaded * 4 >= p.total {
                cancel.store(true, Ordering::Relaxed);
            }
        }, 0);
        assert_eq!(r.unwrap_err(), CANCELLED);
        let part = std::fs::metadata(part_file(dir, info.id)).unwrap().len();
        assert!(part > 0 && part < info.size, "part={part}");
        part
    }

    #[test]
    fn cancel_then_resume_with_range() {
        let data = payload();
        let srv = serve(data.clone(), true);
        let info = info(&srv, &data, &sha_hex(&data));
        let dir = tmp("resume");
        let part = cancel_midway(&dir, &info);

        let last = Mutex::new(None);
        let path = download_inner(&dir, &info, &AtomicBool::new(false), &|p| *last.lock().unwrap() = Some(p), 0).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(!part_file(&dir, info.id).exists());
        let ranges = srv.ranges.lock().unwrap();
        assert_eq!(ranges.last().unwrap().as_deref(), Some(format!("bytes={part}-").as_str()));
        let p = last.lock().unwrap().clone().unwrap();
        assert_eq!((p.downloaded, p.total), (info.size, info.size));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verifying_phase_is_reported_before_the_checksum() {
        let data = payload();
        let srv = serve(data.clone(), true);
        let info = info(&srv, &data, &sha_hex(&data));
        let dir = tmp("verify");
        let events = Mutex::new(Vec::new());
        download_inner(&dir, &info, &AtomicBool::new(false), &|p| events.lock().unwrap().push(p), 0).unwrap();
        let events = events.into_inner().unwrap();
        let last = events.last().unwrap();
        assert_eq!(last.phase, DownloadPhase::Verifying);
        assert_eq!((last.downloaded, last.total), (info.size, info.size));
        assert!(events[..events.len() - 1].iter().all(|p| p.phase == DownloadPhase::Downloading));
        assert_eq!(serde_json::to_value(last).unwrap()["phase"], "verifying");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_response_from_the_wrong_offset_restarts_from_zero() {
        let data = payload();
        let srv = serve_with(data.clone(), Mode::WrongRange);
        let info = info(&srv, &data, &sha_hex(&data));
        let dir = tmp("wrongrange");
        // 途中まで正しい .part を置く
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(part_file(&dir, info.id), &data[..300_000]).unwrap();
        let path = download_inner(&dir, &info, &AtomicBool::new(false), &|_| {}, 0).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        let ranges = srv.ranges.lock().unwrap();
        assert_eq!(*ranges, vec![Some("bytes=300000-".to_string()), None]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_is_noticed_while_waiting_for_data() {
        let data = payload();
        let srv = serve_with(data.clone(), Mode::Stall);
        let info = info(&srv, &data, &sha_hex(&data));
        let dir = tmp("stall");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            flag.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let err = download_inner(&dir, &info, &cancel, &|_| {}, 0).unwrap_err();
        assert_eq!(err, CANCELLED);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        setter.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_is_noticed_while_waiting_for_the_response_headers() {
        let data = payload();
        let srv = serve_with(data.clone(), Mode::NoHeaders);
        let info = info(&srv, &data, &sha_hex(&data));
        let dir = tmp("noheaders");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            flag.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let err = download_inner(&dir, &info, &cancel, &|_| {}, 0).unwrap_err();
        assert_eq!(err, CANCELLED);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        setter.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_lookup_strips_the_verbatim_prefix() {
        let f = |s: &str| disk_lookup_path(PathBuf::from(s)).to_string_lossy().into_owned();
        assert_eq!(f(r"\\?\C:\Users\a\models"), r"C:\Users\a\models");
        assert_eq!(f(r"\\?\UNC\srv\share\models"), r"\\srv\share\models");
        assert_eq!(f("/home/a/models"), "/home/a/models");
    }

    #[test]
    fn disk_is_the_longest_matching_mount_point() {
        let mounts = [(Path::new("/"), 1), (Path::new("/home"), 2), (Path::new("/home2"), 3)];
        assert_eq!(pick_disk(Path::new("/home/a/models"), &mounts), Some(2));
        assert_eq!(pick_disk(Path::new("/var/x"), &mounts), Some(1));
        assert_eq!(pick_disk(Path::new("/var/x"), &mounts[1..]), None);
    }

    #[test]
    fn server_ignoring_range_restarts_from_zero() {
        let data = payload();
        let srv = serve(data.clone(), false);
        let info = info(&srv, &data, &sha_hex(&data));
        let dir = tmp("norange");
        cancel_midway(&dir, &info);
        let path = download_inner(&dir, &info, &AtomicBool::new(false), &|_| {}, 0).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(srv.ranges.lock().unwrap().last().unwrap().is_some()); // Range は送ったが 200 で全体が来た
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checksum_mismatch_removes_part() {
        let data = payload();
        let srv = serve(data.clone(), true);
        let info = info(&srv, &data, &"0".repeat(64));
        let dir = tmp("badsha");
        let err = download_inner(&dir, &info, &AtomicBool::new(false), &|_| {}, 0).unwrap_err();
        assert!(err.contains("checksum mismatch"), "{err}");
        assert!(!part_file(&dir, info.id).exists());
        assert!(!model_file(&dir, info.id).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn insufficient_disk_space_is_rejected_before_download() {
        let data = payload();
        let srv = serve(data.clone(), true);
        let info = info(&srv, &data, &sha_hex(&data));
        let dir = tmp("disk");
        let err = download_inner(&dir, &info, &AtomicBool::new(false), &|_| {}, u64::MAX / 2).unwrap_err();
        assert!(err.contains("not enough disk space"), "{err}");
        assert!(srv.ranges.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_both_files_and_rejects_unknown() {
        let dir = tmp("del");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(model_file(&dir, "gpt-oss-20b"), b"x").unwrap();
        std::fs::write(part_file(&dir, "gpt-oss-20b"), b"y").unwrap();
        delete_model(&dir, "gpt-oss-20b").unwrap();
        assert!(!model_file(&dir, "gpt-oss-20b").exists() && !part_file(&dir, "gpt-oss-20b").exists());
        delete_model(&dir, "gpt-oss-20b").unwrap(); // 無くても Ok
        assert!(delete_model(&dir, "../x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
