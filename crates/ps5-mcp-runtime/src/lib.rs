//! Reusable `#![no_std]` PS5 daemon runtime built on `renan-marcel/PS5_PayloadSDK`
//! and `ps5-mcp-core`.
//!
//! Provides PIN persistence (`/data/<app>/pin.txt`), `--port` / `--quiet` flags,
//! startup TV notification toast, Chrome preconnect-safe HTTP/1.1 + MCP Streamable
//! HTTP (`/mcp`) accept loop, `on_tick` timers, and guaranteed `SIGTERM` teardown.
#![no_std]

use core::ffi::{c_char, c_int, CStr};
use core::fmt::Write;
use core::time::Duration;

use ps5_mcp_core::auth::{is_valid_pin_bytes, AuthGuard, AuthOutcome};
use ps5_mcp_core::buf::StackBuf;
use ps5_mcp_core::http::{
    parse_content_length_header, parse_http_request_line, parse_pin_header, send_auth_failure,
    send_cors_preflight, send_favicon_204, send_http_response, send_pin_required, HttpMethod,
    HttpRequestLine, HttpWriter,
};
use ps5_mcp_core::mcp::{handle_mcp_http, McpToolHandler};
use ps5_mcp_core::PIN_LEN;

pub const MAX_HTTP_BODY: usize = 8192;

pub mod ffi {
    use core::ffi::{c_char, c_int};

    extern "C" {
        pub fn ps5_mcp_install_signals();
        pub fn ps5_mcp_stop_requested() -> c_int;
        pub fn ps5_mcp_file_exists(path: *const c_char) -> c_int;
        pub fn ps5_mcp_random_bytes(buf: *mut u8, len: usize);
        pub fn ps5_mcp_tcp_listen(port: u16) -> c_int;
        pub fn ps5_mcp_poll_read(fd: c_int, timeout_ms: c_int) -> c_int;
        pub fn ps5_mcp_accept(listen_fd: c_int) -> c_int;
        pub fn ps5_mcp_send_all(fd: c_int, buf: *const u8, len: usize) -> c_int;
        pub fn ps5_mcp_recv_exact(fd: c_int, buf: *mut u8, len: usize, timeout_ms: c_int) -> c_int;
        pub fn ps5_mcp_recv_byte(fd: c_int, out: *mut u8, timeout_ms: c_int) -> c_int;
        pub fn ps5_mcp_fw_string(out_buf: *mut c_char, out_cap: usize) -> usize;
        pub fn ps5_mcp_replace_previous(comm_prefix: *const c_char);
    }
}

/// Socket wrapper implementing [`HttpWriter`] for zero-allocation scattered sends.
pub struct FdWriter {
    pub fd: c_int,
}

impl HttpWriter for FdWriter {
    fn write_all(&mut self, data: &[u8]) -> bool {
        unsafe { ffi::ps5_mcp_send_all(self.fd, data.as_ptr(), data.len()) == 0 }
    }
}

/// Configuration for a PS5 MCP daemon powered by `ps5-mcp-runtime`.
pub struct DaemonConfig {
    /// Display name for startup toasts (e.g. `"ps5-inputd"`).
    pub app_name: &'static str,
    /// Version string (e.g. `env!("CARGO_PKG_VERSION")`).
    pub version: &'static str,
    /// Process `ki_comm` prefix used to gracefully replace an earlier instance.
    pub comm_prefix: &'static CStr,
    /// Data directory (e.g. `c"/data/ps5-hello-mcp"`).
    pub data_dir: &'static CStr,
    /// Persisted 6-digit PIN file path (e.g. `c"/data/ps5-hello-mcp/pin.txt"`).
    pub pin_path: &'static CStr,
    /// Marker file that silences the startup TV toast (e.g. `c"/data/ps5-hello-mcp/quiet"`).
    pub quiet_path: &'static CStr,
    /// Default listening TCP/HTTP port.
    pub default_port: u16,
}

/// Immutable-after-start firmware state stored on an application struct and
/// initialized once from [`Ps5McpApp::on_start`] before any tick or HTTP request.
pub struct RuntimeFirmware {
    buf: StackBuf<64>,
}

impl Default for RuntimeFirmware {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeFirmware {
    pub const fn new() -> Self {
        Self {
            buf: StackBuf::new(),
        }
    }

    pub fn set(&mut self, fw: &str) {
        self.buf.clear();
        if !fw.is_empty() && self.buf.write_str(fw).is_err() {
            self.buf.clear();
            let _ = self.buf.write_str("unavailable");
        }
    }

