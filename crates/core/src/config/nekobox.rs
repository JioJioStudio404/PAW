//! NekoBox `sn://config?<payload>` — its "custom config" export.
//!
//! The payload is URL-safe Base64 of a zlib stream holding a Kryo-serialized bean (layout read
//! from a real export, 2026-09-27):
//!
//! ```text
//! i32 LE  bean version (0)
//! str     server address        ┐ placeholders for this bean type
//! i32 LE  server port           ┘
//! i32 LE  config type           0 = a whole sing-box config, 1 = one sing-box outbound
//! str     config                the JSON
//! i32 LE  extra version (1)     ┐
//! str     name                  │ optional tail
//! str     custom outbound JSON  │ NekoBox's own overrides — nothing mihomo can express
//! str     custom config JSON    ┘
//! ```
//!
//! Kryo strings: a first byte without the high bit starts an ASCII run whose last byte carries the
//! high bit; otherwise a varint (`chars + 1`; 0 = null) precedes UTF-16 units written as 1–3 byte
//! modified UTF-8. Only this one bean type is read — NekoBox's other `sn://` types are Java objects
//! whose field order changes with its versions, and NekoBox exports them as standard links.

use std::io::Read as _;

use base64::Engine as _;

/// Upper bound for the inflated payload: the whole import text is capped far below this, so a
/// larger stream is a zip bomb, not a node.
const MAX_INFLATED: u64 = 4 * 1024 * 1024;

/// What `sn://config` held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NekoConfig {
    /// `true`: `json` is one outbound; `false`: a whole sing-box config.
    pub outbound: bool,
    pub json: String,
    pub name: Option<String>,
    /// NekoBox's custom outbound / config JSON, when present (non-empty).
    pub custom: Option<(&'static str, String)>,
}

struct Kryo<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Kryo<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn int(&mut self) -> Option<i32> {
        let bytes: [u8; 4] = self.buf.get(self.pos..self.pos + 4)?.try_into().ok()?;
        self.pos += 4;
        Some(i32::from_le_bytes(bytes))
    }

    fn string(&mut self) -> Option<Option<String>> {
        let first = self.byte()?;
        if first & 0x80 == 0 {
            let mut s = String::from(char::from(first));
            loop {
                let b = self.byte()?;
                s.push(char::from(b & 0x7f));
                if b & 0x80 != 0 {
                    return Some(Some(s));
                }
            }
        }
        let mut len = u32::from(first & 0x3f);
        if first & 0x40 != 0 {
            let mut shift = 6;
            loop {
                let b = self.byte()?;
                len |= u32::from(b & 0x7f).checked_shl(shift)?;
                if b & 0x80 == 0 {
                    break;
                }
                shift += 7;
                if shift > 27 {
                    return None;
                }
            }
        }
        let Some(chars) = len.checked_sub(1) else {
            return Some(None); // 0 = null
        };
        let mut units = Vec::with_capacity(usize::try_from(chars).ok()?.min(self.buf.len()));
        for _ in 0..chars {
            let c = self.byte()?;
            let unit = match c >> 4 {
                0..=7 => u16::from(c),
                12 | 13 => (u16::from(c & 0x1f) << 6) | u16::from(self.byte()? & 0x3f),
                14 => {
                    let b2 = self.byte()?;
                    let b3 = self.byte()?;
                    (u16::from(c & 0x0f) << 12) | (u16::from(b2 & 0x3f) << 6) | u16::from(b3 & 0x3f)
                }
                _ => return None,
            };
            units.push(unit);
        }
        String::from_utf16(&units).ok().map(Some)
    }
}

