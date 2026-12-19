"""Exercise the native binary through its public stdio connection."""

import asyncio
import errno
import fnmatch
import hashlib
import json
import os
import shlex
import stat
import struct
import subprocess
import sys
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path

import pytest
from pathspec import GitIgnoreSpec

ROOT = Path(__file__).resolve().parents[2]
PATTERN = "max_dir_search_files|LARGEFILE_MAX_DIR_SEARCH_FILES"


@pytest.fixture(scope="session")
def native_binary() -> Path:
    if installed := os.environ.get("LARGEFILE_TEST_BINARY"):
        return Path(installed).resolve(strict=True)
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
    env["LARGEFILE_BACKUP_DIR"] = str(cwd / "backups")
    env.update(settings)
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
            assert {t["name"] for t in tools} == {
                "read_content",
                "read_enclosing",
                "get_overview",
                "list_directory",
                "search",
                "search_content",
                "find_files",
                "edit_content",
                "revert_edit",
            }
            for tool in tools:
                write = tool["name"] in ("edit_content", "revert_edit")
                assert tool["annotations"]["readOnlyHint"] is not write
                assert tool["annotations"]["destructiveHint"] is write
            read = next(t for t in tools if t["name"] == "read_content")
            assert read["annotations"]["readOnlyHint"]
            assert not read["inputSchema"]["additionalProperties"]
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


def test_cancellation_not_blocked_at_capacity(native_binary, tmp_path):
    target = tmp_path / "bulk.txt"
    # Build a 2 MiB file with 40 unique markers so the first preview edit stays
    # active across multiple cancellation checks while 15 more mutations queue.
    chunk = b"a" * 50_000 + b"\n"
    parts = [f"marker_{i:02d}\n".encode() + chunk for i in range(40)]
    target.write_bytes(b"".join(parts))
    changes = [
        {"search": f"marker_{i:02d}", "replace": f"updated_{i:02d}"} for i in range(40)
    ]

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_BATCH_CHANGES="50"
        ) as process:
            # Fill all 16 transport slots with serialized mutations plus one excess ping.
            burst = b"".join(
                call(
                    req_id,
                    "edit_content",
                    absolute_file_path=str(target),
                    changes=changes,
                    preview=True,
                )
                for req_id in range(1, 17)
            ) + message("ping", {}, 17)
            process.stdin.write(burst)
            await process.stdin.drain()

            # Wait for the first reply (either #17 busy or a fast #1 completion).
            first, _ = await receive(process)
            seen = {first["id"]: first}
            if 17 not in seen:
                # Even if #1 finished before #17 arrived, send cancellations for all
                # remaining in-flight edits and confirm the connection stays live.
                pass
            else:
                assert first["error"]["code"] == -32000
                assert "Server busy" in first["error"]["message"]

            # Cancel all 16 mutation requests immediately; intake must not block.
            cancels = b"".join(
                message("notifications/cancelled", {"requestId": req_id})
                for req_id in range(1, 17)
            )
            process.stdin.write(cancels)
            await process.stdin.drain()

            # Cancelled handlers release their transport permits once their tasks exit;
            # retry ping briefly until a slot opens (proving cancellations were delivered
            # while all 16 slots were occupied and cleared the queue promptly).
            recovered = False
            for attempt in range(50):
                ping_id = 100 + attempt
                process.stdin.write(message("ping", {}, ping_id))
                await process.stdin.drain()
                while ping_id not in seen:
                    reply, _ = await receive(process)
                    seen[reply["id"]] = reply
                if "result" in seen[ping_id]:
                    recovered = True
                    break
                assert seen[ping_id]["error"]["code"] == -32000
                await asyncio.sleep(0.02)
            assert recovered, "cancelled requests did not free transport capacity"
            if 17 in seen and "error" in seen[17]:
                assert seen[17]["error"]["code"] == -32000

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
            process.stdin.write(call(request_id, "search_directory"))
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


async def read_file(process, path, **kwargs):
    process.stdin.write(call(1, "read_content", absolute_file_path=str(path), **kwargs))
    reply, size = await receive(process)
    assert reply["id"] == 1 and size <= 8000
    result = reply["result"]
    text = result["content"][0]["text"]
    assert not result.get("isError"), text
    header, _, content = text.partition("\n")
    fields = dict(item.split("=", 1) for item in header.split())
    if "continuation" in fields:
        assert content.startswith("delivery=clipped\n")
        content = content.removeprefix("delivery=clipped\n")
        assert content
    return fields, content


async def read_error(process, path, **kwargs):
    process.stdin.write(call(2, "read_content", absolute_file_path=str(path), **kwargs))
    reply, _ = await receive(process)
    if "error" in reply:
        assert reply["error"]["code"] == -32602
        return reply["error"]["message"]
    assert reply["result"]["isError"]
    return reply["result"]["content"][0]["text"]