    pub fn as_str(&self) -> &str {
        if self.buf.is_empty() {
            "unavailable"
        } else {
            self.buf.as_str()
        }
    }
}

/// Application hooks implemented by every PS5 MCP daemon.
pub trait Ps5McpApp: McpToolHandler {
    /// Called once by [`run_daemon`] with the resolved PS5 firmware string
    /// BEFORE the first [`Self::on_tick`] and BEFORE accepting any HTTP/MCP
    /// connections. Store `fw` in a [`RuntimeFirmware`] field so every MCP tool
    /// sees the firmware immediately without waiting for `GET /api/status`.
    fn on_start(&mut self, _fw: &str) {}

    /// Read-only view of the initialized firmware string (no extra syscalls or globals).
    fn firmware_str(&self) -> &str {
        "unavailable"
    }

    /// Fill `out` with the JSON body returned by `GET /api/status` (unauthenticated).
    fn status_json(&mut self, fw: &str, out: &mut StackBuf<512>);

    /// Optional embedded HTML page served at `GET /`.
    fn web_ui_html(&self) -> Option<&'static str> {
        None
    }

    /// Handle custom authenticated `/api/*` REST routes.
    /// Returns `(handled, shutdown_requested)`.
    fn handle_api<W: HttpWriter>(
        &mut self,
        _req: HttpRequestLine<'_>,
        _body: &str,
        _fw: &str,
        _writer: &mut W,
    ) -> (bool, bool) {
        (false, false)
    }

    /// Periodic maintenance hook called every ~250–500 ms (e.g. deadman timers, process monitors).
    fn on_tick(&mut self, _now_ms: u64) {}

    /// Guaranteed teardown hook called before daemon exit (on `POST /api/shutdown`, `SIGTERM`, `SIGINT`).
    fn on_shutdown(&mut self) {}
}

