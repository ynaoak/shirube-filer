//! 画像サムネイルの生成とディスクキャッシュ。
//!
//! グリッド表示でフル解像度の画像を WebView に直接読ませると重いため、Rust 側で
//! 長辺 `THUMB_MAX_EDGE` px に縮小した画像を生成し、`cache_dir()/thumbnails/` に保存する。
//! フロントは `get_thumbnail` が返したキャッシュファイルのパスを `convertFileSrc` で表示する。
//!
//! キャッシュ配置: `cache_dir()/thumbnails/<hex[0..2]>/<hex>.<jpg|png>`
//! （`hex` = `cache_key()`。元ファイルのパス・mtime・サイズが変われば別キーになるので、
//! 古いサムネイルを無効化する処理は持たない。容量は `clear_thumbnail_cache` で回収する）。

use crate::config::cache_dir;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{DynamicImage, ExtendedColorType, ImageEncoder, ImageFormat, ImageReader};
use sha2::{Digest, Sha256};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

/// サムネイルの長辺（px）。128px タイル × HiDPI 2x をカバーする。
pub const THUMB_MAX_EDGE: u32 = 256;
/// これを超えるサイズの元ファイルはサムネイルを作らない（デコードで巨大メモリを使わせない）。
pub const THUMB_MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// ヘッダから読んだ寸法の積がこれを超える画像はデコードしない。
pub const THUMB_MAX_SOURCE_PIXELS: u64 = 80_000_000;
/// JPEG 出力の品質。
pub const JPEG_QUALITY: u8 = 85;

/// サムネイル対象の拡張子（小文字）。フロント側も同じ集合で判定する。
/// svg / avif は対象外（フロントが従来どおり直接表示する）。
const SUPPORTED_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tiff", "tif", "ico",
];

/// キャッシュファイルの拡張子候補（出力形式は JPEG か PNG のどちらか）。
const CACHE_EXTENSIONS: &[&str] = &["jpg", "png"];

/// サムネイルキャッシュのルート（`cache_dir()/thumbnails`）。
fn thumbnails_dir() -> PathBuf {
    cache_dir().join("thumbnails")
}

/// 拡張子がサムネイル対象か（大文字小文字は区別しない）。
fn is_supported_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let e = e.to_ascii_lowercase();
            SUPPORTED_EXTENSIONS.contains(&e.as_str())
        })
        .unwrap_or(false)
}

