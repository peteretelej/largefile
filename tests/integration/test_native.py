"""Exercise the native binary through its public stdio connection."""

import asyncio
import hashlib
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
                {"mode": "semantic"},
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
    return dict(item.split("=", 1) for item in header.split()), content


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
            assert not {"search_content", "search_directory"} & schemas.keys()
            for name in ("search", "list_directory", "find_files"):
                assert not schemas[name]["additionalProperties"]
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
    (tmp_path / "a" / "child").touch()
    (tmp_path / "b" / ".ignore").write_bytes(b"x" * (1024 * 1024 + 1))

    async def run():
        async with server(native_binary, tmp_path) as p:
            status, body = await invoke(
                p, "list_directory", absolute_dir_path=str(tmp_path), max_entries=1
            )
            assert status["scope"] == "incomplete"
            assert status["reason"] == "entry_limit" and status["unchecked"] == '"b"'
            assert body == '"a" type=dir child_count=1'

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