def test_decoded_reads_and_retries(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as process:
            path = tmp_path / "  café 文.log"
            text = "hello你好🌍\r\nbye\rend"
            cases = [
                (b"\xef\xbb\xbf" + text.encode(), text),
                (b"\xff\xfe" + text.encode("utf-16-le"), text),
                (b"\xfe\xff" + text.encode("utf-16-be"), text),
                (b"\xff\xfe\0\0" + text.encode("utf-32-le"), text),
                (b"\0\0\xfe\xff" + text.encode("utf-32-be"), text),
                (b"+/v8-" + "你好".encode("utf-7") + b"\n", "你好\n"),
                (b"plain +- ASCII", "plain +- ASCII"),
                (b"BM is a string\nMZ", "BM is a string\nMZ"),
                (b"\x93caf\xe9\x94 \x80", "“café” €"),
                (b"caf\xe9", "café"),
                (b"", ""),
            ]
            sample = "This is a longer text file without BOM. " * 10
            sample += "\nMultiple lines help detection.\n" * 5
            for codec in ("utf-16-le", "utf-16-be"):
                cases.append((sample.encode(codec), sample))
            for data, expected in cases:
                path.write_bytes(data)
                status, content = await read_file(process, path)
                lines = expected.replace("\r\n", "\n").replace("\r", "\n")
                assert content == lines
                assert status["content_hash"] == hashlib.sha256(data).hexdigest()
                assert int(status["total_lines"]) == len(lines.splitlines())
                for mode, index in (("head", 0), ("tail", -1)):
                    fast, view = await read_file(
                        process, path, mode=mode, fast=True, limit=1
                    )
                    assert view == (lines.splitlines(True)[index] if lines else "")
                    assert "content_hash" not in fast and "total_lines" not in fast
            data = b"first\n" + b"x" * 150000 + b"\n\x80"
            path.write_bytes(data)
            status, content = await read_file(process, path, offset=3)
            assert content == "€" and "encoding_warning" in status
            assert status["content_hash"] == hashlib.sha256(data).hexdigest()

    asyncio.run(run())


def test_read_continuation_and_rotation(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as process:
            path = tmp_path / "active.log"
            for codec, bom in (
                ("utf-8", b""),
                ("utf-7", b"+/v8-"),
                ("utf-16-be", b"\xfe\xff"),
            ):
                line = "x" * 20000 + "🙂文" * 8000 + "\n"
                original = bom + ("skip\n" + line).encode(codec)
                path.write_bytes(original)
                for fast in (False, True):
                    args = {"mode": "tail", "limit": 1, "fast": fast}
                    parts = []
                    for _ in range(25):
                        status, part = await read_file(process, path, **args)
                        parts.append(part)
                        if "continuation" not in status:
                            break
                        args["continuation"] = status["continuation"]
                    assert "".join(parts) == line
                    assert status["slice"] == "complete"
                    assert "continuation" in args
                    assert "continuation" in await read_error(
                        process, path, **(args | {"limit": 2})
                    )
                    path.rename(tmp_path / f"rotated-{codec}-{fast}")
                    path.write_bytes(original)
                    assert "continuation" in await read_error(process, path, **args)
            path.write_bytes(b"x" * 20000)
            status, _ = await read_file(process, path)
            path.write_bytes(b"y" * 20000)
            assert "continuation" in await read_error(
                process, path, continuation=status["continuation"]
            )

    asyncio.run(run())


def test_fast_head_late_codec_retry(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as process:
            path = tmp_path / "legacy.log"
            original = b"a" * 40000 + b"\x80"
            path.write_bytes(original)
            args = {"mode": "head", "fast": True, "limit": 1}
            text = ""
            utf8_pages = 0
            for _ in range(10):
                status, part = await read_file(process, path, **args)
                text += part
                if "continuation" not in status:
                    break
                assert int(status["next_byte"]) == len(text.encode())
                args["continuation"] = status["continuation"]
                if status["encoding"] == "UTF-8":
                    utf8_pages += 1
                    checkpoint = args.copy()
            assert text == original.decode("cp1252")
            assert utf8_pages > 0 and status["slice"] == "complete"
            assert "continuation" in await read_error(
                process, path, **(checkpoint | {"limit": 2})
            )
            path.write_bytes(original[:32000] + b"x" + original[32001:])
            assert "continuation" in await read_error(process, path, **checkpoint)

            path.write_bytes("é".encode() + original)
            del args["continuation"]
            for _ in range(utf8_pages):
                status, _ = await read_file(process, path, **args)
                args["continuation"] = status["continuation"]
            assert "fast=false" in await read_error(process, path, **args)

    asyncio.run(run())


def test_virtual_file_with_unreported_bytes(native_binary, tmp_path):
    path = Path("/proc/version")
    if (
        os.name != "posix"
        or not path.is_file()
        or path.stat().st_size
        or not path.read_bytes()
    ):
        pytest.skip("Requires a readable procfs file with unreported bytes")

    async def run():
        async with server(native_binary, tmp_path) as p:
            assert "File size does not match" in await read_error(p, path)
            status, _ = await invoke(
                p, "search", paths=[str(path)], pattern="Linux", mode="literal"
            )
            assert status["scope"] == "incomplete" and status["issue"] == "unreadable"
            assert "total_matches" not in status

    asyncio.run(run())


def test_ranges_and_validation(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as process:
            folder = tmp_path.joinpath(*(["long path " * 5 + "ok"] * 6))
            folder.mkdir(parents=True)
            path = folder / "example.txt"
            for total, data in enumerate((b"", b"a\n")):
                path.write_bytes(data)
                fields, text = await read_file(process, path, offset=1000)
                assert fields["start_line"] == "1000"
                assert fields["end_line"] == fields["total_lines"] == str(total)
                assert fields["lines_returned"] == "0" and text == ""
            path.write_bytes(b"a\r\nb\nc\rd\ne\nf\ng\nA.*z\nend")
            fields, text = await read_file(process, path, pattern="A.*", limit=6)
            assert fields["start_line"] == "3" and fields["end_line"] == "8"
            assert text == "c\nd\ne\nf\ng\nA.*z\n"
            _, text = await read_file(process, path, pattern="A.*", limit=1)
            assert text == "A.*z\n"
            assert "not found" in await read_error(process, path, pattern="a.*")
            assert "absolute" in await read_error(process, "example.txt")
            assert "regular file" in await read_error(process, tmp_path)
            for invalid in [
                {"fast": True},
                {"mode": "semantic", "fast": True},
                {"offset": 0},
                {"limit": -1},
                {"fast": None},
                {"limit": True},
                {"extra": False},
                {"continuation": "bad"},
            ]:
                assert await read_error(process, path, **invalid)
            for data in (
                b"+/v8-+A",
                b"+/v8-+2AA-",
                b"\xff\xfeX",
                b"\0\0\xfe\xffX",
                b"GIF89aXYZ",
                b"%PDF-x",
                b"\x00\x01\x00\x03",
            ):
                path.write_bytes(data)
                assert await read_error(process, path)
            if os.name == "nt":
                import msvcrt

                with path.open("rb+") as locked:
                    msvcrt.locking(locked.fileno(), msvcrt.LK_NBLCK, 1)
                    assert "permissions" in await read_error(process, path)
            elif os.geteuid() != 0:
                path.chmod(0)
                try:
                    assert "ermission" in await read_error(process, path)
                finally:
                    path.chmod(0o600)

    asyncio.run(run())


def test_growth_and_midline_progress(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as process:
            path = tmp_path / "growing.log"
            original = "🙂" * 22000
            for fast in (False, True):
                path.write_bytes(original.encode())
                args = {"mode": "head", "fast": fast}
                fields, text = await read_file(process, path, **args)
                with path.open("ab") as log:
                    log.write(b"new data")
                args["continuation"] = fields["continuation"]
                if not fast:
                    assert "continuation" in await read_error(process, path, **args)
                    continue
                for _ in range(20):
                    assert int(fields["next_byte"]) == len(text.encode())
                    fields, part = await read_file(process, path, **args)
                    text += part
                    if "continuation" not in fields:
                        break
                    args["continuation"] = fields["continuation"]
                assert text == original

    asyncio.run(run())


async def invoke(process, name, *, limit=8000, **args):
    process.stdin.write(call(10, name, **args))
    reply, size = await receive(process)
    assert reply["id"] == 10 and size <= limit
    assert "error" not in reply, reply
    result = reply["result"]
    text = result["content"][0]["text"]
    assert not result.get("isError"), text
    header, _, content = text.partition("\n")
    fields = (
        shlex.split(header)
        if name in ("get_overview", "read_enclosing", "read_content")
        else header.split()
    )
    return dict(item.split("=", 1) for item in fields), content


async def rejected(process, name, **args):
    process.stdin.write(call(11, name, **args))
    reply, _ = await receive(process)
    assert reply["id"] == 11
    if "error" in reply:
        assert reply["error"]["code"] == -32602
        return reply["error"]["message"]
    assert reply["result"]["isError"]
    return reply["result"]["content"][0]["text"]


def test_edit_exact_batch(native_binary, tmp_path):
    path = tmp_path / "file"
    original = b"value = 123456789\r\nababa\none\rtwo\r\nend"
    path.write_bytes(original)
    args = {"absolute_file_path": str(path)}
    first = {"search": "value = 123456789", "replace": "one"}
    second = {"search": "one\ntwo\nend", "replace": "new\nline\nend"}
    changes = [second, first]
    digest = hashlib.sha256(original).hexdigest()
    backups = tmp_path / "backups"

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_BATCH_CHANGES="2"
        ) as p:
            preview, diff = await invoke(
                p, "edit_content", **args, changes=changes, preview=True
            )
            assert preview["committed"] == "false" and preview["content_hash"] == digest
            assert "-value = 123456789" in diff and "+new" in diff
            for options in [
                {"changes": changes, "fuzzy": False},
                {"changes": [first | {"fuzzy": False}]},
                {"changes": [first | {"search": ""}]},
                {"changes": [first | {"replace": None}]},
                {"changes": [["ababa", "other"]]},
                {"changes": []},
                {"changes": changes + [first | {"search": "ababa"}]},
                {"changes": [first], "expected_hash": "0" * 64},
                {"changes": [first, first]},
                {"changes": [first, first | {"search": "789"}]},
                {"changes": [first, first | {"search": "missing"}]},
                {"changes": [first | {"search": "aba"}]},
            ]:
                assert await rejected(p, "edit_content", **args, **options)
                assert path.read_bytes() == original
            near = await rejected(
                p,
                "edit_content",
                **args,
                changes=[first | {"search": "value = 123456788"}],
            )
            assert "123456789" in near
            assert path.read_bytes() == original and not backups.exists()
            result, _ = await invoke(
                p, "edit_content", **args, changes=changes, expected_hash=digest
            )
            assert result["committed"] == "true"
            assert path.read_bytes() == b"one\r\nababa\nnew\rline\r\nend"
            assert (
                result["content_hash"] == hashlib.sha256(path.read_bytes()).hexdigest()
            )
            assert (backups / result["backup_id"]).read_bytes() == original

    asyncio.run(run())


@pytest.mark.skipif(os.name != "nt", reason="Windows named streams")
def test_named_stream_survives_edit_and_restore_attempts(native_binary, tmp_path):
    path = tmp_path / "file"
    path.write_bytes(b"original")
    stream = Path(f"{path}:annotation")
    args = {"absolute_file_path": str(path)}
    backups = tmp_path / "backups"

    async def run():
        async with server(native_binary, tmp_path) as p:
            result, _ = await invoke(
                p,
                "edit_content",
                **args,
                changes=[{"search": "original", "replace": "edited"}],
            )
            stream.write_bytes(b"metadata")
            for tool, options in [
                ("edit_content", {"changes": [{"search": "edited", "replace": "new"}]}),
                ("revert_edit", {"backup_id": result["backup_id"]}),
            ]:
                error = await rejected(p, tool, **args, **options)
                assert "committed=false" in error and "named streams" in error
                assert path.read_bytes() == b"edited"
                assert stream.read_bytes() == b"metadata"
                assert list(backups.iterdir()) == [backups / result["backup_id"]]

    asyncio.run(run())


def test_edit_no_op_preserves_only_backup(native_binary, tmp_path):
    path = tmp_path / "file"
    path.write_bytes(b"old\r\nend")
    args = {"absolute_file_path": str(path)}
    backups = tmp_path / "backups"

    async def run():
        async with server(native_binary, tmp_path, LARGEFILE_MAX_BACKUPS="1") as p:
            result, _ = await invoke(
                p, "edit_content", **args, changes=[{"search": "old", "replace": "new"}]
            )
            saved = result["backup_id"]
            same = {"search": "new", "replace": "new"}
            for changes, reason in [
                ([same], "identical"),
                ([{"search": "end", "replace": "more"}, same], "identical"),
                ([{"search": "new\r\n", "replace": "new\n"}], "unchanged"),
                (
                    [
                        {"search": "ne", "replace": "n"},
                        {"search": "w", "replace": "ew"},
                    ],
                    "unchanged",
                ),
            ]:
                for preview in (True, False):
                    error = await rejected(
                        p, "edit_content", **args, changes=changes, preview=preview
                    )
                    assert "committed=false" in error and reason in error
                    assert path.read_bytes() == b"new\r\nend"
                    assert list(backups.iterdir()) == [backups / saved]
            await invoke(p, "revert_edit", **args, backup_id=saved)
            assert path.read_bytes() == b"old\r\nend"

    asyncio.run(run())


def test_edit_rejects_merged_line_endings(native_binary, tmp_path):
    path = tmp_path / "file"
    args = {"absolute_file_path": str(path)}

    async def run():
        async with server(native_binary, tmp_path) as p:
            for original, changes in [
                (b"a\rX\nb", [{"search": "X", "replace": ""}]),
                (b"a\rX\nb\r\n", [{"search": "X", "replace": "\nY"}]),
                (b"a\rX\nb", [{"search": "a\nX\nb", "replace": "a\n\nb"}]),
                (
                    b"a\rXY\nb",
                    [
                        {"search": "Y\nb", "replace": "\nb"},
                        {"search": "a\nX", "replace": "a\n"},
                    ],
                ),
            ]:
                path.write_bytes(original)
                for preview in (True, False):
                    error = await rejected(
                        p, "edit_content", **args, changes=changes, preview=preview
                    )
                    assert "committed=false" in error and "more context" in error
                    assert path.read_bytes() == original
                    assert not (tmp_path / "backups").exists()

    asyncio.run(run())


def test_edit_explicit_line_endings(native_binary, tmp_path):
    path = tmp_path / "file"
    original = b"mark start\r\none\ntwo"
    path.write_bytes(original)
    args = {"absolute_file_path": str(path)}

    async def run():
        async with server(native_binary, tmp_path) as p:
            for search in ["one\rtwo", "one\r\ntwo", "start\r"]:
                changes = [
                    {"search": "mark", "replace": "begin"},
                    {"search": search, "replace": "new"},
                ]
                for preview in (True, False):
                    error = await rejected(
                        p, "edit_content", **args, changes=changes, preview=preview
                    )
                    assert "Change 2 has no exact match" in error
                    assert path.read_bytes() == original
                    assert not (tmp_path / "backups").exists()
            path.write_bytes(b"prefix\r\none\ntwo|one\rtwo|one\r\ntwo")
            changes = [
                {"search": "one\r\ntwo", "replace": "A\nB"},
                {"search": "prefix\n", "replace": "start\n"},
                {"search": "one\rtwo", "replace": "C\nD"},
            ]
            expected = b"start\r\none\ntwo|C\rD|A\r\nB"
            preview, _ = await invoke(
                p, "edit_content", **args, changes=changes, preview=True
            )
            assert preview["proposed_hash"] == hashlib.sha256(expected).hexdigest()
            await invoke(p, "edit_content", **args, changes=changes)
            assert path.read_bytes() == expected

    asyncio.run(run())


@pytest.mark.parametrize(
    ("encoding", "signature"),
    [
        ("utf-8", b"\xef\xbb\xbf"),
        ("utf-16-le", b"\xff\xfe"),
        ("utf-16-be", b"\xfe\xff"),
        ("utf-32-le", b"\xff\xfe\0\0"),
        ("utf-32-be", b"\0\0\xfe\xff"),
        ("utf-7", b"+/v8-"),
    ],
)
def test_edit_fidelity_and_undo(native_binary, tmp_path, encoding, signature):
    path = tmp_path / "  文.txt"
    original = signature + "🙂\r\nhello\rBye\n".encode(encoding)
    edited = original.replace("hello".encode(encoding), "你好".encode(encoding))
    path.write_bytes(original)
    path.chmod(0o750)
    mode = path.stat().st_mode
    link = tmp_path / "alias"
    link.symlink_to(path)
    args = {"absolute_file_path": str(link)}
    backups = tmp_path / "backups"

    async def run():
        settings = {"LARGEFILE_MAX_BACKUPS": "1"}
        async with server(native_binary, tmp_path, **settings) as p:
            result, _ = await invoke(
                p,
                "edit_content",
                **args,
                changes=[{"search": "hello", "replace": "你好"}],
            )
            assert path.read_bytes() == edited and link.is_symlink()
            assert (backups / result["backup_id"]).read_bytes() == original
        async with server(native_binary, tmp_path, **settings) as p:
            for data in [original, edited, original]:
                result, _ = await invoke(p, "revert_edit", **args)
                assert path.read_bytes() == data and link.is_symlink()
                assert path.stat().st_mode == mode
                assert list(backups.iterdir()) == [backups / result["backup_id"]]
                assert (backups / result["backup_id"]).read_bytes() != data

    asyncio.run(run())


def test_edit_utf7_shared_shift(native_binary, tmp_path):
    path = tmp_path / "file"
    original = b"+/v8-+AGEAYgBjAGQ-"
    path.write_bytes(original)
    args = {"absolute_file_path": str(path)}
    backups = tmp_path / "backups"

    async def run():
        async with server(native_binary, tmp_path) as p:
            await rejected(
                p, "edit_content", **args, changes=[{"search": "a", "replace": "xy"}]
            )
            assert path.read_bytes() == original and not backups.exists()
            result, _ = await invoke(
                p, "edit_content", **args, changes=[{"search": "d", "replace": "e"}]
            )
            assert path.read_bytes() == b"+/v8-+AGEAYgBjAGU-"
            assert (backups / result["backup_id"]).read_bytes() == original

    asyncio.run(run())


@pytest.mark.skipif(os.name != "posix", reason="Unix double-slash root")
@pytest.mark.parametrize("explicit", [False, True])
def test_edit_legacy_double_slash(native_binary, tmp_path, explicit):
    path = tmp_path.resolve() / "file"
    path.write_bytes(b"current")
    sub = path.parent / "sub"
    sub.mkdir()
    supplied = f"/{sub}/../file"
    backups = tmp_path / "backups"
    backups.mkdir()

    def legacy(name, stamp):
        key = hashlib.md5(os.path.abspath(name).encode(), usedforsecurity=False)
        return backups / f"file.{key.hexdigest()[:8]}.{stamp}"

    older = legacy(path, "1630000000")
    older.write_bytes(b"older")
    newer = legacy(supplied, "1730000000")
    newer.write_bytes(b"newer")

    async def run():
        async with server(native_binary, tmp_path, LARGEFILE_MAX_BACKUPS="1") as p:
            for name in (str(path), f"//{path}"):
                await rejected(
                    p, "revert_edit", absolute_file_path=name, backup_id="1730000000"
                )
            args = {"absolute_file_path": supplied}
            if explicit:
                args["backup_id"] = "1730000000"
            tied = older.rename(legacy(path, "1730000000"))
            assert "Ambiguous" in await rejected(p, "revert_edit", **args)
            assert path.read_bytes() == b"current"
            tied.rename(older)
            result, _ = await invoke(p, "revert_edit", **args)
            assert path.read_bytes() == b"newer"
            undo = backups / result["backup_id"]
            assert list(backups.iterdir()) == [undo]
            assert undo.read_bytes() == b"current"

    asyncio.run(run())


@pytest.mark.skipif(
    os.name == "nt", reason="Windows resolves .. before directory links"
)
def test_edit_legacy_parent_after_symlink(native_binary, tmp_path):
    other = tmp_path / "file"
    other.write_bytes(b"other")
    target = tmp_path / "actual" / "file"
    sub = target.parent / "sub"
    sub.mkdir(parents=True)
    target.write_bytes(b"current")
    link = tmp_path / "link"
    link.symlink_to(sub, target_is_directory=True)
    args = {"absolute_file_path": str(link / ".." / "file")}
    key = hashlib.md5(str(other).encode(), usedforsecurity=False).hexdigest()[:8]
    legacy = tmp_path / "backups" / f"file.{key}.1630000000"
    legacy.parent.mkdir()
    legacy.write_bytes(b"other history")

    async def run():
        async with server(native_binary, tmp_path, LARGEFILE_MAX_BACKUPS="1") as p:
            await rejected(p, "revert_edit", **args, backup_id="1630000000")
            await rejected(p, "revert_edit", **args)
            assert target.read_bytes() == b"current"
            await invoke(
                p,
                "edit_content",
                **args,
                changes=[{"search": "current", "replace": "new"}],
            )
            assert target.read_bytes() == b"new"
            assert other.read_bytes() == b"other"
            assert legacy.read_bytes() == b"other history"

    asyncio.run(run())


def test_edit_unreadable_latest_backup(native_binary, tmp_path):
    path = tmp_path / "file"
    path.write_bytes(b"first")
    args = {"absolute_file_path": str(path)}
    backups = tmp_path / "backups"

    async def run():
        async with server(native_binary, tmp_path) as p:
            history = {}
            for before, after in [("first", "second"), ("second", "third")]:
                result, _ = await invoke(
                    p,
                    "edit_content",
                    **args,
                    changes=[{"search": before, "replace": after}],
                )
                latest = backups / result["backup_id"]
                history[latest] = before.encode()
            if os.name == "nt":
                import msvcrt

                with latest.open("rb+") as handle:
                    msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
                    error = await rejected(p, "revert_edit", **args)
            elif os.geteuid() != 0:
                latest.chmod(0)
                try:
                    error = await rejected(p, "revert_edit", **args)
                finally:
                    latest.chmod(0o600)
            else:
                pytest.skip("Root can read files with no permission bits")
            assert "committed=false" in error
            assert path.read_bytes() == b"third"
            assert {f: f.read_bytes() for f in backups.iterdir()} == history
            await invoke(p, "revert_edit", **args)
            assert path.read_bytes() == b"second"

    asyncio.run(run())


def test_edit_legacy_and_hostile_ids(native_binary, tmp_path):
    path = tmp_path / "[id].txt"
    path.write_bytes(b"current")
    args = {"absolute_file_path": str(path)}
    backups = tmp_path / "backups"
    backups.mkdir()
    key = hashlib.md5(
        os.path.normcase(str(path)).encode(), usedforsecurity=False
    ).hexdigest()[:8]
    prefix = f"{path.name}.{key}."
    second = "1630000000"
    nano = "1730000000000000000"
    (backups / (prefix + second)).write_bytes(b"first")
    (backups / (prefix + nano)).write_bytes(b"second")
    foreign = tmp_path / "different"
    foreign.write_bytes(b"danger")
    (backups / (prefix + "1840000000")).symlink_to(foreign)
    (backups / (prefix + "1840000001")).hardlink_to(foreign)

    async def run():
        async with server(native_binary, tmp_path) as p:
            for hostile in [
                "1840000000",
                "1840000001",
                "../different",
                str(foreign),
                "",
                "123.tmp",
                prefix + nano,
            ]:
                await rejected(p, "revert_edit", **args, backup_id=hostile)
                assert path.read_bytes() == b"current"
            result, _ = await invoke(p, "revert_edit", **args)
            assert path.read_bytes() == b"second"
            await invoke(p, "revert_edit", **args, backup_id=second)
            assert path.read_bytes() == b"first"
            backup = backups / result["backup_id"]
            backup.write_bytes(b"altered")
            await rejected(p, "revert_edit", **args, backup_id=result["backup_id"])
            backup.unlink()
            backup.symlink_to(foreign)
            await rejected(p, "revert_edit", **args, backup_id=result["backup_id"])
            assert path.read_bytes() == b"first"

    asyncio.run(run())


def test_edit_clipping_and_failure(native_binary, tmp_path):
    path = tmp_path / "file"
    backups = tmp_path / "backups"
    args = {
        "absolute_file_path": str(path),
        "changes": [{"search": "before", "replace": "🙂" * 1000}],
    }

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_OUTPUT_BYTES="500"
        ) as p:
            for raw in (b"before\x00data", b"before\xff", b"\xff\xfebefore!"):
                path.write_bytes(raw)
                await rejected(p, "edit_content", **args)
                assert path.read_bytes() == raw
            assert not backups.exists()
            path.write_bytes(b"before")
            backups.write_bytes(b"blocked")
            await rejected(p, "edit_content", **args)
            assert path.read_bytes() == b"before" and backups.read_bytes() == b"blocked"
            backups.unlink()
            status, diff = await invoke(p, "edit_content", limit=500, **args)
            assert "delivery=clipped" in diff and status["committed"] == "true"
            assert (backups / status["backup_id"]).read_bytes() == b"before"
            assert path.read_bytes() == "🙂".encode() * 1000
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_OUTPUT_BYTES="160"
        ) as p:
            await rejected(p, "revert_edit", absolute_file_path=str(path))
            assert path.read_bytes() == "🙂".encode() * 1000
            assert list(backups.iterdir()) == [backups / status["backup_id"]]

    asyncio.run(run())


def test_edit_concurrent_preconditions(native_binary, tmp_path):
    path = tmp_path / "file"
    path.write_bytes(b"before")
    alias = tmp_path / "link"
    alias.symlink_to(path)
    digest = hashlib.sha256(b"before").hexdigest()
    backups = tmp_path / "backups"

    async def run():
        async with server(native_binary, tmp_path, LARGEFILE_MAX_BACKUPS="1") as p:
            p.stdin.write(
                b"".join(
                    call(
                        i,
                        "edit_content",
                        absolute_file_path=str(target),
                        expected_hash=digest,
                        changes=[{"search": "before", "replace": f"before{i}"}],
                    )
                    for i, target in enumerate([path, alias], start=1)
                )
            )
            results = [(await receive(p))[0]["result"] for _ in range(2)]
            assert sum(bool(r.get("isError")) for r in results) == 1
            assert path.read_bytes() in (b"before1", b"before2")
            (previous,) = backups.iterdir()
            assert previous.read_bytes() == b"before"
            if os.name == "nt":
                with previous.open("rb"):
                    warning = await rejected(
                        p, "revert_edit", absolute_file_path=str(path)
                    )
                assert "committed=true" in warning and "retention=incomplete" in warning
                saved = warning.split("backup_id=")[1].split()[0]
                assert (backups / saved).read_bytes() in (b"before1", b"before2")
                assert path.read_bytes() == b"before"
            else:
                assert previous.stat().st_mode & 0o077 == 0

    asyncio.run(run())


async def invalid(process, **args):
    process.stdin.write(call(11, "search", **args))
    reply, _ = await receive(process)
    assert reply["error"]["code"] == -32602, reply


def test_search_schema_and_validation(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as process:
            process.stdin.write(message("tools/list", {}, 2))
            tools = (await receive(process))[0]["result"]["tools"]
            schemas = {t["name"]: t["inputSchema"] for t in tools}
            assert "search_directory" not in schemas
            assert "search_content" in schemas
            for name in ("search", "search_content", "list_directory", "find_files"):
                assert not schemas[name]["additionalProperties"]
            assert set(schemas["search_content"]["required"]) == {
                "absolute_file_path",
                "pattern",
            }
            assert "fuzzy" not in schemas["search_content"]["properties"]
            assert set(schemas["search"]["required"]) == {"paths", "pattern", "mode"}
            fields = schemas["search"]["properties"]
            assert fields["mode"]["enum"] == ["literal", "regex"]
            assert {"continuation", "locations_only", "count_only"} <= fields.keys()
            args = {"paths": [str(tmp_path)], "pattern": "x"}
            await invalid(process, **args)
            args["mode"] = "regex"
            for changes in [
                {"mode": "auto"},
                {"mode": {"regex": None}},
                {"mode": {"literal": None}},
                {"paths": []},
                {"paths": [str(tmp_path), "a"]},
                {"paths": [""]},
                {"paths": str(tmp_path)},
                {"pattern": "["},
                {"pattern": "(?=abc)"},
                {"pattern": ""},
                {"fuzzy": False},
                {"count_only": True, "locations_only": True},
                {"invert": None},
                {"max_results": 501},
                {"context_lines": -1},
                {"continuation": "bad"},
            ]:
                await invalid(process, **(args | changes))
            (tmp_path / "populated").write_bytes(b"text")
            await invalid(process, **(args | {"pattern": "["}))
            fields, text = await invoke(
                process, "search", **(args | {"pattern": "zzz"})
            )
            assert fields["total_matches"] == "0" and not text

    asyncio.run(run())


def test_search_content_deprecated_alias(native_binary, tmp_path):
    target = tmp_path / "sample.txt"
    target.write_text(
        "line 1\nalpha hit\nline 3\nALPHA second\nline 5\nbeta\n", encoding="utf-8"
    )

    async def run():
        async with server(native_binary, tmp_path) as process:
            direct_fields, direct_text = await invoke(
                process,
                "search",
                paths=[str(target)],
                pattern="alpha",
                mode="literal",
            )
            alias_fields, alias_text = await invoke(
                process,
                "search_content",
                absolute_file_path=str(target),
                pattern="alpha",
            )
            assert alias_fields == direct_fields
            assert alias_text == direct_text

            # Explicit fuzzy=False stays compatible.
            f_fields, f_text = await invoke(
                process,
                "search_content",
                absolute_file_path=str(target),
                pattern="alpha",
                fuzzy=False,
            )
            assert f_fields == direct_fields and f_text == direct_text

            # Explicitly named dotfiles and gitignored logs are searched directly.
            (tmp_path / ".gitignore").write_text("*.log\n", encoding="utf-8")
            ignored_log = tmp_path / ".hidden.log"
            ignored_log.write_text("ERROR boom\n", encoding="utf-8")
            log_fields, log_text = await invoke(
                process,
                "search_content",
                absolute_file_path=str(ignored_log),
                pattern="ERROR",
            )
            assert log_fields["total_matches"] == "1" and "ERROR boom" in log_text

            # Regex, case sensitivity, count_only, invert, and continuation work.
            rx_fields, rx_text = await invoke(
                process,
                "search_content",
                absolute_file_path=str(target),
                pattern=r"ALPHA\s+\w+",
                regex=True,
                case_sensitive=True,
                context_lines=0,
            )
            assert rx_fields["total_matches"] == "1"
            assert "ALPHA second" in rx_text and "alpha hit" not in rx_text

            cnt_fields, _ = await invoke(
                process,
                "search_content",
                absolute_file_path=str(target),
                pattern="alpha",
                invert=True,
                count_only=True,
            )
            assert cnt_fields["total_matches"] == "4"

            page1, text1 = await invoke(
                process,
                "search_content",
                absolute_file_path=str(target),
                pattern="alpha",
                max_results=1,
                context_lines=0,
            )
            assert page1["shown"] == "1" and "continuation" in page1
            page2, text2 = await invoke(
                process,
                "search_content",
                absolute_file_path=str(target),
                pattern="alpha",
                max_results=1,
                context_lines=0,
                continuation=page1["continuation"],
            )
            assert page2["shown"] == "1" and "continuation" not in page2
            assert "alpha hit" in text1 and "ALPHA second" in text2

            # Reject fuzzy=True, null fuzzy, directories, relative paths, and unknown fields.
            for bad in (
                {"absolute_file_path": str(target), "pattern": "alpha", "fuzzy": True},
                {"absolute_file_path": str(target), "pattern": "alpha", "fuzzy": None},
                {"absolute_file_path": str(tmp_path), "pattern": "alpha"},
                {"absolute_file_path": "sample.txt", "pattern": "alpha"},
                {"absolute_file_path": str(target), "pattern": "alpha", "extra": 1},
            ):
                process.stdin.write(call(21, "search_content", **bad))
                reply, _ = await receive(process)
                assert reply["error"]["code"] == -32602, (bad, reply)

    asyncio.run(run())


def test_search_coverage_and_recovery(native_binary, tmp_path, search_inputs):
    args = {
        "paths": list(map(str, search_inputs)),
        "pattern": PATTERN,
        "mode": "regex",
        "max_results": 4,
        "locations_only": True,
    }

    async def run():
        for cap, matches in [(10_000, 7), (2, 4), (4, 7)]:
            async with server(
                native_binary, tmp_path, LARGEFILE_MAX_DIR_SEARCH_FILES=str(cap)
            ) as p:
                status, text = await invoke(p, "search", **args)
                assert "[1]" in text and "120:" in text and "1414:" in text
                assert PATTERN not in text and "[2]" not in text
                assert status["shown"] == "4"
                if cap == 10_000:
                    assert status["scope"] == "complete"
                    assert status["total_matches"] == "7"
                else:
                    assert status["scope"] == "incomplete"
                    assert int(status["observed_matches"]) == matches
                    assert "total_matches" not in status
                    assert status["unchecked_root"] == ("2" if cap == 2 else "3")
                retry = args | {"continuation": status["continuation"]}
                await invalid(p, **(retry | {"pattern": "x"}))
                page, rest = await invoke(p, "search", **retry)
                assert "[2]" in rest and "321:" in rest and "[1]" not in rest
                assert page["shown"] == "3"
                if "continuation" in page:
                    last, tail = await invoke(
                        p, "search", **(args | {"continuation": page["continuation"]})
                    )
                    assert not tail and "continuation" not in last
                literal, _ = await invoke(p, "search", **(args | {"mode": "literal"}))
                assert literal["shown"] == "0"

    asyncio.run(run())


def test_search_streaming_and_stale_cursor(native_binary, tmp_path):
    path = tmp_path / "文.txt"
    path.write_bytes(
        ("before\r\n" + "a" * (32768 - 10) + "🍏A.* A.*\ra.*\na.*").encode()
    )
    args = {"paths": [str(path)], "mode": "literal", "pattern": "a.*", "max_results": 1}

    async def run():
        async with server(native_binary, tmp_path) as p:
            status, text = await invoke(p, "search", **args)
            assert status["total_matches"] == "3"
            assert "🍏A.*" in text and "before" in text
            assert "2:32760" in text
            _, context = await invoke(p, "search", **args, context_lines=0)
            assert "before" not in context
            _, inverse = await invoke(p, "search", **args, invert=True)
            assert "before" in inverse
            case, _ = await invoke(p, "search", **args, case_sensitive=True)
            assert case["total_matches"] == "2"
            split, _ = await invoke(p, "search", **(args | {"pattern": "a🍏A."}))
            assert split["total_matches"] == "1"
            stat = path.stat()
            page, body = await invoke(
                p, "search", **args, continuation=status["continuation"]
            )
            assert page["shown"] == "1" and "3:1" in body
            path.write_bytes(path.read_bytes().replace(b"before", b"change"))
            os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
            await invalid(p, **args, continuation=status["continuation"])
            path.write_bytes(b"x" * 2_000_000 + b"missing")
            partial, _ = await invoke(
                p, "search", **(args | {"mode": "regex", "pattern": "missing$"})
            )
            assert partial["scope"] == "incomplete" and "total_matches" not in partial
            assert partial["reason"] == "regex_line_limit"
            assert partial["checked_lines"] == "none" and partial["restart_line"] == "1"
            path.write_bytes(b"alpha\n" + b"x" * 300_000)
            partial, hits = await invoke(
                p, "search", **(args | {"mode": "regex", "pattern": "alpha"})
            )
            assert partial["scope"] == "incomplete" and "total_matches" not in partial
            assert partial["evidence"] == "provisional"
            assert partial["checked_lines"] == "1-1" and partial["restart_line"] == "2"
            assert partial["observed_matches"] == "1" and "1:1 alpha" in hits
            assert "continuation" not in partial

    asyncio.run(run())


@pytest.mark.parametrize(
    ("hits", "padding", "limit"), [(2, 0, 1), (140, 128, 500), (2, 8000, 2)]
)
def test_search_clipped_provisional_hits(native_binary, tmp_path, hits, padding, limit):
    path = tmp_path / "log"
    row = b"alpha" + b"z" * padding + b"\n"
    path.write_bytes((row + b"filler\n" * 3) * hits + b"x" * 300_000)
    args = {
        "paths": [str(path)],
        "mode": "regex",
        "pattern": "al.ha",
        "context_lines": 0,
        "max_results": limit,
    }

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_TRUNCATE_LENGTH="8000"
        ) as p:
            status, body = await invoke(p, "search", **args)
            assert status["scope"] == "incomplete" and status["delivery"] == "clipped"
            assert status["evidence"] == "provisional" and "continuation" not in status
            assert int(status["observed_matches"]) == hits
            assert status["checked_lines"] == f"1-{4 * hits}"
            shown = int(status["shown"])
            assert 0 < shown < hits
            assert body.splitlines()[-1].startswith(f"{4 * shown - 3}:1")
            if padding == 8000:
                assert status["snippets"] == "omitted"
            omitted = int(status["omitted_line"])
            assert omitted == 4 * shown + 1
            _, hit = await read_file(p, path, offset=omitted, limit=1)
            assert hit.startswith("alpha")
            restart = int(status["restart_line"])
            assert restart == 4 * hits + 1
            _, tail = await read_file(p, path, offset=restart, limit=1)
            assert tail.startswith("xxx")
            counts, row = await invoke(p, "search", **args, count_only=True)
            assert counts["delivery"] == "complete" and "omitted_line" not in counts
            assert row.endswith(f" matches={hits}")

    asyncio.run(run())


def test_search_verified_cursor_before_provisional_file(native_binary, tmp_path):
    roots = [tmp_path / "a", tmp_path / "b"]
    for root in roots:
        root.mkdir()
    name = "log \u3000" + "r" * 95
    (roots[0] / name).write_bytes(b"alpha\nalpha again\n")
    (roots[1] / name).write_bytes(b"filler\nalpha here\n" + b"x" * 300_000)
    args = {
        "paths": list(map(str, roots)),
        "mode": "regex",
        "pattern": "alpha",
        "max_results": 1,
    }

    async def run():
        async with server(native_binary, tmp_path) as p:
            first, _ = await invoke(p, "search", **args)
            assert first["observed_matches"] == "3" and first["omitted_line"] == "2"
            page, text = await invoke(
                p, "search", **args, continuation=first["continuation"]
            )
            assert "2:1 alpha again" in text and "continuation" not in page
            assert page["observed_matches"] == "2" and page["files_searched"] == "1"
            assert page["omitted_line"] == "2" and page["restart_line"] == "3"
            counts, _ = await invoke(p, "search", **args, count_only=True)
            assert counts["omitted_line"] == "1" and "continuation" not in counts
            root = roots[int(page["unchecked_root"]) - 1]
            path = root / json.loads(page["unchecked"])
            _, hit = await read_file(p, path, offset=int(page["omitted_line"]), limit=1)
            assert hit == "alpha here\n"

        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_OUTPUT_BYTES="300"
        ) as p:
            assert "raise output budget" in await rejected(p, "search", **args)

    asyncio.run(run())


def test_search_scope_and_discovery(native_binary, tmp_path):
    left = tmp_path / "left"
    right = tmp_path / "right"
    left.mkdir()
    right.mkdir()
    (tmp_path / ".gitignore").write_bytes(b"*.log\n*.tmp\n")
    (left / ".gitignore").write_bytes(b"!keep.log\n")
    (left / ".ignore").write_bytes(b"keep.log\n!show.log\n")
    for base in (left, right):
        (base / "config.py").write_bytes(b"x x")
    for name in (".hidden", "keep.log", "show.log", "x.tmp"):
        (left / name).write_bytes(b"x\n")
    sub = left / "sub"
    sub.mkdir()
    (sub / "data.py").write_bytes(b"other")
    static = left / "node_modules"
    static.mkdir()
    (static / "x.py").write_bytes(b"x")
    (tmp_path / "unrelated").write_bytes(b"x")
    args = {
        "paths": [str(left), str(right), str(right / "config.py"), str(left)],
        "mode": "literal",
        "pattern": "x",
    }
    directory = {"absolute_dir_path": str(left)}

    async def run():
        async with server(native_binary, tmp_path) as p:
            status, text = await invoke(p, "search", **args)
            assert status["total_matches"] == "3" and int(status["overlaps"]) > 0
            assert "[1]" in text and "[2]" in text and text.count("config.py") == 2
            assert "show.log" in text and "keep.log" not in text
            filtered, _ = await invoke(p, "search", **args, include_pattern="*.py")
            assert filtered["total_matches"] == "2"
            _, all_files = await invoke(
                p, "search", **args, include_hidden=True, respect_gitignore=False
            )
            assert ".hidden" in all_files and "keep.log" in all_files
            assert "node_modules" not in all_files and "unrelated" not in all_files
            _, listing = await invoke(p, "list_directory", **directory, max_depth=2)
            assert listing.index("sub") < listing.index("config.py")
            assert "child_count=1" in listing and "sub/data.py" in listing
            _, top = await invoke(p, "list_directory", **directory, max_entries=1)
            assert "config.py" not in top
            _, files = await invoke(
                p, "find_files", **directory, pattern="*.py", max_depth=1
            )
            assert "config.py" in files and "data.py" not in files
            _, typo = await invoke(
                p, "find_files", **directory, pattern="confg.py", fuzzy=True
            )
            assert "config.py" in typo
            (right / "image.png").write_bytes(b"GIF89a")
            missing = tmp_path / "gone"
            status, _ = await invoke(
                p,
                "search",
                **(
                    args | {"paths": [str(right), str(missing), str(left / "keep.log")]}
                ),
            )
            assert status["binary"] == status["absent"] == status["excluded"] == "1"
            assert status["scope"] == "incomplete"

    asyncio.run(run())


@pytest.mark.parametrize("inherited", [False, True])
def test_unicode_ignore_rules_across_tools(native_binary, tmp_path, inherited):
    root = tmp_path / "project"
    root.mkdir()
    base = tmp_path if inherited else root
    anchor = "/project/" if inherited else ""
    rules = [f"{anchor}?.txt", "!ø.txt", "[é].log", r"\#?.log", "?.cache/"]
    (base / ".gitignore").write_text("\n".join(rules), encoding="utf-8")
    names = ["é.txt", "a.txt", "bc.txt", "ø.txt", "é.log", "#文.log", "z.cache"]
    for name in names:
        (root / name).write_bytes(b"hit\n")
    hidden = root / "文.cache"
    hidden.mkdir()
    (hidden / "nested").write_bytes(b"hit\n")
    spec = GitIgnoreSpec.from_lines(rules)
    expected = {
        name
        for name in names
        if not spec.match_file((root / name).relative_to(base).as_posix())
    }
    assert expected == {"bc.txt", "ø.txt", "z.cache"}

    async def run():
        async with server(native_binary, tmp_path) as p:
            directory = {"absolute_dir_path": str(root), "respect_gitignore": True}
            listing = await invoke(p, "list_directory", **directory, max_depth=2)
            found = await invoke(p, "find_files", **directory, pattern="*")
            matches = await invoke(
                p,
                "search",
                paths=[str(root)],
                pattern="hit",
                mode="literal",
                respect_gitignore=True,
            )
            for status, body in (listing, found, matches):
                assert status["scope"] == "complete"
                assert "文.cache" not in body and "nested" not in body
                assert {name for name in names if name in body} == expected
            assert matches[0]["files_searched"] == str(len(expected))

    asyncio.run(run())


@pytest.mark.parametrize("inherited", [False, True])
def test_large_mixed_ignore_rules_across_tools(native_binary, tmp_path, inherited):
    root = tmp_path / "project"
    root.mkdir()
    base = tmp_path if inherited else root
    names = {"one.txt", "a.txt", "z.log", "book.rs"}
    literals = "".join(
        f"/{i:04}{'r' * 96}\n" for i in range(8000 if inherited else 4000)
    )
    rules = literals + "?.txt\n"
    assert len(rules) == (816_006 if inherited else 408_006)
    expected = names - {"a.txt"}
    if inherited:
        rules += "!a.txt\n/one.txt\n/b?ok.rs\nz.log\n?.cache/\n/project/?.obj\n"
        rules += "".join(
            f"/{i:04}{'s' * 95}?\n/{i:04}{'t' * 94}*x\n" for i in range(512)
        )
        rules += "![z].log\n![b].txt\n"
        (root / ".ignore").write_bytes(b"!x.obj\n")
        names.update({"b.txt", "é.txt", "q.cache", "x.obj", "y.obj"})
        expected = names - {"é.txt", "y.obj"}
        (root / "文.cache").mkdir()
        (root / "文.cache" / "pruned").write_bytes(b"hit\n")
    (base / ".gitignore").write_bytes(rules.encode())
    for name in names:
        (root / name).write_bytes(b"hit\n")

    async def run():
        async with server(native_binary, tmp_path) as p:
            directory = {"absolute_dir_path": str(root), "respect_gitignore": True}
            listing = await invoke(p, "list_directory", **directory, max_depth=2)
            found = await invoke(p, "find_files", **directory, pattern="*")
            matches = await invoke(
                p,
                "search",
                paths=[str(root)],
                pattern="hit",
                mode="literal",
                respect_gitignore=True,
            )
            for status, body in (listing, found, matches):
                assert status["scope"] == "complete"
                assert status["shown"] == str(len(expected))
                assert {name for name in names if name in body} == expected
                assert "pruned" not in body

    asyncio.run(run())


def test_filename_punctuation_matches_fnmatch(native_binary, tmp_path):
    names = [
        "v{1,2}.txt",
        "v{q}.txt",
        "vq.txt",
        "v1.txt",
        "v2.txt",
        "v[.txt",
        "v}.txt",
        "v^.txt",
        "vé.txt",
        "va.txt",
        "vM.TXT",
        "vz.txt",
        "v_.txt",
        "vØ.txt",
        "vſ.txt",
        "vİ.txt",
    ]
    for name in names:
        (tmp_path / name).write_bytes(b"hit\n")

    async def run():
        async with server(native_binary, tmp_path) as p:
            for pattern in [
                "v{1,2}.txt",
                "v{q}.txt",
                "v[.txt",
                "v[[]*.txt",
                "v[{}].txt",
                "v[^1].txt",
                "v[!1-2].txt",
                "V[É].txt",
                "v[a-Z].txt",
                "v[!a-Z].txt",
                "v[0-9a-Z].txt",
                "v[A-z].txt",
                "v[0-A].txt",
                "v[z-a].txt",
                "v[!z-a].txt",
                "v[/-Z].txt",
                "v[ø].txt",
                "v[İ].txt",
            ]:
                expected = set(fnmatch.filter(names, pattern))
                found = await invoke(
                    p, "find_files", absolute_dir_path=str(tmp_path), pattern=pattern
                )
                matches = await invoke(
                    p,
                    "search",
                    paths=[str(tmp_path)],
                    pattern="hit",
                    mode="literal",
                    include_pattern=pattern,
                )
                for status, body in (found, matches):
                    assert status["scope"] == "complete", pattern
                    assert status["total_matches"] == str(len(expected)), pattern
                    assert {name for name in names if name in body} == expected, pattern

    asyncio.run(run())


def test_search_filename_glob_characters(native_binary, tmp_path):
    for name in ("é.txt", "a.txt", "éa.txt"):
        (tmp_path / name).write_bytes(b"hit")

    async def run():
        async with server(native_binary, tmp_path) as p:
            for pattern, names in [
                ("?.txt", ["é.txt", "a.txt"]),
                ("??.txt", ["éa.txt"]),
                ("[éa].txt", ["é.txt", "a.txt"]),
                ("é?.txt", ["éa.txt"]),
            ]:
                found = await invoke(
                    p, "find_files", absolute_dir_path=str(tmp_path), pattern=pattern
                )
                matches = await invoke(
                    p,
                    "search",
                    paths=[str(tmp_path)],
                    pattern="hit",
                    mode="literal",
                    include_pattern=pattern,
                )
                for status, body in (found, matches):
                    assert status["total_matches"] == str(len(names))
                    assert all(name in body for name in names)

    asyncio.run(run())


def test_search_project_under_hidden_parent(native_binary, tmp_path):
    root = tmp_path / ".worktrees" / "repo"
    root.mkdir(parents=True)
    (root.parent / ".ignore").write_bytes(b"ignored.txt\n")
    for name in ("visible.txt", ".hidden.txt", "ignored.txt"):
        (root / name).write_bytes(b"hit")

    async def run():
        async with server(native_binary, tmp_path) as p:
            for respect in (True, False):
                directory = {
                    "absolute_dir_path": str(root),
                    "respect_gitignore": respect,
                }
                listing = await invoke(p, "list_directory", **directory)
                found = await invoke(p, "find_files", **directory, pattern="*")
                matches = await invoke(
                    p,
                    "search",
                    paths=[str(root)],
                    pattern="hit",
                    mode="literal",
                    respect_gitignore=respect,
                )
                for status, body in (listing, found, matches):
                    assert status["scope"] == "complete"
                    assert "visible.txt" in body and ".hidden.txt" not in body
                    assert ("ignored.txt" in body) != respect

    asyncio.run(run())


def test_search_listing_stops_before_excess_directory(native_binary, tmp_path):
    for name in ("a", "b"):
        (tmp_path / name).mkdir()
    first = tmp_path / "a"
    for i in range(256):
        (first / f"child{i}").touch()
    (first / "subdir").mkdir()
    (first / ".hidden").touch()
    (first / ".ignore").write_bytes(b"child0\n")
    (tmp_path / "b" / ".ignore").write_bytes(b"x" * (1024 * 1024 + 1))

    async def run():
        async with server(native_binary, tmp_path) as p:
            status, body = await invoke(
                p, "list_directory", absolute_dir_path=str(tmp_path), max_entries=1
            )
            assert status["scope"] == "incomplete"
            assert status["reason"] == "entry_limit" and status["unchecked"] == '"b"'
            assert body == '"a" type=dir child_count=256'

    asyncio.run(run())


def test_search_count_pages(native_binary, tmp_path):
    for i in range(40):
        (tmp_path / f"text{i:02}.txt").write_bytes(b"x\nx\n")
    args = {
        "paths": [str(tmp_path)],
        "mode": "literal",
        "pattern": "x",
        "count_only": True,
    }

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_OUTPUT_BYTES="750"
        ) as p:
            counts = []
            while True:
                status, text = await invoke(p, "search", limit=750, **args)
                counts.extend(text.splitlines())
                assert len(counts) <= 40
                if "continuation" not in status:
                    break
                args["continuation"] = status["continuation"]
            assert len(set(counts)) == len(counts) == 40
            assert all("matches=2" in line for line in counts)

    asyncio.run(run())


