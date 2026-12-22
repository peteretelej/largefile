"""Verify native release inputs, seal a bundle and reconcile immutable files."""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tomllib
import urllib.error
import urllib.request
import zipfile
from pathlib import Path
from urllib.parse import urlsplit

from scripts.package_smoke import (
    NOTICES,
    PACKAGE,
    VERSION,
    WHEEL_BUILD_FILES,
    architecture,
    digest,
)

REPO = "peteretelej/largefile"
TAG = f"v{VERSION}"
CRATE = f"{PACKAGE}.crate"
SOURCE = "x86_64-unknown-linux-gnu"
RUST = "1.98.0"
TARGETS = {
    "x86_64-pc-windows-msvc": ("windows-2025", "win_amd64"),
    "aarch64-pc-windows-msvc": ("windows-11-arm", "win_arm64"),
    "x86_64-apple-darwin": ("macos-15-intel", "macosx_11_0_x86_64"),
    "aarch64-apple-darwin": ("macos-15", "macosx_11_0_arm64"),
    SOURCE: ("ubuntu-22.04", "manylinux_2_35_x86_64"),
    "aarch64-unknown-linux-gnu": ("ubuntu-22.04-arm", "manylinux_2_35_aarch64"),
    "x86_64-unknown-linux-musl": ("ubuntu-24.04", "musllinux_1_2_x86_64"),
}
BUILDERS = {
    "win_amd64": "9d43a2adf51a2794e907a8f7dbad06eb114d5edb0909c73c1fa9040f15e584e9",
    "win_arm64": "95f34ce53249fb7095ff4f2aff64d2562c511d6edf3e216c15dbffcd82b72b4f",
    "macosx_10_12_universal2.macosx_10_12_x86_64.macosx_11_0_arm64": "131fcc17ddb3ccc48aa183d2172ebf994c322b858e1b9694fb8744d783df66f6",
    "manylinux2010_x86_64.manylinux_2_12_x86_64.musllinux_1_1_x86_64": "837db2f4d93d4899c3ac393fb3cc9eebf35b6002336e5d574f4a4fb6c49fe283",
    "manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64": "e285ec9eb10243d45d10417178cb2eb76e0cbb184d0aa4378b503489fa12ee78",
}
BUNDLE = Path("bundle")
PROVENANCE = "provenance.json"
SUMS = "SHA256SUMS"


def require(condition: object, message: str) -> None:
    if not condition:
        raise ValueError(message)


def unique(pairs: list) -> dict:
    result = {}
    for key, value in pairs:
        require(key not in result, f"Duplicate entry: {key}")
        result[key] = value
    return result


def parse(data: bytes):
    return json.loads(data, object_pairs_hook=unique)


def output(*args: str) -> str:
    return subprocess.check_output(
        args, cwd=Path.cwd(), timeout=90, encoding="utf-8"
    ).strip()


def revision() -> str:
    commit = output("git", "rev-parse", "HEAD")
    project = tomllib.loads(Path("pyproject.toml").read_text("utf-8"))["project"]
    cargo = tomllib.loads(Path("Cargo.toml").read_text("utf-8"))["package"]
    server = parse(Path("server.json").read_bytes())
    (package,) = server["packages"]
    require(
        re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", VERSION)
        and project["version"] == server["version"] == package["version"] == VERSION
        and project["name"] == cargo["name"] == package["identifier"] == "largefile"
        and server["repository"]["url"]
        == cargo["repository"]
        == f"https://github.com/{REPO}",
        "Package identity mismatch",
    )
    require(
        os.environ["GITHUB_SHA"] == commit and os.environ["GITHUB_REPOSITORY"] == REPO,
        "Wrong upstream revision",
    )
    require(
        not output("git", "status", "--porcelain", "--untracked-files=no"),
        "Tracked changes",
    )
    if os.environ["GITHUB_REF_TYPE"] == "tag":
        require(os.environ["GITHUB_REF"] == f"refs/tags/{TAG}", "Wrong version tag")
    return commit


