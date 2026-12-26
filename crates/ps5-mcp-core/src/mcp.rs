//! Reusable `#![no_std]` MCP Streamable HTTP (`2025-03-26`) JSON-RPC 2.0 dispatcher.
//!
//! Implement [`McpToolHandler`] for your PS5 payload and pass incoming `/mcp`
//! HTTP requests to [`handle_mcp_http`] to expose a spec-compliant MCP server
//! directly from the console.

use core::fmt::{self, Write};

use crate::buf::{json_escaped_len, write_json_escaped, StackBuf};
use crate::http::{
    send_http_header, send_http_parts, send_http_response, HttpMethod, HttpWriter,
};
use crate::json::{json_get_raw, json_get_str};

pub const MCP_PROTOCOL_LATEST: &str = "2025-03-26";
pub const MCP_PROTOCOL_PREV: &str = "2024-11-05";

#[derive(Debug, Clone, Copy)]
pub struct McpServerInfo {
    pub name: &'static str,
    pub version: &'static str,
    pub instructions: &'static str,
    /// Pre-serialized JSON array of MCP Tool objects (`[{"name":...}, ...]`).
    pub tools_json: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonRpcEnvelope<'a> {
    pub id_raw: Option<&'a str>,
    pub method: &'a str,
    pub params_raw: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonRpcError {
    InvalidJson,
    MissingMethod,
}

pub fn parse_jsonrpc_envelope(body: &str) -> Result<JsonRpcEnvelope<'_>, JsonRpcError> {
    let trimmed = body.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return Err(JsonRpcError::InvalidJson);
    }
    let method = json_get_str(trimmed, "method").ok_or(JsonRpcError::MissingMethod)?;
    let id_raw = match json_get_raw(trimmed, "id") {
        None | Some("null") => None,
        Some(v) => Some(v),
    };
    let params_raw = json_get_raw(trimmed, "params");
    Ok(JsonRpcEnvelope {
        id_raw,
        method,
        params_raw,
    })
}

pub fn negotiate_protocol_version(params_raw: Option<&str>) -> &'static str {
    match params_raw.and_then(|p| json_get_str(p, "protocolVersion")) {
        Some(MCP_PROTOCOL_PREV) => MCP_PROTOCOL_PREV,
        _ => MCP_PROTOCOL_LATEST,
    }
}

/// Trait implemented by every PS5 MCP payload using `ps5-mcp-core`.
pub trait McpToolHandler {
    fn server_info(&self) -> McpServerInfo;

    /// Handle a `tools/call` invocation and write the reply using
    /// [`send_tool_text`], [`send_streaming_tool_text`],
    /// [`send_streaming_tool_text_fn`], or [`send_tool_image_and_text`].
    fn call_tool<W: HttpWriter>(
        &mut self,
        name: &str,
        arguments_json: &str,
        id_raw: &str,
        writer: &mut W,
    );
}

/// First-pass counter computing the exact JSON-escaped byte length without allocating.
struct JsonEscapedCounter {
    len: usize,
}

impl fmt::Write for JsonEscapedCounter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.len = self.len.saturating_add(json_escaped_len(s));
        Ok(())
    }
}

/// Chunked raw HTTP byte buffer that stops immediately on write errors.
struct ChunkedRawWriter<'a, W: HttpWriter> {
    writer: &'a mut W,
    buf: [u8; 512],
    pos: usize,
    failed: bool,
}

impl<'a, W: HttpWriter> ChunkedRawWriter<'a, W> {
    fn new(writer: &'a mut W) -> Self {
        Self {
            writer,
            buf: [0; 512],
            pos: 0,
            failed: false,
        }
    }

    fn flush(&mut self) -> bool {
        if self.failed {
            return false;
        }
        if self.pos > 0 {
            if !self.writer.write_all(&self.buf[..self.pos]) {
                self.failed = true;
                return false;
            }
            self.pos = 0;
        }
        true
    }

