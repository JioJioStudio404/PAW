//! 图片皮肤:用户自选的图片。
//!
//! 内置皮肤是前端静态资源(`src/assets/skins/`),不经过这里。这里只管用户自选的图片:
//!
//! - **格式按文件头判断**,不信扩展名:只收 PNG / JPEG / WebP / GIF。SVG 一律不收 —— 它能带脚本。
//! - **导入即裁剪、缩小、重新编码**(「尽量减少系统的开销」)——
//!   见 [`prepare_image`]。GIF 原样存(重新编码会丢动画)。
//! - **复制**进应用数据目录的 `skins/`,文件名由(处理后的)内容哈希生成;设置里只记这个文件名,
//!   不记用户原路径 —— 原图被删、被挪都不影响,也不会被人借设置文件指向任意路径。
//! - **最多留三张**(与上面一排预设皮肤对齐)—— 导入第四张时删掉最早的那张。
//! - 显示时读成 `data:` 地址交给界面:现有安全策略本来就允许 `data:` 图片,**不用放宽**。

use base64::Engine as _;
use image::{DynamicImage, ImageDecoder as _};
use sha2::Digest as _;
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt as _;

/// 单张图片(导入时的原文件)上限。
pub const MAX_SKIN_BYTES: u64 = 10 * 1024 * 1024;

/// 自选图片最多留几张(三张,与预设皮肤一排对齐)。
pub const MAX_CUSTOM_SKINS: usize = 3;

/// 存盘尺寸上限(宽, 高)。默认窗口 1200×800 的 2 倍再略宽,高分屏上也清楚;
/// 更多的像素显示时用不上,只会多占内存、拖慢模糊。
pub const MAX_STORED_SIZE: (u32, u32) = (2560, 1600);

/// 存盘的横纵比范围 = 窗口能摆出的横向比例(最窄 4:3,最宽 16:9),以 `(宽, 高)` 表示。
///
/// 超出这个范围的部分,显示时反正会被 `background-size: cover` 裁掉 ⇒ 导入时就裁掉。
/// ⛔ 不一律裁成 3:2:窗口最大化到 16:9 时,一张先被裁成 3:2 的 16:9 壁纸会被**第二次**裁掉上下。
const ASPECT_NARROWEST: (u64, u64) = (4, 3);
const ASPECT_WIDEST: (u64, u64) = (16, 9);

/// 重新编码的 JPEG 质量:背景图(常常还开着模糊)看不出与原图的差别,体积约为原图的零头。
const JPEG_QUALITY: u8 = 85;

/// 解码上限 —— 防「几 KB 的文件声明几万像素」的解压炸弹。
const MAX_DECODE_SIDE: u32 = 16_384;
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;

/// 自选图片在设置里的前缀:`custom:<文件名>`。
const CUSTOM_PREFIX: &str = "custom:";
/// 应用数据目录下存放皮肤图片的子目录。
const SKINS_DIR: &str = "skins";

