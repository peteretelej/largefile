"""Single-writer release steps. Never build or run bundle contents in these jobs."""

import argparse
import hashlib
import json
import os
import subprocess
import time
import tomllib
from pathlib import Path

from scripts.release_inventory import (
    BUNDLE,
    CRATE,
    PROVENANCE,
    REPO,
    TAG,
    VERSION,
    inventory,
    missing,
    parse,
    reconcile,
    request,
    require,
    revision,
    unique,
    verify,
)

GITHUB = f"https://api.github.com/repos/{REPO}"
CRATES = "https://crates.io/api/v1"


def pypi_files() -> dict:
    data = request(f"https://pypi.org/pypi/largefile/{VERSION}/json", absent=True)
    if data is None:
        return {}
    release = parse(data)
    files = release["urls"]
    require(
        release["info"]["name"] == "largefile"
        and release["info"]["version"] == VERSION
        and isinstance(files, list)
        and files,
        "Invalid PyPI response",
    )
    require(all(f["yanked"] is False for f in files), "Yanked PyPI distribution")
    return unique([(f["filename"], f["digests"]["sha256"]) for f in files])


def wait_for_pypi(expected: dict) -> None:
    for delay in (0, 5, 10, 20, 40, 60):
        time.sleep(delay)
        if not missing(expected, pypi_files()):
            return
    raise ValueError("Incomplete PyPI release")


def publish_pypi(expected: dict) -> None:
    names = missing(expected, pypi_files())
    if names:
        subprocess.run(
            [
                "uv",
                "publish",
                "--trusted-publishing",
                "always",
                *(BUNDLE / name for name in names),
            ],
            cwd=Path.cwd(),
            env={k: v for k, v in os.environ.items() if k != "GH_TOKEN"},
            check=True,
            timeout=1200,
        )
    wait_for_pypi(expected)


def cargo_files() -> dict:
    rows = [
        parse(line)
        for line in request("https://index.crates.io/la/rg/largefile").splitlines()
    ]
    require(
        rows and all(row["name"] == "largefile" for row in rows), "Wrong Cargo registry"
    )
    versions = unique([(row["vers"], row) for row in rows])
    if VERSION not in versions:
        return {}
    entry = versions[VERSION]
    require(entry["yanked"] is False, "Yanked Cargo package")
    return {CRATE: entry["cksum"]}


def cargo_payload(archive: bytes, approved: str) -> bytes:
    require(hashlib.sha256(archive).hexdigest() == approved, "Changed Cargo package")
    manifest = tomllib.loads(Path("Cargo.toml").read_text("utf-8"))
    package = manifest["package"]
    require(
        set(manifest) == {"package", "bin", "dependencies"}
        and package["name"] == "largefile"
        and package["version"] == VERSION,
        "Review new Cargo metadata",
    )
    deps = []
    for name, spec in manifest["dependencies"].items():
        if isinstance(spec, str):
            spec = {"version": spec}
        require(
            spec.keys() <= {"version", "default-features", "features"},
            "Review new dependency fields",
        )
        deps.append(
            {
                "name": name,
                "version_req": spec["version"],
                "features": spec.get("features", []),
                "optional": False,
                "default_features": spec.get("default-features", True),
                "target": None,
                "kind": "normal",
                "registry": None,
                "explicit_name_in_toml": None,
            }
        )
    info = {
        "name": package["name"],
        "vers": VERSION,
        "deps": deps,
        "features": {},
        "authors": [],
        "description": package["description"],
        "readme": Path("README.md").read_text("utf-8"),
        "readme_file": "README.md",
        "keywords": [],
        "categories": [],
        "license": package["license"],
        "repository": package["repository"],
        "badges": {},
        "rust_version": package["rust-version"],
    }
    metadata = json.dumps(info).encode()
    return (
        len(metadata).to_bytes(4, "little")
        + metadata
        + len(archive).to_bytes(4, "little")
        + archive
    )


def submit_crate(payload: bytes) -> None:
    url = os.environ["ACTIONS_ID_TOKEN_REQUEST_URL"] + "&audience=crates.io"
    jwt = parse(
        request(url, auth="Bearer " + os.environ["ACTIONS_ID_TOKEN_REQUEST_TOKEN"])
    )["value"]
    endpoint = CRATES + "/trusted_publishing/tokens"
    token = parse(
        request(endpoint, method="POST", data=json.dumps({"jwt": jwt}).encode())
    )["token"]
    require(isinstance(token, str) and token, "Missing publishing token")
    try:
        response = parse(
            request(
                CRATES + "/crates/new",
                method="PUT",
                data=payload,
                content="application/octet-stream",
                auth=token,
            )
        )
        require(
            isinstance(response, dict) and "errors" not in response,
            "Cargo rejected submission",
        )
    finally:
        request(endpoint, method="DELETE", auth="Bearer " + token)