    fn push_bytes(&mut self, mut data: &[u8]) -> fmt::Result {
        if self.failed {
            return Err(fmt::Error);
        }
        while !data.is_empty() {
            let space = self.buf.len() - self.pos;
            let take = data.len().min(space);
            self.buf[self.pos..self.pos + take].copy_from_slice(&data[..take]);
            self.pos += take;
            data = &data[take..];
            if self.pos == self.buf.len() && !self.flush() {
                return Err(fmt::Error);
            }
        }
        Ok(())
    }
}

impl<W: HttpWriter> fmt::Write for ChunkedRawWriter<'_, W> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.push_bytes(s.as_bytes())
    }
}

/// Second-pass streaming JSON-string escaper writing chunks directly to an [`HttpWriter`].
struct JsonEscapedHttpWriter<'a, W: HttpWriter> {
    raw: ChunkedRawWriter<'a, W>,
}

impl<'a, W: HttpWriter> JsonEscapedHttpWriter<'a, W> {
    fn new(writer: &'a mut W) -> Self {
        Self {
            raw: ChunkedRawWriter::new(writer),
        }
    }

    fn finish(&mut self) -> bool {
        self.raw.flush()
    }
}

impl<W: HttpWriter> fmt::Write for JsonEscapedHttpWriter<'_, W> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_json_escaped(&mut self.raw, s)
    }
}

fn stream_escaped_str<W: HttpWriter>(writer: &mut W, text: &str) -> bool {
    let mut esc = JsonEscapedHttpWriter::new(writer);
    write_json_escaped(&mut esc.raw, text).is_ok() && esc.finish()
}

/// Write a two-pass, zero-heap streaming MCP `TextContent` reply over an immutable
/// payload generated by `emit`.
///
/// Pass 1 calls `emit` to count the exact JSON-escaped byte length. Pass 2 emits the
/// HTTP headers with exact `Content-Length`, then streams the escaped JSON chunks over
/// the same data, stopping immediately if `writer` reports a write failure.
///
/// Callers MUST ensure `emit` is deterministic and reads only immutable in-memory
/// state (never re-reading directories, sensors, or clocks between passes).
pub fn send_streaming_tool_text_fn<W: HttpWriter, F>(
    writer: &mut W,
    id_raw: &str,
    is_error: bool,
    mut emit: F,
) -> bool
where
    F: FnMut(&mut dyn Write) -> fmt::Result,
{
    const PREFIX_A: &[u8] = br#"{"jsonrpc":"2.0","id":"#;
    const PREFIX_B: &[u8] = br#","result":{"content":[{"type":"text","text":""#;
    let suffix: &[u8] = if is_error {
        br#""}],"isError":true}}"#
    } else {
        br#""}],"isError":false}}"#
    };

    let mut counter = JsonEscapedCounter { len: 0 };
    if emit(&mut counter).is_err() {
        send_jsonrpc_error(writer, id_raw, -32603, "Internal serialization error");
        return false;
    }

    let total_len = PREFIX_A
        .len()
        .saturating_add(id_raw.len())
        .saturating_add(PREFIX_B.len())
        .saturating_add(counter.len)
        .saturating_add(suffix.len());

    if !send_http_header(writer, "200 OK", "application/json", total_len)
        || !writer.write_all(PREFIX_A)
        || !writer.write_all(id_raw.as_bytes())
        || !writer.write_all(PREFIX_B)
    {
        return false;
    }

    let mut esc = JsonEscapedHttpWriter::new(writer);
    if emit(&mut esc).is_err() || !esc.finish() {
        return false;
    }
    writer.write_all(suffix)
}

/// Write a two-pass, zero-heap streaming MCP `TextContent` reply for an arbitrary-length
/// `payload_text` with no fixed escape-buffer size cap.
pub fn send_streaming_tool_text<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    payload_text: &str,
    is_error: bool,
) -> bool {
    send_streaming_tool_text_fn(writer, id_raw, is_error, |out| out.write_str(payload_text))
}

/// Write a standard MCP `TextContent` tool reply (`isError: false | true`).
/// Delegates directly to [`send_streaming_tool_text`] with no 2 KiB cap.
pub fn send_tool_text<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    payload_text: &str,
    is_error: bool,
) {
    let _ = send_streaming_tool_text(writer, id_raw, payload_text, is_error);
}