/// 按文件头判断出的图片格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl SkinFormat {
    const fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }

    const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    fn from_ext(ext: &str) -> Option<Self> {
        match ext {
            "png" => Some(Self::Png),
            "jpg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    /// 导入时要解码处理的格式;GIF 为 `None`(原样存,保住动画)。
    const fn decodable(self) -> Option<image::ImageFormat> {
        match self {
            Self::Png => Some(image::ImageFormat::Png),
            Self::Jpeg => Some(image::ImageFormat::Jpeg),
            Self::Webp => Some(image::ImageFormat::WebP),
            Self::Gif => None,
        }
    }
}

/// 按文件头(magic bytes)判断格式;不认识的一律 `None`。
#[must_use]
pub fn sniff(bytes: &[u8]) -> Option<SkinFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(SkinFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(SkinFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(SkinFormat::Gif)
    } else if bytes.get(..4) == Some(b"RIFF".as_slice())
        && bytes.get(8..12) == Some(b"WEBP".as_slice())
    {
        Some(SkinFormat::Webp)
    } else {
        None
    }
}

/// 把横纵比收进 [4:3, 16:9]:返回居中裁切框 `(x, y, 宽, 高)`;已在范围内则是整张图。
#[must_use]
pub fn crop_to_window_aspect(width: u32, height: u32) -> (u32, u32, u32, u32) {
    let (w, h) = (u64::from(width), u64::from(height));
    let (wide_w, wide_h) = ASPECT_WIDEST;
    let (narrow_w, narrow_h) = ASPECT_NARROWEST;
    if w * wide_h > h * wide_w {
        // 比 16:9 还宽(全景图)⇒ 裁左右。
        let cw = u32::try_from(h * wide_w / wide_h).unwrap_or(width).max(1);
        ((width - cw.min(width)) / 2, 0, cw.min(width), height)
    } else if w * narrow_h < h * narrow_w {
        // 比 4:3 还窄(竖图)⇒ 裁上下。
        let ch = u32::try_from(w * narrow_h / narrow_w)
            .unwrap_or(height)
            .max(1);
        (0, (height - ch.min(height)) / 2, width, ch.min(height))
    } else {
        (0, 0, width, height)
    }
}

/// 等比缩到 `MAX_STORED_SIZE` 以内(只缩不放)。
#[must_use]
pub fn fit_within_stored_size(width: u32, height: u32) -> (u32, u32) {
    let (max_w, max_h) = MAX_STORED_SIZE;
    if width <= max_w && height <= max_h {
        return (width, height);
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(max_w), u64::from(max_h));
    // 哪一边先顶到上限,就按哪一边缩。四舍五入,且至少 1 像素。
    if w * mh >= h * mw {
        let nh = (h * mw + w / 2) / w;
        (max_w, u32::try_from(nh).unwrap_or(max_h).clamp(1, max_h))
    } else {
        let nw = (w * mh + h / 2) / h;
        (u32::try_from(nw).unwrap_or(max_w).clamp(1, max_w), max_h)
    }
}

/// 解码(带尺寸 / 内存上限),并按 EXIF 方向摆正 —— 手机照片常靠 EXIF 标方向,
/// 重新编码会丢掉 EXIF,不先摆正就会存成横躺的图。
fn decode_upright(bytes: &[u8], format: image::ImageFormat) -> Result<DynamicImage, String> {
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let unreadable = |e: image::ImageError| format!("Could not read the image: {e}");
    let mut decoder = reader.into_decoder().map_err(unreadable)?;
    let orientation = decoder.orientation().map_err(unreadable)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// 真有透明像素才算透明(很多 PNG 带 alpha 通道但全不透明,照样存 JPEG)。
fn has_transparency(image: &DynamicImage) -> bool {
    image.color().has_alpha()
        && image
            .to_rgba8()
            .pixels()
            .any(|p| p.0.get(3) != Some(&u8::MAX))
}

/// ⭐ 导入时的处理:摆正 → 裁到窗口比例范围 → 缩到存盘上限 → 重新编码。
///
/// - 不透明 ⇒ JPEG(质量 85);有透明像素 ⇒ PNG(保住透明);
/// - 原图本来就是 JPEG / WebP、比例与尺寸都不用动 ⇒ **原样保留字节**(不做一次白白的有损重编码);
/// - GIF ⇒ 原样(重新编码会丢动画;导入时前端另有「持续占用 CPU / GPU」的提示)。
///
/// # Errors
/// 图片解不开(损坏、超出解码上限)、编码失败。
pub fn prepare_image(bytes: &[u8], format: SkinFormat) -> Result<(Vec<u8>, SkinFormat), String> {
    let Some(decode_as) = format.decodable() else {
        return Ok((bytes.to_vec(), format));
    };
    let image = decode_upright(bytes, decode_as)?;
    let (width, height) = (image.width(), image.height());
    let (x, y, cw, ch) = crop_to_window_aspect(width, height);
    let (tw, th) = fit_within_stored_size(cw, ch);
    let untouched = (cw, ch) == (width, height) && (tw, th) == (cw, ch);
    if untouched && matches!(format, SkinFormat::Jpeg | SkinFormat::Webp) {
        return Ok((bytes.to_vec(), format));
    }
    let mut image = if (cw, ch) == (width, height) {
        image
    } else {
        image.crop_imm(x, y, cw, ch)
    };
    if (tw, th) != (cw, ch) {
        image = image.resize_exact(tw, th, image::imageops::FilterType::CatmullRom);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    let encode_failed = |e: image::ImageError| format!("Failed to compress the image: {e}");
    if has_transparency(&image) {
        image
            .write_to(&mut out, image::ImageFormat::Png)
            .map_err(encode_failed)?;
        Ok((out.into_inner(), SkinFormat::Png))
    } else {
        let rgb = image.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
            .encode_image(&rgb)
            .map_err(encode_failed)?;
        Ok((out.into_inner(), SkinFormat::Jpeg))
    }
}

/// 由内容生成的文件名:`custom-<16 位十六进制>.<扩展名>`。同一张图重复导入得到同一个名字。
fn custom_file_name(bytes: &[u8], format: SkinFormat) -> String {
    let digest = sha2::Sha256::digest(bytes);
    let short = hex::encode(digest.get(..8).unwrap_or_default());
    format!("custom-{short}.{}", format.ext())
}

/// 只认本模块生成的文件名 —— 设置文件里写什么都不能让它读到 `skins/` 以外的东西。
fn parse_custom_file_name(name: &str) -> Option<SkinFormat> {
    let (stem, ext) = name.rsplit_once('.')?;
    let hash = stem.strip_prefix("custom-")?;
    let valid_hash = hash.len() == 16
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid_hash {
        return None;
    }
    SkinFormat::from_ext(ext)
}

/// `skins/` 里本模块生成的图片,**新的在前**(按修改时间;同一张图重新导入会被刷新到最前)。
fn custom_files_newest_first(skins_dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(skins_dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            parse_custom_file_name(&name)?;
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, name))
        })
        .collect();
    // 新的在前;时间相同时按名字排,保证顺序稳定。
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files.into_iter().map(|(_, name)| name).collect()
}

