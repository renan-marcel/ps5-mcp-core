//! Zero-allocation `#![no_std]` HTTP/1.1 request parser and response writer.

use core::fmt::Write;

use crate::auth::AuthOutcome;
use crate::buf::StackBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Delete,
    Options,
    Head,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpRequestLine<'a> {
    pub method: HttpMethod,
    pub path: &'a str,
    pub query: &'a str,
}

/// Abstract sink for writing HTTP responses (PS5 socket, host TcpStream, or test Vec<u8>).
pub trait HttpWriter {
    fn write_all(&mut self, data: &[u8]) -> bool;
}

#[cfg(feature = "std")]
impl HttpWriter for std::vec::Vec<u8> {
    fn write_all(&mut self, data: &[u8]) -> bool {
        self.extend_from_slice(data);
        true
    }
}

#[cfg(feature = "std")]
impl HttpWriter for std::net::TcpStream {
    fn write_all(&mut self, data: &[u8]) -> bool {
        use std::io::Write;
        <std::net::TcpStream as Write>::write_all(self, data).is_ok()
    }
}

pub fn parse_http_request_line(line: &str) -> Option<HttpRequestLine<'_>> {
    let trimmed = line.trim();
    let mut parts = trimmed.split_ascii_whitespace();
    let method_str = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    let method = match method_str {
        "GET" => HttpMethod::Get,
        "POST" => HttpMethod::Post,
        "DELETE" => HttpMethod::Delete,
        "OPTIONS" => HttpMethod::Options,
        "HEAD" => HttpMethod::Head,
        _ => return None,
    };
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    Some(HttpRequestLine {
        method,
        path,
        query,
    })
}

pub fn parse_header_value<'a>(line: &'a str, expected_name: &str) -> Option<&'a str> {
    let (name, value) = line.split_once(':')?;
    if name.trim().eq_ignore_ascii_case(expected_name) {
        Some(value.trim())
    } else {
        None
    }
}

/// Extract PIN from either `X-PIN: <pin>` or `Authorization: Bearer <pin>`.
pub fn parse_pin_header(line: &str) -> Option<&str> {
    if let Some(pin) = parse_header_value(line, "X-PIN") {
        return Some(pin);
    }
    if let Some(auth) = parse_header_value(line, "Authorization") {
        let mut parts = auth.split_ascii_whitespace();
        let scheme = parts.next()?;
        let token = parts.next()?;
        if scheme.eq_ignore_ascii_case("Bearer") && parts.next().is_none() {
            return Some(token);
        }
    }
    None
}

pub fn parse_content_length_header(line: &str) -> Option<usize> {
    parse_header_value(line, "Content-Length")?.parse::<usize>().ok()
}

pub fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    if query.is_empty() {
        return None;
    }
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode a query value into `out` (preserving literal `+` if `keep_plus` is true).
pub fn decode_query_value<'a>(raw: &str, out: &'a mut [u8], keep_plus: bool) -> &'a str {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut len = 0usize;
    while i < bytes.len() && len < out.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out[len] = (hi << 4) | lo;
                len += 1;
                i += 3;
                continue;
            }
        } else if !keep_plus && bytes[i] == b'+' {
            out[len] = b' ';
            len += 1;
            i += 1;
            continue;
        }
        out[len] = bytes[i];
        len += 1;
        i += 1;
    }
    core::str::from_utf8(&out[..len]).unwrap_or("")
}

/// Write standard PS5 MCP HTTP/1.1 response headers with exact `Content-Length`.
pub fn send_http_header<W: HttpWriter>(
    writer: &mut W,
    status: &str,
    content_type: &str,
    content_length: usize,
) -> bool {
    let mut hdr = StackBuf::<512>::new();
    if write!(
        hdr,
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: X-PIN, Authorization, Content-Type, Accept, Mcp-Session-Id, MCP-Protocol-Version\r\nAccess-Control-Expose-Headers: Mcp-Session-Id\r\nAccess-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status, content_type, content_length
    )
    .is_err()
    {
        return false;
    }
    writer.write_all(hdr.as_bytes())
}