pub fn now_ms() -> u64 {
    ps5_platform::time::monotonic()
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn stop_requested() -> bool {
    unsafe { ffi::ps5_mcp_stop_requested() != 0 }
}

pub fn sleep_interruptible(ms: u32) {
    let mut remaining = ms;
    while remaining > 0 {
        if stop_requested() {
            break;
        }
        let step = remaining.min(50);
        let _ = ps5_platform::time::sleep(Duration::from_millis(step as u64));
        remaining -= step;
    }
}

fn load_or_create_pin(cfg: &DaemonConfig) -> [u8; PIN_LEN] {
    let _ = ps5_platform::fs::create_dir(cfg.data_dir);

    if let Ok(mut f) = ps5_platform::fs::File::open(cfg.pin_path) {
        let mut raw = [0u8; 16];
        if f.read_exact(&mut raw[..PIN_LEN]).is_ok() && is_valid_pin_bytes(&raw[..PIN_LEN]) {
            let mut pin = [0u8; PIN_LEN];
            pin.copy_from_slice(&raw[..PIN_LEN]);
            return pin;
        }
    }

    let mut rand = [0u8; PIN_LEN];
    unsafe { ffi::ps5_mcp_random_bytes(rand.as_mut_ptr(), PIN_LEN) };
    let mut pin = [0u8; PIN_LEN];
    for i in 0..PIN_LEN {
        pin[i] = b'0' + (rand[i] % 10);
    }

    let _ = ps5_platform::fs::remove_file(cfg.pin_path);
    if let Ok(mut f) = ps5_platform::fs::File::create_new(cfg.pin_path) {
        let mut line = [0u8; PIN_LEN + 1];
        line[..PIN_LEN].copy_from_slice(&pin);
        line[PIN_LEN] = b'\n';
        let _ = f.write_all(&line);
        let _ = f.close();
    }
    pin
}

fn parse_args(argc: c_int, argv: *const *const c_char, cfg: &DaemonConfig) -> (u16, bool) {
    let mut port = cfg.default_port;
    let mut quiet = unsafe { ffi::ps5_mcp_file_exists(cfg.quiet_path.as_ptr()) != 0 };

    if argc <= 1 || argv.is_null() {
        return (port, quiet);
    }
    let mut i = 1isize;
    while i < argc as isize {
        let ptr = unsafe { *argv.offset(i) };
        if !ptr.is_null() {
            if let Ok(arg) = unsafe { CStr::from_ptr(ptr) }.to_str() {
                if arg == "--quiet" || arg == "-q" {
                    quiet = true;
                } else if arg == "--port" || arg == "-p" {
                    if i + 1 < argc as isize {
                        i += 1;
                        let next_ptr = unsafe { *argv.offset(i) };
                        if !next_ptr.is_null() {
                            if let Ok(pstr) = unsafe { CStr::from_ptr(next_ptr) }.to_str() {
                                if let Ok(p) = pstr.parse::<u16>() {
                                    if p > 0 {
                                        port = p;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    (port, quiet)
}

fn read_line<A: Ps5McpApp>(
    cfd: c_int,
    out: &mut [u8],
    app: &mut A,
    idle_timeout_ms: u32,
) -> Option<usize> {
    let mut len = 0usize;
    let mut waited_ms = 0u32;
    loop {
        if stop_requested() {
            return None;
        }
        app.on_tick(now_ms());

        let mut byte = 0u8;
        let rc = unsafe { ffi::ps5_mcp_recv_byte(cfd, &mut byte, 250) };
        if rc == 0 {
            waited_ms = waited_ms.saturating_add(250);
            if waited_ms >= idle_timeout_ms {
                return None;
            }
            continue;
        }
        if rc < 0 {
            return None;
        }
        waited_ms = 0;
        if byte == b'\n' {
            return Some(len);
        }
        if byte == b'\r' {
            continue;
        }
        if len < out.len() {
            out[len] = byte;
            len += 1;
        }
    }
}

/// Handle one incoming HTTP/1.1 connection. Returns `true` if shutdown was requested.
fn handle_connection<A: Ps5McpApp>(
    cfd: c_int,
    fw_str: &str,
    auth: &mut AuthGuard,
    app: &mut A,
) -> bool {
    let mut first_buf = [0u8; 512];
    // 250 ms first-line timeout drops speculative browser preconnect sockets immediately.
    let Some(n) = read_line(cfd, &mut first_buf, app, 250) else {
        return false;
    };
    let Ok(first_str) = core::str::from_utf8(&first_buf[..n]) else {
        return false;
    };
    let Some(req) = parse_http_request_line(first_str) else {
        return false;
    };

    let mut pin_buf = [0u8; 32];
    let mut pin_len = 0usize;
    let mut content_length = 0usize;
    let mut hdr_buf = [0u8; 512];

    for _ in 0..64 {
        let Some(hn) = read_line(cfd, &mut hdr_buf, app, 2000) else {
            break;
        };
        if hn == 0 {
            break;
        }
        if let Ok(line) = core::str::from_utf8(&hdr_buf[..hn]) {
            if let Some(p) = parse_pin_header(line) {
                let bytes = p.as_bytes();
                let copy = bytes.len().min(pin_buf.len());
                pin_buf[..copy].copy_from_slice(&bytes[..copy]);
                pin_len = copy;
            } else if let Some(cl) = parse_content_length_header(line) {
                content_length = cl;
            }
        }
    }

    let mut writer = FdWriter { fd: cfd };

    if req.method == HttpMethod::Options {
        send_cors_preflight(&mut writer);
        return false;
    }

    if (req.method == HttpMethod::Get || req.method == HttpMethod::Head)
        && req.path == "/favicon.ico"
    {
        send_favicon_204(&mut writer);
        return false;
    }

    if (req.method == HttpMethod::Get || req.method == HttpMethod::Head)
        && (req.path == "/" || req.path == "/index.html")
    {
        if let Some(html) = app.web_ui_html() {
            send_http_response(
                &mut writer,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
                req.method != HttpMethod::Head,
            );
        } else {
            send_http_response(
                &mut writer,
                "200 OK",
                "text/plain",
                b"PS5 MCP Server running. Endpoint: POST /mcp\n",
                req.method != HttpMethod::Head,
            );
        }
        return false;
    }

    if req.method == HttpMethod::Get && req.path == "/api/status" {
        let mut status = StackBuf::<512>::new();
        app.status_json(fw_str, &mut status);
        if status.is_overflowed() || status.is_empty() {
            send_http_response(
                &mut writer,
                "500 Internal Server Error",
                "application/json",
                b"{\"ok\":false,\"error\":\"status_serialization_overflow\"}",
                true,
            );
        } else {
            send_http_response(
                &mut writer,
                "200 OK",
                "application/json",
                status.as_bytes(),
                true,
            );
        }
        return false;
    }

    // Native Streamable HTTP MCP endpoint (`/mcp`)
    if req.path == "/mcp" || req.path == "/mcp/" {
        if req.method == HttpMethod::Get || req.method == HttpMethod::Delete {
            handle_mcp_http(req.method, "", app, &mut writer);
            return false;
        }
        if pin_len == 0 {
            send_pin_required(&mut writer);
            return false;
        }
        match auth.verify(&pin_buf[..pin_len], now_ms()) {
            AuthOutcome::Accepted => {}
            other => {
                send_auth_failure(&mut writer, other);
                return false;
            }
        }
        if content_length > MAX_HTTP_BODY {
            send_http_response(
                &mut writer,
                "413 Payload Too Large",
                "application/json",
                b"{\"ok\":false,\"error\":\"payload_too_large\"}",
                true,
            );
            return false;
        }
        let mut body_buf = [0u8; MAX_HTTP_BODY];
        if content_length > 0 {
            let rc = unsafe {
                ffi::ps5_mcp_recv_exact(cfd, body_buf.as_mut_ptr(), content_length, 3000)
            };
            if rc != 0 {
                send_http_response(
                    &mut writer,
                    "408 Request Timeout",
                    "application/json",
                    b"{\"ok\":false,\"error\":\"incomplete_body\"}",
                    true,
                );
                return false;
            }
        }
        let body_str = core::str::from_utf8(&body_buf[..content_length]).unwrap_or("");
        handle_mcp_http(req.method, body_str, app, &mut writer);
        return false;
    }

    // Authenticated `/api/*` REST routes
    if req.path.starts_with("/api/") {
        if content_length > MAX_HTTP_BODY {
            send_http_response(
                &mut writer,
                "413 Payload Too Large",
                "application/json",
                b"{\"ok\":false,\"error\":\"payload_too_large\"}",
                true,
            );
            return false;
        }
        let mut body_buf = [0u8; MAX_HTTP_BODY];
        if content_length > 0 {
            let _ = unsafe {
                ffi::ps5_mcp_recv_exact(cfd, body_buf.as_mut_ptr(), content_length, 2000)
            };
        }
        if pin_len == 0 {
            send_pin_required(&mut writer);
            return false;
        }
        match auth.verify(&pin_buf[..pin_len], now_ms()) {
            AuthOutcome::Accepted => {}
            other => {
                send_auth_failure(&mut writer, other);
                return false;
            }
        }
        if req.method == HttpMethod::Post && req.path == "/api/shutdown" {
            send_http_response(
                &mut writer,
                "200 OK",
                "application/json",
                b"{\"ok\":true,\"action\":\"shutdown\"}",
                true,
            );
            return true;
        }
        let body_str = core::str::from_utf8(&body_buf[..content_length]).unwrap_or("");
        let (handled, shutdown) = app.handle_api(req, body_str, fw_str, &mut writer);
        if !handled {
            send_http_response(
                &mut writer,
                "404 Not Found",
                "application/json",
                b"{\"ok\":false,\"error\":\"not_found\"}",
                true,
            );
        }
        return shutdown;
    }

    send_http_response(
        &mut writer,
        "404 Not Found",
        "application/json",
        b"{\"ok\":false,\"error\":\"not_found\"}",
        true,
    );
    false
}

/// Entry point helper that boots and runs a complete PS5 MCP Streamable HTTP daemon.
pub fn run_daemon<A: Ps5McpApp>(
    argc: c_int,
    argv: *const *const c_char,
    cfg: &DaemonConfig,
    app: &mut A,
) -> c_int {
    unsafe {
        ffi::ps5_mcp_install_signals();
        ffi::ps5_mcp_replace_previous(cfg.comm_prefix.as_ptr());
    }

    let (port, quiet) = parse_args(argc, argv, cfg);
    let pin = load_or_create_pin(cfg);
    let mut auth = AuthGuard::new(pin);

    let mut fw_buf = [0u8; 64];
    let fw_len = unsafe { ffi::ps5_mcp_fw_string(fw_buf.as_mut_ptr().cast(), fw_buf.len()) }
        .min(fw_buf.len());
    let fw_str = match core::str::from_utf8(&fw_buf[..fw_len]) {
        Ok(s) if !s.is_empty() => s,
        _ => "unavailable",
    };

    // Deliver the resolved firmware to the application before opening the
    // listener, running the first on_tick, or accepting any HTTP/MCP requests.
    app.on_start(fw_str);

    let listen_fd = unsafe { ffi::ps5_mcp_tcp_listen(port) };
    if listen_fd < 0 {
        if !quiet {
            let mut msg = StackBuf::<160>::new();
            let _ = write!(msg, "{} v{}: erro porta {}", cfg.app_name, cfg.version, port);
            let _ = ps5_platform::notify(msg.as_str());
        }
        return 1;
    }

    if !quiet {
        let pin_str = core::str::from_utf8(&pin).unwrap_or("------");
        let mut toast = StackBuf::<192>::new();
        let _ = write!(
            toast,
            "{} v{}\nMCP :{} /mcp | PIN: {}",
            cfg.app_name, cfg.version, port, pin_str
        );
        let _ = ps5_platform::notify(toast.as_str());
    }

    while !stop_requested() {
        app.on_tick(now_ms());
        let ready = unsafe { ffi::ps5_mcp_poll_read(listen_fd, 500) };
        if ready <= 0 {
            continue;
        }
        let cfd = unsafe { ffi::ps5_mcp_accept(listen_fd) };
        if cfd < 0 {
            continue;
        }
        let shutdown = handle_connection(cfd, fw_str, &mut auth, app);
        unsafe { ps5_sys::close(cfd) };
        if shutdown {
            break;
        }
    }

    app.on_shutdown();
    unsafe { ps5_sys::close(listen_fd) };
    0
}
