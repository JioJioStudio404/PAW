//! Loopback HTTP client for the running core's controller: config reload (`PUT /configs`) and
//! the chain data plane's proxy reads / selection / connection reset.
//!
//! This file used to hold `JioJioPawPrismHost` and `DryRunPrismHost` — the bridges the Prism
//! engine compiled rule files through. They went with the hand-placed rule-file capability;
//! the client below is what the rest of the app was already using from here.

use crate::core_manager::core::MAX_RESPONSE_SIZE;

/// Synchronous **loopback-only** HTTP PUT for config reload. Preserves the query
/// (`force=true`) and accepts any 2xx status.
///
/// Takes the port as a `u16` rather than a URL. The only caller already holds it as a `u16`;
/// formatting it into a URL just to parse it back out was a lossy round-trip whose failure mode
/// was **silently substituting port 9090**. That is the worst possible default here: 9090 is the
/// historic Clash control port and therefore the one most likely to be held by *another*
/// Clash-family client, so the fallback could push our config into someone else's core. It also
/// masked the service-mode `port == 0` sentinel as a plain connect error.
///
/// Now fail-fast on a bad port/target, matching the guard `loopback_json_request_status` has
/// always had — and, like that function, the host is pinned to loopback so no caller can turn
/// this into an SSRF primitive.
pub(crate) fn http_put_json(
    port: u16,
    request_target: &str,
    body: &str,
    bearer: &str,
) -> Result<(), String> {
    use std::io::{Read as _, Write as _};
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};

    if port == 0 || !request_target.starts_with('/') || request_target.contains(['\r', '\n']) {
        return Err("Invalid Mihomo reload request".to_owned());
    }
    let host = "127.0.0.1";
    let address = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, std::time::Duration::from_secs(2))
        .map_err(|e| format!("Failed to connect to Mihomo: {e}"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .map_err(|e| format!("Failed to set Mihomo read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(5)))
        .map_err(|e| format!("Failed to set Mihomo write timeout: {e}"))?;

    let auth_header = if bearer.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {bearer}\r\n")
    };
    let request = format!(
        "PUT {request_target} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         {auth_header}\
         \r\n\
         {body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("Failed to send Mihomo reload: {e}"))?;

    let mut buf = [0u8; 256];
    let mut response = Vec::new();
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => response.extend_from_slice(buf.get(..n).unwrap_or_default()),
            Err(e) => return Err(format!("Failed to read Mihomo reload response: {e}")),
        }
        if response.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let status = response
        .get(9..12)
        .and_then(|code| std::str::from_utf8(code).ok())
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "Invalid Mihomo reload HTTP response".to_owned())?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("Mihomo rejected config reload with HTTP {status}"))
    }
}

fn decode_chunked_body(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoded = Vec::new();
    loop {
        let line_end = input
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| "Invalid chunked Mihomo response".to_owned())?;
        let size_text = std::str::from_utf8(input.get(..line_end).unwrap_or_default())
            .map_err(|_error| "Invalid chunk size from Mihomo".to_owned())?;
        let size =
            usize::from_str_radix(size_text.split(';').next().unwrap_or_default().trim(), 16)
                .map_err(|_error| "Invalid chunk size from Mihomo".to_owned())?;
        input = input
            .get(line_end.saturating_add(2)..)
            .ok_or_else(|| "Truncated chunked Mihomo response".to_owned())?;
        if size == 0 {
            break;
        }
        let chunk = input
            .get(..size)
            .ok_or_else(|| "Truncated chunked Mihomo response".to_owned())?;
        if decoded.len().saturating_add(chunk.len()) > MAX_RESPONSE_SIZE {
            return Err("Mihomo response exceeds the maximum allowed size".to_owned());
        }
        decoded.extend_from_slice(chunk);
        input = input
            .get(size..)
            .and_then(|rest| rest.strip_prefix(b"\r\n"))
            .ok_or_else(|| "Invalid chunk terminator from Mihomo".to_owned())?;
    }
    Ok(decoded)
}

