"""Check freshly built local packages from a disposable external directory."""

import argparse
import asyncio
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import venv
import zipfile
from contextlib import asynccontextmanager
from email.parser import BytesParser
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
DIST = ROOT / "dist"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"][
    "version"
]
PACKAGE = f"largefile-{VERSION}"
BIN = "Scripts" if os.name == "nt" else "bin"
EXE = "largefile-mcp.exe" if os.name == "nt" else "largefile-mcp"
NOTICES = ("LICENSE", "THIRD_PARTY_NOTICES.txt")
WHEEL_BUILD_FILES = ("build.rs", "windows/legacy.py")
TOOLS = {
    "read_content": "line",
    "read_enclosing": "definition",
    "get_overview": "outline",
    "search": "literal",
    "search_content": "deprecated",
    "list_directory": "directory",
    "find_files": "filename",
    "edit_content": "preview",
    "revert_edit": "backup",
}


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def executable(path: Path, expected: str | None = None) -> None:
    assert path.is_file() and os.access(path, os.X_OK), path
    actual = digest(path)
    print(path, actual, flush=True)
    if expected:
        assert actual == expected, path


def architecture(data: bytes, host: str) -> None:
    arm = host.startswith("aarch64-")
    assert arm or host.startswith("x86_64-"), host
    if host.endswith("-windows-msvc"):
        pe = int.from_bytes(data[60:64], "little")
        assert data[:2] == b"MZ" and data[pe : pe + 4] == b"PE\0\0"
        assert int.from_bytes(data[pe + 4 : pe + 6], "little") == (
            0xAA64 if arm else 0x8664
        )
    elif host.endswith("-apple-darwin"):
        assert data[:4] == b"\xcf\xfa\xed\xfe"
        assert int.from_bytes(data[4:8], "little") == (0x100000C if arm else 0x1000007)
    else:
        assert data[:6] == b"\x7fELF\x02\x01"
        assert int.from_bytes(data[18:20], "little") == (183 if arm else 62)


def artifacts(work: Path) -> tuple[Path, Path, str, Path]:
    registry = json.loads((ROOT / "server.json").read_bytes())
    project = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))[
        "project"
    ]
    assert (
        project["version"]
        == registry["version"]
        == registry["packages"][0]["version"]
        == VERSION
    )
    assert project["name"] == registry["packages"][0]["identifier"] == "largefile"
    host = (
        subprocess.check_output(
            ["rustc", "-vV"], cwd=ROOT, timeout=30, encoding="utf-8"
        )
        .split("host: ")[1]
        .splitlines()[0]
    )
    source = TARGET / "package" / f"{PACKAGE}.crate"
    release = TARGET / "release" / EXE
    (wheel,) = DIST.glob(f"{PACKAGE}-py3-none-*.whl")
    archive = DIST / f"{PACKAGE}-{host}.zip"
    print(host, VERSION, work)
    with tarfile.open(source) as crate:
        expected = {
            "Cargo.lock",
            "Cargo.toml",
            "Cargo.toml.orig",
            ".cargo_vcs_info.json",
            *WHEEL_BUILD_FILES,
            "README.md",
            *NOTICES,
        }
        expected.update(
            p.relative_to(ROOT).as_posix() for p in (ROOT / "src").rglob("*.rs")
        )
        assert sorted(crate.getnames()) == sorted(f"{PACKAGE}/{p}" for p in expected)
        for member in crate:
            assert member.isfile()
            path = work / member.name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(crate.extractfile(member).read())
            name = path.relative_to(work / PACKAGE)
            if str(name) not in {"Cargo.toml", ".cargo_vcs_info.json"}:
                original = ROOT / (
                    "Cargo.toml" if name.name == "Cargo.toml.orig" else name
                )
                if name.name == "Cargo.lock":
                    assert tomllib.loads(
                        path.read_text(encoding="utf-8")
                    ) == tomllib.loads(original.read_text(encoding="utf-8"))
                else:
                    assert digest(path) == digest(original), name

    architecture(release.read_bytes(), host)
    with zipfile.ZipFile(archive, "w") as package:
        for path in (release, *(ROOT / name for name in NOTICES)):
            info = zipfile.ZipInfo(path.name)
            info.create_system = 3
            info.external_attr = (0o100755 if path == release else 0o100644) << 16
            package.writestr(
                info, path.read_bytes(), compress_type=zipfile.ZIP_DEFLATED
            )
    with zipfile.ZipFile(archive) as package:
        assert package.namelist() == [EXE, *NOTICES]
        native = Path(package.extract(EXE, work / "native"))
        native.chmod(package.getinfo(EXE).external_attr >> 16 & 0o777)
        executable(native, digest(release))
        for name in NOTICES:
            assert package.read(name) == (ROOT / name).read_bytes()

    with zipfile.ZipFile(wheel) as package:
        info_dir = f"{PACKAGE}.dist-info/"
        script = f"{PACKAGE}.data/scripts/{EXE}"
        files = [script]
        if host.endswith("-windows-msvc"):
            bridge = "_largefile_legacy/src/main.py"
            paths = "largefile_legacy.pth"
            files.extend([bridge, paths])
            assert package.read(bridge) == (ROOT / "windows/legacy.py").read_bytes()
            assert package.read(paths) == b"_largefile_legacy\n"
        assert sorted(
            name for name in package.namelist() if not name.startswith(info_dir)
        ) == sorted(files)
        assert info_dir + "entry_points.txt" not in package.namelist()
        assert (package.getinfo(script).external_attr >> 16) & 0o111
        metadata = BytesParser().parsebytes(package.read(info_dir + "METADATA"))
        assert metadata["Name"] == "largefile" and metadata["Version"] == VERSION
        assert "Requires-Dist" not in metadata
        assert "mcp-name: io.github.peteretelej/largefile" in metadata.get_payload()
        tags = BytesParser().parsebytes(package.read(info_dir + "WHEEL"))
        assert tags["Root-Is-Purelib"] == "false"
        platforms = wheel.stem.removeprefix(PACKAGE + "-py3-none-").split(".")
        assert sorted(tags.get_all("Tag")) == sorted(f"py3-none-{p}" for p in platforms)
        assert "any" not in platforms
        for name in NOTICES:
            assert (
                package.read(info_dir + "licenses/" + name)
                == (ROOT / name).read_bytes()
            )
        data = package.read(script)
        architecture(data, host)
        wheel_hash = hashlib.sha256(data).hexdigest()
    for item in (source, archive, wheel):
        print(item.name, digest(item))
    house = work / "wheelhouse"
    house.mkdir()
    return (
        native,
        Path(shutil.copyfile(wheel, house / wheel.name)),
        wheel_hash,
        work / PACKAGE,
    )