def wait_for_cargo(expected: dict) -> None:
    for delay in (0, 5, 10, 20, 40, 60):
        time.sleep(delay)
        if not missing(expected, cargo_files()):
            return
    raise RuntimeError(
        "Cargo status uncertain. Reconcile the registry before any retry."
    )


def publish_cargo(expected: dict) -> None:
    if not missing(expected, cargo_files()):
        return
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    approval = f"{os.environ['GITHUB_RUN_ID']}/{attempt}/{expected[CRATE]}"
    if attempt != "1" and os.environ.get("CARGO_RETRY") != approval:
        wait_for_cargo(expected)
        return
    payload = cargo_payload((BUNDLE / CRATE).read_bytes(), expected[CRATE])
    submit_crate(payload)
    wait_for_cargo(expected)


def github(path: str, method="GET", data=None) -> dict | list:
    return parse(
        request(
            GITHUB + path,
            method=method,
            auth="Bearer " + os.environ["GH_TOKEN"],
            data=json.dumps(data).encode() if data is not None else None,
        )
    )


def pages(path: str):
    for page in range(1, 101):
        rows = github(f"{path}?per_page=100&page={page}")
        require(isinstance(rows, list), "Unknown GitHub collection")
        yield from rows
        if len(rows) < 100:
            return
    raise ValueError("Incomplete GitHub inventory")


def assets(release: int) -> dict:
    files = []
    for asset in pages(f"/releases/{release}/assets"):
        require(
            asset["state"] == "uploaded" and asset["digest"].startswith("sha256:"),
            "Incomplete GitHub upload",
        )
        files.append((asset["name"], asset["digest"][7:]))
    return unique(files)


def github_release(hashes: dict, commit: str, final: bool) -> None:
    matches = [r for r in pages("/releases") if r["tag_name"] == TAG]
    require(len(matches) <= 1, "Duplicate GitHub release")
    current = matches[0] if matches else None
    if current is not None:
        require(
            type(current["draft"]) is bool and type(current["id"]) is int,
            "Invalid release state",
        )
    present = assets(current["id"]) if current else {}
    pending = reconcile(
        hashes, {"pypi": pypi_files(), "cargo": cargo_files(), "github": present}
    )
    if final:
        require(current and not any(pending.values()), "Still missing release files")
        if current["draft"]:
            result = github(f"/releases/{current['id']}", "PATCH", {"draft": False})
            require(
                result["draft"] is False and result["tag_name"] == TAG,
                "Unconfirmed release",
            )
        require(assets(current["id"]) == hashes, "Incomplete published release")
        return
    if current and not current["draft"]:
        require(not pending["github"], "Cannot stage assets on a public release")
        require(not any(pending.values()), "Public release missing registry files")
        return
    if not current:
        current = github(
            "/releases",
            "POST",
            {
                "tag_name": TAG,
                "target_commitish": commit,
                "draft": True,
                "generate_release_notes": True,
            },
        )
        require(current["draft"] is True, "Expected a draft")
    require(
        current["tag_name"] == TAG and type(current["id"]) is int,
        "Wrong GitHub release",
    )
    for name in pending["github"]:
        data = (BUNDLE / name).read_bytes()
        require(hashlib.sha256(data).hexdigest() == hashes[name], "Changed asset")
        request(
            f"https://uploads.github.com/repos/{REPO}/releases/{current['id']}/assets?name={name}",
            method="POST",
            content="application/octet-stream",
            data=data,
            auth="Bearer " + os.environ["GH_TOKEN"],
        )
    require(assets(current["id"]) == hashes, "Incomplete GitHub upload")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("step", choices=["stage", "pypi", "cargo", "finish"])
    step = parser.parse_args().step
    commit = revision()
    require(
        os.environ["GITHUB_REF"] == f"refs/tags/{TAG}"
        and os.environ["GITHUB_EVENT_NAME"] == "push",
        "Tag required",
    )
    hashes = verify(BUNDLE, os.environ["APPROVED_DIGEST"])
    require(github(f"/commits/refs/tags/{TAG}")["sha"] == commit, "Tag moved")
    report = parse((BUNDLE / PROVENANCE).read_bytes())
    require(
        report["commit"] == commit
        and report["tag"] == TAG
        and report["repository"] == REPO,
        "Wrong release provenance",
    )
    expected = inventory(hashes)
    if step == "cargo":
        publish_cargo(expected["cargo"])
    elif step == "pypi":
        publish_pypi(expected["pypi"])
    else:
        github_release(hashes, commit, step == "finish")


if __name__ == "__main__":
    main()