def test_directory_link_roots(native_binary, tmp_path):
    directory = tmp_path / "private"
    directory.mkdir()
    path = directory / "sample.txt"
    path.write_bytes(b"before")
    link = tmp_path / "alias"
    try:
        link.symlink_to(directory, target_is_directory=True)
    except OSError as error:
        pytest.skip(f"Host cannot create symlinks: {error}")

    async def run():
        for suffix in ("", os.sep, os.sep + "." + os.sep):
            root = str(link) + suffix
            async with server(native_binary, tmp_path, LARGEFILE_BACKUP_DIR=root) as p:
                for tool, args in (
                    (
                        "search",
                        {"paths": [root], "pattern": "before", "mode": "literal"},
                    ),
                    ("find_files", {"absolute_dir_path": root, "pattern": "*"}),
                    ("list_directory", {"absolute_dir_path": root}),
                ):
                    status, body = await invoke(p, tool, **args)
                    assert status["issue"] == "directory_link" and not body
                message = await rejected(
                    p,
                    "edit_content",
                    absolute_file_path=str(path),
                    changes=[{"search": "before", "replace": "after"}],
                )
                assert "Backup directory unavailable or linked" in message
                assert path.read_bytes() == b"before" and list(directory.iterdir()) == [
                    path
                ]

    asyncio.run(run())