@asynccontextmanager
async def connect(command: list, work: Path, env: dict):
    print("Connecting", *command, flush=True)
    proc = await asyncio.create_subprocess_exec(
        *command, cwd=work, env=env, stdin=-1, stdout=-1
    )
    seq = 0

    async def rpc(method: str, **params) -> dict:
        nonlocal seq
        frame = {"jsonrpc": "2.0", "method": method, "params": params}
        if not method.startswith("notifications/"):
            seq += 1
            frame["id"] = seq
        proc.stdin.write(json.dumps(frame).encode() + b"\n")
        await proc.stdin.drain()
        if "id" not in frame:
            return {}
        raw = await asyncio.wait_for(proc.stdout.readline(), 60)
        reply = json.loads(raw)
        assert reply["jsonrpc"] == "2.0" and reply["id"] == seq, reply
        return reply

    async def call(name: str, reject: bool = False, **args) -> str:
        frame = await rpc("tools/call", name=name, arguments=args)
        if "error" in frame:
            assert reject and frame["error"]["code"] == -32602, frame
            return frame["error"]["message"]
        result = frame["result"]
        assert result.get("isError", False) is reject, result
        return result["content"][0]["text"]

    try:
        init = await rpc(
            "initialize",
            protocolVersion="2025-11-25",
            capabilities={},
            clientInfo={"name": "package-smoke", "version": "1"},
        )
        server = init["result"]["serverInfo"]
        assert server["name"] == "largefile"
        await rpc("notifications/initialized")
        tools = (await rpc("tools/list"))["result"]["tools"]
        names = [t["name"] for t in tools]
        assert server["version"] == VERSION, server
        assert sorted(names) == sorted(TOOLS)
        for tool in tools:
            write = tool["name"] in {"edit_content", "revert_edit"}
            assert TOOLS[tool["name"]] in tool["description"].lower()
            assert "outputSchema" not in tool
            assert tool["annotations"]["readOnlyHint"] is not write
            assert tool["annotations"]["destructiveHint"] is write
        probe = work / "probe.txt"
        probe.write_bytes(b"first\nknown evidence\nlast\n")
        text = await call(
            "read_content", absolute_file_path=str(probe), offset=2, limit=1
        )
        assert (
            "known evidence" in text and "first" not in text and "last" not in text
        ), text
        print(server, len(tools), "tools, read passed", flush=True)
        yield call
    finally:
        try:
            rest, _ = await asyncio.wait_for(proc.communicate(b""), 20)
            assert proc.returncode == 0 and not rest, (proc.returncode, rest)
        except TimeoutError:
            proc.kill()
            await proc.wait()
            raise


