"""End-to-end test validating `ps5-mcp-core` with the official MCP Python SDK
`streamable_http_client` + `ClientSession` (TextContent, ImageContent, PIN lockout)."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import httpx
import pytest
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client

REPO_ROOT = Path(__file__).resolve().parents[1]


def _find_cargo() -> str:
    found = shutil.which("cargo")
    if found:
        return found
    home_cargo = Path.home() / ".cargo" / "bin" / ("cargo.exe" if os.name == "nt" else "cargo")
    if home_cargo.is_file():
        return str(home_cargo)
    raise RuntimeError("cargo not found")


@pytest.mark.asyncio
async def test_official_mcp_sdk_against_ps5_mcp_core() -> None:
    cargo = _find_cargo()
    build = subprocess.run(
        [cargo, "build", "--example", "mock_mcp_server", "-p", "ps5-mcp-core"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    assert build.returncode == 0, build.stderr

    bin_name = "mock_mcp_server.exe" if os.name == "nt" else "mock_mcp_server"
    exe = REPO_ROOT / "target" / "debug" / "examples" / bin_name
    proc = subprocess.Popen(
        [str(exe), "778899"],
        cwd=REPO_ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        assert proc.stdout is not None
        ready = proc.stdout.readline().strip()
        assert ready.startswith("READY "), ready
        port = int(ready.split()[1])
        url = f"http://127.0.0.1:{port}/mcp"

        # 1. Missing PIN -> 401 without lockout; favicon -> 204
        async with httpx.AsyncClient() as raw:
            assert (await raw.get(f"http://127.0.0.1:{port}/favicon.ico")).status_code == 204
            r = await raw.post(url, json={"jsonrpc": "2.0", "id": 1, "method": "ping"})
            assert r.status_code == 401
            assert r.json()["error"] == "pin_required"

        # 2. Full MCP SDK session (TextContent + ImageContent!)
        async with httpx.AsyncClient(headers={"Authorization": "Bearer 778899"}) as hc:
            async with streamable_http_client(url, http_client=hc) as (r, w):
                async with ClientSession(r, w) as s:
                    init = await s.initialize()
                    assert init.server_info.name == "ps5-mcp-core-mock"
                    assert init.server_info.version == "0.1.0"

                    tools = await s.list_tools()
                    assert {t.name for t in tools.tools} == {"core_echo", "core_image", "core_large"}

                    echo = await s.call_tool("core_echo", {"msg": "Ação 🎮 \"ps5\" \\rust"})
                    assert not echo.is_error
                    assert json.loads(echo.content[0].text)["echo"] == "Ação 🎮 \"ps5\" \\rust"

                    large = await s.call_tool("core_large", {})
                    assert not large.is_error
                    parsed_large = json.loads(large.content[0].text)
                    assert parsed_large["ok"] is True
                    assert parsed_large["count"] == 40
                    assert len(parsed_large["items"]) == 40
                    assert parsed_large["items"][0]["label"] == "Ação 🎮 \"quoted\" \\path\\title"
                    assert parsed_large["items"][39]["idx"] == 39

                    img = await s.call_tool("core_image", {})
                    assert not img.is_error
                    assert img.content[0].type == "image"
                    assert img.content[0].mime_type == "image/png"
                    assert json.loads(img.content[1].text) == {"width": 1, "height": 1}

        # 3. 5 wrong PINs trigger HTTP 429 lockout
        async with httpx.AsyncClient(headers={"X-PIN": "000000"}) as bad:
            for _ in range(4):
                assert (await bad.post(url, json={"jsonrpc": "2.0", "id": 1, "method": "ping"})).status_code == 401
            assert (await bad.post(url, json={"jsonrpc": "2.0", "id": 1, "method": "ping"})).status_code == 429
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
