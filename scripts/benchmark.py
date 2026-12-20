"""Compare largefile-mcp executables over stdio (2.x vs 2.x, or 1.1.0 vs 2.x).

Each pair starts both servers once, alternating order. Launch time includes
discovery and a checked read. Other timings run from request write to response
newline. Sum the round trips of a multi-call task before computing percentiles.
Use --stress --pairs 4 for a separate 1 GiB tail run with a 30-second server
deadline. Both modes use the OS file cache.
"""

import argparse
import asyncio
import hashlib
import json
import math
import os
import platform
import re
import statistics
import subprocess
import tempfile
import time
from datetime import UTC, datetime
from pathlib import Path

FUNCTIONS = [f"def step_{i}(x):\n    return x + {i}\n" for i in range(32)]
SOURCE = "\n".join(FUNCTIONS).encode()
ORIGINAL = b"# caf\xc3\xa9\r\n" + SOURCE.replace(b"\n", b"\r\n")
UPDATED = ORIGINAL.replace(b"step_17", b"updated")
LONG_LINE = ("aéΩ" * 6400 + "END\n").encode()
ROOTS = ("app", "tests", "index.txt")
SPARSE = range(8192, 65537, 8192)
UNICODE = range(4096, 65537, 16384)
TAIL = b"last entry\n"
SHORT_TAIL = b"last line\n"
STRESS_TAIL = b"last entry ".ljust(1023, b".") + b"\n"


def log_line(i: int) -> bytes:
    tag = "WARN" if i in SPARSE else "INFO"
    name = "café Ωmega" if i in UNICODE else "api"
    return f"{i:06} {tag} unit={name} unit={name} ".encode().ljust(127, b".") + b"\n"


def fixtures(work: Path) -> dict[str, str]:
    (work / "code.py").write_bytes(SOURCE)
    (work / "edit.py").write_bytes(ORIGINAL)
    (work / "long.txt").write_bytes(LONG_LINE)
    (work / "events.log").write_bytes(b"".join(map(log_line, range(1, 65537))))
    with (work / "large.log").open("wb") as log:
        block = log_line(1) * 8192
        for _ in range(128):
            log.write(block)
        log.write(TAIL)
    (work / "short-lines.log").write_bytes(b"middle line\n" * 4500000 + SHORT_TAIL)
    for root in ROOTS[:2]:
        folder = work / root
        folder.mkdir()
        for i in range(512):
            last = f"route_{i:03}()" if i % 128 == 0 else "pass"
            (folder / f"mod_{i:03}.py").write_bytes(
                b"# code\n" * 31 + last.encode() + b"\n"
            )
    (work / ROOTS[2]).write_bytes(b"route_999()\n")
    return {file.name: digest(file) for file in work.iterdir() if file.is_file()}


def stress_fixture(work: Path) -> dict[str, str]:
    path = work / "stress.log"
    block = (b"record ".ljust(1023, b".") + b"\n") * 1024
    with path.open("wb") as stream:
        for _ in range(1023):
            stream.write(block)
        stream.write(block[:-1024])
        stream.write(STRESS_TAIL)
    assert path.stat().st_size == 1 << 30
    return {path.name: digest(path)}


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