def matrix() -> list[dict]:
    rows = []
    for target, (runner, tag) in TARGETS.items():
        libc = target.rsplit("-", 1)[-1]
        cc, cxx = {"msvc": ("cl.exe", "cl.exe"), "darwin": ("clang", "clang++")}.get(
            libc, ("gcc", "g++")
        )
        compatibility = (
            tag.rsplit("_", 2)[0] if tag.endswith("x86_64") else tag.rsplit("_", 1)[0]
        )
        rows.append(
            {
                "target": target,
                "runner": runner,
                "libc": libc,
                "cc": cc,
                "cxx": cxx,
                "arch": "x64" if target.startswith("x86_64") else "arm64",
                "options": f"--compatibility {compatibility} --auditwheel check"
                if libc in {"gnu", "musl"}
                else "",
            }
        )
    return rows


def builder(target: str) -> tuple[str, str]:
    tag = TARGETS[target][1]
    suffix = (
        tag
        if tag.startswith("win")
        else ("universal2" if "apple" in target else target.split("-")[0])
    )
    (item,) = [
        key
        for key in BUILDERS
        if suffix in key and ("linux" not in target or key.startswith("manylinux"))
    ]
    return f"maturin-1.16.0-py3-none-{item}.whl", BUILDERS[item]


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def request(
    url: str,
    *,
    method="GET",
    data=None,
    auth=None,
    content="application/json",
    absent=False,
) -> bytes | None:
    require(urlsplit(url).scheme == "https", "HTTPS required")
    headers = {
        "User-Agent": f"largefile-release (https://github.com/{REPO})",
        "Content-Type": content,
        "Accept": "application/json",
    }
    if auth:
        headers["Authorization"] = auth
    req = urllib.request.Request(url, method=method, headers=headers, data=data)
    try:
        with urllib.request.build_opener(NoRedirect).open(req, timeout=60) as response:
            require(response.status in {200, 201, 204}, "Unknown response")
            return response.read()
    except urllib.error.HTTPError as error:
        if absent and error.code == 404:
            return None
        raise RuntimeError(f"HTTP {error.code} from {urlsplit(url).hostname}") from None


def prepare(target: str) -> None:
    revision()
    require(
        sys.version_info[:2] == (3, 13)
        and output("uv", "--version").split()[1] == "0.9.24",
        "Unexpected Python or uv",
    )
    require(
        f"host: {target}" in output("rustc", "-vV").splitlines()
        and output("rustc", "-V").split()[1] == RUST,
        "Wrong Rust host",
    )
    cpu = platform.machine().lower()
    arch = "ARM64" if target.startswith("aarch64") else "X64"
    require(
        cpu in ({"aarch64", "arm64"} if arch == "ARM64" else {"amd64", "x86_64"})
        and os.environ["RUNNER_ARCH"] == arch,
        "Not a native runner",
    )
    if sys.platform == "darwin":
        require(
            output("sysctl", "-in", "sysctl.proc_translated") != "1",
            "Translated process",
        )
    elif sys.platform == "linux":
        require(os.geteuid() != 0, "Run permission tests as an ordinary user")
        require(
            ("ld-musl" in output("readelf", "-l", sys.executable))
            == target.endswith("-musl"),
            "Python libc mismatch",
        )
    folder = Path("target/builder")
    folder.mkdir(parents=True)
    name, checksum = builder(target)
    records = parse(request("https://pypi.org/pypi/maturin/1.16.0/json"))["urls"]
    (file,) = [r for r in records if r["filename"] == name]
    require(
        not file["yanked"]
        and file["digests"]["sha256"] == checksum
        and urlsplit(file["url"]).netloc == "files.pythonhosted.org",
        "Unapproved wheel",
    )
    data = request(file["url"])
    require(hashlib.sha256(data).hexdigest() == checksum, "Wheel digest mismatch")
    (folder / name).write_bytes(data)


