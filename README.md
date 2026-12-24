# ps5-mcp-core

Fundação reutilizável em **Rust `#![no_std]`** sobre [`renan-marcel/PS5_PayloadSDK`](https://github.com/renan-marcel/PS5_PayloadSDK) para construir **servidores MCP Streamable HTTP (`2025-03-26`) rodando diretamente no PS5** — sem precisar instalar Python ou bridges no PC!

Base oficial compartilhada da [**PS5 MCP Suite**](https://renan-marcel.github.io/ps5-mcp-suite/).

## O que a biblioteca fornece

| Módulo | Responsabilidade |
| :--- | :--- |
| **`crates/ps5-mcp-core`** (`#![no_std]`, 0 deps) | Motor MCP Streamable HTTP `2025-03-26` (`initialize`, `notifications/* -> 202`, `ping`, `tools/list`, `tools/call`, `GET -> 405`, `DELETE -> 204`), respostas `TextContent` **e** `ImageContent` (Base64 zero-copy), parser HTTP/1.1 + JSON zero-allocation, `StackBuf`, `AuthGuard` (PIN 6 dígitos + lockout 30s após 5 erros). |
| **`crates/ps5-mcp-runtime`** (`#![no_std]` + `PS5_PayloadSDK`) | Runtime completo de daemon PS5: persistência de PIN em `/data/<app>/pin.txt` (`0600`), flags `--port` / `--quiet` + arquivo marcador, toast inicial na TV (`ps5_platform::notify`), substituição limpa de instância anterior (`SIGTERM`), loop `poll`/`accept` imune a *speculative preconnect* do Chrome (`250 ms`), CORS, `/favicon.ico -> 204`, `on_tick()` e `on_shutdown()` garantido. |
| **`c_shim/ps5_mcp_shim.c`** | Camada C mínima (`-Wall -Wextra -Werror`) para syscalls/headers FreeBSD do PS5 (`socket`, `listen(16)`, `poll`, `recv_exact`, `sigaction`, `sysctl KERN_PROC_PROC`, `arc4random_buf`). |
| **`examples/hello-mcp`** | Payload funcional de referência (`hello-mcp.elf`) em ~100 linhas de Rust expondo `ps5_hello_info` (firmware + RAM livre/flexível via `PS5_PayloadSDK`) e `ps5_hello_notify` (toast na TV). |

## Como criar um novo servidor MCP nativo no PS5

1. Implemente `McpToolHandler` (`server_info()` + `call_tool()`) e `Ps5McpApp` (`status_json()`, `web_ui_html()`, `handle_api()`, `on_tick()`, `on_shutdown()`).
2. Chame `ps5_mcp_runtime::run_daemon(argc, argv, &CONFIG, &mut app)` no seu `#[no_mangle] pub extern "C" fn main(...)`.
3. Compile com `cargo build --release --target x86_64-unknown-freebsd` e linke com `prospero-clang` + `ps5_mcp_shim.o` + `-lps5platform -lkernel_sys`.

Veja o exemplo completo em [examples/hello-mcp/src/lib.rs](examples/hello-mcp/src/lib.rs).

## Compilação e Testes

```powershell
# Testes unitários e clippy da crate no_std no host
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Build Docker completo (Rust tests + hello-mcp.elf + teste E2E com cliente oficial MCP SDK)
.\build.ps1
```

## Licença

[GPL-3.0-only](LICENSE.txt)