class Client:
    def __init__(self, process: asyncio.subprocess.Process, legacy: bool):
        self.process = process
        self.legacy = legacy
        self.calls: list[dict] = []

    async def request(self, task: str, method: str, **params: object) -> dict:
        request_id = len(self.calls) + 1
        frame = {"jsonrpc": "2.0", "method": method, "params": params, "id": request_id}
        data = json.dumps(frame, ensure_ascii=False).encode() + b"\n"
        stdin, stdout = self.process.stdin, self.process.stdout
        assert stdin and stdout
        start = time.perf_counter_ns()
        async with asyncio.timeout(60):
            stdin.write(data)
            await stdin.drain()
            raw = await stdout.readline()
        elapsed = time.perf_counter_ns() - start
        assert raw.endswith(b"\n"), (task, raw[:500])
        reply = json.loads(raw)
        assert (
            reply["jsonrpc"] == "2.0"
            and reply["id"] == request_id
            and "result" in reply
        ), reply
        result: dict = reply["result"]
        assert not result.get("isError"), (task, result)
        self.calls.append({"task": task, "ns": elapsed, "wire_bytes": len(raw)})
        if method != "tools/call":
            return result
        (item,) = result["content"]
        assert item["type"] == "text"
        text = item["text"]
        self.calls[-1]["text_bytes"] = len(text.encode())
        if self.legacy:
            payload: dict = json.loads(text)
            return payload
        assert len(raw) <= 8000
        header, _, body = text.partition("\n")
        fields = dict(re.findall(r"(\w+)=(\S+)", header))
        if "committed" not in fields:
            check(fields, scope="window" if task == "fast_tail" else "complete")
        return dict(fields, content=body)

    async def call(self, task: str, tool: str, **arguments: object) -> dict:
        return await self.request(task, "tools/call", name=tool, arguments=arguments)


def check(result: dict, **expected: object) -> None:
    for key, value in expected.items():
        assert str(result[key]) == str(value), (key, value, result)


async def connect(client: Client) -> dict:
    info = await client.request(
        "initialize",
        "initialize",
        protocolVersion="2025-11-25",
        capabilities={},
        clientInfo={"name": "benchmark", "version": "1"},
    )
    server: dict = info["serverInfo"]
    assert server["name"] == "largefile"
    assert client.legacy or server["version"].startswith("2."), server
    assert client.process.stdin
    client.process.stdin.write(
        b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n'
    )
    tools = (await client.request("discovery", "tools/list"))["tools"]
    expected = {
        "read_content",
        "get_overview",
        "read_enclosing",
        "edit_content",
        "revert_edit",
        "list_directory",
        "find_files",
    }
    if client.legacy:
        expected |= {"search_content", "search_directory"}
    elif server["version"] == "2.0.0":
        expected |= {"search"}
    else:
        expected |= {"search", "search_content"}
    assert {tool["name"] for tool in tools} == expected and len(tools) == len(expected)
    return server


async def small_read(client: Client, task: str, path: Path, identity: str) -> None:
    result = await client.call(
        task, "read_content", absolute_file_path=str(path), offset=52, limit=2
    )
    check(
        result, content=FUNCTIONS[17], start_line=52, end_line=53, content_hash=identity
    )


async def searches(client: Client, work: Path) -> None:
    for task, file, pattern, lines in [
        ("sparse", "events.log", "WARN", SPARSE),
        ("unicode", "events.log", "Ωmega", UNICODE),
        ("dense_count", "events.log", "unit=", range(1, 65537)),
        ("no_hit_count", "events.log", "not_present", range(0)),
        ("large_no_hit_count", "large.log", "not_present", range(0)),
    ]:
        path = work / file
        count = task.endswith("_count")
        options = {"pattern": pattern, "case_sensitive": True, "count_only": count}
        if not count:
            options["context_lines"] = 0
        if client.legacy:
            result = await client.call(
                task,
                "search_content",
                absolute_file_path=str(path),
                fuzzy=False,
                **options,
            )
            if count:
                check(result, count=len(lines))
            else:
                check(result, total_matches=len(lines))
                assert [
                    (row["line_number"], row["match"]) for row in result["results"]
                ] == [(i, log_line(i).decode().rstrip("\n")) for i in lines]
        else:
            result = await client.call(
                task, "search", paths=[str(path)], mode="literal", **options
            )
            check(
                result, files_searched=1, total_matches=len(lines), delivery="complete"
            )
            rows = []
            if lines:
                rows.append(f'[1] "{file}"')
                if count:
                    rows[0] += f" matches={len(lines)}"
                else:
                    for i in lines:
                        line = log_line(i).decode().rstrip("\n")
                        rows.append(f"{i}:{line.index(pattern) + 1} {line}")
            assert result["content"].splitlines() == rows, result

    paths = [str(work / root) for root in ROOTS]
    options = {
        "pattern": r"route_[0-9]{3}\(",
        "case_sensitive": True,
        "context_lines": 0,
    }
    if client.legacy:
        for directory in paths[:2]:
            result = await client.call(
                "tree",
                "search_directory",
                absolute_dir_path=directory,
                regex=True,
                **options,
            )
            check(result, files_searched=512, total_matches=4, truncated=False)
            assert sorted(
                (r["file"], m["line_number"], m["match"])
                for r in result["results"]
                for m in r["matches"]
            ) == [(f"mod_{i:03}.py", 32, f"route_{i:03}()") for i in range(0, 512, 128)]
        result = await client.call(
            "tree", "search_content", absolute_file_path=paths[2], regex=True, **options
        )
        check(result, total_matches=1)
        check(result["results"][0], line_number=1, match="route_999()")
    else:
        result = await client.call(
            "tree", "search", paths=paths, mode="regex", **options
        )
        check(
            result,
            scope="complete",
            files_searched=1025,
            total_matches=9,
            shown=9,
            delivery="complete",
        )
        rows = result["content"].splitlines()
        expected = [
            (f'[{root}] "mod_{i:03}.py"', f"32:1 route_{i:03}()")
            for root in (1, 2)
            for i in range(0, 512, 128)
        ]
        expected.append(('[3] "index.txt"', "1:1 route_999()"))
        assert sorted(zip(rows[::2], rows[1::2], strict=True)) == expected, result


