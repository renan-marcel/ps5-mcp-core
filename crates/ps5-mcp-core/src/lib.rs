//! `ps5-mcp-core`: Zero-allocation `#![no_std]` foundation for running native
//! **MCP Streamable HTTP (`2025-03-26`)** + Web UI + REST API servers directly
//! on PlayStation 5 payloads built with `renan-marcel/PS5_PayloadSDK`.
#![cfg_attr(not(feature = "std"), no_std)]

pub mod auth;
pub mod buf;
pub mod http;
pub mod json;
pub mod mcp;

pub const CORE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const PIN_LEN: usize = 6;
pub const PIN_MAX_TRIES: u32 = 5;
pub const PIN_LOCKOUT_MS: u64 = 30_000;
