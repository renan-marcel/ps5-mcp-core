//! Minimal reference PS5 MCP Streamable HTTP payload built with `ps5-mcp-core`
//! and `ps5-mcp-runtime` on `renan-marcel/PS5_PayloadSDK`.
#![cfg_attr(not(test), no_std)]

use core::ffi::{c_char, c_int};
use core::fmt::Write;

use ps5_mcp_core::buf::{write_json_escaped, StackBuf};
use ps5_mcp_core::http::HttpWriter;
use ps5_mcp_core::json::{json_get_str, unescape_json_str};
use ps5_mcp_core::mcp::{send_streaming_tool_text_fn, send_tool_text, McpServerInfo, McpToolHandler};
use ps5_mcp_runtime::{run_daemon, DaemonConfig, Ps5McpApp, RuntimeFirmware};

const TOOLS_JSON: &str = r#"[
{"name":"ps5_hello_info","description":"Return PS5 firmware and live memory statistics from PS5_PayloadSDK.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","properties":{}}},
{"name":"ps5_hello_notify","description":"Display a custom notification toast on the PS5 TV screen.","annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false},"inputSchema":{"type":"object","required":["message"],"properties":{"message":{"type":"string","description":"UTF-8 message to display on the PS5."}}}}
]"#;

const WEB_UI: &str = r#"<!DOCTYPE html><meta charset="utf-8"><title>hello-mcp (PS5)</title>
<body style="background:#070b14;color:#f1f5f9;font:15px system-ui;padding:24px">
<h2>hello-mcp · PS5 MCP Streamable HTTP</h2>
<p>Powered by <code>ps5-mcp-core</code> + <code>PS5_PayloadSDK</code>. Endpoint: <code>POST /mcp</code>.</p>
<pre id="st">Loading...</pre>
<script>fetch('/api/status').then(r=>r.json()).then(j=>st.textContent=JSON.stringify(j,null,2));</script>
</body>"#;

struct HelloApp {
    fw: RuntimeFirmware,
}

impl HelloApp {
    const fn new() -> Self {
        Self {
            fw: RuntimeFirmware::new(),
        }
    }
}

impl McpToolHandler for HelloApp {
    fn server_info(&self) -> McpServerInfo {
        McpServerInfo {
            name: "hello-mcp",
            version: env!("CARGO_PKG_VERSION"),
            instructions: "Reference PS5 MCP Streamable HTTP server built with ps5-mcp-core.",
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
            "ps5_hello_info" => {
                let mut info = ps5_sys::MemoryInfo::default();
                let ok_mem = unsafe { ps5_sys::ps5_memory_info_query(&mut info) };
                let fw = self.firmware_str();
                send_streaming_tool_text_fn(writer, id_raw, false, |out| {
                    out.write_str("{\"ok\":true,\"firmware\":\"")?;
                    write_json_escaped(out, fw)?;
                    write!(
                        out,
                        "\",\"memory_ok\":{},\"direct_free\":{},\"flexible_available\":{}}}",
                        ok_mem, info.direct_free, info.flexible_available
                    )
                });
            }
            "ps5_hello_notify" => {
                let Some(raw) = json_get_str(arguments_json, "message") else {
                    send_tool_text(writer, id_raw, "missing required 'message'", true);
                    return;
                };
                let mut decoded = [0u8; 256];
                let msg = unescape_json_str(raw, &mut decoded);
                match ps5_platform::notify(msg) {
                    Ok(()) => send_tool_text(writer, id_raw, "{\"ok\":true,\"sent\":true}", false),
                    Err(_) => send_tool_text(writer, id_raw, "sceKernelSendNotificationRequest failed", true),
                }
            }
            _ => send_tool_text(writer, id_raw, "Unknown tool", true),
        }
    }
}

impl Ps5McpApp for HelloApp {
    fn on_start(&mut self, fw: &str) {
        self.fw.set(fw);
    }

    fn firmware_str(&self) -> &str {
        self.fw.as_str()
    }

    fn status_json(&mut self, fw: &str, out: &mut StackBuf<512>) {
        let _ = (|| -> core::fmt::Result {
            out.write_str("{\"ok\":true,\"name\":\"hello-mcp\",\"version\":\"")?;
            write_json_escaped(out, env!("CARGO_PKG_VERSION"))?;
            out.write_str("\",\"firmware\":\"")?;
            write_json_escaped(out, fw)?;
            out.write_str("\",\"mcp_endpoint\":\"/mcp\"}")
        })();
    }

    fn web_ui_html(&self) -> Option<&'static str> {
        Some(WEB_UI)
    }
}

const CONFIG: DaemonConfig = DaemonConfig {
    app_name: "hello-mcp",
    version: env!("CARGO_PKG_VERSION"),
    comm_prefix: c"hello-mcp",
    data_dir: c"/data/ps5-hello-mcp",
    pin_path: c"/data/ps5-hello-mcp/pin.txt",
    quiet_path: c"/data/ps5-hello-mcp/quiet",
    default_port: 9099,
};

#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn main(argc: c_int, argv: *const *const c_char, _envp: *const *const c_char) -> c_int {
    let mut app = HelloApp::new();
    run_daemon(argc, argv, &CONFIG, &mut app)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    extern "C" {
        fn abort() -> !;
    }
    unsafe { abort() }
}