async def tail(
    client: Client,
    path: Path,
    identity: str,
    lines: int,
    last: bytes,
    task: str = "verified_tail",
) -> None:
    request = {"absolute_file_path": str(path), "mode": "tail", "limit": 1}
    result = await client.call(task, "read_content", **request)
    check(
        result,
        total_lines=lines,
        start_line=lines,
        end_line=lines,
        content_hash=identity,
        content=last.decode(),
    )
    if not client.legacy and task == "verified_tail":
        result = await client.call("fast_tail", "read_content", fast=True, **request)
        check(result, validation="local-only", content=last.decode())
        assert "content_hash" not in result and "total_lines" not in result


async def reads(client: Client, work: Path, hashes: dict[str, str]) -> None:
    code = str(work / "code.py")
    identity = hashes["code.py"]
    await small_read(client, "warm_read", work / "code.py", identity)
    result = await client.call("outline", "get_overview", absolute_file_path=code)
    check(result, content_hash=identity, line_count=95, outline_status="ok")
    if client.legacy:
        assert len(result["outline"]) == len(FUNCTIONS)
        for i, item in enumerate(result["outline"]):
            check(
                item, line_number=3 * i + 1, end_line=3 * i + 2, name=f"def step_{i}()"
            )
    else:
        check(result, scope="complete", delivery="complete", symbols=len(FUNCTIONS))
        assert result["content"].splitlines() == [
            f"{3 * i + 1}-{3 * i + 2} function - def step_{i}()"
            for i in range(len(FUNCTIONS))
        ], result
    result = await client.call(
        "enclosing", "read_enclosing", absolute_file_path=code, line=53
    )
    check(result, content_hash=identity, mode="enclosing", start_line=52, end_line=53)
    assert result["content"].removesuffix("\n") == FUNCTIONS[17].removesuffix("\n")

    await tail(
        client,
        work / "short-lines.log",
        hashes["short-lines.log"],
        4500001,
        SHORT_TAIL,
        "short_lines_tail",
    )
    await tail(client, work / "large.log", hashes["large.log"], 1048577, TAIL)

    request = {"absolute_file_path": str(work / "long.txt"), "limit": 1}
    recovered = b""
    for _ in range(10):
        task = "clipped_prefix" if client.legacy else "recover_line"
        result = await client.call(task, "read_content", **request)
        check(result, content_hash=hashes["long.txt"])
        if client.legacy:
            check(result, truncated=True)
            assert "next_offset" not in result and "END" not in result["content"]
            prefix = result["content"].removesuffix("...").encode()
            assert prefix and LONG_LINE.startswith(prefix)
            return
        recovered += result["content"].removeprefix("delivery=clipped\n").encode()
        if "continuation" not in result:
            check(result, slice="complete", delivery="complete")
            break
        check(result, slice="incomplete", next_byte=len(recovered))
        request["continuation"] = result["continuation"]
    assert recovered == LONG_LINE


