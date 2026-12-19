"""Exercise release decisions without opening a network connection."""

import hashlib
import json
import sys
import zipfile

import pytest

from scripts import publish
from scripts import release_inventory as release


@pytest.fixture
def hashes(tmp_path):
    for name in release.expected():
        (tmp_path / name).write_bytes(name.encode())
    report = {"commit": "abc", "tag": release.TAG, "repository": release.REPO}
    (tmp_path / release.PROVENANCE).write_text(json.dumps(report), encoding="utf-8")
    checksum_file = tmp_path / release.SUMS
    checksum_file.write_bytes(
        release.checksums(release.members(list(tmp_path.iterdir())))
    )
    return release.verify(tmp_path, release.digest(checksum_file))


def test_matrix_and_initial_release(hashes):
    rows = release.matrix()
    assert len(rows) == len(release.TARGETS) == 7
    assert {row["target"] for row in rows} == release.TARGETS.keys()
    assert len({release.builder(row["target"]) for row in rows}) == 5
    result = release.reconcile(hashes, {"pypi": {}, "github": {}, "cargo": {}})
    assert result["cargo"] == [release.CRATE]
    assert len(result["pypi"]) == 7
    assert len(result["github"]) == 19
    assert sum(n.endswith(".zip") for n in result["github"]) == 7


def test_linux_arm64_builder():
    assert release.builder("aarch64-unknown-linux-gnu") == (
        "maturin-1.16.0-py3-none-manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64.whl",
        "e285ec9eb10243d45d10417178cb2eb76e0cbb184d0aa4378b503489fa12ee78",
    )


def test_native_musl_runner():
    (musl,) = [row for row in release.matrix() if row["libc"] == "musl"]
    assert musl["runner"] == "ubuntu-24.04"
    assert musl["target"] == "x86_64-unknown-linux-musl"
    assert musl["options"] == "--compatibility musllinux_1_2 --auditwheel check"


def test_publish_checks_fully_qualified_tag_before_staging(
    monkeypatch, tmp_path, hashes
):
    monkeypatch.setattr(sys, "argv", ["publish", "stage"])
    monkeypatch.setenv("GITHUB_REF", f"refs/tags/{release.TAG}")
    monkeypatch.setenv("GITHUB_EVENT_NAME", "push")
    monkeypatch.setenv("GH_TOKEN", "test")
    monkeypatch.setenv("APPROVED_DIGEST", hashes[release.SUMS])
    monkeypatch.setattr(publish, "BUNDLE", tmp_path)
    monkeypatch.setattr(publish, "revision", lambda: "abc")
    staged = []
    monkeypatch.setattr(publish, "github_release", lambda *args: staged.append(args))
    commits = iter(["def", "abc"])

    def lookup(url, method, **kwargs):
        assert method == "GET"
        assert url == f"{publish.GITHUB}/commits/refs/tags/{release.TAG}"
        return json.dumps({"sha": next(commits)}).encode()

    monkeypatch.setattr(publish, "request", lookup)
    with pytest.raises(ValueError, match="Tag moved"):
        publish.main()
    assert not staged
    publish.main()
    assert staged == [(hashes, "abc", False)]


def test_offline_one_wheel_partial_native_and_repeated_success(
    tmp_path, hashes, monkeypatch, capsys
):
    manifest = tmp_path / "manifest.json"
    manifest.write_text(json.dumps(hashes), encoding="utf-8")
    state = tmp_path / "observed.json"
    observed = release.inventory(hashes)
    observed["github"] = hashes.copy()
    archive, wheel = release.files(release.SOURCE)
    del observed["github"][archive]
    observed["pypi"] = {wheel: hashes[wheel]}
    state.write_text(json.dumps(observed), encoding="utf-8")
    monkeypatch.setattr(
        sys, "argv", ["inventory", "compare", str(manifest), str(state)]
    )
    release.main()
    todo = json.loads(capsys.readouterr().out)
    assert todo["github"] == [archive]
    assert len(todo["pypi"]) == 6 and wheel not in todo["pypi"]
    assert not todo["cargo"]
    for site, names in todo.items():
        observed[site].update({name: hashes[name] for name in names})
    for _ in range(2):
        assert release.reconcile(hashes, observed) == {
            "github": [],
            "pypi": [],
            "cargo": [],
        }