def test_search_links(native_binary, tmp_path):
    base = tmp_path / "scope"
    base.mkdir()
    outside = tmp_path / "outside"
    outside.write_bytes(b"visible.txt\nexternal sentinel")
    (base / "visible.txt").write_bytes(b"local sentinel")
    try:
        (base / ".ignore").symlink_to(outside)
        (base / "escape").symlink_to(outside)
        (base / "cycle").symlink_to(base, target_is_directory=True)
    except OSError as error:
        pytest.skip(f"Host cannot create symlinks: {error}")
    args = {
        "paths": [str(base)],
        "pattern": "sentinel",
        "mode": "literal",
        "include_hidden": True,
    }

    async def run():
        async with server(native_binary, tmp_path) as p:
            status, body = await invoke(p, "search", **args)
            assert status["total_matches"] == "1" and int(status["skipped_links"]) >= 3
            assert "local sentinel" in body and "external" not in body
            _, listing = await invoke(
                p,
                "list_directory",
                absolute_dir_path=str(base),
                include_hidden=True,
                max_depth=3,
            )
            assert listing.count("type=link") == 3 and "cycle/" not in listing
            _, found = await invoke(
                p,
                "find_files",
                absolute_dir_path=str(base),
                pattern="*",
                include_hidden=True,
            )
            assert (
                "visible.txt" in found
                and "escape" not in found
                and ".ignore" not in found
            )
            _, body = await invoke(
                p, "search", **(args | {"paths": [str(base / "escape")]})
            )
            assert "external sentinel" in body

    asyncio.run(run())