async def migrate(
    work: Path, env: dict, wheel: Path, wheel_hash: str, native: Path
) -> None:
    env = env | {"LARGEFILE_MAX_BACKUPS": "1"}
    root = work / "migration"
    venv.create(root)
    binary = root / BIN / EXE
    subprocess.run(
        [
            "uv",
            "pip",
            "install",
            "--offline",
            "--no-index",
            "--no-deps",
            "--python",
            root,
            wheel,
        ],
        cwd=work,
        env=env,
        check=True,
        timeout=90,
    )
    executable(binary, wheel_hash)

    target = work / "edit.py"
    original = 'def example():\r\n    return "café"\r\n'.encode()
    changed = original.replace(b"example", b"updated")
    target.write_bytes(changed)
    backup_dir = Path(env["LARGEFILE_BACKUP_DIR"])
    backup_dir.mkdir(parents=True, exist_ok=True)
    md5_8 = hashlib.md5(
        os.path.normcase(os.path.abspath(str(target))).encode()
    ).hexdigest()[:8]
    stamp = "1730000000"
    legacy = backup_dir / f"{target.name}.{md5_8}.{stamp}"
    legacy.write_bytes(original)
    path = {"absolute_file_path": str(target)}
    change = {"search": "example", "replace": "updated"}

    async with connect([binary], work, env) as call:
        assert "mode" in await call(
            "search_directory", reject=True, pattern="updated", **path
        )
        assert "updated" in await call("search_content", pattern="updated", **path)
        await call("search_content", reject=True, pattern="updated", fuzzy=True, **path)
        reverse = {"search": "updated", "replace": "unsafe"}
        for args in (
            {"changes": [reverse], "fuzzy": False},
            {"changes": [reverse | {"fuzzy": True}]},
            {"changes": [reverse], "replace_all": True},
        ):
            await call("edit_content", reject=True, **path, **args)
            assert target.read_bytes() == changed and legacy.read_bytes() == original
        await call("revert_edit", **path, backup_id=stamp)
        assert target.read_bytes() == original
        result = await call("edit_content", **path, changes=[change])
        assert "committed=true" in result and target.read_bytes() == changed
        backup = result.split("backup_id=")[1].split()[0]
        saved = backup_dir / backup
        assert backup.startswith("lf2.") and list(saved.parent.iterdir()) == [saved]
        assert saved.read_bytes() == original

    subprocess.run(
        ["uv", "pip", "uninstall", "--python", root, "largefile"],
        cwd=work,
        env=env,
        check=True,
        timeout=60,
    )
    assert not binary.exists() and saved.read_bytes() == original
    async with connect([native], work, env) as call:
        await call("revert_edit", **path, backup_id=backup)
        assert target.read_bytes() == original
    print(
        "Upgrade, old ID, uninstall and recovery passed",
        stamp,
        backup,
        digest(target),
    )


def legacy_wheel(folder: Path) -> None:
    # Let uv generate the actual 1.1.0 launcher without fetching the old server's dependencies.
    info = "largefile-1.1.0.dist-info"
    with zipfile.ZipFile(folder / "largefile-1.1.0-py3-none-any.whl", "w") as package:
        package.writestr(
            f"{info}/METADATA",
            "Metadata-Version: 2.1\nName: largefile\nVersion: 1.1.0\n",
        )
        package.writestr(
            f"{info}/WHEEL",
            "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
        )
        package.writestr(
            f"{info}/entry_points.txt",
            "[console_scripts]\nlargefile-mcp = src.main:cli_main\n",
        )
        package.writestr("src/__init__.py", "")
        package.writestr(
            "src/main.py",
            "def cli_main():\n    print('ready', flush=True)\n    input()\n",
        )
        record = f"{info}/RECORD"
        package.writestr(
            record, "".join(f"{p},,\n" for p in [*package.namelist(), record])
        )


async def windows_upgrade(work: Path, env: dict, wheel: Path, wheel_hash: str) -> None:
    folder = work / "upgrade"
    folder.mkdir()
    legacy_wheel(folder)
    env = env | {
        "UV_TOOL_DIR": str(folder / "tools"),
        "UV_TOOL_BIN_DIR": str(folder / "bin"),
    }

    async def tool(*args: str, check: bool = True) -> subprocess.CompletedProcess:
        return await asyncio.to_thread(
            subprocess.run,
            [
                "uv",
                "tool",
                *args,
                "--offline",
                "--no-index",
                "--find-links",
                folder,
                "largefile",
            ],
            cwd=work,
            env=env,
            check=check,
            timeout=90,
            stderr=subprocess.PIPE if not check else None,
        )

    await tool("install")
    public = folder / "bin" / EXE
    old_hash = digest(public)
    shutil.copyfile(wheel, folder / wheel.name)
    old = await asyncio.create_subprocess_exec(
        public, cwd=work, env=env, stdin=-1, stdout=-1
    )
    try:
        assert (await asyncio.wait_for(old.stdout.readline(), 15)).strip() == b"ready"
        upgrade = await tool("upgrade", check=False)
        executable(folder / "tools" / "largefile" / BIN / EXE, wheel_hash)
        if upgrade.returncode:
            assert b"os error 32" in upgrade.stderr, upgrade.stderr
            executable(public, old_hash)
        else:
            executable(public, wheel_hash)
        async with connect([public], work, env):
            pass
    finally:
        try:
            await asyncio.wait_for(old.communicate(b"\n"), 15)
        except TimeoutError:
            old.kill()
            await old.wait()
            raise
    assert old.returncode == 0
    await tool("install", "--force")
    executable(public, wheel_hash)
    async with connect([public], work, env):
        pass