/// Write an HTTP/1.1 response from scattered slices without allocating a combined body buffer.
pub fn send_http_parts<W: HttpWriter>(
    writer: &mut W,
    status: &str,
    content_type: &str,
    parts: &[&[u8]],
    send_body: bool,
) {
    let mut total_len = 0usize;
    for p in parts {
        total_len = total_len.saturating_add(p.len());
    }
    if !send_http_header(writer, status, content_type, total_len) || !send_body {
        return;
    }
    for p in parts {
        if !p.is_empty() && !writer.write_all(p) {
            return;
        }
    }
}

pub fn send_http_response<W: HttpWriter>(
    writer: &mut W,
    status: &str,
    content_type: &str,
    body: &[u8],
    send_body: bool,
) {
    send_http_parts(writer, status, content_type, &[body], send_body);
}

pub fn send_cors_preflight<W: HttpWriter>(writer: &mut W) {
    send_http_response(writer, "204 No Content", "text/plain", b"", false);
}

pub fn send_favicon_204<W: HttpWriter>(writer: &mut W) {
    send_http_response(writer, "204 No Content", "image/x-icon", b"", false);
}

pub fn send_pin_required<W: HttpWriter>(writer: &mut W) {
    send_http_response(
        writer,
        "401 Unauthorized",
        "application/json",
        b"{\"ok\":false,\"error\":\"pin_required\",\"hint\":\"Send X-PIN or Authorization: Bearer <6-digit PIN>\"}",
        true,
    );
}

pub fn send_auth_failure<W: HttpWriter>(writer: &mut W, outcome: AuthOutcome) {
    let mut body = StackBuf::<160>::new();
    match outcome {
        AuthOutcome::Rejected { remaining_tries } => {
            if write!(
                body,
                "{{\"ok\":false,\"error\":\"auth_failed\",\"remaining_tries\":{}}}",
                remaining_tries
            )
            .is_ok()
            {
                send_http_response(writer, "401 Unauthorized", "application/json", body.as_bytes(), true);
            }
        }
        AuthOutcome::Locked { remaining_ms } => {
            if write!(
                body,
                "{{\"ok\":false,\"error\":\"locked\",\"remaining_ms\":{}}}",
                remaining_ms
            )
            .is_ok()
            {
                send_http_response(writer, "429 Too Many Requests", "application/json", body.as_bytes(), true);
            }
        }
        AuthOutcome::Accepted => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_lines_headers_and_queries() {
        assert!(parse_http_request_line("PING").is_none());
        let r = parse_http_request_line("POST /mcp?debug=1 HTTP/1.1").unwrap();
        assert_eq!(r.method, HttpMethod::Post);
        assert_eq!(r.path, "/mcp");
        assert_eq!(query_param(r.query, "debug"), Some("1"));

        assert_eq!(parse_pin_header("X-PIN: 561950"), Some("561950"));
        assert_eq!(parse_pin_header("authorization: bearer 561950"), Some("561950"));
        assert_eq!(parse_content_length_header("content-length: 128"), Some(128));

        let mut dec = [0u8; 32];
        assert_eq!(decode_query_value("CROSS%2BL1", &mut dec, true), "CROSS+L1");
        assert_eq!(decode_query_value("hello+world%21", &mut dec, false), "hello world!");
    }

    #[test]
    fn formats_http_parts_with_exact_length() {
        let mut out = std::vec::Vec::new();
        send_http_parts(&mut out, "200 OK", "application/json", &[b"{\"a\":", b"1}"], true);
        let text = core::str::from_utf8(&out).unwrap();
        assert!(text.contains("Content-Length: 7\r\n"));
        assert!(text.contains("Access-Control-Expose-Headers: Mcp-Session-Id\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"a\":1}"));
    }
}