/// Fixed-loopback Mihomo request used only by the Rust data plane. Callers cannot provide a
/// host or URL; this prevents the WebView from turning the core client into an SSRF primitive.
fn loopback_json_request(
    method: &str,
    port: u16,
    request_target: &str,
    body: Option<&str>,
    bearer: &str,
) -> Result<String, String> {
    let (status, body) = loopback_json_request_status(method, port, request_target, body, bearer)?;
    if (200..300).contains(&status) {
        Ok(body)
    } else {
        Err(format!(
            "Mihomo rejected data-plane request with HTTP {status}"
        ))
    }
}

/// As [`loopback_json_request`], but hands the caller the HTTP status instead of collapsing every
/// non-2xx into one opaque message.
///
/// Only needed where a specific status carries meaning — a `404` from `GET /proxies/{group}` means
/// "that group is gone", which must classify as `NeedsRetarget` exactly like the full-snapshot
/// path does. The body is still returned so a caller can inspect an error payload if it ever
/// needs to; no status/length oracle is exposed to the WebView (this is Rust-internal).
fn loopback_json_request_status(
    method: &str,
    port: u16,
    request_target: &str,
    body: Option<&str>,
    bearer: &str,
) -> Result<(u16, String), String> {
    use std::io::{Read as _, Write as _};
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};

    if port == 0 || !request_target.starts_with('/') || request_target.contains(['\r', '\n']) {
        return Err("Invalid Mihomo loopback request".to_owned());
    }
    let address = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, std::time::Duration::from_secs(2))
        .map_err(|e| format!("Failed to connect to Mihomo: {e}"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .map_err(|e| format!("Failed to set Mihomo read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(5)))
        .map_err(|e| format!("Failed to set Mihomo write timeout: {e}"))?;

    let auth_header = if bearer.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {bearer}\r\n")
    };
    let payload = body.unwrap_or_default();
    let content_headers = body.map_or_else(String::new, |_| {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        )
    });
    let request = format!(
        "{method} {request_target} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Accept: application/json\r\n\
         Connection: close\r\n\
         {content_headers}\
         {auth_header}\
         \r\n\
         {payload}"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("Failed to send Mihomo request: {e}"))?;

    let wire_limit = MAX_RESPONSE_SIZE.saturating_add(16 * 1024);
    let take_limit = u64::try_from(wire_limit.saturating_add(1)).unwrap_or(u64::MAX);
    let mut response = Vec::new();
    stream
        .take(take_limit)
        .read_to_end(&mut response)
        .map_err(|e| format!("Failed to read Mihomo response: {e}"))?;
    if response.len() > wire_limit {
        return Err("Mihomo response exceeds the maximum allowed size".to_owned());
    }
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "Invalid Mihomo HTTP response".to_owned())?;
    let headers = std::str::from_utf8(response.get(..header_end).unwrap_or_default())
        .map_err(|_error| "Invalid Mihomo HTTP response headers".to_owned())?;
    let status = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "Invalid Mihomo HTTP response status".to_owned())?;
    let body_start = header_end.saturating_add(4);
    let wire_body = response.get(body_start..).unwrap_or_default();
    let body_bytes = if headers
        .lines()
        .any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"))
    {
        decode_chunked_body(wire_body)?
    } else {
        wire_body.to_vec()
    };
    if body_bytes.len() > MAX_RESPONSE_SIZE {
        return Err("Mihomo response exceeds the maximum allowed size".to_owned());
    }
    let text = String::from_utf8(body_bytes)
        .map_err(|_error| "Mihomo returned non-UTF-8 JSON".to_owned())?;
    Ok((status, text))
}

fn proxy_group_target(group: &str) -> Result<String, String> {
    let mut url = url::Url::parse("http://127.0.0.1/proxies")
        .map_err(|e| format!("Failed to construct Mihomo proxy URL: {e}"))?;
    url.path_segments_mut()
        .map_err(|()| "Failed to construct Mihomo proxy URL".to_owned())?
        .push(group);
    Ok(url.path().to_owned())
}

pub(crate) fn mihomo_get_proxies(port: u16, bearer: &str) -> Result<String, String> {
    loopback_json_request("GET", port, "/proxies", None, bearer)
}