async def smoke(work: Path, receipt: Path | None) -> None:
    assert not work.is_relative_to(ROOT)
    native, wheel, wheel_hash, source = artifacts(work)
    if receipt:
        (archive,) = DIST.glob(f"{PACKAGE}-*.zip")
        tested = {
            path.name: digest(path)
            for path in (
                archive,
                wheel,
                TARGET / "package" / f"{PACKAGE}.crate",
            )
        }
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(
            ("UV_", "PIP_", "LARGEFILE_", "PYTHON", "VIRTUAL_ENV", "CARGO_TARGET_DIR")
        )
    }
    env.update(
        LARGEFILE_BACKUP_DIR=str(work / "backups"),
        PYTHONIOENCODING="utf-8",
        PYTHONNOUSERSITE="1",
        PIP_CONFIG_FILE=os.devnull,
        UV_CACHE_DIR=str(work / "cache"),
        UV_NO_CONFIG="1",
        UV_PYTHON=sys.executable,
        UV_PYTHON_DOWNLOADS="never",
        UV_TOOL_DIR=str(work / "tools"),
        UV_TOOL_BIN_DIR=str(work / "bin"),
    )
    async with connect([native], work, env | {"PATH": str(native.parent)}):
        pass

    pip = work / "pip"
    subprocess.run(
        [sys.executable, "-I", "-m", "venv", pip],
        cwd=work,
        env=env,
        check=True,
        timeout=90,
    )
    subprocess.run(
        [
            pip / BIN / "python",
            "-I",
            "-m",
            "pip",
            "install",
            "--no-index",
            "--no-cache-dir",
            "--find-links",
            wheel.parent,
            "largefile",
        ],
        cwd=work,
        env=env,
        check=True,
        timeout=90,
    )
    executable(pip / BIN / EXE, wheel_hash)
    async with connect([pip / BIN / EXE], work, env):
        pass

    local = ["--no-index", "--offline", "--find-links", wheel.parent]
    subprocess.run(
        ["uv", "tool", "install", *local, "largefile"],
        cwd=work,
        env=env,
        check=True,
        timeout=90,
    )
    executable(work / "bin" / EXE, wheel_hash)
    async with connect([work / "bin" / EXE], work, env):
        pass

    if os.name == "nt":
        await windows_upgrade(work, env, wheel, wheel_hash)

    cache = work / "uvx-cache"
    launcher = shutil.which("uvx")
    assert launcher
    uvx = env | {
        "PATH": str(work / "uvx-bin"),
        "UV_TOOL_DIR": str(work / "uvx-tools"),
        "UV_TOOL_BIN_DIR": str(work / "uvx-bin"),
        "UV_CACHE_DIR": str(cache),
    }
    async with connect(
        [launcher, *local, "--from", "largefile", "largefile-mcp"], work, uvx
    ):
        (installed,) = [p for p in cache.rglob(EXE) if p.parent.name == BIN]
        executable(installed, wheel_hash)

    await migrate(work, env, wheel, wheel_hash, native)

    if receipt:
        subprocess.run(
            ["cargo", "test", "--tests", "--locked", "--offline"],
            cwd=ROOT,
            env=env | {"LARGEFILE_TEST_BINARY": str(native)},
            check=True,
            timeout=900,
        )

    build = source / "target"
    try:
        subprocess.run(
            [
                "cargo",
                "install",
                "--locked",
                "--offline",
                "--target-dir",
                build,
                "--path",
                source,
                "--root",
                work / "cargo",
            ],
            cwd=work,
            env=env,
            check=True,
            timeout=1200,
        )
        installed = work / "cargo/bin" / EXE
        executable(installed)
        async with connect([installed], work, env):
            pass
    finally:
        subprocess.run(
            ["cargo", "clean", "--target-dir", build],
            cwd=source,
            env=env,
            check=True,
            timeout=90,
        )

    if receipt:
        with receipt.open("x", encoding="utf-8") as out:
            json.dump(tested, out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--local", action="store_true", required=True)
    parser.add_argument("--receipt", type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Verification requires Python assertions")
    with tempfile.TemporaryDirectory() as directory:
        asyncio.run(smoke(Path(directory).resolve(), args.receipt))