def test_search_denied(native_binary, tmp_path):
    path = tmp_path / "locked"
    path.write_bytes(b"sentinel")
    args = {"paths": [str(tmp_path)], "pattern": "sentinel", "mode": "literal"}

    async def run():
        async with server(native_binary, tmp_path) as p:
            if os.name == "nt":
                import msvcrt

                with path.open("rb+") as handle:
                    msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
                    fields, _ = await invoke(p, "search", **args)
            elif os.geteuid() != 0:
                path.chmod(0)
                try:
                    fields, _ = await invoke(p, "search", **args)
                finally:
                    path.chmod(0o600)
            else:
                pytest.skip("Root can read files with no permission bits")
            assert fields["scope"] == "incomplete" and fields["denied"] == "1"
            assert "total_matches" not in fields

    asyncio.run(run())


def test_search_resume_rechecks_eligibility(native_binary, tmp_path):
    (tmp_path / "a.txt").write_bytes(b"seen")
    (tmp_path / "b.txt").write_bytes(b"unseen")
    (tmp_path / "c.txt").write_bytes(b"unseen")
    args = {
        "paths": [str(tmp_path)],
        "pattern": "seen",
        "mode": "literal",
        "include_pattern": "*.txt",
    }

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_DIR_SEARCH_FILES="1"
        ) as p:
            status, text = await invoke(p, "search", **args)
            assert "a.txt" in text and status["scope"] == "incomplete"
            retry = args | {"continuation": status["continuation"]}
            await invalid(p, **(retry | {"include_pattern": "b*"}))
            await invalid(p, **(retry | {"paths": [str(tmp_path / "b.txt")]}))
            (tmp_path / ".ignore").write_bytes(b"b.txt\n")
            await invalid(p, **retry)

    asyncio.run(run())