/// キャッシュキー: `sha256(パス文字列 + "\0" + mtime秒 + "\0" + len)` の hex。
/// mtime が UNIX エポックより前なら負の秒数を使う。
fn cache_key(path: &Path, mtime: SystemTime, len: u64) -> String {
    let secs: i64 = match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    hasher.update(secs.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(len.to_string().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// キーに対応するキャッシュファイルの拡張子抜きのパス（`<root>/<hex[0..2]>/<hex>`）。
/// 実ファイルはこれに `.jpg` か `.png` が付く。
fn cache_stem(root: &Path, key: &str) -> PathBuf {
    root.join(&key[..2]).join(key)
}

/// 既存のキャッシュファイルを探す。出力形式は元画像に対して決定的なので実際には
/// どちらか一方しか存在しないが、安全側に倒して両方の候補を stat する。
fn find_cached(root: &Path, key: &str) -> Option<PathBuf> {
    let stem = cache_stem(root, key);
    CACHE_EXTENSIONS
        .iter()
        .map(|ext| stem.with_extension(ext))
        .find(|p| p.is_file())
}

/// ヘッダから読んだ寸法がデコードを許す範囲内か。
fn check_pixel_limit(width: u32, height: u32) -> Result<(), String> {
    let pixels = width as u64 * height as u64;
    if pixels > THUMB_MAX_SOURCE_PIXELS {
        return Err(format!(
            "image too large: {width}x{height} ({pixels} pixels > {THUMB_MAX_SOURCE_PIXELS})"
        ));
    }
    Ok(())
}

/// EXIF の Orientation（1〜8）を画像に適用して正立させる。範囲外の値は 1（そのまま）扱い。
///
/// | 値 | 意味（保存画像 → 正立）       | 変換                 |
/// |----|-------------------------------|----------------------|
/// | 1  | そのまま                      | なし                 |
/// | 2  | 左右反転                      | fliph                |
/// | 3  | 180° 回転                     | rotate180            |
/// | 4  | 上下反転                      | flipv                |
/// | 5  | 転置（左上-右下の対角で反転） | rotate90 → fliph     |
/// | 6  | 時計回り 90°                  | rotate90             |
/// | 7  | 反転置（右上-左下の対角）     | rotate270 → fliph    |
/// | 8  | 反時計回り 90°                | rotate270            |
fn apply_orientation(img: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

/// EXIF の Orientation タグを読む。jpeg / tiff / webp のみ対象で、それ以外の形式や
/// 読めない場合は 1（そのまま）を返す。
fn read_orientation(src: &Path, format: Option<ImageFormat>) -> u32 {
    if !matches!(
        format,
        Some(ImageFormat::Jpeg | ImageFormat::Tiff | ImageFormat::WebP)
    ) {
        return 1;
    }
    let Ok(file) = std::fs::File::open(src) else {
        return 1;
    };
    let mut reader = std::io::BufReader::new(file);
    exif::Reader::new()
        .read_from_container(&mut reader)
        .ok()
        .and_then(|ex| {
            ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                .and_then(|f| f.value.get_uint(0))
        })
        .filter(|v| (1..=8).contains(v))
        .unwrap_or(1)
}

/// 同じディレクトリ内の一時ファイル名（`<name>.tmp-<pid>-<rand>`）。
fn temp_path_for(out: &Path) -> PathBuf {
    let mut rand = [0u8; 8];
    if getrandom::getrandom(&mut rand).is_err() {
        // OS 乱数が取れない環境でも衝突しにくい値にする（pid と組み合わせるので十分）。
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        rand = nanos.to_le_bytes();
    }
    let rand_hex: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    out.with_file_name(format!(
        "{name}.tmp-{}-{rand_hex}",
        std::process::id()
    ))
}

/// `src` からサムネイルを生成して保存する。
///
/// `out` は拡張子抜きのキャッシュパス（`cache_stem()`）。出力形式は画像の内容で決まり
/// （アルファあり → PNG、なし → JPEG）、実ファイルは `out.jpg` か `out.png` になる。
/// 書き込みは同じディレクトリの一時ファイルに書いてから rename するアトミック方式で、
/// 同じキーを並行生成しても壊れたファイルは残らない。
fn generate(src: &Path, out: &Path) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", src.display());

    // 1. 寸法だけ先に読み、巨大画像はデコード前に弾く。
    let probe = ImageReader::open(src)
        .map_err(|e| err(&e))?
        .with_guessed_format()
        .map_err(|e| err(&e))?;
    let format = probe.format();
    let (w, h) = probe.into_dimensions().map_err(|e| err(&e))?;
    check_pixel_limit(w, h)?;

    let img = ImageReader::open(src)
        .map_err(|e| err(&e))?
        .with_guessed_format()
        .map_err(|e| err(&e))?
        .decode()
        .map_err(|e| err(&e))?;

    // 2〜3. 縮小と EXIF orientation の適用。
    // 縮小の枠は正方形（THUMB_MAX_EDGE × THUMB_MAX_EDGE）なので、回転・反転と縮小は
    // どちらを先にしても結果の寸法は同じ。フル解像度で回転すると元画像と同サイズの
    // バッファがもう 1 枚必要になるため、縮小してから回転してピークメモリを抑える。
    // 長辺が既に THUMB_MAX_EDGE 以下なら拡大せずそのまま使う。
    let img = if img.width() > THUMB_MAX_EDGE || img.height() > THUMB_MAX_EDGE {
        img.thumbnail(THUMB_MAX_EDGE, THUMB_MAX_EDGE)
    } else {
        img
    };
    let img = apply_orientation(img, read_orientation(src, format));

    // 4. 出力形式: アルファあり → PNG、なし → JPEG。
    let has_alpha = img.color().has_alpha();
    let final_path = out.with_extension(if has_alpha { "png" } else { "jpg" });
    if let Some(dir) = final_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }

    // 5. 一時ファイルに書いてから rename。
    let tmp = temp_path_for(&final_path);
    let written = (|| -> Result<(), String> {
        let file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut writer = BufWriter::new(file);
        if has_alpha {
            // 16bit / float の RGBA も含めて 8bit RGBA に正規化する（PNG エンコーダは float 非対応）。
            let rgba = img.to_rgba8();
            PngEncoder::new(&mut writer)
                .write_image(rgba.as_raw(), rgba.width(), rgba.height(), ExtendedColorType::Rgba8)
                .map_err(|e| e.to_string())?;
        } else {
            let rgb = img.to_rgb8();
            JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY)
                .encode_image(&rgb)
                .map_err(|e| e.to_string())?;
        }
        writer.flush().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", final_path.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, &final_path) {
        let _ = std::fs::remove_file(&tmp);
        // 並行生成した側が先に rename 済みで、かつ置き換えに失敗した場合（Windows で
        // 相手のファイルが読み取り中など）は、既にある方を正として成功扱いにする。
        if final_path.is_file() {
            return Ok(());
        }
        return Err(format!("{}: {e}", final_path.display()));
    }
    Ok(())
}

/// 同時生成数を制限するセマフォ（permits = 論理 CPU 数、最低 2・最大 8）。
/// フォルダに画像が数百枚あってもデコードが一斉に走らないようにする。
fn generation_semaphore() -> &'static Semaphore {
    static SEMAPHORE: OnceLock<Semaphore> = OnceLock::new();
    SEMAPHORE.get_or_init(|| {
        let permits = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(2, 8);
        Semaphore::new(permits)
    })
}

/// `get_thumbnail` の中核（キャッシュルートを引数で受け取る。テストから直接呼ぶ）。
async fn get_thumbnail_in(root: &Path, path: &str) -> Result<PathBuf, String> {
    if crate::archive_commands::is_archive_path(path) || crate::mtp_commands::is_mtp_path(path) {
        return Err("thumbnails are not supported for virtual paths".into());
    }
    let src = PathBuf::from(path);
    if !src.is_absolute() {
        return Err(format!("not an absolute path: {path}"));
    }
    if !is_supported_extension(&src) {
        return Err(format!("unsupported image type: {path}"));
    }

    let meta = std::fs::metadata(&src).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("not a file: {path}"));
    }
    let len = meta.len();
    if len > THUMB_MAX_SOURCE_BYTES {
        return Err(format!(
            "file too large for thumbnail: {len} bytes > {THUMB_MAX_SOURCE_BYTES}"
        ));
    }
    let mtime = meta.modified().map_err(|e| format!("{path}: {e}"))?;
    let key = cache_key(&src, mtime, len);

    // キャッシュがあれば生成待ちせずに即返す。
    if let Some(hit) = find_cached(root, &key) {
        return Ok(hit);
    }

    let _permit = generation_semaphore()
        .acquire()
        .await
        .map_err(|e| e.to_string())?;
    // permit 待ちの間に同じキーが別リクエストで生成されていれば、それを使う。
    if let Some(hit) = find_cached(root, &key) {
        return Ok(hit);
    }

    let stem = cache_stem(root, &key);
    tokio::task::spawn_blocking(move || generate(&src, &stem))
        .await
        .map_err(|e| e.to_string())??;

    find_cached(root, &key).ok_or_else(|| "thumbnail was not written".to_string())
}

