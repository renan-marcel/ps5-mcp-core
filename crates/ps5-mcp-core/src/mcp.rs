//! Reusable `#![no_std]` MCP Streamable HTTP (`2025-03-26`) JSON-RPC 2.0 dispatcher.
//!
//! Implement [`McpToolHandler`] for your PS5 payload and pass incoming `/mcp`
//! HTTP requests to [`handle_mcp_http`] to expose a spec-compliant MCP server
//! directly from the console.

use core::fmt::Write;

use crate::buf::{write_json_escaped, StackBuf};
use crate::http::{send_http_parts, send_http_response, HttpMethod, HttpWriter};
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
    /// [`send_tool_text`] or [`send_tool_image_and_text`].
    fn call_tool<W: HttpWriter>(
        &mut self,
        name: &str,
        arguments_json: &str,
        id_raw: &str,
        writer: &mut W,
    );
}

/// Write a standard MCP `TextContent` tool reply (`isError: false | true`).
pub fn send_tool_text<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    payload_text: &str,
    is_error: bool,
) {
    let mut prefix = StackBuf::<160>::new();
    let _ = write!(
        prefix,
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"",
        id_raw
    );
    let mut escaped = StackBuf::<2048>::new();
    write_json_escaped(&mut escaped, payload_text);
    let suffix = if is_error {
        "\"}],\"isError\":true}}"
    } else {
        "\"}],\"isError\":false}}"
    };
    send_http_parts(
        writer,
        "200 OK",
        "application/json",
        &[prefix.as_bytes(), escaped.as_bytes(), suffix.as_bytes()],
        true,
    );
}

/// Write an MCP `ImageContent` (Base64) + `TextContent` (metadata) reply without
/// copying the image buffer — ready for `ps5-screen-mcp` on-console captures.
pub fn send_tool_image_and_text<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    mime_type: &str,
    base64_data: &[u8],
    metadata_text: &str,
) {
    let mut prefix = StackBuf::<256>::new();
    let _ = write!(
        prefix,
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[{{\"type\":\"image\",\"mimeType\":\"{}\",\"data\":\"",
        id_raw, mime_type
    );
    let mid = b"\"},{\"type\":\"text\",\"text\":\"";
    let mut escaped_meta = StackBuf::<1024>::new();
    write_json_escaped(&mut escaped_meta, metadata_text);
    let suffix = b"\"}],\"isError\":false}}";

    send_http_parts(
        writer,
        "200 OK",
        "application/json",
        &[
            prefix.as_bytes(),
            base64_data,
            mid,
            escaped_meta.as_bytes(),
            suffix,
        ],
        true,
    );
}

pub fn send_jsonrpc_error<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    code: i32,
    message: &str,
) {
    let mut body = StackBuf::<384>::new();
    let _ = write!(
        body,
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{},\"message\":\"",
        id_raw, code
    );
    write_json_escaped(&mut body, message);
    let _ = body.write_str("\"}}");
    send_http_response(writer, "200 OK", "application/json", body.as_bytes(), true);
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
            let mut prefix = StackBuf::<320>::new();
            let _ = write!(
                prefix,
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"protocolVersion\":\"{}\",\"capabilities\":{{\"tools\":{{\"listChanged\":false}}}},\"serverInfo\":{{\"name\":\"{}\",\"version\":\"{}\"}},\"instructions\":\"",
                id_raw, negotiated, info.name, info.version
            );
            let mut escaped_instr = StackBuf::<1024>::new();
            write_json_escaped(&mut escaped_instr, info.instructions);
            send_http_parts(
                writer,
                "200 OK",
                "application/json",
                &[prefix.as_bytes(), escaped_instr.as_bytes(), b"\"}}"],
                true,
            );
        }
        "ping" => {
            let mut resp = StackBuf::<128>::new();
            let _ = write!(resp, "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{}}}}", id_raw);
            send_http_response(writer, "200 OK", "application/json", resp.as_bytes(), true);
        }
        "tools/list" => {
            let mut prefix = StackBuf::<128>::new();
            let _ = write!(
                prefix,
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"tools\":",
                id_raw
            );
            send_http_parts(
                writer,
                "200 OK",
                "application/json",
                &[prefix.as_bytes(), info.tools_json.as_bytes(), b"}}"],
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

    struct DummyHandler;

    impl McpToolHandler for DummyHandler {
        fn server_info(&self) -> McpServerInfo {
            McpServerInfo {
                name: "dummy-ps5",
                version: "0.1.0",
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
        let s = core::str::from_utf8(&out).unwrap();
        assert!(s.contains(r#""name":"dummy-ps5""#));

        // Image + text tool reply
        out.clear();
        handle_mcp_http(
            HttpMethod::Post,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"img","arguments":{}}}"#,
            &mut h,
            &mut out,
        );
        let s2 = core::str::from_utf8(&out).unwrap();
        assert!(s2.contains(r#""type":"image""#));
        assert!(s2.contains(r#""data":"/9j/AAAA""#));
    }
}