/// Write an MCP `ImageContent` (Base64) + `TextContent` (metadata) reply without
/// copying the image buffer or capping `metadata_text`.
pub fn send_tool_image_and_text<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    mime_type: &str,
    base64_data: &[u8],
    metadata_text: &str,
) {
    const P1: &[u8] = br#"{"jsonrpc":"2.0","id":"#;
    const P2: &[u8] = br#","result":{"content":[{"type":"image","mimeType":""#;
    const P3: &[u8] = br#"","data":""#;
    const MID: &[u8] = br#""},{"type":"text","text":""#;
    const SUFFIX: &[u8] = br#""}],"isError":false}}"#;

    let mime_esc_len = json_escaped_len(mime_type);
    let meta_esc_len = json_escaped_len(metadata_text);
    let total_len = P1
        .len()
        .saturating_add(id_raw.len())
        .saturating_add(P2.len())
        .saturating_add(mime_esc_len)
        .saturating_add(P3.len())
        .saturating_add(base64_data.len())
        .saturating_add(MID.len())
        .saturating_add(meta_esc_len)
        .saturating_add(SUFFIX.len());

    if !send_http_header(writer, "200 OK", "application/json", total_len)
        || !writer.write_all(P1)
        || !writer.write_all(id_raw.as_bytes())
        || !writer.write_all(P2)
        || !stream_escaped_str(writer, mime_type)
        || !writer.write_all(P3)
        || !writer.write_all(base64_data)
        || !writer.write_all(MID)
        || !stream_escaped_str(writer, metadata_text)
    {
        return;
    }
    let _ = writer.write_all(SUFFIX);
}

pub fn send_jsonrpc_error<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    code: i32,
    message: &str,
) {
    const P1: &[u8] = br#"{"jsonrpc":"2.0","id":"#;
    const P2: &[u8] = br#","error":{"code":"#;
    const P3: &[u8] = br#","message":""#;
    const SUFFIX: &[u8] = br#""}}"#;

    let mut code_buf = StackBuf::<16>::new();
    if write!(code_buf, "{}", code).is_err() {
        return;
    }
    let msg_esc_len = json_escaped_len(message);
    let total_len = P1
        .len()
        .saturating_add(id_raw.len())
        .saturating_add(P2.len())
        .saturating_add(code_buf.len())
        .saturating_add(P3.len())
        .saturating_add(msg_esc_len)
        .saturating_add(SUFFIX.len());

    if !send_http_header(writer, "200 OK", "application/json", total_len)
        || !writer.write_all(P1)
        || !writer.write_all(id_raw.as_bytes())
        || !writer.write_all(P2)
        || !writer.write_all(code_buf.as_bytes())
        || !writer.write_all(P3)
        || !stream_escaped_str(writer, message)
    {
        return;
    }
    let _ = writer.write_all(SUFFIX);
}