/// Decode an `sn://config?…` link. `None` when it is not a well-formed config export.
#[must_use]
pub fn decode_config_link(link: &str) -> Option<NekoConfig> {
    let body = link.trim().strip_prefix("sn://config?")?;
    let body = body.split('#').next()?.trim();
    let compressed = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body.trim_end_matches('='))
        .ok()?;
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(compressed.as_slice())
        .take(MAX_INFLATED + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_INFLATED {
        return None;
    }
    let mut k = Kryo { buf: &raw, pos: 0 };
    if k.int()? != 0 {
        return None; // an unknown bean version: its layout is not this one
    }
    let _server = k.string()?;
    let _port = k.int()?;
    let outbound = match k.int()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let json = k.string()??;
    // The tail is optional (older exports end here).
    let mut name = None;
    let mut custom = None;
    if k.int() == Some(1) {
        name = k.string().flatten().filter(|n| !n.trim().is_empty());
        for label in ["customOutboundJson", "customConfigJson"] {
            if let Some(Some(extra)) = k.string() {
                if !extra.trim().is_empty() && custom.is_none() {
                    custom = Some((label, extra));
                }
            }
        }
    }
    Some(NekoConfig {
        outbound,
        json,
        name,
        custom,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write as _;

    /// Kryo-encode like NekoBox: ASCII runs for plain ASCII (≥ 2 chars), else varint + UTF-8.
    fn kryo_string(out: &mut Vec<u8>, s: Option<&str>) {
        let Some(s) = s else {
            out.push(0x80);
            return;
        };
        let units: Vec<u16> = s.encode_utf16().collect();
        if units.len() > 1 && s.is_ascii() {
            let bytes = s.as_bytes();
            out.extend_from_slice(&bytes[..bytes.len() - 1]);
            out.push(bytes[bytes.len() - 1] | 0x80);
            return;
        }
        let len = units.len() as u32 + 1;
        if len < 0x40 {
            out.push(0x80 | len as u8);
        } else {
            out.push(0xc0 | (len & 0x3f) as u8);
            let mut rest = len >> 6;
            loop {
                if rest < 0x80 {
                    out.push(rest as u8);
                    break;
                }
                out.push(0x80 | (rest & 0x7f) as u8);
                rest >>= 7;
            }
        }
        for u in units {
            match u {
                0..=0x7f => out.push(u as u8),
                0x80..=0x7ff => {
                    out.push(0xc0 | (u >> 6) as u8);
                    out.push(0x80 | (u & 0x3f) as u8);
                }
                _ => {
                    out.push(0xe0 | (u >> 12) as u8);
                    out.push(0x80 | ((u >> 6) & 0x3f) as u8);
                    out.push(0x80 | (u & 0x3f) as u8);
                }
            }
        }
    }

    pub(crate) fn encode(
        kind: i32,
        json: &str,
        name: Option<&str>,
        custom_outbound: &str,
    ) -> String {
        let mut raw = Vec::new();
        raw.extend_from_slice(&0_i32.to_le_bytes());
        kryo_string(&mut raw, Some("127.0.0.1"));
        raw.extend_from_slice(&1080_i32.to_le_bytes());
        raw.extend_from_slice(&kind.to_le_bytes());
        kryo_string(&mut raw, Some(json));
        raw.extend_from_slice(&1_i32.to_le_bytes());
        kryo_string(&mut raw, name);
        kryo_string(&mut raw, Some(custom_outbound));
        kryo_string(&mut raw, Some(""));
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(&raw).unwrap();
        format!(
            "sn://config?{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(z.finish().unwrap())
        )
    }

    #[test]
    fn round_trips_an_outbound_export_with_a_non_ascii_name() {
        let json =
            r#"{"type":"http","tag":"[哈萨克斯坦] 🇰🇿 Almaty","server":"s","server_port":443}"#;
        let link = encode(1, json, Some("[哈萨克斯坦] 🇰🇿 Almaty#32"), "");
        let c = decode_config_link(&link).unwrap();
        assert!(c.outbound);
        assert_eq!(c.json, json);
        assert_eq!(c.name.as_deref(), Some("[哈萨克斯坦] 🇰🇿 Almaty#32"));
        assert_eq!(c.custom, None);
    }

    #[test]
    fn long_strings_use_multi_byte_lengths() {
        let json = format!(
            r#"{{"type":"http","server":"s","server_port":1,"tag":"{}"}}"#,
            "x".repeat(9000)
        );
        let link = encode(1, &json, None, "");
        assert_eq!(decode_config_link(&link).unwrap().json, json);
    }

    #[test]
    fn custom_json_is_reported_not_dropped() {
        let link = encode(1, "{}", None, r#"{"mtu":1300}"#);
        let c = decode_config_link(&link).unwrap();
        assert_eq!(
            c.custom,
            Some(("customOutboundJson", r#"{"mtu":1300}"#.to_owned()))
        );
    }

    #[test]
    fn garbage_is_not_a_config() {
        assert_eq!(decode_config_link("sn://config?AAAA"), None);
        assert_eq!(decode_config_link("sn://vmess?eNpjYGBgAAAABAAB"), None);
        let bomb = {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
            z.write_all(&vec![0_u8; (MAX_INFLATED + 10) as usize])
                .unwrap();
            format!(
                "sn://config?{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(z.finish().unwrap())
            )
        };
        assert_eq!(decode_config_link(&bomb), None);
    }
}