/// `GET /proxies/{group}` — ONE selector instead of the entire proxy map (阶段4).
///
/// The full `/proxies` body is hundreds of KB on a 196-node profile, and the chain code routes
/// EVERY interactive node pick through a verification read, so that payload was being transferred
/// and parsed twice per click. A `404` is translated to the canonical `NeedsRetarget:` message so
/// the caller's status classification is byte-identical to the full-snapshot path.
pub(crate) fn mihomo_get_proxy_group(
    port: u16,
    bearer: &str,
    group: &str,
) -> Result<String, String> {
    let target = proxy_group_target(group)?;
    let (status, body) = loopback_json_request_status("GET", port, &target, None, bearer)?;
    if status == 404 {
        return Err(format!(
            "NeedsRetarget: target group '{group}' does not exist"
        ));
    }
    if !(200..300).contains(&status) {
        return Err(format!(
            "Mihomo rejected data-plane request with HTTP {status}"
        ));
    }
    Ok(body)
}

pub(crate) fn mihomo_switch_proxy(
    port: u16,
    bearer: &str,
    group: &str,
    name: &str,
) -> Result<(), String> {
    let target = proxy_group_target(group)?;
    let body = serde_json::to_string(&serde_json::json!({ "name": name }))
        .map_err(|e| format!("Failed to serialize Mihomo selector update: {e}"))?;
    loopback_json_request("PUT", port, &target, Some(&body), bearer).map(|_| ())
}

/// `GET /proxies/{name}/delay` against [`crate::core_manager::core::probe_core::PROBE_URL_QUERY`] —
/// a real dial through `name`. Read-only: it changes neither config nor selection.
/// `timeout_ms` must stay below the 5 s loopback read timeout, so mihomo answers first.
pub(crate) fn mihomo_delay(
    port: u16,
    bearer: &str,
    name: &str,
    timeout_ms: u32,
) -> Result<u32, String> {
    let target = format!(
        "{}/delay?timeout={timeout_ms}&url={}",
        proxy_group_target(name)?,
        crate::core_manager::core::probe_core::PROBE_URL_QUERY
    );
    let body = loopback_json_request("GET", port, &target, None, bearer)?;
    serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| value.get("delay")?.as_u64())
        .and_then(|delay| u32::try_from(delay).ok())
        .ok_or_else(|| format!("Mihomo delay reply carries no delay: {body}"))
}

pub(crate) fn mihomo_close_all_connections(port: u16, bearer: &str) -> Result<(), String> {
    loopback_json_request("DELETE", port, "/connections", None, bearer).map(|_| ())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::http_put_json;
    use std::io::{Read as _, Write as _};

    #[test]
    fn http_put_json_preserves_query_auth_and_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let count = stream.read(&mut buffer).unwrap();
                if count == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&bytes);
                let Some(header_end) = text.find("\r\n\r\n") else {
                    continue;
                };
                let content_length = text[..header_end]
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("Content-Length: ")
                            .and_then(|value| value.parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if bytes.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            let request = String::from_utf8(bytes).unwrap();
            assert!(request.starts_with("PUT /configs?force=true HTTP/1.1\r\n"));
            assert!(request.contains("Authorization: Bearer secret\r\n"));
            assert!(request.ends_with("{\"path\":\"run_config.yaml\"}"));
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });

        http_put_json(
            address.port(),
            "/configs?force=true",
            "{\"path\":\"run_config.yaml\"}",
            "secret",
        )
        .unwrap();
        server.join().unwrap();
    }

    /// 端口 0 是服务模式的哨兵值。旧实现会把它静默替换成 9090 并真的发出请求 ——
    /// 要么连不上报个含混的错误，要么**把配置推给占着 9090 的另一个客户端**。必须在碰网络之前就拒。
    #[test]
    fn http_put_json_rejects_a_zero_port_instead_of_falling_back() {
        let error = http_put_json(0, "/configs?force=true", "{}", "secret").unwrap_err();
        assert!(
            error.contains("Invalid Mihomo reload request"),
            "port 0 must fail fast, got: {error}"
        );
    }

    /// 请求行不得被注入（与数据面 `loopback_json_request_status` 同一道守卫）。
    #[test]
    fn http_put_json_rejects_a_malformed_request_target() {
        for target in ["configs", "/configs\r\nX-Injected: 1"] {
            assert!(
                http_put_json(9090, target, "{}", "secret").is_err(),
                "{target:?} must be rejected"
            );
        }
    }
}
