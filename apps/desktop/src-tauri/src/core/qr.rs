//! ⭐ 二维码。
//!
//! - **生成**:订阅地址 / 节点分享链接 → SVG,给手机客户端扫码添加(CVR、Clash Party、v2rayN 都有)。
//!   在后端生成:订阅地址进界面前是打码的(`mask_url`),节点链接的「复制」也是后端直接写剪贴板 ——
//!   这里同样只把一张图交给界面,链接文本不经过前端。
//! - **识别**:剪贴板里的图片(截图工具截到剪贴板后一键识别,别家没有)或一张图片文件。识别出来的是
//!   用户自己给的内容 —— 和粘贴一样 —— 交回前端,填进「添加订阅」或「导入节点」。
//!
//! 不做:扫整个屏幕(macOS 要录屏权限;v2rayN 也只做了 Windows 主屏)、摄像头、整份订阅做成一个码。

use serde::Serialize;
use tauri::AppHandle;

/// 识别时最多读这么多像素(4K 截图约 830 万)。更大的图不值得等。
const MAX_SCAN_PIXELS: u64 = 40_000_000;
/// 识别用的图片文件最大字节数。
const MAX_SCAN_FILE_BYTES: u64 = 30 * 1024 * 1024;

/// 文本 → SVG 二维码。纠错等级 M(同 CVR / Clash Party);装不下就降到 L;还装不下 ⇒ `"too-long"`。
pub(crate) fn qr_svg(text: &str) -> Result<String, String> {
    use qrcode::render::svg;
    use qrcode::{EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(text, EcLevel::M)
        .or_else(|_| QrCode::with_error_correction_level(text, EcLevel::L))
        // The only way both levels fail is data too long for version 40 — say that, not the enum.
        .map_err(|_too_long| "too-long".to_owned())?;
    Ok(code
        .render::<svg::Color<'_>>()
        .min_dimensions(256, 256)
        .quiet_zone(true)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build())
}

/// 订阅地址的二维码(只有链接订阅有地址;本地文件 / 节点订阅没有)。
#[tauri::command]
pub async fn subscription_qr(app: AppHandle, name: String) -> Result<String, String> {
    let url = super::config_manager::get_config_url(&app, &name)?;
    qr_svg(&url)
}

/// 节点二维码的结果:有图就是 `svg`;给不了时是 `reason`(界面据此说明,不报成错误)。
#[derive(Debug, Serialize)]
pub struct NodeQr {
    #[serde(skip_serializing_if = "Option::is_none")]
    svg: Option<String>,
    /// `no-link-format`(这种节点没有分享链接格式)/ `link-would-differ`(写不出一条读回来还是它的
    /// 链接)/ `too-long`(链接太长,一个码装不下)。
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

/// 节点分享链接的二维码 —— 与「复制分享链接」同一份导出与往返校验。只能导出成 YAML 的
/// 节点不给码:手机客户端扫到 YAML 用不了。
#[tauri::command]
pub async fn node_qr(app: AppHandle, fingerprint: String) -> Result<NodeQr, String> {
    use jiojiopaw_core::config::share_link_export::{share_text, ShareText, YamlReason};
    let node = super::node_store::find_node_by_fingerprint(&app, &fingerprint)?;
    Ok(match share_text(&node)? {
        ShareText::Link(link) => match qr_svg(&link) {
            Ok(svg) => NodeQr {
                svg: Some(svg),
                reason: None,
            },
            Err(_) => NodeQr {
                svg: None,
                reason: Some("too-long"),
            },
        },
        ShareText::Yaml { reason, .. } => NodeQr {
            svg: None,
            reason: Some(match reason {
                YamlReason::NoLinkFormat => "no-link-format",
                YamlReason::LinkWouldDiffer => "link-would-differ",
            }),
        },
    })
}

/// 识别出来的内容。`kind`:`url`(订阅地址)/ `links`(节点链接或节点列表)/ `other`。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct QrDecoded {
    kind: &'static str,
    text: String,
    /// `clipboard` / `file` —— 界面据此说「从剪贴板图片识别到…」。
    source: &'static str,
}

/// 一张灰度图里的第一个二维码(读不出 ⇒ `None`)。
fn decode_greyscale(
    width: usize,
    height: usize,
    pixel: impl FnMut(usize, usize) -> u8,
) -> Option<String> {
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(width, height, pixel);
    image
        .detect_grids()
        .into_iter()
        .find_map(|grid| grid.decode().ok().map(|(_, text)| text))
}

// 识别内容归类 —— 定义在 `super::subscription::classify_import_text`,「添加订阅」认不出时的
// 提示用的是同一个。
use super::subscription::classify_import_text as classify;

/// RGBA(剪贴板给的就是它)→ 与白底合成后的灰度。
fn rgba_luma(rgba: &[u8], width: usize, x: usize, y: usize) -> u8 {
    let at = (y * width + x) * 4;
    let Some(&[r, g, b, a]) = rgba
        .get(at..at + 4)
        .and_then(|px| <&[u8; 4]>::try_from(px).ok())
    else {
        return 255;
    };
    let luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
    let blended = (luma * u32::from(a) + 255 * (255 - u32::from(a))) / 255;
    u8::try_from(blended).unwrap_or(255)
}

fn decode_clipboard(app: &AppHandle) -> Option<String> {
    use tauri_plugin_clipboard_manager::ClipboardExt as _;
    let image = app.clipboard().read_image().ok()?;
    let (width, height) = (image.width(), image.height());
    if u64::from(width) * u64::from(height) > MAX_SCAN_PIXELS {
        return None;
    }
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let rgba = image.rgba();
    decode_greyscale(w, h, |x, y| rgba_luma(rgba, w, x, y))
}

fn decode_file(path: &std::path::Path) -> Result<Option<String>, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("Failed to read the image: {e}"))?
        .len();
    if size > MAX_SCAN_FILE_BYTES {
        return Err("The image is too large".to_owned());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read the image: {e}"))?;
    // ⭐ 先只读文件头拿尺寸,超大就不解码 —— 以前先整张解码再查,一张「声明了超大尺寸」的
    // 压缩图会先吃掉几百 MB。
    let reader = || {
        image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|e| format!("Not an image this app can read: {e}"))
    };
    let (declared_w, declared_h) = reader()?
        .into_dimensions()
        .map_err(|e| format!("Not an image this app can read: {e}"))?;
    if u64::from(declared_w) * u64::from(declared_h) > MAX_SCAN_PIXELS {
        return Err("The image is too large".to_owned());
    }
    let image = reader()?
        .decode()
        .map_err(|e| format!("Not an image this app can read: {e}"))?
        .to_luma8();
    let (width, height) = image.dimensions();
    if u64::from(width) * u64::from(height) > MAX_SCAN_PIXELS {
        return Err("The image is too large".to_owned());
    }
    let (w, h) = (
        usize::try_from(width).map_err(|e| e.to_string())?,
        usize::try_from(height).map_err(|e| e.to_string())?,
    );
    Ok(decode_greyscale(w, h, |x, y| {
        let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
            return 255;
        };
        image.get_pixel_checked(x, y).map_or(255, |px| px.0[0])
    }))
}

