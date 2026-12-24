# syntax=docker/dockerfile:1
FROM rust:1.91-slim-trixie AS builder

RUN rustup target add x86_64-unknown-freebsd && \
    rustup component add clippy && \
    apt-get update && \
    apt-get install -y --no-install-recommends \
        ca-certificates clang-19 llvm-19 lld-19 make unzip wget \
        python3 python3-venv python3-pip && \
    rm -rf /var/lib/apt/lists/*

ENV PATH="/opt/sdk/bin:/usr/lib/llvm-19/bin:${PATH}"

WORKDIR /src

# Install pinned renan-marcel/PS5_PayloadSDK into /opt/sdk
COPY docker/sdk.ref /tmp/sdk.ref
COPY .cache/sdk.tar /tmp/sdk.tar
RUN set -eu; \
    SDK_REF="$(tr -d '\r\n' < /tmp/sdk.ref)"; \
    mkdir -p /tree; \
    tar -xf /tmp/sdk.tar -C /tree; \
    sed -i 's/\r$//' /tree/platform/tools/setup-sdk.sh /tree/host/bin/prospero-clang /tree/host/bin/prospero-clang++; \
    bash /tree/platform/tools/setup-sdk.sh /opt/sdk "$SDK_REF" /tmp/sdk-cache; \
    rm -rf /tmp/sdk.tar /tmp/sdk-cache

COPY Cargo.toml ./
COPY c_shim/ ./c_shim/
COPY crates/ ./crates/
COPY examples/ ./examples/
COPY tests/ ./tests/

# Attach the pinned Rust SDK crates from PS5_PayloadSDK
RUN mkdir -p /src/sdk && \
    cp -R /tree/rust/ps5-platform /tree/rust/ps5-sys /src/sdk/

# 1. Host unit tests and clippy on ps5-mcp-core
RUN cargo test --workspace && \
    cargo clippy --workspace --all-targets -- -D warnings

# 2. Cross-compile reference PS5 payload (hello-mcp.elf) with prospero-clang
RUN set -eu; \
    mkdir -p /out; \
    prospero-clang -std=gnu11 -Wall -Wextra -Werror -O2 \
        -c /src/c_shim/ps5_mcp_shim.c -o /tmp/ps5_mcp_shim.o; \
    RUSTFLAGS="-D warnings -C relocation-model=pic -C force-unwind-tables=yes" \
        cargo build --manifest-path /src/examples/hello-mcp/Cargo.toml \
            --release --target x86_64-unknown-freebsd; \
    prospero-clang -Wl,-u,main \
        /src/examples/hello-mcp/target/x86_64-unknown-freebsd/release/libhello_mcp.a \
        /tmp/ps5_mcp_shim.o \
        -lps5platform -lkernel_sys \
        -o /out/hello-mcp.elf; \
    llvm-readelf -l /out/hello-mcp.elf | grep LOAD

# 3. Official MCP Python SDK Streamable HTTP E2E test against ps5-mcp-core
RUN set -eu; \
    python3 -m venv /opt/venv; \
    /opt/venv/bin/pip install --no-cache-dir "mcp>=2.4,<3" httpx pytest pytest-asyncio; \
    /opt/venv/bin/pytest -v /src/tests/test_mcp_sdk_e2e.py

FROM scratch AS out
COPY --from=builder /out/hello-mcp.elf /hello-mcp.elf