/// 校验、处理并存入一张自选图片;超过三张时删掉最早的。返回设置里要记的 `custom:<文件名>`。
///
/// # Errors
/// 太大、不是支持的图片格式、解不开、写盘失败。报错里不带用户的原路径。
pub fn store_custom(skins_dir: &std::path::Path, bytes: &[u8]) -> Result<String, String> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SKIN_BYTES {
        return Err("Image too large (max 10 MB)".to_owned());
    }
    let format = sniff(bytes)
        .ok_or_else(|| "Unsupported image format (PNG, JPEG, WebP or GIF only)".to_owned())?;
    let (stored, stored_format) = prepare_image(bytes, format)?;
    std::fs::create_dir_all(skins_dir)
        .map_err(|e| format!("Failed to create the skins folder: {e}"))?;
    let name = custom_file_name(&stored, stored_format);
    crate::core_manager::core::secure_io::write_bytes_secure_atomic(
        &skins_dir.join(&name),
        &stored,
    )?;
    // 最多留三张:刚写的这张最新,留它和它之前最近的两张,其余删掉(内置皮肤不在这个目录里)。
    for stale in custom_files_newest_first(skins_dir)
        .into_iter()
        .filter(|other| *other != name)
        .skip(MAX_CUSTOM_SKINS - 1)
    {
        let _ = std::fs::remove_file(skins_dir.join(stale));
    }
    Ok(format!("{CUSTOM_PREFIX}{name}"))
}