/// 识别二维码:先看剪贴板里的图片;没有图、或图里没有码,就打开图片文件选择。用户取消 ⇒ `None`;
/// 选了图但读不出码 ⇒ 报错 `no-qr`。
#[tauri::command]
pub async fn qr_decode(app: AppHandle) -> Result<Option<QrDecoded>, String> {
    use tauri_plugin_dialog::DialogExt as _;
    let from_clipboard = {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || decode_clipboard(&app))
            .await
            .map_err(|e| e.to_string())?
    };
    if let Some(text) = from_clipboard {
        return Ok(Some(QrDecoded {
            kind: classify(&text),
            text,
            source: "clipboard",
        }));
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Image", &["png", "jpg", "jpeg", "webp"])
        .pick_file(move |path| {
            let _ = tx.send(path);
        });
    // map_err_ignore: a `RecvError` means the dialog was dismissed without a pick.
    #[allow(clippy::map_err_ignore)]
    let picked = rx.await.map_err(|_| "Dialog cancelled".to_owned())?;
    let Some(file) = picked else {
        return Ok(None);
    };
    let path = file
        .as_path()
        .ok_or_else(|| "Invalid file path".to_owned())?
        .to_path_buf();
    let text = tauri::async_runtime::spawn_blocking(move || decode_file(&path))
        .await
        .map_err(|e| e.to_string())??
        .ok_or_else(|| "no-qr".to_owned())?;
    Ok(Some(QrDecoded {
        kind: classify(&text),
        text,
        source: "file",
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 把 `qrcode` 生成的码按模块放大成灰度图(四周留白),再交给识别 —— 生成与识别首尾相接。
    fn roundtrip(text: &str) -> Option<String> {
        use qrcode::{Color, EcLevel, QrCode};
        let code = QrCode::with_error_correction_level(text, EcLevel::M)
            .or_else(|_| QrCode::with_error_correction_level(text, EcLevel::L))
            .unwrap();
        let modules = code.width();
        let colors = code.to_colors();
        let (scale, quiet) = (4, 4);
        let size = (modules + quiet * 2) * scale;
        decode_greyscale(size, size, |x, y| {
            let (mx, my) = (x / scale, y / scale);
            if mx < quiet || my < quiet || mx >= modules + quiet || my >= modules + quiet {
                return 255;
            }
            match colors.get((my - quiet) * modules + (mx - quiet)) {
                Some(Color::Dark) => 0,
                _ => 255,
            }
        })
    }

    /// ⭐ 文件头声明了超大尺寸的图,不解码就拒(说「太大」,而不是解码到一半才失败)。
    #[test]
    fn a_huge_declared_image_is_refused_before_decoding() {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        // PNG 签名 + IHDR(100000 × 100000,灰度 8 位)+ 空的 IDAT + IEND:声明巨大、没有像素。
        // (读尺寸要读到第一个 IDAT,只有 IHDR 会先报「文件结束」。)
        let chunk = |kind: &[u8; 4], data: &[u8]| -> Vec<u8> {
            let mut body = kind.to_vec();
            body.extend(data);
            let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
            out.extend(&body);
            out.extend(crc32(&body).to_be_bytes());
            out
        };
        let mut ihdr = Vec::new();
        ihdr.extend(100_000u32.to_be_bytes());
        ihdr.extend(100_000u32.to_be_bytes());
        ihdr.extend([8, 0, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(chunk(b"IHDR", &ihdr));
        png.extend(chunk(b"IDAT", &[]));
        png.extend(chunk(b"IEND", &[]));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.png");
        std::fs::write(&path, png).unwrap();
        assert_eq!(decode_file(&path).unwrap_err(), "The image is too large");
    }

    /// ⭐ 生成的码读回来必须逐字节一致 —— 短的订阅地址、长的 vless reality 链接、带中文名的都试。
    #[test]
    fn generated_codes_read_back_exactly() {
        let long_vless = format!(
            "vless://11111111-2222-3333-4444-555555555555@a.example.com:443?security=reality&sni=www.example.com&fp=chrome&pbk={}&sid=6ba85179e30d4fc2&type=xhttp&path=%2Fx&mode=auto#{}",
            "K".repeat(43),
            "%E9%A6%99%E6%B8%AF%2001"
        );
        for text in [
            "https://sub.example.com/api/v1/client/subscribe?token=0123456789abcdef",
            long_vless.as_str(),
            "trojan://pw@1.2.3.4:443#香港 01",
        ] {
            assert_eq!(roundtrip(text).as_deref(), Some(text));
            assert!(
                qr_svg(text).unwrap().starts_with("<?xml")
                    || qr_svg(text).unwrap().contains("<svg")
            );
        }
    }

    /// 2600 字节:M 级装不下(版本 40 最多 2331 字节),L 级装得下(2953)—— 必须降级而不是拒绝。
    #[test]
    fn a_long_link_drops_to_low_error_correction_instead_of_failing() {
        let long = format!("trojan://pw@1.2.3.4:443?x={}#n", "a".repeat(2560));
        assert!(qr_svg(&long).is_ok());
        assert_eq!(roundtrip(&long).as_deref(), Some(long.as_str()));
    }

    #[test]
    fn a_text_too_long_for_one_code_is_refused() {
        assert_eq!(qr_svg(&"x".repeat(5000)).unwrap_err(), "too-long");
    }

    #[test]
    fn decoded_text_is_routed_by_what_it_is() {
        assert_eq!(
            classify("https://sub.example.com/api/v1/client/subscribe?token=abc"),
            "url"
        );
        assert_eq!(classify("https://sub.example.com/link/abcd"), "url");
        assert_eq!(classify("trojan://pw@1.2.3.4:443#A"), "links");
        assert_eq!(
            classify("trojan://pw@1.2.3.4:443#A\nvless://u@2.2.2.2:443#B"),
            "links"
        );
        assert_eq!(
            classify("http://user:pass@1.2.3.4:8080"),
            "links",
            "an http proxy link"
        );
        assert_eq!(classify("hello"), "other");
    }

    #[test]
    fn transparent_pixels_read_as_white() {
        let rgba = [0, 0, 0, 0, 0, 0, 0, 255];
        assert_eq!(rgba_luma(&rgba, 2, 0, 0), 255);
        assert_eq!(rgba_luma(&rgba, 2, 1, 0), 0);
        assert_eq!(
            rgba_luma(&rgba, 2, 5, 5),
            255,
            "out of range reads as background"
        );
    }
}