def files(target: str) -> tuple[str, str]:
    return f"{PACKAGE}-{target}.zip", f"{PACKAGE}-py3-none-{TARGETS[target][1]}.whl"


def members(paths: list[Path]) -> dict[str, str]:
    return unique([(p.name, digest(p)) for p in paths])


def validate_binary(path: Path, target: str) -> None:
    architecture(path.read_bytes(), target)
    if target.endswith(("-gnu", "-musl")):
        elf = output("readelf", "-l", "-d", str(path))
        if target.endswith("-gnu"):
            require("ld-linux" in elf and "[libc.so.6]" in elf, "Expected glibc")
        else:
            require(
                "ld-linux" not in elf
                and ("ld-musl" in elf or ("INTERP" not in elf and "NEEDED" not in elf)),
                "Expected static or musl linkage",
            )


def collect(target: str) -> None:
    commit = revision()
    archive, wheel = files(target)
    paths = [Path("dist") / name for name in (archive, wheel)]
    crate = Path("target/package") / CRATE
    receipt = parse(Path("target/smoke.json").read_bytes())
    require(
        receipt == members([*paths, crate]),
        "Missing or mismatched installed tests",
    )
    exe = "largefile-mcp.exe" if "windows" in target else "largefile-mcp"
    for path, script in zip(paths, [exe, f"{PACKAGE}.data/scripts/{exe}"], strict=True):
        with zipfile.ZipFile(path) as package:
            binary = Path("target") / exe
            binary.write_bytes(package.read(script))
            validate_binary(binary, target)
    graph = parse(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--locked",
                "--filter-platform",
                target,
                "--format-version",
                "1",
            ],
            cwd=Path.cwd(),
            timeout=180,
        )
    )
    notices = Path("THIRD_PARTY_NOTICES.txt").read_text(encoding="utf-8").splitlines()
    for p in graph["packages"]:
        if p["source"]:
            require(
                p["source"] == "registry+https://github.com/rust-lang/crates.io-index"
                and f"{p['name']}@{p['version']}" in notices,
                f"Check license and origin for {p['name']}",
            )
    dest = Path("target/verified")
    dest.mkdir()
    if target == SOURCE:
        paths.append(crate)
    for path in paths:
        shutil.copyfile(path, dest / path.name)
    report = {
        "target": target,
        "commit": commit,
        "rust": output("rustc", "-V"),
        "cargo": output("cargo", "-V"),
        "builder": builder(target)[1],
        "smoke": receipt,
    }
    (dest / "receipt.json").write_text(json.dumps(report), encoding="utf-8")


def check_crate(path: Path, commit: str) -> None:
    source = tomllib.loads(Path("Cargo.toml").read_text("utf-8"))
    expected = {
        "Cargo.toml.orig",
        "Cargo.toml",
        "Cargo.lock",
        "README.md",
        ".cargo_vcs_info.json",
        *WHEEL_BUILD_FILES,
        *NOTICES,
    }
    expected.update(p.as_posix() for p in Path("src").rglob("*.rs"))
    with tarfile.open(path) as package:
        require(
            sorted(package.getnames())
            == sorted(f"{PACKAGE}/{name}" for name in expected),
            "Unexpected crate members",
        )
        for member in package:
            require(member.isfile(), "Invalid source member")
            data = package.extractfile(member).read()
            name = member.name.removeprefix(f"{PACKAGE}/")
            if name == ".cargo_vcs_info.json":
                require(
                    parse(data) == {"git": {"sha1": commit}, "path_in_vcs": ""},
                    "Wrong source revision",
                )
            elif name == "Cargo.toml":
                normalized = tomllib.loads(data.decode())
                generated = dict.fromkeys(
                    (
                        "autolib",
                        "autobins",
                        "autoexamples",
                        "autotests",
                        "autobenches",
                    ),
                    False,
                )
                generated["build"] = "build.rs"
                deps = {
                    k: ({"version": v} if isinstance(v, str) else v)
                    for k, v in source["dependencies"].items()
                }
                require(
                    normalized
                    == source
                    | {"package": source["package"] | generated, "dependencies": deps},
                    "Generated manifest changed",
                )
            elif name == "Cargo.lock":
                require(
                    tomllib.loads(data.decode())
                    == tomllib.loads(Path(name).read_text("utf-8")),
                    "Lock changed",
                )
            else:
                require(
                    data == Path(name.removesuffix(".orig")).read_bytes(),
                    f"Source mismatch: {name}",
                )