def test_search_filename_order_and_threshold(native_binary, tmp_path):
    for i, name in enumerate(["abcde", "abcdf", "abczz"]):
        path = tmp_path / name
        path.write_bytes(b"")
        os.utime(path, (1600000000 + i, 1600000000 + i))
    args = {"absolute_dir_path": str(tmp_path), "pattern": "abcde", "fuzzy": True}

    async def run():
        async with server(native_binary, tmp_path) as p:
            status, text = await invoke(p, "find_files", **args)
            assert status["order"] == "newest_first"
            assert text.index("abcdf") < text.index("abcde") and "abczz" not in text
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_DIR_SEARCH_FILES="1"
        ) as p:
            status, _ = await invoke(p, "find_files", **args)
            assert status["order"] == "traversal" and status["scope"] == "incomplete"
            assert status["observed_matches"] == "1" and "total_matches" not in status

    asyncio.run(run())


@pytest.mark.parametrize(
    "file,label,first,last",
    [
        ("python/nested_class.py", "def process()", 12, 17),
        ("javascript/nested_arrow.js", "def on()", 10, 15),
        ("typescript/vscode-extension.ts", "function wrap()", 45, 56),
        ("rust/serde-derive.rs", "fn precondition()", 71, 74),
        ("go/docker-daemon.go", "ID()", 158, 160),
        ("go/docker-daemon.go", "struct Daemon", 99, 155),
        ("java/spring-application.java", "getApplicationName()", 72, 72),
        ("csharp/inventory-service.cs", "Value()", 33, 36),
        ("powershell/deploy-pipeline.ps1", "function Resolve-Target", 5, 8),
        ("bash/backup-runner.sh", "rotate_backups()", 10, 13),
        ("c/geometry.c", "distance_squared()", 15, 19),
        ("cpp/greeter.cpp", "greet()", 10, 12),
        ("ruby/task-runner.rb", "def self.merge", 15, 20),
        ("php/order-repository.php", "add()", 24, 27),
        ("kotlin/shape-utils.kt", "fun describe()", 17, 19),
        ("render.JSX", "function Render()", 2, 4),
        ("render.TSX", "function Render()", 2, 4),
    ],
)
def test_navigation_grammars(native_binary, tmp_path, file, label, first, last):
    path = ROOT / "tests/test_data" / file
    if file.startswith("render."):
        path = tmp_path / file
        param = "n: number" if file.endswith("TSX") else "n"
        path.write_bytes(
            f"// 文\r\nfunction Render({param}) {{\r  return <div>{{n}}</div>;\n}}".encode()
        )
    expected = "".join(
        path.read_text(encoding="utf-8").splitlines(True)[first - 1 : last]
    )
    args = {"absolute_file_path": str(path)}
    target = (first + last) // 2

    async def run():
        async with server(native_binary, tmp_path) as p:
            header, rows = await invoke(p, "get_overview", **args)
            assert header["outline_status"] == "ok"
            rows = rows.removeprefix("delivery=clipped\n")
            while "continuation" in header:
                header, rest = await invoke(
                    p, "get_overview", **args, continuation=header["continuation"]
                )
                rows += rest.removeprefix("delivery=clipped\n")
            assert any(
                r.startswith(f"{first}-{last} ") and label in r
                for r in rows.splitlines()
            )
            for name, options in [
                ("read_enclosing", {"line": target}),
                ("read_content", {"mode": "semantic", "offset": target}),
            ]:
                status, body = await invoke(p, name, **args, **options)
                assert status["enclosing_symbol"] == label
                assert (
                    status["content_hash"]
                    == hashlib.sha256(path.read_bytes()).hexdigest()
                )
                assert status["span"] == f"{first}-{last}"
                assert body == expected

    asyncio.run(run())


def test_navigation_markdown_and_changes(native_binary, tmp_path):
    path = tmp_path / "文.MARKDOWN"
    lines = [
        "intro",
        "# C#",
        "##",
        "````",
        "# hidden",
        "```",
        "# hidden",
        "````",
        "",
        "## B ##",
        "~~~",
        "# hidden",
        "~~~~",
        "",
        "# C",
    ]
    path.write_bytes(("\r\n".join(lines) + "\n").encode("utf-16"))
    args = {"absolute_file_path": str(path)}

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_ENABLE_TREE_SITTER="false"
        ) as p:
            status, body = await invoke(
                p,
                "get_overview",
                **args,
                changed_lines=[
                    [5, 8, "added"],
                    [3, 4, "added"],
                    [8, 9, "added"],
                    [11, 11, "removed"],
                    [15, 15],
                ],
            )
            assert status["changed_symbols"] == "4"
            assert body.splitlines() == [
                "2-14 h1 modified C#",
                "3-9 h2 added h2",
                "10-14 h2 removed B",
                "15-15 h1 modified C",
            ]
            for depth, span, label in [
                (1, "3-9", "##"),
                (2, "2-14", "# C#"),
                (30, "2-14", "# C#"),
            ]:
                status, body = await invoke(
                    p, "read_enclosing", **args, line=5, depth=depth
                )
                assert status["span"] == span
                assert status["enclosing_symbol"] == label
                assert body.endswith("\n\n")
            status, body = await invoke(
                p, "read_enclosing", **args, line=1, context_lines=2
            )
            assert status["fallback"] == "preamble" and body == "intro\n# C#\n"
            status, body = await invoke(
                p, "read_content", **args, mode="semantic", pattern="## B"
            )
            assert status["span"] == "10-14" and body.startswith("## B")
            for bad in [
                [0, 1],
                [3, 2],
                [1, 2, "unknown"],
                [1, 2, None],
                [1],
                [True, 2],
                [2, 3, "added", 1],
            ]:
                p.stdin.write(call(4, "get_overview", **args, changed_lines=[bad]))
                assert (await receive(p))[0]["error"]["code"] == -32602

    asyncio.run(run())


def test_navigation_fallbacks(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path, LARGEFILE_MAX_LINE_LENGTH="3") as p:
            for suffix, text, reason in [
                ("py", "def bad(:\n    pass\n", "syntax_error"),
                ("other", "NOTE a\nb\nc\nd\n", "unsupported_language"),
                ("rs", "// " + "a" * (2**21) + "\nlast", "size_limit"),
            ]:
                path = tmp_path / f"source.{suffix}"
                path.write_bytes(text.encode())
                args = {"absolute_file_path": str(path)}
                status, body = await invoke(p, "get_overview", **args)
                assert status["outline_status"] == (
                    "unsupported_language" if suffix == "other" else "parse_failed"
                )
                assert status["fallback"] == reason and int(status["long_lines"]) > 0
                if suffix == "py":
                    assert "def bad" in body
                status, body = await invoke(
                    p, "read_enclosing", **args, line=2, context_lines=1
                )
                assert (
                    status["fallback"] == reason and status["mode"] == "context_window"
                )
                assert body == text.splitlines(True)[1]
            path.write_bytes(b"GIF89a")
            status, body = await invoke(p, "get_overview", **args)
            assert (
                status["is_binary"] == "true"
                and "content_hash" not in status
                and not body
            )
            path.write_bytes(b"fn ok() {}\n")
            status, body = await invoke(p, "read_enclosing", **args, line=1)
            assert status["enclosing_symbol"] == "fn ok()"
        async with server(
            native_binary, tmp_path, LARGEFILE_ENABLE_TREE_SITTER="false"
        ) as p:
            status, body = await invoke(p, "get_overview", **args)
            assert status["fallback"] == "disabled" and "fn ok" in body
            status, body = await invoke(p, "read_content", **args, mode="semantic")
            assert status["fallback"] == "disabled" and body == "fn ok() {}\n"

    asyncio.run(run())