async def edits(client: Client, target: Path) -> None:
    edit: dict[str, object] = {
        "absolute_file_path": str(target),
        "changes": [{"search": "step_17", "replace": "updated"}],
    }
    if client.legacy:
        edit["fuzzy"] = False
    response = await client.call("preview", "edit_content", preview=True, **edit)
    if client.legacy:
        check(response, success=True, changes_failed=0)
        assert "updated" in response["preview"] and not response["backup_created"]
    else:
        check(
            response,
            committed="false",
            preview="true",
            content_hash=digest(target),
            proposed_hash=hashlib.sha256(UPDATED).hexdigest(),
        )
        assert "updated" in response["content"]
    assert target.read_bytes() == ORIGINAL
    response = await client.call("edit", "edit_content", preview=False, **edit)
    assert target.read_bytes() == UPDATED
    if client.legacy:
        check(response, success=True, changes_applied=1)
        backup = response["backup_created"].rsplit(".", 1)[1]
    else:
        check(response, committed="true", content_hash=digest(target))
        backup = response["backup_id"]
    result = await client.call(
        "revert", "revert_edit", absolute_file_path=str(target), backup_id=backup
    )
    assert target.read_bytes() == ORIGINAL
    if client.legacy:
        check(result, success=True)
        check(result["reverted_to"], id=backup)
    else:
        check(result, committed="true", content_hash=digest(target))


async def trial(
    binary: Path, legacy: bool, work: Path, hashes: dict[str, str], env: dict[str, str]
) -> dict:
    start = time.perf_counter_ns()
    process = await asyncio.create_subprocess_exec(
        binary,
        cwd=work,
        env=env,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
    )
    try:
        client = Client(process, legacy)
        server = await connect(client)
        if "stress.log" in hashes:
            await tail(
                client, work / "stress.log", hashes["stress.log"], 1048576, STRESS_TAIL
            )
            return {"server": server, "calls": client.calls}
        await small_read(client, "first_read", work / "code.py", hashes["code.py"])
        launch = time.perf_counter_ns() - start
        await reads(client, work, hashes)
        await searches(client, work)
        await edits(client, work / "edit.py")
        return {"server": server, "launch_ns": launch, "calls": client.calls}
    finally:
        try:
            rest, _ = await asyncio.wait_for(process.communicate(b""), 10)
            assert process.returncode == 0 and not rest, rest
        except TimeoutError:
            process.kill()
            await asyncio.wait_for(process.wait(), 10)
            raise


def summary(trials: list[dict]) -> dict:
    by_task: dict[str, list[int]] = {}
    for row in trials:
        totals = {"launch": row["launch_ns"]} if "launch_ns" in row else {}
        for call in row["calls"]:
            task = call["task"]
            totals[task] = totals.get(task, 0) + call["ns"]
        for task, ns in totals.items():
            by_task.setdefault(task, []).append(ns)
    result = {}
    for task, values in by_task.items():
        ms = sorted(ns / 1e6 for ns in values)
        result[task] = {
            "n": len(ms),
            "min_ms": ms[0],
            "median_ms": statistics.median(ms),
            "max_ms": ms[-1],
        }
        if len(ms) >= 20:
            result[task]["p95_ms"] = ms[math.ceil(0.95 * len(ms)) - 1]
    return result