@pytest.mark.parametrize("site", ["cargo", "github", "pypi"])
def test_stop_on_conflict_or_unknown_state(hashes, site):
    expected = release.inventory(hashes)
    name = next(iter(expected[site]))
    for bad in (None, {name: "0" * 64}, {"wrong-version": hashes[name]}):
        with pytest.raises(ValueError):
            release.reconcile(hashes, expected | {site: bad})
    del expected[site]
    with pytest.raises(ValueError):
        release.reconcile(hashes, expected)


def test_missing_target_wrong_version_and_extra_file(hashes, tmp_path):
    archive, _ = release.files(release.SOURCE)
    incomplete = hashes.copy()
    del incomplete[archive]
    for bad in (
        incomplete,
        incomplete | {"largefile-1.0.0.zip": hashes[archive]},
        hashes | {"other": "a" * 64},
    ):
        with pytest.raises(ValueError):
            release.inventory(bad)
    (tmp_path / release.CRATE).write_bytes(b"new crate")
    with pytest.raises(ValueError, match="digest"):
        release.verify(tmp_path, hashes[release.SUMS])


def test_missing_matrix_and_mismatched_receipt(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    inputs = tmp_path / "inputs"
    inputs.mkdir()
    with pytest.raises(ValueError, match="matrix"):
        release.seal("abc")
    for target in release.TARGETS:
        folder = inputs / f"native-{target}"
        folder.mkdir()
        for name in release.files(target):
            (folder / name).write_bytes(b"x")
        (folder / "receipt.json").write_bytes(b'{"target":"wrong"}')
    with pytest.raises(ValueError, match="receipt"):
        release.seal("abc")


@pytest.mark.parametrize("mismatch", [False, True])
def test_all_native_installs_must_match_the_sealed_crate(
    tmp_path, monkeypatch, mismatch
):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(release, "check_advisories", lambda: None)
    monkeypatch.setattr(release, "check_crate", lambda path, commit: None)
    monkeypatch.setattr(release, "architecture", lambda data, target: None)
    for name in (
        *release.NOTICES,
        "Cargo.toml",
        "Cargo.lock",
        "pyproject.toml",
        "uv.lock",
        "server.json",
    ):
        (tmp_path / name).write_bytes(name.encode())
    crate = b"shared source package"
    checksum = hashlib.sha256(crate).hexdigest()
    for target in release.TARGETS:
        folder = tmp_path / "inputs" / f"native-{target}"
        folder.mkdir(parents=True)
        if target == release.SOURCE:
            (folder / release.CRATE).write_bytes(crate)
        archive, wheel = release.files(target)
        exe = "largefile-mcp.exe" if "windows" in target else "largefile-mcp"
        with zipfile.ZipFile(folder / archive, "w") as package:
            package.writestr(exe, b"binary")
        with zipfile.ZipFile(folder / wheel, "w") as package:
            package.writestr(f"{release.PACKAGE}.data/scripts/{exe}", b"binary")
        smoke = release.members([folder / archive, folder / wheel])
        smoke[release.BASELINE] = release.BASELINE_SHA
        smoke[release.CRATE] = checksum
        if mismatch and target == "aarch64-pc-windows-msvc":
            smoke[release.CRATE] = hashlib.sha256(b"other package").hexdigest()
        report = {
            "commit": "abc",
            "target": target,
            "builder": release.builder(target)[1],
            "rust": f"rustc {release.RUST} (test)",
            "cargo": f"cargo {release.RUST} (test)",
            "smoke": smoke,
        }
        (folder / "receipt.json").write_text(json.dumps(report), encoding="utf-8")

    if mismatch:
        with pytest.raises(ValueError, match="Cargo receipt.*aarch64-pc-windows-msvc"):
            release.seal("abc")
    else:
        approved = release.seal("abc")
        assert release.verify(release.BUNDLE, approved)[release.CRATE] == checksum


def test_duplicate_records_and_yanked_files(monkeypatch):
    with pytest.raises(ValueError, match="Duplicate"):
        release.parse(b'{"pypi": {}, "pypi": {}}')
    name = release.files(release.SOURCE)[1]
    file = {"filename": name, "digests": {"sha256": "a" * 64}, "yanked": False}
    data = {
        "info": {"name": "largefile", "version": release.VERSION},
        "urls": [file, file],
    }
    monkeypatch.setattr(
        publish, "request", lambda *args, **kwargs: json.dumps(data).encode()
    )
    with pytest.raises(ValueError, match="Duplicate"):
        publish.pypi_files()
    file["yanked"] = True
    with pytest.raises(ValueError, match="Yanked"):
        publish.pypi_files()


def test_cargo_exact_wire_bytes_and_changed_package(tmp_path, hashes):
    data = (tmp_path / release.CRATE).read_bytes()
    checksum = hashes[release.CRATE]
    body = publish.cargo_payload(data, checksum)
    end = 4 + int.from_bytes(body[:4], "little")
    metadata = json.loads(body[4:end])
    assert metadata["vers"] == release.VERSION
    rmcp = next(d for d in metadata["deps"] if d["name"] == "rmcp")
    assert not rmcp["default_features"] and "transport-io" in rmcp["features"]
    assert len(data) == int.from_bytes(body[end : end + 4], "little")
    assert hashlib.sha256(body[end + 4 :]).hexdigest() == checksum
    with pytest.raises(ValueError, match="Changed Cargo"):
        publish.cargo_payload(data + b"changed", checksum)


def test_pypi_publishes_only_missing_wheels(monkeypatch, hashes):
    wheels = release.inventory(hashes)["pypi"]
    existing = release.files(release.SOURCE)[1]
    states = iter([{existing: wheels[existing]}, wheels, wheels, wheels])
    calls = []
    monkeypatch.setattr(publish, "pypi_files", lambda: next(states))
    monkeypatch.setattr(
        publish.subprocess, "run", lambda argv, **kwargs: calls.append(argv)
    )
    publish.publish_pypi(wheels)
    publish.publish_pypi(wheels)
    (argv,) = calls
    assert argv[:4] == ["uv", "publish", "--trusted-publishing", "always"]
    assert {p.name for p in argv[4:]} == wheels.keys() - {existing}


def test_cargo_delayed_visibility_and_no_blind_retry(monkeypatch, tmp_path, hashes):
    expected = {release.CRATE: hashes[release.CRATE]}
    monkeypatch.setattr(publish, "BUNDLE", tmp_path)
    monkeypatch.setattr(publish.time, "sleep", lambda seconds: None)
    monkeypatch.setenv("GITHUB_RUN_ID", "7")
    monkeypatch.setenv("GITHUB_RUN_ATTEMPT", "1")
    monkeypatch.delenv("CARGO_RETRY", raising=False)
    sent = []
    monkeypatch.setattr(publish, "submit_crate", sent.append)
    monkeypatch.setattr(publish, "cargo_files", lambda: {})
    with pytest.raises(RuntimeError, match="uncertain"):
        publish.publish_cargo(expected)
    monkeypatch.setenv("GITHUB_RUN_ATTEMPT", "2")
    with pytest.raises(RuntimeError, match="uncertain"):
        publish.publish_cargo(expected)
    responses = iter([{}, {}, expected, expected])
    monkeypatch.setattr(publish, "cargo_files", lambda: next(responses))
    publish.publish_cargo(expected)
    publish.publish_cargo(expected)
    assert len(sent) == 1


def test_first_cargo_upload_after_staging_failure(monkeypatch, tmp_path, hashes):
    checksum = hashes[release.CRATE]
    expected = {release.CRATE: checksum}
    sent = []
    monkeypatch.setattr(publish, "BUNDLE", tmp_path)
    monkeypatch.setattr(publish.time, "sleep", lambda seconds: None)
    monkeypatch.setattr(publish, "submit_crate", sent.append)
    monkeypatch.setattr(publish, "cargo_files", lambda: expected if sent else {})
    monkeypatch.setenv("GITHUB_RUN_ID", "7")
    monkeypatch.setenv("GITHUB_RUN_ATTEMPT", "2")

    for approval in ("", f"8/2/{checksum}", f"7/1/{checksum}", "7/2/" + "0" * 64):
        monkeypatch.setenv("CARGO_RETRY", approval)
        with pytest.raises(RuntimeError, match="uncertain"):
            publish.publish_cargo(expected)
        assert not sent

    monkeypatch.setenv("CARGO_RETRY", f"7/2/{checksum}")
    publish.publish_cargo(expected)
    assert len(sent) == 1


def test_cargo_conflicting_registry_checksum(monkeypatch, hashes):
    row = {
        "name": "largefile",
        "vers": release.VERSION,
        "cksum": "0" * 64,
        "yanked": False,
    }
    monkeypatch.setattr(publish, "request", lambda url: json.dumps(row).encode())
    with pytest.raises(ValueError, match="conflicting"):
        publish.publish_cargo(release.inventory(hashes)["cargo"])


def test_cargo_rejection_in_success_response_revokes_token(monkeypatch):
    monkeypatch.setenv("ACTIONS_ID_TOKEN_REQUEST_URL", "https://example.invalid/?")
    monkeypatch.setenv("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "test")
    calls = []

    def response(url, method="GET", **kwargs):
        calls.append(method)
        return {
            "GET": b'{"value":"test"}',
            "POST": b'{"token":"test"}',
            "PUT": b'{"errors":[{}]}',
            "DELETE": b"",
        }[method]

    monkeypatch.setattr(publish, "request", response)
    with pytest.raises(ValueError, match="rejected"):
        publish.submit_crate(b"payload")
    assert calls == ["GET", "POST", "PUT", "DELETE"]


def test_staging_never_uploads_to_a_public_release(monkeypatch, hashes, tmp_path):
    observed = release.inventory(hashes)
    current = {"id": 1, "tag_name": release.TAG, "draft": False}
    present = hashes.copy()
    monkeypatch.setattr(publish, "pages", lambda path: [current])
    monkeypatch.setattr(publish, "assets", lambda release_id: present)
    monkeypatch.setattr(publish, "pypi_files", lambda: observed["pypi"])
    monkeypatch.setattr(publish, "cargo_files", lambda: observed["cargo"])
    monkeypatch.setattr(publish, "BUNDLE", tmp_path)
    monkeypatch.setenv("GH_TOKEN", "test")
    uploads = []

    def upload(url, method, **kwargs):
        assert method == "POST"
        uploads.append(url)
        present[release.SUMS] = hashlib.sha256(kwargs["data"]).hexdigest()

    monkeypatch.setattr(publish, "request", upload)
    publish.github_release(hashes, "abc", False)
    for registry in ("cargo", "pypi"):
        with monkeypatch.context() as patch:
            patch.setattr(publish, f"{registry}_files", lambda: {})
            with pytest.raises(ValueError, match="missing registry files"):
                publish.github_release(hashes, "abc", False)
    del present[release.SUMS]
    with pytest.raises(ValueError, match="public release"):
        publish.github_release(hashes, "abc", False)
    assert not uploads

    current["draft"] = True
    publish.github_release(hashes, "abc", False)
    assert len(uploads) == 1 and uploads[0].endswith(f"?name={release.SUMS}")


def test_no_final_release_before_all_registries_match(monkeypatch, hashes):
    observed = release.inventory(hashes)
    monkeypatch.setattr(
        publish,
        "pages",
        lambda path: [{"id": 1, "tag_name": release.TAG, "draft": True}],
    )
    monkeypatch.setattr(publish, "assets", lambda release_id: hashes)
    monkeypatch.setattr(publish, "pypi_files", lambda: observed["pypi"])
    monkeypatch.setattr(publish, "cargo_files", lambda: {})
    updates = []

    def github(path, method, data):
        updates.append((path, method, data))
        return {"draft": False, "tag_name": release.TAG}

    monkeypatch.setattr(publish, "github", github)
    with pytest.raises(ValueError, match="missing"):
        publish.github_release(hashes, "abc", True)
    assert not updates
    monkeypatch.setattr(publish, "cargo_files", lambda: observed["cargo"])
    publish.github_release(hashes, "abc", True)
    assert updates == [("/releases/1", "PATCH", {"draft": False})]


def test_publish_pypi_waits_for_propagation(monkeypatch, tmp_path, hashes):
    expected = release.inventory(hashes)["pypi"]
    partial = dict(list(expected.items())[:-1])
    sleeps = []
    uploaded = []
    monkeypatch.setattr(publish, "BUNDLE", tmp_path)
    monkeypatch.setattr(publish.time, "sleep", sleeps.append)
    monkeypatch.setattr(
        publish.subprocess,
        "run",
        lambda cmd, **kwargs: uploaded.append(cmd),
    )
    responses = iter([{}, partial, expected])
    monkeypatch.setattr(publish, "pypi_files", lambda: next(responses))
    publish.publish_pypi(expected)
    assert len(uploaded) == 1
    assert sleeps == [0, 5]

    sleeps.clear()
    monkeypatch.setattr(publish, "pypi_files", lambda: partial)
    with pytest.raises(ValueError, match="Incomplete PyPI release"):
        publish.wait_for_pypi(expected)
    assert sleeps == [0, 5, 10, 20, 40, 60]

    sleeps.clear()
    name = next(iter(expected))
    monkeypatch.setattr(publish, "pypi_files", lambda: {name: "0" * 64})
    with pytest.raises(ValueError, match="conflicting"):
        publish.wait_for_pypi(expected)
    assert sleeps == [0]