/// 画像のサムネイルを（必要なら生成して）返す。戻り値はキャッシュファイルの絶対パス。
/// 仮想パス（archive:// / mtp://）・相対パス・非対象拡張子・サイズ超過・生成失敗は Err。
#[tauri::command]
pub async fn get_thumbnail(path: String) -> Result<String, String> {
    let out = get_thumbnail_in(&thumbnails_dir(), &path).await?;
    Ok(out.to_string_lossy().into_owned())
}

/// ディレクトリ配下のファイルサイズの合計（シンボリックリンクはたどらない）。
fn dir_size(dir: &Path) -> std::io::Result<u64> {
    let entries = match std::fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut total = 0u64;
    for entry in entries {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_dir() {
            total += dir_size(&entry.path())?;
        } else if ft.is_file() {
            // 生成中の一時ファイルが途中で rename / 削除されることがあるので、消えていたら無視する。
            match entry.metadata() {
                Ok(m) => total += m.len(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(total)
}

/// キャッシュディレクトリを空にする（ディレクトリ自体は作り直す）。
fn clear_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::create_dir_all(dir)
}

/// サムネイルキャッシュの合計バイト数。
#[tauri::command(async)]
pub fn get_thumbnail_cache_size() -> Result<u64, String> {
    dir_size(&thumbnails_dir()).map_err(|e| e.to_string())
}

/// サムネイルキャッシュをすべて削除する。
#[tauri::command(async)]
pub fn clear_thumbnail_cache() -> Result<(), String> {
    clear_dir(&thumbnails_dir()).map_err(|e| e.to_string())
}

/// サムネイルキャッシュを asset プロトコルで読めるようにする（setup から呼ぶ）。
///
/// tauri.conf.json の assetProtocol scope は `**` だが、Unix では
/// `require_literal_leading_dot` が既定で有効なため `**` は `.cache` のような
/// ドット始まりのディレクトリにマッチしない（Linux の既定キャッシュ `~/.cache/...`
/// が表示できない）。キャッシュディレクトリを明示的に許可しておく。
pub fn allow_cache_in_asset_scope(app: &tauri::AppHandle) {
    use tauri::Manager;
    let dir = thumbnails_dir();
    let _ = std::fs::create_dir_all(&dir);
    // scope の判定は canonicalize 後のパスで行われるので、許可する側も揃えておく。
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    let _ = app.asset_protocol_scope().allow_directory(&dir, true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("shirube-thumb-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).expect("create temp dir");
            TempDir(base)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tauri::async_runtime::block_on(f)
    }

    const RED: Rgb<u8> = Rgb([255, 0, 0]);
    const BLUE: Rgb<u8> = Rgb([0, 0, 255]);

    /// 2x1（左: 赤、右: 青）。
    fn red_blue() -> DynamicImage {
        let mut img = RgbImage::new(2, 1);
        img.put_pixel(0, 0, RED);
        img.put_pixel(1, 0, BLUE);
        DynamicImage::ImageRgb8(img)
    }

    fn px(img: &DynamicImage, x: u32, y: u32) -> Rgb<u8> {
        img.to_rgb8().get_pixel(x, y).to_owned()
    }

    fn write_rgb_png(path: &Path, w: u32, h: u32) {
        RgbImage::from_pixel(w, h, Rgb([10, 200, 30]))
            .save_with_format(path, ImageFormat::Png)
            .unwrap();
    }

    fn write_rgba_png(path: &Path, w: u32, h: u32) {
        RgbaImage::from_pixel(w, h, Rgba([10, 200, 30, 128]))
            .save_with_format(path, ImageFormat::Png)
            .unwrap();
    }

    // ── cache_key ──────────────────────────────────────────────

    #[test]
    fn cache_key_is_stable_and_sensitive_to_each_input() {
        let p = Path::new("/photos/a.jpg");
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let k = cache_key(p, t, 1234);
        assert_eq!(k, cache_key(p, t, 1234));
        assert_eq!(k.len(), 64);
        assert!(k.chars().all(|c| c.is_ascii_hexdigit()));

        assert_ne!(k, cache_key(p, t + Duration::from_secs(1), 1234));
        assert_ne!(k, cache_key(p, t, 1235));
        assert_ne!(k, cache_key(Path::new("/photos/b.jpg"), t, 1234));
    }

    #[test]
    fn cache_layout_uses_two_level_fanout() {
        let root = Path::new("/cache/thumbnails");
        let key = "abcdef0123";
        assert_eq!(cache_stem(root, key), root.join("ab").join("abcdef0123"));
    }

    // ── apply_orientation ──────────────────────────────────────

    #[test]
    fn orientation_1_is_identity() {
        let o = apply_orientation(red_blue(), 1);
        assert_eq!((o.width(), o.height()), (2, 1));
        assert_eq!(px(&o, 0, 0), RED);
        assert_eq!(px(&o, 1, 0), BLUE);
    }

    #[test]
    fn orientation_2_flips_horizontally() {
        let o = apply_orientation(red_blue(), 2);
        assert_eq!((o.width(), o.height()), (2, 1));
        assert_eq!(px(&o, 0, 0), BLUE);
        assert_eq!(px(&o, 1, 0), RED);
    }

    #[test]
    fn orientation_3_rotates_180() {
        let o = apply_orientation(red_blue(), 3);
        assert_eq!((o.width(), o.height()), (2, 1));
        assert_eq!(px(&o, 0, 0), BLUE);
        assert_eq!(px(&o, 1, 0), RED);
    }

    #[test]
    fn orientation_4_flips_vertically() {
        // 高さ 1 なので上下反転しても見た目は変わらない。
        let o = apply_orientation(red_blue(), 4);
        assert_eq!((o.width(), o.height()), (2, 1));
        assert_eq!(px(&o, 0, 0), RED);
        assert_eq!(px(&o, 1, 0), BLUE);
    }

    #[test]
    fn orientation_5_transposes() {
        let o = apply_orientation(red_blue(), 5);
        assert_eq!((o.width(), o.height()), (1, 2));
        assert_eq!(px(&o, 0, 0), RED);
        assert_eq!(px(&o, 0, 1), BLUE);
    }

    #[test]
    fn orientation_6_rotates_90_cw() {
        // 時計回り 90°: 左にあった赤が上、右にあった青が下に来る。
        let o = apply_orientation(red_blue(), 6);
        assert_eq!((o.width(), o.height()), (1, 2));
        assert_eq!(px(&o, 0, 0), RED);
        assert_eq!(px(&o, 0, 1), BLUE);
    }

    #[test]
    fn orientation_7_transverses() {
        let o = apply_orientation(red_blue(), 7);
        assert_eq!((o.width(), o.height()), (1, 2));
        assert_eq!(px(&o, 0, 0), BLUE);
        assert_eq!(px(&o, 0, 1), RED);
    }

    #[test]
    fn orientation_8_rotates_90_ccw() {
        // 反時計回り 90°: 右にあった青が上、左にあった赤が下に来る。
        let o = apply_orientation(red_blue(), 8);
        assert_eq!((o.width(), o.height()), (1, 2));
        assert_eq!(px(&o, 0, 0), BLUE);
        assert_eq!(px(&o, 0, 1), RED);
    }

    #[test]
    fn orientation_out_of_range_is_identity() {
        for v in [0, 9, 1000] {
            let o = apply_orientation(red_blue(), v);
            assert_eq!((o.width(), o.height()), (2, 1));
            assert_eq!(px(&o, 0, 0), RED);
        }
    }

    // ── 寸法上限 ───────────────────────────────────────────────

    #[test]
    fn pixel_limit_rejects_only_above_threshold() {
        assert!(check_pixel_limit(10_000, 8_000).is_ok()); // ちょうど 80M
        assert!(check_pixel_limit(10_000, 8_001).is_err());
        assert!(check_pixel_limit(u32::MAX, u32::MAX).is_err()); // u64 で溢れない
        assert!(check_pixel_limit(0, 0).is_ok());
    }

    // ── generate ───────────────────────────────────────────────

    #[test]
    fn generate_downscales_opaque_png_to_jpeg() {
        let tmp = TempDir::new("gen-opaque");
        let src = tmp.0.join("wide.png");
        write_rgb_png(&src, 1000, 500);
        let stem = tmp.0.join("out").join("ab").join("abcd");

        generate(&src, &stem).unwrap();

        let out = stem.with_extension("jpg");
        assert!(out.is_file());
        assert!(!stem.with_extension("png").exists());
        let img = image::open(&out).unwrap();
        assert_eq!((img.width(), img.height()), (256, 128));
        assert_eq!(
            ImageReader::open(&out).unwrap().with_guessed_format().unwrap().format(),
            Some(ImageFormat::Jpeg)
        );
        // 一時ファイルが残っていないこと。
        let leftovers: Vec<_> = std::fs::read_dir(stem.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn generate_keeps_alpha_as_png() {
        let tmp = TempDir::new("gen-alpha");
        let src = tmp.0.join("tall.png");
        write_rgba_png(&src, 300, 600);
        let stem = tmp.0.join("abcd");

        generate(&src, &stem).unwrap();

        let out = stem.with_extension("png");
        assert!(out.is_file());
        assert!(!stem.with_extension("jpg").exists());
        let img = image::open(&out).unwrap();
        assert_eq!((img.width(), img.height()), (128, 256));
        assert!(img.color().has_alpha());
    }

    #[test]
    fn generate_does_not_upscale_small_images() {
        let tmp = TempDir::new("gen-small");
        let src = tmp.0.join("small.png");
        write_rgb_png(&src, 100, 40);
        let stem = tmp.0.join("abcd");

        generate(&src, &stem).unwrap();

        let img = image::open(stem.with_extension("jpg")).unwrap();
        assert_eq!((img.width(), img.height()), (100, 40));
    }

    /// 左半分が赤・右半分が青の JPEG に EXIF Orientation を埋め込んで書く。
    fn write_jpeg_with_orientation(path: &Path, w: u32, h: u32, orientation: u16) {
        let img = RgbImage::from_fn(w, h, |x, _| if x < w / 2 { RED } else { BLUE });
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&img)
            .unwrap();

        let field = exif::Field {
            tag: exif::Tag::Orientation,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Short(vec![orientation]),
        };
        let mut writer = exif::experimental::Writer::new();
        writer.push_field(&field);
        let mut tiff = std::io::Cursor::new(Vec::new());
        writer.write(&mut tiff, false).unwrap();
        let tiff = tiff.into_inner();

        // SOI の直後に APP1（"Exif\0\0" + TIFF）を差し込む。
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let seg_len = (app1.len() + 2) as u16;
        let mut out = jpeg[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&seg_len.to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&jpeg[2..]);
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn generate_applies_exif_orientation() {
        let tmp = TempDir::new("gen-exif");
        let src = tmp.0.join("rotated.jpg");
        write_jpeg_with_orientation(&src, 600, 300, 6);
        assert_eq!(read_orientation(&src, Some(ImageFormat::Jpeg)), 6);
        let stem = tmp.0.join("abcd");

        generate(&src, &stem).unwrap();

        let img = image::open(stem.with_extension("jpg")).unwrap();
        // 600x300 → 縮小 256x128 → 時計回り 90° で 128x256（赤が上、青が下）。
        assert_eq!((img.width(), img.height()), (128, 256));
        let top = px(&img, 64, 32);
        let bottom = px(&img, 64, 224);
        assert!(top[0] > 200 && top[2] < 60, "top should be red: {top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 60, "bottom should be blue: {bottom:?}");
    }

    #[test]
    fn orientation_is_ignored_for_formats_without_exif_support() {
        let tmp = TempDir::new("exif-png");
        let src = tmp.0.join("plain.png");
        write_rgb_png(&src, 4, 4);
        assert_eq!(read_orientation(&src, Some(ImageFormat::Png)), 1);
        assert_eq!(read_orientation(&src, Some(ImageFormat::Jpeg)), 1); // 読めなければ 1
    }

    #[test]
    fn generate_fails_on_corrupt_image() {
        let tmp = TempDir::new("gen-corrupt");
        let src = tmp.0.join("broken.jpg");
        std::fs::write(&src, b"not an image").unwrap();
        let stem = tmp.0.join("abcd");
        assert!(generate(&src, &stem).is_err());
        assert!(find_cached(&tmp.0, "abcd").is_none());
    }

    // ── get_thumbnail（中核） ──────────────────────────────────

    #[test]
    fn second_call_returns_cache_without_regenerating() {
        let tmp = TempDir::new("cache-hit");
        let root = tmp.0.join("thumbnails");
        let src = tmp.0.join("photo.png");
        write_rgb_png(&src, 1000, 500);
        let src_str = src.to_string_lossy().into_owned();

        let first = block_on(get_thumbnail_in(&root, &src_str)).unwrap();
        assert!(first.starts_with(&root));
        assert_eq!(first.extension().unwrap(), "jpg");
        let mtime1 = std::fs::metadata(&first).unwrap().modified().unwrap();

        // 再生成されれば mtime が変わるよう、ファイルシステムの時刻分解能より長く待つ。
        std::thread::sleep(Duration::from_millis(1100));

        let second = block_on(get_thumbnail_in(&root, &src_str)).unwrap();
        assert_eq!(first, second);
        let mtime2 = std::fs::metadata(&second).unwrap().modified().unwrap();
        assert_eq!(mtime1, mtime2);

        assert!(dir_size(&root).unwrap() > 0);
        clear_dir(&root).unwrap();
        assert!(root.is_dir());
        assert_eq!(dir_size(&root).unwrap(), 0);
    }

    #[test]
    fn rejects_unsupported_extension_and_virtual_paths() {
        let tmp = TempDir::new("reject");
        let root = tmp.0.join("thumbnails");

        let svg = tmp.0.join("icon.svg");
        std::fs::write(&svg, b"<svg/>").unwrap();
        assert!(block_on(get_thumbnail_in(&root, &svg.to_string_lossy())).is_err());

        let avif = tmp.0.join("photo.avif");
        std::fs::write(&avif, b"").unwrap();
        assert!(block_on(get_thumbnail_in(&root, &avif.to_string_lossy())).is_err());

        let txt = tmp.0.join("note.txt");
        std::fs::write(&txt, b"hello").unwrap();
        assert!(block_on(get_thumbnail_in(&root, &txt.to_string_lossy())).is_err());

        assert!(block_on(get_thumbnail_in(&root, "archive:///tmp/a.zip!/x.png")).is_err());
        assert!(block_on(get_thumbnail_in(&root, "mtp://Phone/DCIM/x.jpg")).is_err());
        assert!(block_on(get_thumbnail_in(&root, "relative/x.png")).is_err());

        // 何も生成されていないこと。
        assert_eq!(dir_size(&root).unwrap(), 0);
    }

    #[test]
    fn extension_check_is_case_insensitive() {
        assert!(is_supported_extension(Path::new("/a/B.JPG")));
        assert!(is_supported_extension(Path::new("/a/b.Tif")));
        assert!(!is_supported_extension(Path::new("/a/b.svg")));
        assert!(!is_supported_extension(Path::new("/a/b.avif")));
        assert!(!is_supported_extension(Path::new("/a/noext")));
    }
}