def check_advisories() -> None:
    seen = {("PyPI", "maturin", "1.16.0")}
    queries = [
        {"package": {"name": "maturin", "ecosystem": "PyPI"}, "version": "1.16.0"}
    ]
    for lock, ecosystem in (
        ("Cargo.lock", "crates.io"),
        ("smoke/Cargo.lock", "crates.io"),
        ("uv.lock", "PyPI"),
    ):
        for p in tomllib.loads(Path(lock).read_text("utf-8"))["package"]:
            key = (ecosystem, p["name"], p["version"])
            if p["name"] not in {"largefile", "largefile-smoke"} and key not in seen:
                seen.add(key)
                queries.append(
                    {
                        "package": {"name": p["name"], "ecosystem": ecosystem},
                        "version": p["version"],
                    }
                )
    results = parse(
        request(
            "https://api.osv.dev/v1/querybatch",
            method="POST",
            data=json.dumps({"queries": queries}).encode(),
        )
    )["results"]
    require(
        isinstance(results, list) and len(results) == len(queries),
        "Incomplete advisory results",
    )
    for query, result in zip(queries, results, strict=True):
        require(result in ({}, {"vulns": []}), f"Review advisories for {query}")


def expected() -> set[str]:
    return {CRATE, *NOTICES, *(name for t in TARGETS for name in files(t))}


def checksums(hashes: dict[str, str]) -> bytes:
    return "".join(f"{hashes[name]}  {name}\n" for name in sorted(hashes)).encode()


def seal(commit: str) -> str:
    inputs = Path("inputs")
    require(
        {p.name for p in inputs.iterdir()} == {f"native-{t}" for t in TARGETS},
        "Incomplete matrix",
    )
    BUNDLE.mkdir()
    reports = []
    for target in TARGETS:
        folder = inputs / f"native-{target}"
        names = set(files(target))
        if target == SOURCE:
            names.add(CRATE)
        require(
            {p.name for p in folder.iterdir()} == names | {"receipt.json"},
            f"Unexpected files: {target}",
        )
        report = parse((folder / "receipt.json").read_bytes())
        require(
            report["target"] == target
            and report["commit"] == commit
            and report["builder"] == builder(target)[1],
            "Wrong receipt",
        )
        require(
            report["rust"].startswith(f"rustc {RUST} ")
            and report["cargo"].startswith(f"cargo {RUST} "),
            "Wrong toolchain",
        )
        smoke = report["smoke"]
        require(
            set(smoke) == names | {CRATE}
            and re.fullmatch("[0-9a-f]{64}", smoke[CRATE]),
            "Incomplete smoke receipt",
        )
        for name in names:
            copy = Path(shutil.copyfile(folder / name, BUNDLE / name))
            require(digest(copy) == smoke[name], f"Untested artifact: {name}")
            if name == CRATE:
                check_crate(copy, commit)
                continue
            exe = "largefile-mcp.exe" if "windows" in target else "largefile-mcp"
            with zipfile.ZipFile(copy) as pack:
                if name.endswith(".whl"):
                    exe = f"{PACKAGE}.data/scripts/{exe}"
                architecture(pack.read(exe), target)
        reports.append(report)
    for name in NOTICES:
        shutil.copyfile(name, BUNDLE / name)
    hashes = members(list(BUNDLE.iterdir()))
    require(set(hashes) == expected(), "Incomplete inventory")
    for report in reports:
        require(
            report["smoke"][CRATE] == hashes[CRATE],
            f"Cargo receipt mismatch: {report['target']}",
        )
    check_advisories()
    report = {
        "repository": REPO,
        "tag": TAG,
        "commit": commit,
        "files": hashes,
        "native": reports,
        "inputs": members(
            [
                Path(n)
                for n in (
                    "Cargo.toml",
                    "Cargo.lock",
                    "pyproject.toml",
                    "uv.lock",
                    "server.json",
                )
            ]
        ),
    }
    (BUNDLE / PROVENANCE).write_bytes(
        json.dumps(report, sort_keys=True, indent=2).encode()
    )
    (BUNDLE / SUMS).write_bytes(checksums(members(list(BUNDLE.iterdir()))))
    return digest(BUNDLE / SUMS)