/// Execute one HTTP request targeting `/mcp` according to MCP Streamable HTTP (`2025-03-26`).
pub fn handle_mcp_http<H: McpToolHandler, W: HttpWriter>(
    method: HttpMethod,
    body: &str,
    handler: &mut H,
    writer: &mut W,
) {
    match method {
        HttpMethod::Get => {
            let resp = b"HTTP/1.1 405 Method Not Allowed\r\nAllow: POST, DELETE, OPTIONS\r\nContent-Type: application/json\r\nContent-Length: 43\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n{\"error\":\"GET SSE stream is not offered\"}";
            let _ = writer.write_all(resp);
            return;
        }
        HttpMethod::Delete => {
            send_http_response(writer, "204 No Content", "text/plain", b"", false);
            return;
        }
        HttpMethod::Options => {
            send_http_response(writer, "204 No Content", "text/plain", b"", false);
            return;
        }
        HttpMethod::Post => {}
        HttpMethod::Head => {
            send_http_response(writer, "405 Method Not Allowed", "application/json", b"", false);
            return;
        }
    }

    let env = match parse_jsonrpc_envelope(body) {
        Ok(e) => e,
        Err(JsonRpcError::InvalidJson) => {
            send_http_response(
                writer,
                "400 Bad Request",
                "application/json",
                b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"Parse error\"}}",
                true,
            );
            return;
        }
        Err(JsonRpcError::MissingMethod) => {
            send_http_response(
                writer,
                "400 Bad Request",
                "application/json",
                b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"Invalid Request\"}}",
                true,
            );
            return;
        }
    };

    let Some(id_raw) = env.id_raw else {
        send_http_response(writer, "202 Accepted", "text/plain", b"", false);
        return;
    };
    if env.method.starts_with("notifications/") {
        send_http_response(writer, "202 Accepted", "text/plain", b"", false);
        return;
    }

    let info = handler.server_info();
    match env.method {
        "initialize" => {
            let negotiated = negotiate_protocol_version(env.params_raw);
            const P1: &[u8] = br#"{"jsonrpc":"2.0","id":"#;
            const P2: &[u8] = br#","result":{"protocolVersion":""#;
            const P3: &[u8] = br#"","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":""#;
            const P4: &[u8] = br#"","version":""#;
            const P5: &[u8] = br#""},"instructions":""#;
            const SUFFIX: &[u8] = br#""}}"#;

            let total_len = P1
                .len()
                .saturating_add(id_raw.len())
                .saturating_add(P2.len())
                .saturating_add(negotiated.len())
                .saturating_add(P3.len())
                .saturating_add(json_escaped_len(info.name))
                .saturating_add(P4.len())
                .saturating_add(json_escaped_len(info.version))
                .saturating_add(P5.len())
                .saturating_add(json_escaped_len(info.instructions))
                .saturating_add(SUFFIX.len());

            if !send_http_header(writer, "200 OK", "application/json", total_len)
                || !writer.write_all(P1)
                || !writer.write_all(id_raw.as_bytes())
                || !writer.write_all(P2)
                || !writer.write_all(negotiated.as_bytes())
                || !writer.write_all(P3)
                || !stream_escaped_str(writer, info.name)
                || !writer.write_all(P4)
                || !stream_escaped_str(writer, info.version)
                || !writer.write_all(P5)
                || !stream_escaped_str(writer, info.instructions)
            {
                return;
            }
            let _ = writer.write_all(SUFFIX);
        }
        "ping" => {
            send_http_parts(
                writer,
                "200 OK",
                "application/json",
                &[br#"{"jsonrpc":"2.0","id":"#, id_raw.as_bytes(), br#","result":{}}"#],
                true,
            );
        }
        "tools/list" => {
            send_http_parts(
                writer,
                "200 OK",
                "application/json",
                &[
                    br#"{"jsonrpc":"2.0","id":"#,
                    id_raw.as_bytes(),
                    br#","result":{"tools":"#,
                    info.tools_json.as_bytes(),
                    br#"}}"#,
                ],
                true,
            );
        }
        "tools/call" => {
            let Some(params) = env.params_raw else {
                send_tool_text(writer, id_raw, "Missing params", true);
                return;
            };
            let Some(tool_name) = json_get_str(params, "name") else {
                send_tool_text(writer, id_raw, "Missing tool name", true);
                return;
            };
            let args_raw = json_get_raw(params, "arguments").unwrap_or("{}");
            handler.call_tool(tool_name, args_raw, id_raw, writer);
        }
        _ => send_jsonrpc_error(writer, id_raw, -32601, "Method not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::parse_content_length_header;

    struct DummyHandler;

    impl McpToolHandler for DummyHandler {
        fn server_info(&self) -> McpServerInfo {
            McpServerInfo {
                name: "dummy-ps5",
                version: "0.2.0",
                instructions: "Test instructions",
                tools_json: r#"[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"msg":{"type":"string"}}}}]"#,
            }
        }

        fn call_tool<W: HttpWriter>(
            &mut self,
            name: &str,
            arguments_json: &str,
            id_raw: &str,
            writer: &mut W,
        ) {
            match name {
                "echo" => {
                    let msg = json_get_str(arguments_json, "msg").unwrap_or("empty");
                    send_tool_text(writer, id_raw, msg, false);
                }
                "img" => {
                    send_tool_image_and_text(writer, id_raw, "image/jpeg", b"/9j/AAAA", r#"{"w":1280}"#);
                }
                _ => send_tool_text(writer, id_raw, "Unknown tool", true),
            }
        }
    }

    fn split_http_response(raw: &[u8]) -> (usize, &str) {
        let s = core::str::from_utf8(raw).unwrap();
        let (hdrs, body) = s.split_once("\r\n\r\n").unwrap();
        let cl = hdrs
            .lines()
            .find_map(parse_content_length_header)
            .expect("Content-Length header");
        assert_eq!(cl, body.len(), "Content-Length must equal exact body byte length");
        (cl, body)
    }

    #[test]
    fn handles_full_streamable_http_lifecycle() {
        let mut h = DummyHandler;

        // GET /mcp -> 405
        let mut out = std::vec::Vec::new();
        handle_mcp_http(HttpMethod::Get, "", &mut h, &mut out);
        assert!(core::str::from_utf8(&out).unwrap().starts_with("HTTP/1.1 405"));

        // Notification -> 202 Accepted
        out.clear();
        handle_mcp_http(
            HttpMethod::Post,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &mut h,
            &mut out,
        );
        assert!(core::str::from_utf8(&out).unwrap().starts_with("HTTP/1.1 202"));

        // Initialize -> 200 OK
        out.clear();
        handle_mcp_http(
            HttpMethod::Post,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            &mut h,
            &mut out,
        );
        let (_, init_body) = split_http_response(&out);
        assert!(init_body.contains(r#""name":"dummy-ps5""#));

        // Image + text tool reply
        out.clear();
        handle_mcp_http(
            HttpMethod::Post,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"img","arguments":{}}}"#,
            &mut h,
            &mut out,
        );
        let (_, img_body) = split_http_response(&out);
        assert!(img_body.contains(r#""type":"image""#));
        assert!(img_body.contains(r#""data":"/9j/AAAA""#));
    }

    #[test]
    fn streams_large_utf8_payload_beyond_2048_bytes_with_exact_content_length() {
        let mut payload = std::string::String::from(r#"{"ok":true,"items":["#);
        for i in 0..80 {
            if i > 0 {
                payload.push(',');
            }
            payload.push_str(&std::format!(
                r#"{{"id":{},"label":"Ação 🎮 \"item\" \\path\\{}"}}"#,
                i, i
            ));
        }
        payload.push_str("]}");
        assert!(payload.len() > 4096);

        let mut out = std::vec::Vec::new();
        send_tool_text(&mut out, "\"req-42\"", &payload, false);
        let (cl, body) = split_http_response(&out);
        assert!(cl > 4096);
        assert!(body.contains(r#""id":"req-42""#));
        assert!(body.contains(r#""isError":false"#));
        assert!(body.contains("Ação 🎮"));
        assert!(body.contains(r#"\\\"item\\\""#));
        assert!(body.contains(r#"\\\\path\\\\79"#));
    }

    #[test]
    fn streaming_fn_aborts_immediately_on_writer_error() {
        struct FailingWriter {
            limit: usize,
            written: usize,
            calls_after_fail: usize,
            failed: bool,
        }
        impl HttpWriter for FailingWriter {
            fn write_all(&mut self, data: &[u8]) -> bool {
                if self.failed {
                    self.calls_after_fail += 1;
                    return false;
                }
                if self.written + data.len() > self.limit {
                    self.failed = true;
                    return false;
                }
                self.written += data.len();
                true
            }
        }

        let mut w = FailingWriter {
            limit: 400,
            written: 0,
            calls_after_fail: 0,
            failed: false,
        };
        let big = "Ação 🎮 ".repeat(200);
        let ok = send_streaming_tool_text(&mut w, "7", &big, false);
        assert!(!ok);
        assert!(w.failed);
        assert_eq!(w.calls_after_fail, 0);
    }

    #[test]
    fn streaming_fn_reports_jsonrpc_error_instead_of_partial_json_on_emit_failure() {
        let mut out = std::vec::Vec::new();
        let ok = send_streaming_tool_text_fn(&mut out, "9", false, |sink| {
            sink.write_str("{\"partial\":")?;
            Err(fmt::Error)
        });
        assert!(!ok);
        let (_, body) = split_http_response(&out);
        assert!(body.contains(r#""error":{"code":-32603"#));
        assert!(!body.contains("partial"));
    }
}