/// 读出一张已存的自选图片,返回 `data:` 地址。
///
/// # Errors
/// 名字不是本模块生成的、文件不在了、文件内容与扩展名不符。
pub fn load_custom_data_url(skins_dir: &std::path::Path, skin: &str) -> Result<String, String> {
    let name = skin.strip_prefix(CUSTOM_PREFIX).unwrap_or(skin);
    let declared = parse_custom_file_name(name).ok_or_else(|| "Invalid skin name".to_owned())?;
    let bytes = std::fs::read(skins_dir.join(name))
        .map_err(|e| format!("Failed to read the skin image: {e}"))?;
    // 文件被换过也不认:内容必须仍是生成名字时的那种格式。
    if sniff(&bytes) != Some(declared) {
        return Err("The skin image file is not a valid image any more".to_owned());
    }
    Ok(format!(
        "data:{};base64,{}",
        declared.mime(),
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// 已导入的自选图片(最多三张,新的在前):`custom:<文件名>`。
/// 「更换皮肤」页的「我的图片」一排据此显示 —— 切到预设皮肤后,自己的图仍在,随时切回。
#[must_use]
pub fn list_custom(skins_dir: &std::path::Path) -> Vec<String> {
    custom_files_newest_first(skins_dir)
        .into_iter()
        .take(MAX_CUSTOM_SKINS)
        .map(|name| format!("{CUSTOM_PREFIX}{name}"))
        .collect()
}

/// 删掉一张自选图片。本来就不在也算成功(删除是幂等的)。
///
/// # Errors
/// 名字不是本模块生成的(不许借它删 `skins/` 以外的东西)、删除失败。
pub fn delete_custom(skins_dir: &std::path::Path, skin: &str) -> Result<(), String> {
    let name = skin.strip_prefix(CUSTOM_PREFIX).unwrap_or(skin);
    parse_custom_file_name(name).ok_or_else(|| "Invalid skin name".to_owned())?;
    match std::fs::remove_file(skins_dir.join(name)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Failed to delete the skin image: {e}")),
    }
}

fn skins_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(crate::core_manager::ensure_app_storage(app)?
        .app_data_dir
        .join(SKINS_DIR))
}

/// 选一张本地图片作为皮肤。取消返回 `None`;成功返回设置里要记的 `custom:<文件名>`
/// (由前端写进 `skin` 设置 —— 与其它外观设置同一条保存路径)。
#[tauri::command]
pub async fn skin_import_image(app: AppHandle) -> Result<Option<String>, String> {
    let dir = skins_dir(&app)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Image", &["png", "jpg", "jpeg", "webp", "gif"])
        .pick_file(move |path| {
            let _ = tx.send(path);
        });
    // map_err_ignore: a `RecvError` means the dialog was dismissed without a pick.
    #[allow(clippy::map_err_ignore)]
    let picked = rx.await.map_err(|_| "Dialog cancelled".to_owned())?;
    let Some(file_path) = picked else {
        return Ok(None);
    };
    let src = file_path
        .as_path()
        .ok_or_else(|| "Invalid file path".to_owned())?
        .to_path_buf();
    // 先看大小再读,别把一个几个 GB 的文件整个读进内存。
    let size = std::fs::metadata(&src)
        .map_err(|e| format!("Failed to read the image: {e}"))?
        .len();
    if size > MAX_SKIN_BYTES {
        return Err("Image too large (max 10 MB)".to_owned());
    }
    let bytes = std::fs::read(&src).map_err(|e| format!("Failed to read the image: {e}"))?;
    // 解码、缩放、编码是 CPU 活(大图约几百毫秒),别占着异步运行时的线程。
    tokio::task::spawn_blocking(move || store_custom(&dir, &bytes))
        .await
        .map_err(|e| format!("Image processing was interrupted: {e}"))?
        .map(Some)
}

/// 已导入的自选图片(最多三张,新的在前)。
#[tauri::command]
pub async fn skin_custom_list(app: AppHandle) -> Result<Vec<String>, String> {
    Ok(list_custom(&skins_dir(&app)?))
}

/// 删掉一张自选图片(前端负责:删的若是正在用的那张,先切回「不用皮肤」)。
#[tauri::command]
pub async fn skin_custom_delete(app: AppHandle, skin: String) -> Result<(), String> {
    delete_custom(&skins_dir(&app)?, &skin)
}

/// 读出一张自选皮肤图片的 `data:` 地址。
#[tauri::command]
pub async fn skin_custom_image(app: AppHandle, skin: String) -> Result<String, String> {
    load_custom_data_url(&skins_dir(&app)?, &skin)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00";
    const WEBP: &[u8] = b"RIFF\x24\x00\x00\x00WEBPVP8 ";

    /// 一张真能解码的不透明图,`seed` 不同则内容不同(文件名也不同)。
    fn photo(width: u32, height: u32, seed: u8, format: image::ImageFormat) -> Vec<u8> {
        let img = image::RgbImage::from_fn(width, height, |x, y| {
            let r = u8::try_from((x * 7 + y * 3) % 256).unwrap();
            let g = u8::try_from((x * 2 + y * 5) % 256).unwrap();
            image::Rgb([r, g, seed])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img)
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    fn dims(bytes: &[u8]) -> (u32, u32) {
        let img = image::load_from_memory(bytes).unwrap();
        (img.width(), img.height())
    }

    fn sleep_a_tick() {
        // 修改时间是「新的在前」的依据 —— 给文件系统一个看得出的先后。
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    #[test]
    fn formats_are_told_by_their_header_not_their_name() {
        assert_eq!(sniff(PNG), Some(SkinFormat::Png));
        assert_eq!(sniff(JPEG), Some(SkinFormat::Jpeg));
        assert_eq!(sniff(GIF), Some(SkinFormat::Gif));
        assert_eq!(sniff(WEBP), Some(SkinFormat::Webp));
        // SVG / HTML / RIFF that is not WebP / empty ⇒ refused
        assert_eq!(
            sniff(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>"),
            None
        );
        assert_eq!(sniff(b"<!doctype html>"), None);
        assert_eq!(sniff(b"RIFF\x24\x00\x00\x00WAVEfmt "), None);
        assert_eq!(sniff(b""), None);
    }

    #[test]
    fn only_generated_names_are_readable() {
        assert_eq!(
            parse_custom_file_name("custom-0123456789abcdef.png"),
            Some(SkinFormat::Png)
        );
        for bad in [
            "../custom-0123456789abcdef.png",
            "custom-0123456789abcdef.svg",
            "custom-0123456789ABCDEF.png",
            "custom-0123.png",
            "custom-0123456789abcdef.png/../../x",
            "bunny.webp",
        ] {
            assert_eq!(parse_custom_file_name(bad), None, "{bad}");
        }
    }

    // ── 裁剪 / 缩小 / 重新编码 ─────────────────────────────

    #[test]
    fn the_aspect_is_clamped_to_what_a_window_can_show() {
        // 范围内(4:3 / 3:2 / 16:9)不裁。
        for (w, h) in [(1600, 1200), (2400, 1600), (1920, 1080)] {
            assert_eq!(crop_to_window_aspect(w, h), (0, 0, w, h), "{w}x{h}");
        }
        // 全景图 ⇒ 居中裁成 16:9。
        assert_eq!(crop_to_window_aspect(5000, 1000), (1611, 0, 1777, 1000));
        // 竖图 ⇒ 居中裁成 4:3。
        assert_eq!(crop_to_window_aspect(1000, 2000), (0, 625, 1000, 750));
    }

    #[test]
    fn big_images_are_scaled_down_never_up() {
        assert_eq!(fit_within_stored_size(1200, 800), (1200, 800));
        assert_eq!(fit_within_stored_size(4000, 3000), (2133, 1600));
        assert_eq!(fit_within_stored_size(6000, 3375), (2560, 1440));
        assert_eq!(fit_within_stored_size(2560, 1600), (2560, 1600));
    }

    #[test]
    fn a_big_photo_is_downscaled_and_compressed_to_jpeg() {
        let original = photo(4000, 3000, 1, image::ImageFormat::Png);
        let (stored, format) = prepare_image(&original, SkinFormat::Png).unwrap();
        assert_eq!(format, SkinFormat::Jpeg);
        assert_eq!(dims(&stored), (2133, 1600));
        assert!(
            stored.len() < original.len(),
            "{} vs {}",
            stored.len(),
            original.len()
        );
    }

    #[test]
    fn a_panorama_and_a_portrait_are_cropped() {
        let (pano, _) = prepare_image(
            &photo(5000, 1000, 2, image::ImageFormat::Png),
            SkinFormat::Png,
        )
        .unwrap();
        assert_eq!(dims(&pano), (1777, 1000));
        let (tall, _) = prepare_image(
            &photo(1000, 2000, 3, image::ImageFormat::Jpeg),
            SkinFormat::Jpeg,
        )
        .unwrap();
        assert_eq!(dims(&tall), (1000, 750));
    }

    #[test]
    fn a_webp_is_decoded_and_re_encoded() {
        let (stored, format) = prepare_image(
            &photo(3000, 2000, 4, image::ImageFormat::WebP),
            SkinFormat::Webp,
        )
        .unwrap();
        assert_eq!(format, SkinFormat::Jpeg);
        assert_eq!(dims(&stored), (2400, 1600));
    }

    #[test]
    fn a_jpeg_that_already_fits_is_kept_byte_for_byte() {
        let original = photo(1200, 800, 5, image::ImageFormat::Jpeg);
        let (stored, format) = prepare_image(&original, SkinFormat::Jpeg).unwrap();
        assert_eq!(format, SkinFormat::Jpeg);
        assert_eq!(stored, original, "不做一次白白的有损重编码");
    }

    #[test]
    fn transparency_survives_as_png_and_opaque_alpha_does_not_count() {
        let mut img = image::RgbaImage::from_pixel(800, 600, image::Rgba([10, 20, 30, 255]));
        let mut opaque = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut opaque, image::ImageFormat::Png)
            .unwrap();
        let (_, format) = prepare_image(&opaque.into_inner(), SkinFormat::Png).unwrap();
        assert_eq!(
            format,
            SkinFormat::Jpeg,
            "有 alpha 通道但全不透明 ⇒ 照样 JPEG"
        );

        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        let mut clear = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut clear, image::ImageFormat::Png)
            .unwrap();
        let (stored, format) = prepare_image(&clear.into_inner(), SkinFormat::Png).unwrap();
        assert_eq!(format, SkinFormat::Png);
        assert_eq!(sniff(&stored), Some(SkinFormat::Png));
    }

    /// 手机竖拍:像素是横的,EXIF 标着「顺时针转 90°」。重新编码会丢 EXIF ⇒ 必须先摆正再裁。
    #[test]
    fn exif_orientation_is_applied_before_cropping() {
        use image::ImageEncoder as _;
        // 最小 TIFF:小端、IFD0 一项 —— Orientation(0x0112)= 6(顺时针 90°)。
        let exif = vec![
            0x49, 0x49, 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00, // header, IFD0 at 8
            0x01, 0x00, // one entry
            0x12, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, // no next IFD
        ];
        let pixels = image::RgbImage::from_pixel(600, 400, image::Rgb([200, 120, 40]));
        let mut out = std::io::Cursor::new(Vec::new());
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.encode_image(&pixels).unwrap();
        let original = out.into_inner();
        assert_eq!(dims(&original), (600, 400), "夹具自检:像素本身是横的");
        let (stored, _) = prepare_image(&original, SkinFormat::Jpeg).unwrap();
        // 摆正后是 400×600 的竖图 ⇒ 裁成 4:3 = 400×300。没摆正的话它是 3:2,会被原样保留成 600×400。
        assert_eq!(dims(&stored), (400, 300));
    }

    #[test]
    fn a_gif_is_stored_untouched() {
        let (stored, format) = prepare_image(GIF, SkinFormat::Gif).unwrap();
        assert_eq!((stored.as_slice(), format), (GIF, SkinFormat::Gif));
    }

    #[test]
    fn a_broken_image_is_refused_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        // 文件头是 PNG,内容是坏的。
        assert!(store_custom(&skins, PNG).is_err());
        assert!(list_custom(&skins).is_empty());
    }

    // ── 存取 ────────────────────────────────────────────────────────────

    #[test]
    fn a_stored_image_reads_back_as_a_data_url() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        let name = store_custom(&skins, &photo(1200, 800, 6, image::ImageFormat::Jpeg)).unwrap();
        assert!(name.starts_with("custom:custom-") && name.ends_with(".jpg"));
        let url = load_custom_data_url(&skins, &name).unwrap();
        assert!(url.starts_with("data:image/jpeg;base64,"));
        let gif = store_custom(&skins, GIF).unwrap();
        assert!(load_custom_data_url(&skins, &gif)
            .unwrap()
            .starts_with("data:image/gif;base64,"));
    }

    #[test]
    fn at_most_three_are_kept_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        let mut names = Vec::new();
        for seed in 0..4 {
            names.push(
                store_custom(&skins, &photo(600, 400, seed, image::ImageFormat::Jpeg)).unwrap(),
            );
            sleep_a_tick();
        }
        let listed = list_custom(&skins);
        assert_eq!(listed.len(), MAX_CUSTOM_SKINS);
        assert_eq!(
            listed,
            vec![names[3].clone(), names[2].clone(), names[1].clone()]
        );
        assert!(
            load_custom_data_url(&skins, &names[0]).is_err(),
            "最早那张已删"
        );
        let on_disk = std::fs::read_dir(&skins).unwrap().flatten().count();
        assert_eq!(on_disk, MAX_CUSTOM_SKINS);
    }

    #[test]
    fn re_importing_the_same_image_moves_it_to_the_front_without_a_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        let first = store_custom(&skins, &photo(600, 400, 7, image::ImageFormat::Jpeg)).unwrap();
        sleep_a_tick();
        let second = store_custom(&skins, &photo(600, 400, 8, image::ImageFormat::Jpeg)).unwrap();
        sleep_a_tick();
        let again = store_custom(&skins, &photo(600, 400, 7, image::ImageFormat::Jpeg)).unwrap();
        assert_eq!(again, first);
        assert_eq!(list_custom(&skins), vec![first, second]);
    }

    #[test]
    fn deleting_is_scoped_to_generated_names_and_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        let name = store_custom(&skins, &photo(600, 400, 9, image::ImageFormat::Jpeg)).unwrap();
        std::fs::write(dir.path().join("keep.txt"), b"x").unwrap();
        assert!(delete_custom(&skins, "custom:../keep.txt").is_err());
        assert!(delete_custom(&skins, "../keep.txt").is_err());
        assert!(dir.path().join("keep.txt").exists());
        delete_custom(&skins, &name).unwrap();
        assert!(list_custom(&skins).is_empty());
        delete_custom(&skins, &name).unwrap();
    }

    #[test]
    fn unsupported_or_oversized_images_are_refused_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        assert!(store_custom(&skins, b"<svg/>").is_err());
        let huge = vec![0u8; usize::try_from(MAX_SKIN_BYTES).unwrap() + 1];
        assert!(store_custom(&skins, &huge).is_err());
        assert!(!skins.exists() || std::fs::read_dir(&skins).unwrap().next().is_none());
    }

    #[test]
    fn strangers_in_the_folder_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        assert!(list_custom(&skins).is_empty(), "目录不存在 ⇒ 没有");
        let name = store_custom(&skins, &photo(600, 400, 10, image::ImageFormat::Jpeg)).unwrap();
        std::fs::write(skins.join("notes.txt"), b"x").unwrap();
        std::fs::write(skins.join("custom-zz.png"), b"x").unwrap();
        assert_eq!(list_custom(&skins), vec![name]);
    }

    /// 文件在盘上被换成别的东西(比如一个 SVG 改名成 .png)⇒ 不给。
    #[test]
    fn a_swapped_file_is_not_served() {
        let dir = tempfile::tempdir().unwrap();
        let skins = dir.path().join("skins");
        let name = store_custom(&skins, &photo(600, 400, 11, image::ImageFormat::Jpeg)).unwrap();
        let file = name.strip_prefix(CUSTOM_PREFIX).unwrap();
        std::fs::write(skins.join(file), b"<svg onload='x'/>").unwrap();
        assert!(load_custom_data_url(&skins, &name).is_err());
    }
}