def detect_baseline(
    baseline: Path,
    env: dict[str, str],
    work: Path,
    legacy_v1_baseline: bool = False,
) -> tuple[bool, tuple[str, dict[str, str]] | None]:
    python = baseline.with_name("python.exe" if os.name == "nt" else "python")
    if python.is_file():
        raw = subprocess.check_output(
            [
                python,
                "-I",
                "-B",
                "-c",
                "import json, platform, importlib.metadata as m; print(json.dumps([platform.python_version(), {d.name: d.version for d in m.distributions()}]))",
            ],
            env=env,
            cwd=work,
            timeout=30,
        )
        python_version, packages = json.loads(raw)
        installed = packages.get("largefile")
        if installed == "1.1.0":
            return True, (python_version, packages)
        if legacy_v1_baseline:
            raise ValueError(
                f"Expected largefile 1.1.0 in {python}, found {installed!r}"
            )
        return False, None
    if legacy_v1_baseline:
        return True, None
    return False, None


async def benchmark(
    baseline: Path,
    native: Path,
    pairs: int,
    work: Path,
    stress: bool,
    legacy_v1_baseline: bool = False,
) -> dict:
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("LARGEFILE_", "PYTHON"))
    }
    env.update(
        PYTHONIOENCODING="utf-8", PYTHONNOUSERSITE="1", PYTHONDONTWRITEBYTECODE="1"
    )
    legacy_baseline, metadata = detect_baseline(baseline, env, work, legacy_v1_baseline)
    if stress:
        env["LARGEFILE_SEARCH_TIMEOUT"] = "30"
    hashes = stress_fixture(work) if stress else fixtures(work)
    baseline_name = "python" if legacy_baseline else "baseline"
    servers = {baseline_name: baseline, "native": native}
    trials = []
    for pair in range(1, pairs + 1):
        for name in servers if pair % 2 else reversed(servers):
            print(f"Pair {pair}/{pairs} {name}", flush=True)
            env["LARGEFILE_BACKUP_DIR"] = str(work / f"backup-{pair}-{name}")
            measurement = await trial(
                servers[name],
                legacy_baseline and name == baseline_name,
                work,
                hashes,
                env,
            )
            trials.append({"pair": pair, "implementation": name, **measurement})
    versions = {
        name: next(
            row["server"]["version"] for row in trials if row["implementation"] == name
        )
        for name in servers
    }
    return {
        "platform": platform.platform(),
        "stress": stress,
        "cpu": platform.processor(),
        "logical_cpus": os.cpu_count(),
        "client_python": platform.python_version(),
        "baseline_legacy": legacy_baseline,
        "baseline_python": metadata[0] if metadata else None,
        "baseline_packages": metadata[1] if metadata else None,
        "server_version": versions,
        "completed": datetime.now(UTC).isoformat(),
        "executable_sha256": {name: digest(path) for name, path in servers.items()},
        "fixture_sha256": hashes,
        "summary": {
            name: summary([row for row in trials if row["implementation"] == name])
            for name in servers
        },
        "trials": trials,
    }


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable result checks")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "baseline",
        type=Path,
        help="Baseline 2.x executable (or 1.1.0 venv launcher)",
    )
    parser.add_argument("native", type=Path, help="Candidate 2.x release executable")
    parser.add_argument("--pairs", type=int, default=24)
    parser.add_argument(
        "--stress", action="store_true", help="Run only the 1 GiB tail comparison"
    )
    parser.add_argument(
        "--legacy-v1-baseline",
        action="store_true",
        help="Treat baseline as a legacy 1.1.0 JSON server",
    )
    parser.add_argument(
        "--output", type=Path, required=True, help="New JSON results file"
    )
    args = parser.parse_args()
    if args.pairs < 1 or args.output.exists():
        parser.error("Use a positive number of pairs and a new output file")
    with tempfile.TemporaryDirectory() as tmp:
        report = asyncio.run(
            benchmark(
                args.baseline.resolve(strict=True),
                args.native.resolve(strict=True),
                args.pairs,
                Path(tmp),
                args.stress,
                args.legacy_v1_baseline,
            )
        )
    with args.output.open("x", encoding="utf-8") as output:
        json.dump(report, output, indent=2)
    print(json.dumps(report["summary"], indent=2))
