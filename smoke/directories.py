"""Exercise directory selection over stdio MCP against an installed Largefile server."""

import asyncio
import hashlib
import json
import os
import sys
from pathlib import Path
from tempfile import TemporaryDirectory


def discover(tools: list[dict], native: bool) -> None:
    writes = {"edit_content", "revert_edit"}
    expected = writes | {
        "read_content",
        "get_overview",
        "read_enclosing",
        "list_directory",
        "find_files",
    }
    expected |= (
        {"search", "search_content"}
        if native
        else {"search_content", "search_directory"}
    )
    names = sorted(tool["name"] for tool in tools)
    assert names == sorted(expected), (names, sorted(expected))
    for tool in tools:
        name = tool["name"]
        assert tool["description"].strip() and "outputSchema" not in tool, name
        schema = tool["inputSchema"]
        assert schema["type"] == "object" and schema["properties"], name
        hints = tool["annotations"]
        assert hints["readOnlyHint"] is (name not in writes), name
        assert hints["destructiveHint"] is (name in writes), name
        if native:
            assert hints["openWorldHint"] is False, name
            assert schema["additionalProperties"] is False, name
    print("PASS tools/list", *names)


def project(root: Path, files: list[str], rules: dict[str, bytes]) -> None:
    for name, data in {**dict.fromkeys(files, b"hit\n"), **rules}.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)


def page(text: str, *, scope="complete", delivery="complete") -> tuple[dict, list[str]]:
    header, *rows = text.split("\n")
    fields = header.split()
    status = dict(item.split("=", 1) for item in fields)
    assert len(status) == len(fields), header
    assert (status["scope"], status["delivery"]) == (scope, delivery), header
    assert "continuation" not in status, header
    return status, rows


async def exercise(proc: asyncio.subprocess.Process, work: Path, native: bool) -> None:
    sequence = 0

    async def rpc(method: str, **params) -> dict:
        nonlocal sequence
        frame = {"jsonrpc": "2.0", "method": method, "params": params}
        if method != "notifications/initialized":
            sequence += 1
            frame["id"] = sequence
        async with asyncio.timeout(10):
            proc.stdin.write(json.dumps(frame).encode() + b"\n")
            await proc.stdin.drain()
            if "id" not in frame:
                return {}
            raw = await proc.stdout.readline()
        assert raw.endswith(b"\n"), f"Missing complete reply to {method}"
        reply = json.loads(raw.decode("utf-8"))
        assert reply["jsonrpc"] == "2.0" and "error" not in reply, repr(reply)[:500]
        assert type(reply["id"]) is int and reply["id"] == sequence, reply["id"]
        return reply["result"]

    async def call(name: str, **args) -> str:
        result = await rpc("tools/call", name=name, arguments=args)
        assert result.get("isError", False) is False, (name, repr(result)[:500])
        (block,) = result["content"]
        assert block["type"] == "text", name
        return block["text"]

    info = await rpc(
        "initialize",
        protocolVersion="2025-11-25",
        capabilities={},
        clientInfo={"name": "directory-check", "version": "1"},
    )
    assert info["protocolVersion"] == "2025-11-25" and "tools" in info["capabilities"]
    assert info["serverInfo"]["name"] == "largefile"
    await rpc("notifications/initialized")
    listing = await rpc("tools/list")
    assert "nextCursor" not in listing
    discover(listing["tools"], native)
    await directory_checks(work, native, call)