def test_navigation_nesting_and_names(native_binary, tmp_path):
    async def run():
        async with server(native_binary, tmp_path) as p:
            path = tmp_path / "deep.js"
            text = (
                "const f = () => {\nreturn " + "(" * 4000 + "x" + ")" * 4000 + ";\n};\n"
            )
            path.write_bytes(text.encode())
            args = {"absolute_file_path": str(path)}
            status, _ = await invoke(p, "get_overview", **args)
            assert status["outline_status"] == "ok"
            status, body = await invoke(p, "read_enclosing", **args, line=2)
            assert status["enclosing_symbol"] == "const f()"
            if "continuation" in status:
                tail, rest = await invoke(
                    p,
                    "read_enclosing",
                    **args,
                    line=2,
                    continuation=status["continuation"],
                )
                assert "continuation" not in tail
                body = body.removeprefix("delivery=clipped\n") + rest
            assert body == text
            path = tmp_path / "api.H"
            path.write_bytes(
                b"typedef int Count;\nconst char *title(void);\nvoid (*callback)(void);\nstruct Foo *f(void) {\n    return 0;\n}\n"
            )
            args = {"absolute_file_path": str(path)}
            status, rows = await invoke(p, "get_overview", **args)
            assert status["outline_status"] == "ok"
            assert "typedef Count" in rows and "title()" in rows and "f()" in rows
            assert "callback" not in rows and "struct Foo" not in rows
            status, _ = await invoke(p, "read_enclosing", **args, line=4)
            assert status["enclosing_symbol"] == "f()" and status["span"] == "4-6"
            status, body = await invoke(
                p, "read_enclosing", **args, line=2, context_lines=1
            )
            assert (
                status["fallback"] == "top_level"
                and body == "const char *title(void);\n"
            )
            for invalid in [
                {"line": 0},
                {"line": 7},
                {"line": 1, "depth": 0},
                {"line": 1, "context_lines": 0},
            ]:
                p.stdin.write(call(4, "read_enclosing", **args, **invalid))
                reply, _ = await receive(p)
                assert "error" in reply or reply["result"]["isError"]
            assert await read_error(p, path, mode={"semantic": None})
            assert "not found" in await read_error(
                p, path, mode="semantic", pattern="missing"
            )
            path = tmp_path / "member.kts"
            path.write_bytes(
                b"interface Shape {\n val width: Int\n fun area(): Int {\n val local = 0\n return local\n }\n}\n"
            )
            args = {"absolute_file_path": str(path)}
            _, rows = await invoke(p, "get_overview", **args)
            assert (
                "interface Shape" in rows
                and "property width" in rows
                and "local" not in rows
            )
            status, _ = await invoke(p, "read_enclosing", **args, line=4)
            assert status["enclosing_symbol"] == "fun area()"
            status, _ = await invoke(p, "read_enclosing", **args, line=4, depth=2)
            assert status["enclosing_symbol"] == "interface Shape"

    asyncio.run(run())


@pytest.mark.parametrize(
    "file,source,line,chain,outline",
    [
        (
            "local.cpp",
            "namespace {\n int local() {\n return 0;\n }\n}\n",
            3,
            [("local()", 2, 4), ("namespace", 1, 5)],
            "2-4 function - local()\n",
        ),
        (
            "default.ts",
            "export default class {\n  go() {\n    return true;\n  }\n}\n",
            3,
            [("def go()", 2, 4), ("class", 1, 5)],
            "2-4 method - def go()\n",
        ),
        (
            "point.c",
            "typedef struct {\n int x;\n} Point;\n",
            2,
            [("struct", 1, 3), ("typedef Point", 1, 3)],
            "1-3 typedef - typedef Point\n",
        ),
        (
            "callback.c",
            "typedef void (*handler)(\n int x\n);\n",
            2,
            [("typedef", 1, 3)],
            "",
        ),
        (
            "factory.c",
            "int (*choose(void))(int) {\n return 0;\n}\n",
            2,
            [("()", 1, 3)],
            "",
        ),
    ],
)
def test_navigation_unnamed_definitions(
    native_binary, tmp_path, file, source, line, chain, outline
):
    path = tmp_path / file
    path.write_bytes(source.encode())
    args = {"absolute_file_path": str(path)}

    async def run():
        async with server(native_binary, tmp_path) as p:
            status, rows = await invoke(p, "get_overview", **args)
            assert status["outline_status"] == "ok"
            assert rows == outline
            for depth, (label, first, last) in enumerate(chain, 1):
                status, body = await invoke(
                    p, "read_enclosing", **args, line=line, depth=depth
                )
                assert status.get("enclosing_symbol") == label
                assert status["span"] == f"{first}-{last}"
                assert body == "".join(source.splitlines(True)[first - 1 : last])
                if depth == 1:
                    semantic, text = await invoke(
                        p, "read_content", **args, mode="semantic", offset=line
                    )
                    assert semantic["enclosing_symbol"] == label
                    assert semantic["span"] == status["span"]
                    assert text == body

    asyncio.run(run())


def test_navigation_recovery(native_binary, tmp_path):
    path = tmp_path / "m.py"
    text = "class Outer:\n" + "".join(
        f"    def f{i}(self):\n        return '文🙂'\n" for i in range(70)
    )
    text += "    def huge(self):\n        return '" + "🙂" * 500 + "'\n"
    args = {"absolute_file_path": str(path)}
    path.write_bytes(text.encode())

    async def run():
        async with server(
            native_binary, tmp_path, LARGEFILE_MAX_OUTPUT_BYTES="940"
        ) as p:
            p.stdin.write(message("tools/list", {}, 3))
            tools = (await receive(p))[0]["result"]["tools"]
            schemas = {t["name"]: t["inputSchema"]["properties"] for t in tools}
            assert "semantic" in schemas["read_content"]["mode"]["enum"]
            for name, query, change in [
                ("get_overview", {}, {"changed_lines": [[1, 1]]}),
                ("read_enclosing", {"line": 3, "depth": 2}, {"depth": 1}),
                ("read_content", {"mode": "semantic", "offset": 143}, {"offset": 5}),
            ]:
                assert "continuation" in schemas[name]
                request = args | query
                result = ""
                for _ in range(50):
                    status, body = await invoke(p, name, limit=940, **request)
                    if "continuation" not in status:
                        result += body
                        break
                    assert status["slice"] == "incomplete" and body.startswith(
                        "delivery=clipped\n"
                    )
                    result += body.removeprefix("delivery=clipped\n")
                    request["continuation"] = status["continuation"]
                assert "continuation" in request and status["slice"] == "complete"
                if name == "get_overview":
                    assert len(result.splitlines()) == 72
                    assert all(f"def f{i}()" in result for i in range(70))
                elif name == "read_enclosing":
                    assert (
                        result == text and status["enclosing_symbol"] == "class Outer"
                    )
                else:
                    assert result == text[text.index("    def huge") :]
                for alters in [
                    change,
                    {"continuation": request["continuation"] + "x"},
                    {},
                ]:
                    if not alters:
                        path.write_bytes(text.replace("Outer", "Other").encode())
                    p.stdin.write(call(4, name, **(request | alters)))
                    reply, _ = await receive(p)
                    error = str(reply.get("error") or reply["result"]["content"])
                    assert "continuation" in error and "fast=false" not in error
                path.write_bytes(text.encode())

    asyncio.run(run())


@pytest.mark.skipif(os.name != "nt", reason="Windows invariant filename casing")
@pytest.mark.parametrize("relative", ["İ.txt", "İ/file.txt"])
def test_edit_legacy_windows_normcase(native_binary, tmp_path, monkeypatch, relative):
    from src.file_access import config, create_backup

    monkeypatch.setattr(config, "backup_dir", str(tmp_path / "backups"))
    path = tmp_path / relative
    path.parent.mkdir(exist_ok=True)
    path.write_bytes(b"old")
    saved = create_backup(str(path))
    path.write_bytes(b"new")

    async def run():
        async with server(native_binary, tmp_path) as p:
            result, _ = await invoke(
                p, "revert_edit", absolute_file_path=str(path), backup_id=saved.id
            )
            assert result["committed"] == "true"
            assert path.read_bytes() == b"old"

    asyncio.run(run())


@pytest.mark.skipif(os.name != "nt", reason="Windows exclusive sharing modes")
@pytest.mark.parametrize("lock_latest", [False, True], ids=["older", "latest"])
def test_edit_exclusive_backup_lock(native_binary, tmp_path, lock_latest):
    import _winapi

    path = tmp_path / "file"
    path.write_bytes(b"first")
    args = {"absolute_file_path": str(path)}
    backups = tmp_path / "backups"

    async def run():
        async with server(native_binary, tmp_path) as p:
            ids = []
            for old, new in [("first", "second"), ("second", "third")]:
                result, _ = await invoke(
                    p, "edit_content", **args, changes=[{"search": old, "replace": new}]
                )
                ids.append(result["backup_id"])
            older, latest = ids
            locked = latest if lock_latest else older
            handle = _winapi.CreateFile(
                str(backups / locked),
                _winapi.GENERIC_READ,
                0,
                _winapi.NULL,
                _winapi.OPEN_EXISTING,
                0,
                _winapi.NULL,
            )
            try:
                error = await rejected(p, "revert_edit", **args, backup_id=locked)
                assert "committed=false" in error
                if lock_latest:
                    error = await rejected(p, "revert_edit", **args)
                    assert "committed=false" in error
                assert path.read_bytes() == b"third"
                assert {f.name for f in backups.iterdir()} == set(ids)
                if not lock_latest:
                    await invoke(p, "revert_edit", **args)
                    assert path.read_bytes() == b"second"
                current = "third" if lock_latest else "second"
                await invoke(
                    p,
                    "edit_content",
                    **args,
                    changes=[{"search": current, "replace": "fourth"}],
                )
                assert path.read_bytes() == b"fourth"
                await invoke(
                    p, "revert_edit", **args, backup_id=older if lock_latest else latest
                )
                assert path.read_bytes() == (b"first" if lock_latest else b"second")
            finally:
                _winapi.CloseHandle(handle)

    asyncio.run(run())