def verify(bundle: Path, approved: str) -> dict[str, str]:
    require(
        {p.name for p in bundle.iterdir()} == expected() | {PROVENANCE, SUMS},
        "Unexpected bundle members",
    )
    hashes = members([p for p in bundle.iterdir() if p.name != SUMS])
    require(
        (bundle / SUMS).read_bytes() == checksums(hashes)
        and digest(bundle / SUMS) == approved,
        "Unapproved release digest",
    )
    return hashes | {SUMS: approved}


def inventory(hashes: dict[str, str]) -> dict[str, dict]:
    require(
        set(hashes) == expected() | {SUMS, PROVENANCE},
        "Wrong release version or incomplete bundle",
    )
    require(
        all(re.fullmatch("[0-9a-f]{64}", v) for v in hashes.values()), "Invalid digest"
    )
    return {
        "github": hashes,
        "pypi": {k: v for k, v in hashes.items() if k.endswith(".whl")},
        "cargo": {CRATE: hashes[CRATE]},
    }


def missing(expected_files: dict, observed: dict) -> list[str]:
    require(isinstance(observed, dict), "Unknown registry state")
    for name, value in observed.items():
        require(
            name in expected_files and value == expected_files[name],
            f"Unexpected or conflicting artifact: {name}",
        )
    return sorted(expected_files.keys() - observed.keys())


def reconcile(hashes: dict, observed: dict) -> dict:
    wanted = inventory(hashes)
    require(observed.keys() == wanted.keys(), "Missing registry status")
    return {site: missing(wanted[site], observed[site]) for site in wanted}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    for name in ("matrix", "prepare", "collect", "seal"):
        commands.add_parser(name)
    offline = commands.add_parser("compare")
    offline.add_argument("manifest", type=Path)
    offline.add_argument("observed", type=Path)
    args = parser.parse_args()
    if args.mode == "matrix":
        commit = revision()
        if os.environ["GITHUB_REF_TYPE"] == "tag":
            token = os.environ.get("GH_TOKEN", "")
            require(token, "GH_TOKEN required to verify main CI")
            runs = parse(
                request(
                    f"https://api.github.com/repos/{REPO}/actions/workflows/ci.yml/runs?branch=main&event=push&status=success&head_sha={commit}",
                    auth=f"Bearer {token}",
                )
            )
            require(
                any(
                    r["head_sha"] == commit
                    and r["conclusion"] == "success"
                    and r["event"] == "push"
                    and r["head_branch"] == "main"
                    for r in runs["workflow_runs"]
                ),
                "Missing successful main CI on this revision",
            )
        print("matrix=" + json.dumps({"include": matrix()}))
    elif args.mode == "prepare":
        prepare(os.environ["TARGET"])
    elif args.mode == "collect":
        collect(os.environ["TARGET"])
    elif args.mode == "seal":
        approved = seal(revision())
        print(f"SHA256SUMS digest {approved}", file=sys.stderr)
        print("digest=" + approved)
    else:
        manifest = parse(args.manifest.read_bytes())
        print(
            json.dumps(reconcile(manifest, parse(args.observed.read_bytes())), indent=2)
        )


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required")
    main()