async def directory_checks(work: Path, native: bool, call) -> None:
    failures = []

    def check(label: str, actual, expected) -> None:
        if actual == expected:
            print("PASS", label, flush=True)
            return
        failures.append(label)
        print(f"FAIL {label} expected {expected!r}, observed {actual!r}", flush=True)

    async def listed(root: Path, names: list[str], children: int = 0, **opts) -> None:
        text = await call("list_directory", absolute_dir_path=str(root), **opts)
        limited = "max_entries" in opts
        expected = [(name, "file", 4) for name in names]
        if children:
            expected.append(("src", "dir", children))
        if native:
            status, rows = page(text, scope="incomplete" if limited else "complete")
            actual = []
            for row in rows:
                path, kind, detail = row.rsplit(" ", 2)
                key, count = detail.split("=")
                assert (kind, key) in {
                    ("type=dir", "child_count"),
                    ("type=file", "size_bytes"),
                }, row
                actual.append((json.loads(path), kind[5:], int(count)))
            assert int(status["shown"]) == len(rows), status
            if limited:
                assert status["reason"] == "entry_limit", status
        else:
            result = json.loads(text)
            actual = [
                (
                    r["name"],
                    r["type"],
                    r["child_count"] if r["type"] == "dir" else r["size_bytes"],
                )
                for r in result["entries"]
            ]
            assert result["truncated"] is limited
            assert result["total_dirs"] == sum(t == "dir" for _, t, _ in actual)
            assert result["total_files"] == sum(t == "file" for _, t, _ in actual)
        check(
            f"{root.name} list_directory {opts or ''}".rstrip(),
            sorted(actual),
            sorted(expected),
        )

    async def found(root: Path, pattern: str, names: list[str], **opts) -> None:
        text = await call(
            "find_files", absolute_dir_path=str(root), pattern=pattern, **opts
        )
        limited = len(names) > opts.get("max_results", len(names))
        if native:
            status, rows = page(text, delivery="clipped" if limited else "complete")
            paths = []
            for row in rows:
                path, size, modified = row.rsplit(" ", 2)
                assert size == "size_bytes=4", row
                key, timestamp = modified.split("=")
                assert key == "modified_unix_ns" and timestamp.isdigit(), row
                paths.append(json.loads(path))
            assert int(status["shown"]) == len(rows), status
            assert status["order"] == "newest_first", status
            total = int(status["total_matches"])
        else:
            result = json.loads(text)
            assert result["truncated"] is limited
            assert all(r["size_bytes"] == 4 for r in result["results"])
            paths = [r["path"] for r in result["results"]]
            total = result["total_matches"]
        prefix = str(root) + os.sep
        assert all(p.startswith(prefix) for p in paths), paths
        actual = [p[len(prefix) :].replace(os.sep, "/") for p in paths]
        expected = names[: opts.get("max_results")]
        check(
            f"{root.name} find_files {pattern} {opts or ''}".rstrip(),
            (total, sorted(actual)),
            (len(names), sorted(expected)),
        )

    async def searched(
        root: Path,
        names: list[str],
        *,
        pattern: str = "hit",
        scanned_files: int | None = None,
        **opts,
    ) -> None:
        tool = "search" if native else "search_directory"
        if native:
            text = await call(
                tool, paths=[str(root)], pattern=pattern, mode="literal", **opts
            )
            status, rows = page(text)
            assert len(rows) == int(status["shown"]) * 2, rows
            actual = []
            for group, line in zip(rows[::2], rows[1::2], strict=True):
                assert group.startswith("[1] ") and line == "1:1 hit", (group, line)
                actual.append(json.loads(group[4:]))
            total = int(status["total_matches"])
            scanned = int(status["files_searched"])
        else:
            text = await call(
                tool, absolute_dir_path=str(root), pattern=pattern, **opts
            )
            result = json.loads(text)
            assert result["truncated"] is False
            actual = []
            for group in result["results"]:
                (hit,) = group["matches"]
                assert type(hit["line_number"]) is int and hit["line_number"] == 1, hit
                assert hit["match"] == "hit" and hit["truncated"] is False, hit
                actual.append(group["file"])
            assert result["files_with_matches"] == len(actual)
            total = result["total_matches"]
            scanned = result["files_searched"]
        check(
            f"{root.name} {tool} {pattern} {opts or ''}".rstrip(),
            (total, scanned, sorted(actual)),
            (
                len(names),
                len(names) if scanned_files is None else scanned_files,
                sorted(names),
            ),
        )

    keep = ["file1.txt", "file2.txt"]
    literal = "file{1,2}.txt"
    for variant, extra in (("plain", b""), ("mixed", b"?.log\n")):
        root = work / f"ignore.literal-braces.{variant}"
        project(root, [*keep, literal], {".gitignore": b"file{1,2}.txt\n" + extra})
        await listed(root, keep)
        await found(root, "*", keep)
        await searched(root, keep)
        await found(root, literal, [literal], respect_gitignore=False)

    tree = work / "tree"
    visible = ["main.txt", "src/config.py", "src/keep.log"]
    project(
        tree,
        [*visible, ".hidden.txt", "src/drop.log", "node_modules/vendor.py"],
        {".gitignore": b"*.log\n", "src/.ignore": b"!keep.log\n"},
    )
    os.utime(tree / "main.txt", (1_600_000_000, 1_600_000_000))
    await listed(tree, ["main.txt"], children=2)
    await listed(tree, visible, children=2, max_depth=2)
    await listed(tree, [], children=2, max_entries=1)
    await found(tree, "*", ["main.txt"], max_depth=1)
    await found(tree, "*.py", ["src/config.py"], respect_gitignore=False)
    await found(tree, "confg.py", [])
    await found(tree, "confg.py", ["src/config.py"], fuzzy=True)
    hidden = [".hidden.txt", "main.txt"]
    await found(tree, "*.txt", hidden, include_hidden=True, max_results=1)
    await searched(tree, visible)
    await searched(tree, [], pattern="absent", scanned_files=len(visible))
    await searched(tree, [*visible, "src/drop.log"], respect_gitignore=False)
    await searched(tree, hidden, include_hidden=True, include_pattern="*.txt")

    if native:
        other = work / "other"
        project(other, [], {"config.py": b"hit hit\nskip\nhit\n"})
        roots = [str(tree), str(other), str(tree / "src/config.py")]
        for option, shown, rows in [
            (
                "count_only",
                "2",
                ['[1] "src/config.py" matches=1', '[2] "config.py" matches=2'],
            ),
            (
                "locations_only",
                "3",
                ['[1] "src/config.py"', "1:1", '[2] "config.py"', "1:1", "3:1"],
            ),
        ]:
            text = await call(
                "search",
                paths=roots,
                pattern="hit",
                mode="literal",
                include_pattern="*.py",
                **{option: True},
            )
            status, actual = page(text)
            assert status["total_matches"] == "3", status
            assert status["files_searched"] == "2", status
            assert status["overlaps"] == "1" and status["shown"] == shown, status
            check(f"overlapping roots {option}", actual, rows)
    if failures:
        raise SystemExit(f"{len(failures)} directory checks failed")