def test_linux_posix_acl_preservation(native_binary, tmp_path):
    if sys.platform != "linux":
        pytest.skip("Linux POSIX ACL test")
    else:

        def pack_acl(entries: list[tuple[int, int, int]]) -> bytes:
            header = struct.pack("<I", 2)
            body = b"".join(
                struct.pack("<HHI", tag, perm, ident) for tag, perm, ident in entries
            )
            return header + body

        undefined = 0xFFFFFFFF
        file_acl = pack_acl(
            [
                (0x01, 6, undefined),  # user::rw-
                (0x02, 4, 65533),  # user:65533:r--
                (0x04, 0, undefined),  # group::---
                (0x10, 4, undefined),  # mask::r--
                (0x20, 0, undefined),  # other::---
            ]
        )
        default_acl = pack_acl(
            [
                (0x01, 7, undefined),  # user::rwx
                (0x02, 5, 65533),  # user:65533:r-x
                (0x04, 5, undefined),  # group::r-x
                (0x10, 5, undefined),  # mask::r-x
                (0x20, 0, undefined),  # other::---
            ]
        )
        unsupported = {errno.EOPNOTSUPP, errno.ENOTSUP}

        def clear_attr(path: Path, attr: str) -> None:
            try:
                os.removexattr(path, attr)
            except OSError as exc:
                if exc.errno not in unsupported | {errno.ENODATA}:
                    raise

        def assert_no_acl(path: Path) -> None:
            with pytest.raises(OSError) as exc:
                os.getxattr(path, "system.posix_acl_access")
            assert exc.value.errno == errno.ENODATA

        acl_dir = tmp_path / "acl_file"
        acl_dir.mkdir(mode=0o700)
        clear_attr(acl_dir, "system.posix_acl_default")
        secret = acl_dir / "secret.txt"
        secret.write_bytes(b"original line\n")
        try:
            os.setxattr(secret, "system.posix_acl_access", file_acl)
        except OSError as exc:
            if exc.errno in unsupported:
                pytest.skip("Filesystem lacks POSIX ACL support")
            raise
        assert stat.S_IMODE(secret.stat().st_mode) == 0o640
        assert os.getxattr(secret, "system.posix_acl_access") == file_acl

        default_dir = tmp_path / "acl_default"
        default_dir.mkdir(mode=0o700)
        try:
            os.setxattr(default_dir, "system.posix_acl_default", default_acl)
        except OSError as exc:
            if exc.errno in unsupported:
                pytest.skip("Filesystem lacks POSIX default ACL support")
            raise

        private = default_dir / "private.txt"
        private.write_bytes(b"private original\n")
        clear_attr(private, "system.posix_acl_access")
        os.chmod(private, 0o600)
        assert stat.S_IMODE(private.stat().st_mode) == 0o600
        assert_no_acl(private)

        private_group = default_dir / "private_group.txt"
        private_group.write_bytes(b"group original\n")
        clear_attr(private_group, "system.posix_acl_access")
        os.chmod(private_group, 0o640)
        assert stat.S_IMODE(private_group.stat().st_mode) == 0o640
        assert_no_acl(private_group)

        backups = tmp_path / "backups"
        backups.mkdir(mode=0o700)
        os.setxattr(backups, "system.posix_acl_default", default_acl)

        async def run():
            async with server(native_binary, tmp_path) as p:
                edited, _ = await invoke(
                    p,
                    "edit_content",
                    absolute_file_path=str(secret),
                    changes=[{"search": "original", "replace": "edited"}],
                )
                assert secret.read_bytes() == b"edited line\n"
                assert stat.S_IMODE(secret.stat().st_mode) == 0o640
                assert os.getxattr(secret, "system.posix_acl_access") == file_acl

                await invoke(
                    p,
                    "revert_edit",
                    absolute_file_path=str(secret),
                    backup_id=edited["backup_id"],
                )
                assert secret.read_bytes() == b"original line\n"
                assert stat.S_IMODE(secret.stat().st_mode) == 0o640
                assert os.getxattr(secret, "system.posix_acl_access") == file_acl

                await invoke(
                    p,
                    "edit_content",
                    absolute_file_path=str(private),
                    changes=[
                        {"search": "private original", "replace": "private edited"}
                    ],
                )
                assert private.read_bytes() == b"private edited\n"
                assert stat.S_IMODE(private.stat().st_mode) == 0o600
                assert_no_acl(private)

                await invoke(
                    p,
                    "edit_content",
                    absolute_file_path=str(private_group),
                    changes=[{"search": "group original", "replace": "group edited"}],
                )
                assert private_group.read_bytes() == b"group edited\n"
                assert stat.S_IMODE(private_group.stat().st_mode) == 0o640
                assert_no_acl(private_group)

                backup_files = [f for f in backups.iterdir() if f.is_file()]
                assert len(backup_files) == 4
                for backup_file in backup_files:
                    assert stat.S_IMODE(backup_file.stat().st_mode) == 0o600
                    assert_no_acl(backup_file)

        asyncio.run(run())


def test_linux_user_xattr_survives_edit_and_restore_attempts(
    native_binary: Path, tmp_path: Path
) -> None:
    if sys.platform != "linux":
        pytest.skip("Linux extended attribute test")
    else:
        unsupported = {errno.EOPNOTSUPP, errno.ENOTSUP}
        path = tmp_path / "file"
        path.write_bytes(b"original")
        args = {"absolute_file_path": str(path)}
        backups = tmp_path / "backups"

        async def run() -> None:
            async with server(native_binary, tmp_path) as p:
                result, _ = await invoke(
                    p,
                    "edit_content",
                    **args,
                    changes=[{"search": "original", "replace": "edited"}],
                )
                try:
                    os.setxattr(path, "user.annotation", b"metadata")
                except OSError as exc:
                    if exc.errno in unsupported:
                        pytest.skip("Filesystem lacks user extended attributes")
                    raise
                preview, _ = await invoke(
                    p,
                    "edit_content",
                    **args,
                    preview=True,
                    changes=[{"search": "edited", "replace": "new"}],
                )
                assert preview["committed"] == "false" and preview["preview"] == "true"
                for tool, options in [
                    (
                        "edit_content",
                        {"changes": [{"search": "edited", "replace": "new"}]},
                    ),
                    ("revert_edit", {"backup_id": result["backup_id"]}),
                ]:
                    error = await rejected(p, tool, **args, **options)
                    assert "committed=false" in error and "extended attributes" in error
                    assert path.read_bytes() == b"edited"
                    assert os.getxattr(path, "user.annotation") == b"metadata"
                    assert list(backups.iterdir()) == [backups / result["backup_id"]]

        asyncio.run(run())


def test_windows_protected_dacl_preserved(native_binary: Path, tmp_path: Path) -> None:
    if sys.platform != "win32":
        pytest.skip("Windows DACL protection test")
    else:
        import ctypes
        from ctypes import wintypes

        advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        advapi32.GetNamedSecurityInfoW.argtypes = [
            wintypes.LPCWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        advapi32.GetNamedSecurityInfoW.restype = wintypes.DWORD
        advapi32.SetNamedSecurityInfoW.argtypes = [
            wintypes.LPWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_void_p,
        ]
        advapi32.SetNamedSecurityInfoW.restype = wintypes.DWORD
        advapi32.GetSecurityDescriptorControl.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(wintypes.WORD),
            ctypes.POINTER(wintypes.DWORD),
        ]
        advapi32.GetSecurityDescriptorControl.restype = wintypes.BOOL
        kernel32.LocalFree.argtypes = [ctypes.c_void_p]
        kernel32.LocalFree.restype = ctypes.c_void_p

        se_file_object = 1
        dacl_info = 0x00000004
        protected_dacl = 0x80000000
        unprotected_dacl = 0x20000000
        se_dacl_protected = 0x1000

        def read_dacl_protected(target: Path) -> bool:
            sd = ctypes.c_void_p()
            rc = advapi32.GetNamedSecurityInfoW(
                str(target),
                se_file_object,
                dacl_info,
                None,
                None,
                None,
                None,
                ctypes.byref(sd),
            )
            assert rc == 0, f"GetNamedSecurityInfoW failed: {rc}"
            try:
                control = wintypes.WORD()
                revision = wintypes.DWORD()
                ok = advapi32.GetSecurityDescriptorControl(
                    sd, ctypes.byref(control), ctypes.byref(revision)
                )
                assert ok != 0
                return bool(control.value & se_dacl_protected)
            finally:
                kernel32.LocalFree(sd)

        def set_dacl_protected(target: Path, protect: bool) -> None:
            dacl = ctypes.c_void_p()
            sd = ctypes.c_void_p()
            rc = advapi32.GetNamedSecurityInfoW(
                str(target),
                se_file_object,
                dacl_info,
                None,
                None,
                ctypes.byref(dacl),
                None,
                ctypes.byref(sd),
            )
            assert rc == 0, f"GetNamedSecurityInfoW failed: {rc}"
            try:
                flag = protected_dacl if protect else unprotected_dacl
                rc = advapi32.SetNamedSecurityInfoW(
                    str(target),
                    se_file_object,
                    dacl_info | flag,
                    None,
                    None,
                    dacl,
                    None,
                )
                assert rc == 0, f"SetNamedSecurityInfoW failed: {rc}"
            finally:
                kernel32.LocalFree(sd)

        protected_path = tmp_path / "protected.txt"
        protected_path.write_bytes(b"original\n")
        set_dacl_protected(protected_path, True)
        assert read_dacl_protected(protected_path) is True

        unprotected_path = tmp_path / "unprotected.txt"
        unprotected_path.write_bytes(b"original\n")
        set_dacl_protected(unprotected_path, False)
        assert read_dacl_protected(unprotected_path) is False

        async def run() -> None:
            async with server(native_binary, tmp_path) as p:
                for target, expected in [
                    (protected_path, True),
                    (unprotected_path, False),
                ]:
                    edited, _ = await invoke(
                        p,
                        "edit_content",
                        absolute_file_path=str(target),
                        changes=[{"search": "original", "replace": "edited"}],
                    )
                    assert target.read_bytes() == b"edited\n"
                    assert read_dacl_protected(target) is expected

                    await invoke(
                        p,
                        "revert_edit",
                        absolute_file_path=str(target),
                        backup_id=edited["backup_id"],
                    )
                    assert target.read_bytes() == b"original\n"
                    assert read_dacl_protected(target) is expected

        asyncio.run(run())


def test_rust_and_go_type_outlines(native_binary: Path, tmp_path: Path) -> None:
    rust_file = tmp_path / "types.rs"
    rust_file.write_text(
        "enum Color {\n    Red,\n    Blue,\n}\n\ntrait Runner {\n    fn run(&self) {}\n}\n",
        encoding="utf-8",
    )
    go_file = tmp_path / "types.go"
    go_file.write_text(
        "package demo\n\ntype Runner interface {\n    Run() error\n}\n\ntype Box[T any] struct {\n    Value T\n}\n",
        encoding="utf-8",
    )

    async def run() -> None:
        async with server(native_binary, tmp_path) as p:
            header, rows = await invoke(
                p, "get_overview", absolute_file_path=str(rust_file)
            )
            assert header["outline_status"] == "ok"
            assert "1-4 enum - enum Color" in rows
            assert "6-8 trait - trait Runner" in rows
            enclosing, body = await invoke(
                p, "read_enclosing", absolute_file_path=str(rust_file), line=2
            )
            assert enclosing["span"] == "1-4" and "enum Color" in body

            header, rows = await invoke(
                p, "get_overview", absolute_file_path=str(go_file)
            )
            assert header["outline_status"] == "ok"
            assert "3-5 interface - interface Runner" in rows
            assert "7-9 struct - struct Box" in rows
            enclosing, body = await invoke(
                p, "read_enclosing", absolute_file_path=str(go_file), line=4
            )
            assert enclosing["span"] == "3-5" and "Runner interface" in body

    asyncio.run(run())
