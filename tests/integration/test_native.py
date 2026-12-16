"""Exercise the native binary through its public stdio connection."""

import asyncio
import json
import os
import subprocess
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
PATTERN = "max_dir_search_files|LARGEFILE_MAX_DIR_SEARCH_FILES"


@pytest.fixture(scope="session")
def native_binary() -> Path:
    subprocess.run(["cargo", "build", "--locked"], cwd=ROOT, check=True, timeout=600)
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    name = "largefile-mcp.exe" if os.name == "nt" else "largefile-mcp"
    binary = ROOT / target / "debug" / name
    assert binary.is_file()
    return binary


@pytest.fixture
def search_inputs(tmp_path: Path) -> list[Path]:
    """Reproduce the 1.1.0 search workload without needing a historical checkout."""
    lines = {
        "src/config.py": {
            120: "    max_dir_search_files: int = _env_int(",
            121: '        "LARGEFILE_MAX_DIR_SEARCH_FILES", 10000, minimum=1',
        },
        "src/tools.py": {
            1414: "        if files_visited > config.max_dir_search_files:",
            1641: "            if files_visited > config.max_dir_search_files:",
        },
        "tests/unit/test_tools_find_files.py": {
            134: '        with patch.object(config, "max_dir_search_files", 10):',
        },
        "tests/unit/test_tools_search_directory.py": {
            320: "    def test_max_files_cap_truncates(self, tmp_path: Path) -> None:",
            321: '        """files_visited > max_dir_search_files sets truncated=True and stops the walk."""',
            326: "            mock_cfg.max_dir_search_files = 2",
        },
        "README.md": {1: "# Largefile MCP Server"},
    }
    for name, rows in lines.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            "".join(rows.get(n, "") + "\n" for n in range(1, max(rows) + 1)),
            encoding="utf-8",
            newline="\n",
        )
    return [tmp_path / name for name in ("src", "tests", "README.md")]


def message(method: str, params: dict, request_id: int | str | None = None) -> bytes:
    data = {"jsonrpc": "2.0", "method": method, "params": params}
    if request_id is not None:
        data["id"] = request_id
    return json.dumps(data, ensure_ascii=False).encode() + b"\n"


def call(request_id: int | str, name: str, **arguments: object) -> bytes:
    return message("tools/call", {"name": name, "arguments": arguments}, request_id)


async def receive(process: asyncio.subprocess.Process) -> tuple[dict, int]:
    raw = await asyncio.wait_for(process.stdout.readline(), 10)
    assert raw.endswith(b"\n"), f"Missing protocol frame, got {raw!r}"
    result = json.loads(raw)
    assert result["jsonrpc"] == "2.0"
    return result, len(raw)


@asynccontextmanager
async def server(
    binary: Path, cwd: Path, **settings: str
) -> AsyncIterator[asyncio.subprocess.Process]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("LARGEFILE_")}
    env.update(LARGEFILE_BACKUP_DIR=str(cwd / "backups"), **settings)
    process = await asyncio.create_subprocess_exec(
        binary,
        cwd=cwd,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        env=env,
    )
    try:
        process.stdin.write(
            message(
                "initialize",
                {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "test", "version": "1"},
                },
                0,
            )
        )
        initialized, _ = await receive(process)
        assert initialized["id"] == 0
        assert initialized["result"]["serverInfo"]["name"] == "largefile"
        assert "tools" in initialized["result"]["capabilities"]
        process.stdin.write(message("notifications/initialized", {}))
        yield process
    finally:
        try:
            stdout, _ = await asyncio.wait_for(process.communicate(b""), 10)
            assert process.returncode == 0
            assert not stdout
        except TimeoutError:
            process.kill()
            await process.wait()
            raise


def test_discovery_and_concurrent_calls(native_binary, tmp_path, search_inputs):
    async def run():
        async with server(native_binary, tmp_path) as process:
            process.stdin.write(
                message("tools/list", {}, 1)
                + call("1", "unknown")
                + call(
                    2,
                    "search_directory",
                    absolute_dir_path=str(search_inputs[0]),
                    pattern=PATTERN,
                    regex=True,
                )
                + message("ping", {}, 3)
            )
            replies = [(await receive(process))[0] for _ in range(4)]
            by_id = {reply["id"]: reply for reply in replies}
            tools = by_id[1]["result"]["tools"]
            assert all("outputSchema" not in tool for tool in tools)
            assert tools == []
            assert by_id["1"]["error"]["code"] == -32601
            assert "tools/list" in by_id["1"]["error"]["message"]
            retired = by_id[2]["result"]
            assert retired["isError"]
            assert "mode" in retired["content"][0]["text"]
            assert "result" in by_id[3]

    asyncio.run(run())


def test_paused_reader_limits_intake_until_replies_drain(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as process:
            ids = {f"{i}:" + "x" * 4096 for i in range(512)}
            process.stdin.write(b"".join(call(i, "unknown") for i in ids))
            # Exceed both pipe buffers and the client's own read-ahead.
            drain = asyncio.create_task(process.stdin.drain())
            _, pending = await asyncio.wait([drain], timeout=2)
            while ids:
                reply, _ = await receive(process)
                ids.remove(reply["id"])
            await asyncio.wait_for(drain, 10)
            assert pending, "server kept reading requests while stdout was blocked"
            process.stdin.write(message("ping", {}, 1))
            response, _ = await receive(process)
            assert response["id"] == 1 and "result" in response

    asyncio.run(run())


def test_malformed_and_cancelled_calls_leave_connection_usable(native_binary, tmp_path):
    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_OUTPUT_BYTES="120"
        ) as process:
            process.stdin.write(
                message("tools/call", {"name": "unknown", "arguments": []}, 4)
            )
            failed, size = await receive(process)
            assert failed["id"] == 4
            assert failed["error"]["code"] == -32602
            assert size <= 120
            assert "parameters" in failed["error"]["message"]
            for request_id in range(5, 69, 2):
                process.stdin.write(
                    call(request_id, "unknown")
                    + message("notifications/cancelled", {"requestId": request_id})
                    + message("tools/list", {}, request_id + 1)
                )
                response, _ = await receive(process)
                if response["id"] == request_id:
                    assert "error" in response
                    response, _ = await receive(process)
                assert (
                    response["id"] == request_id + 1 and "tools" in response["result"]
                )

    asyncio.run(run())


@pytest.mark.parametrize(
    ("tokens", "byte_limit", "limit"),
    [("1234", "999999", 4936), ("bad", "4936", 4936), ("", "bad", 8000)],
)
def test_wire_budget(native_binary, tmp_path, tokens, byte_limit, limit):
    async def run():
        async with server(
            native_binary,
            tmp_path,
            LARGEFILE_MAX_OUTPUT_TOKENS=tokens,
            LARGEFILE_MAX_OUTPUT_BYTES=byte_limit,
        ) as process:
            request_id = '🙂\n"\\\0' * ((limit - 190) // 16)
            process.stdin.write(call(request_id, "search_content"))
            response, size = await receive(process)
            assert response["id"] == request_id
            assert size == limit
            assert response["result"]["isError"]
            assert "delivery=clipped" in response["result"]["content"][0]["text"]

    asyncio.run(run())


def test_impossible_envelope(native_binary, tmp_path):
    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_OUTPUT_TOKENS="1"
        ) as process:
            process.stdin.write(call(1, "unknown"))
            response, _ = await receive(process)
            assert response["id"] == 1
            assert "raise" in response["error"]["message"].lower()
            assert "budget" in response["error"]["message"]

    asyncio.run(run())