async def run(target: Path, work: Path, native: bool) -> None:
    env = dict.fromkeys(("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR"), str(work))
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]
    proc = await asyncio.create_subprocess_exec(
        target,
        cwd=work,
        env=env,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
        limit=65536,
    )
    try:
        async with asyncio.timeout(45):
            await exercise(proc, work, native)
    finally:
        proc.stdin.close()
        try:
            async with asyncio.timeout(5):
                assert not await proc.stdout.read(1), "Unexpected trailing stdout"
                assert await proc.wait() == 0, proc.returncode
        finally:
            if proc.returncode is None:
                proc.kill()
                await asyncio.wait_for(proc.wait(), 5)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Directory checks require Python assertions")
    if len(sys.argv) != 3 or sys.argv[1] not in ("v1", "v2"):
        raise SystemExit("usage: python directories.py v1|v2 <target>")
    target = Path(sys.argv[2]).resolve(strict=True)
    if not target.is_file() or (os.name == "nt" and target.suffix.lower() != ".exe"):
        raise SystemExit("Expected a server executable")
    with target.open("rb") as stream:
        print(
            sys.argv[1],
            "target SHA-256",
            hashlib.file_digest(stream, "sha256").hexdigest(),
        )
    with TemporaryDirectory() as tmp:
        asyncio.run(run(target, Path(tmp).resolve(), sys.argv[1] == "v2"))
