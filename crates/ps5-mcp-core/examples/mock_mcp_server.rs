//! Host-side mock MCP Streamable HTTP server powered directly by `ps5-mcp-core`,
//! used by `tests/test_mcp_sdk_e2e.py` to verify compatibility with the official MCP SDK.

use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::Instant;

use ps5_mcp_core::auth::{AuthGuard, AuthOutcome};
use ps5_mcp_core::http::{
    parse_content_length_header, parse_http_request_line, parse_pin_header, send_auth_failure,
    send_cors_preflight, send_favicon_204, send_http_response, send_pin_required, HttpMethod,
    HttpWriter,
};
use ps5_mcp_core::buf::write_json_escaped;
use ps5_mcp_core::json::{json_get_str, unescape_json_str};
use ps5_mcp_core::mcp::{
    handle_mcp_http, send_streaming_tool_text_fn, send_tool_image_and_text, send_tool_text,
    McpServerInfo, McpToolHandler,
};
use ps5_mcp_core::CORE_VERSION;

const TOOLS_JSON: &str = r#"[
{"name":"core_echo","description":"Echo a message","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","required":["msg"],"properties":{"msg":{"type":"string"}}}},
{"name":"core_image","description":"Return a 1x1 PNG ImageContent + metadata TextContent","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","properties":{}}},
{"name":"core_large","description":"Return a >4 KiB UTF-8 JSON payload via two-pass streaming","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","properties":{}}}
]"#;

// 1x1 transparent PNG in base64
const TINY_PNG_B64: &[u8] = b"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

struct MockCoreApp;

impl McpToolHandler for MockCoreApp {
    fn server_info(&self) -> McpServerInfo {
        McpServerInfo {
            name: "ps5-mcp-core-mock",
            version: CORE_VERSION,
            instructions: "Mock PS5 MCP server testing ps5-mcp-core.",
            tools_json: TOOLS_JSON,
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
            "core_echo" => {
                let raw = json_get_str(arguments_json, "msg").unwrap_or("");
                let mut dec = [0u8; 256];
                let msg = unescape_json_str(raw, &mut dec);
                send_streaming_tool_text_fn(writer, id_raw, false, |out| {
                    out.write_str("{\"echo\":\"")?;
                    write_json_escaped(out, msg)?;
                    out.write_str("\"}")
                });
            }
            "core_image" => {
                send_tool_image_and_text(
                    writer,
                    id_raw,
                    "image/png",
                    TINY_PNG_B64,
                    r#"{"width":1,"height":1}"#,
                );
            }
            "core_large" => {
                send_streaming_tool_text_fn(writer, id_raw, false, |out| {
                    out.write_str("{\"ok\":true,\"items\":[")?;
                    for i in 0..40 {
                        if i > 0 {
                            out.write_str(",")?;
                        }
                        out.write_str("{\"idx\":")?;
                        write!(out, "{}", i)?;
                        out.write_str(",\"label\":\"")?;
                        write_json_escaped(out, "Ação 🎮 \"quoted\" \\path\\title")?;
                        out.write_str("\"}")?;
                    }
                    out.write_str("],\"count\":40}")
                });
            }
            _ => send_tool_text(writer, id_raw, "Unknown tool", true),
        }
    }
}

fn main() {
    let pin_str = env::args().nth(1).unwrap_or_else(|| "123456".to_string());
    let mut pin = [0u8; 6];
    pin.copy_from_slice(&pin_str.as_bytes()[..6]);
    let mut auth = AuthGuard::new(pin);
    let mut app = MockCoreApp;
    let start = Instant::now();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    println!("READY {port}");
    let _ = std::io::stdout().flush();

    for stream in listener.incoming().flatten() {
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            continue;
        }
        let Some(req) = parse_http_request_line(&first) else {
            continue;
        };

        let mut pin_hdr = String::new();
        let mut content_len = 0usize;
        loop {
            let mut h = String::new();
            let n = reader.read_line(&mut h).unwrap_or(0);
            if n == 0 || h == "\r\n" || h == "\n" {
                break;
            }
            if let Some(p) = parse_pin_header(&h) {
                pin_hdr = p.to_string();
            } else if let Some(cl) = parse_content_length_header(&h) {
                content_len = cl;
            }
        }
        let mut body_bytes = vec![0u8; content_len];
        if content_len > 0 && reader.read_exact(&mut body_bytes).is_err() {
            continue;
        }
        let body = String::from_utf8_lossy(&body_bytes).to_string();

        if req.method == HttpMethod::Options {
            send_cors_preflight(&mut writer);
        } else if req.path == "/favicon.ico" {
            send_favicon_204(&mut writer);
        } else if req.path == "/mcp" || req.path == "/mcp/" {
            if req.method == HttpMethod::Get || req.method == HttpMethod::Delete {
                handle_mcp_http(req.method, "", &mut app, &mut writer);
                continue;
            }
            if pin_hdr.is_empty() {
                send_pin_required(&mut writer);
                continue;
            }
            match auth.verify(pin_hdr.as_bytes(), start.elapsed().as_millis() as u64) {
                AuthOutcome::Accepted => handle_mcp_http(req.method, &body, &mut app, &mut writer),
                other => send_auth_failure(&mut writer, other),
            }
        } else {
            send_http_response(&mut writer, "404 Not Found", "application/json", b"{\"ok\":false}", true);
        }
    }
}
