"""Exercise release decisions without opening a network connection."""

import contextlib
import hashlib
import io
import json
import os
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

from scripts import publish
from scripts import release_inventory as release


class ReleaseInventoryTests(unittest.TestCase):
    def _make_bundle(self) -> tuple[Path, dict[str, str]]:
        tmp_dir = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name in release.expected():
            (tmp_dir / name).write_bytes(name.encode())
        report = {"commit": "abc", "tag": release.TAG, "repository": release.REPO}
        (tmp_dir / release.PROVENANCE).write_text(json.dumps(report), encoding="utf-8")
        checksum_file = tmp_dir / release.SUMS
        checksum_file.write_bytes(
            release.checksums(release.members(list(tmp_dir.iterdir())))
        )
        hashes = release.verify(tmp_dir, release.digest(checksum_file))
        return tmp_dir, hashes

    def test_matrix_and_initial_release(self) -> None:
        _, hashes = self._make_bundle()
        rows = release.matrix()
        self.assertEqual(len(rows), 7)
        self.assertEqual(len(release.TARGETS), 7)
        self.assertEqual({row["target"] for row in rows}, set(release.TARGETS.keys()))
        self.assertEqual(len({release.builder(row["target"]) for row in rows}), 5)
        result = release.reconcile(hashes, {"pypi": {}, "github": {}, "cargo": {}})
        self.assertEqual(result["cargo"], [release.CRATE])
        self.assertEqual(len(result["pypi"]), 7)
        self.assertEqual(len(result["github"]), 19)
        self.assertEqual(sum(n.endswith(".zip") for n in result["github"]), 7)

    def test_tag_matrix_authenticates(self) -> None:
        commit = "a" * 40
        run = {
            "head_sha": commit,
            "conclusion": "success",
            "event": "push",
            "head_branch": "main",
        }
        with (
            patch.object(sys, "argv", ["release_inventory", "matrix"]),
            patch.dict(
                os.environ, {"GITHUB_REF_TYPE": "tag", "GH_TOKEN": "test-token"}
            ),
            patch.object(release, "revision", return_value=commit),
            patch.object(release, "request") as request,
            contextlib.redirect_stdout(io.StringIO()),
        ):
            request.return_value = json.dumps({"workflow_runs": [run]}).encode()
            release.main()
            request.assert_called_once_with(
                f"https://api.github.com/repos/{release.REPO}/actions/workflows/ci.yml/runs?branch=main&event=push&status=success&head_sha={commit}",
                auth="Bearer test-token",
            )

    def test_linux_arm64_builder(self) -> None:
        self.assertEqual(
            release.builder("aarch64-unknown-linux-gnu"),
            (
                "maturin-1.16.0-py3-none-manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64.whl",
                "e285ec9eb10243d45d10417178cb2eb76e0cbb184d0aa4378b503489fa12ee78",
            ),
        )

    def test_native_musl_runner(self) -> None:
        (musl,) = [row for row in release.matrix() if row["libc"] == "musl"]
        self.assertEqual(musl["runner"], "ubuntu-24.04")
        self.assertEqual(musl["target"], "x86_64-unknown-linux-musl")
        self.assertEqual(
            musl["options"], "--compatibility musllinux_1_2 --auditwheel check"
        )

    def test_publish_checks_fully_qualified_tag_before_staging(self) -> None:
        tmp_path, hashes = self._make_bundle()
        staged: list[tuple[object, ...]] = []
        commits = iter(["def", "abc"])

        def lookup(url: str, method: str, **kwargs: object) -> bytes:
            self.assertEqual(method, "GET")
            self.assertEqual(url, f"{publish.GITHUB}/commits/refs/tags/{release.TAG}")
            return json.dumps({"sha": next(commits)}).encode()

        env = {
            "GITHUB_REF": f"refs/tags/{release.TAG}",
            "GITHUB_EVENT_NAME": "push",
            "GH_TOKEN": "test",
            "APPROVED_DIGEST": hashes[release.SUMS],
        }
        with (
            patch.object(sys, "argv", ["publish", "stage"]),
            patch.dict(os.environ, env),
            patch.object(publish, "BUNDLE", tmp_path),
            patch.object(publish, "revision", lambda: "abc"),
            patch.object(publish, "github_release", lambda *args: staged.append(args)),
            patch.object(publish, "request", lookup),
        ):
            with self.assertRaisesRegex(ValueError, "Tag moved"):
                publish.main()
            self.assertEqual(staged, [])
            publish.main()
            self.assertEqual(staged, [(hashes, "abc", False)])

    def test_offline_one_wheel_partial_native_and_repeated_success(self) -> None:
        tmp_path, hashes = self._make_bundle()
        manifest = tmp_path / "manifest.json"
        manifest.write_text(json.dumps(hashes), encoding="utf-8")
        state = tmp_path / "observed.json"
        observed = release.inventory(hashes)
        observed["github"] = hashes.copy()
        archive, wheel = release.files(release.SOURCE)
        del observed["github"][archive]
        observed["pypi"] = {wheel: hashes[wheel]}
        state.write_text(json.dumps(observed), encoding="utf-8")

        out = io.StringIO()
        with (
            patch.object(
                sys, "argv", ["inventory", "compare", str(manifest), str(state)]
            ),
            contextlib.redirect_stdout(out),
        ):
            release.main()
        todo = json.loads(out.getvalue())
        self.assertEqual(todo["github"], [archive])
        self.assertEqual(len(todo["pypi"]), 6)
        self.assertNotIn(wheel, todo["pypi"])
        self.assertEqual(todo["cargo"], [])
        for site, names in todo.items():
            observed[site].update({name: hashes[name] for name in names})
        for _ in range(2):
            self.assertEqual(
                release.reconcile(hashes, observed),
                {"github": [], "pypi": [], "cargo": []},
            )

    def test_stop_on_conflict_or_unknown_state(self) -> None:
        _, hashes = self._make_bundle()
        for site in ("cargo", "github", "pypi"):
            with self.subTest(site=site):
                expected = release.inventory(hashes)
                name = next(iter(expected[site]))
                for bad in (None, {name: "0" * 64}, {"wrong-version": hashes[name]}):
                    with self.assertRaises(ValueError):
                        release.reconcile(hashes, expected | {site: bad})
                del expected[site]
                with self.assertRaises(ValueError):
                    release.reconcile(hashes, expected)

    def test_missing_target_wrong_version_and_extra_file(self) -> None:
        tmp_path, hashes = self._make_bundle()
        archive, _ = release.files(release.SOURCE)
        incomplete = hashes.copy()
        del incomplete[archive]
        for bad in (
            incomplete,
            incomplete | {"largefile-1.0.0.zip": hashes[archive]},
            hashes | {"other": "a" * 64},
        ):
            with self.assertRaises(ValueError):
                release.inventory(bad)
        (tmp_path / release.CRATE).write_bytes(b"new crate")
        with self.assertRaisesRegex(ValueError, "digest"):
            release.verify(tmp_path, hashes[release.SUMS])

    def test_missing_matrix_and_mismatched_receipt(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            with contextlib.chdir(tmp_path):
                inputs = tmp_path / "inputs"
                inputs.mkdir()
                with self.assertRaisesRegex(ValueError, "matrix"):
                    release.seal("abc")
                for target in release.TARGETS:
                    folder = inputs / f"native-{target}"
                    folder.mkdir()
                    for name in release.files(target):
                        (folder / name).write_bytes(b"x")
                    (folder / "receipt.json").write_bytes(b'{"target":"wrong"}')
                with self.assertRaisesRegex(ValueError, "receipt"):
                    release.seal("abc")

    def test_all_native_installs_must_match_the_sealed_crate(self) -> None:
        for mismatch in (False, True):
            with self.subTest(mismatch=mismatch), tempfile.TemporaryDirectory() as tmp:
                tmp_path = Path(tmp)
                with (
                    contextlib.chdir(tmp_path),
                    patch.object(release, "check_advisories", lambda: None),
                    patch.object(release, "check_crate", lambda path, commit: None),
                    patch.object(release, "architecture", lambda data, target: None),
                ):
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
                        exe = (
                            "largefile-mcp.exe"
                            if "windows" in target
                            else "largefile-mcp"
                        )
                        with zipfile.ZipFile(folder / archive, "w") as package:
                            package.writestr(exe, b"binary")
                        with zipfile.ZipFile(folder / wheel, "w") as package:
                            package.writestr(
                                f"{release.PACKAGE}.data/scripts/{exe}", b"binary"
                            )
                        smoke = release.members([folder / archive, folder / wheel])
                        smoke[release.CRATE] = checksum
                        if mismatch and target == "aarch64-pc-windows-msvc":
                            smoke[release.CRATE] = hashlib.sha256(
                                b"other package"
                            ).hexdigest()
                        report = {
                            "commit": "abc",
                            "target": target,
                            "builder": release.builder(target)[1],
                            "rust": f"rustc {release.RUST} (test)",
                            "cargo": f"cargo {release.RUST} (test)",
                            "smoke": smoke,
                        }
                        (folder / "receipt.json").write_text(
                            json.dumps(report), encoding="utf-8"
                        )

                    if mismatch:
                        with self.assertRaisesRegex(
                            ValueError, "Cargo receipt.*aarch64-pc-windows-msvc"
                        ):
                            release.seal("abc")
                    else:
                        approved = release.seal("abc")
                        self.assertEqual(
                            release.verify(release.BUNDLE, approved)[release.CRATE],
                            checksum,
                        )

    def test_duplicate_records_and_yanked_files(self) -> None:
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            release.parse(b'{"pypi": {}, "pypi": {}}')
        name = release.files(release.SOURCE)[1]
        file = {"filename": name, "digests": {"sha256": "a" * 64}, "yanked": False}
        data = {
            "info": {"name": "largefile", "version": release.VERSION},
            "urls": [file, file],
        }
        with patch.object(
            publish, "request", lambda *args, **kwargs: json.dumps(data).encode()
        ):
            with self.assertRaisesRegex(ValueError, "Duplicate"):
                publish.pypi_files()
            file["yanked"] = True
            with self.assertRaisesRegex(ValueError, "Yanked"):
                publish.pypi_files()

    def test_cargo_exact_wire_bytes_and_changed_package(self) -> None:
        tmp_path, hashes = self._make_bundle()
        data = (tmp_path / release.CRATE).read_bytes()
        checksum = hashes[release.CRATE]
        body = publish.cargo_payload(data, checksum)
        end = 4 + int.from_bytes(body[:4], "little")
        metadata = json.loads(body[4:end])
        self.assertEqual(metadata["vers"], release.VERSION)
        rmcp = next(d for d in metadata["deps"] if d["name"] == "rmcp")
        self.assertFalse(rmcp["default_features"])
        self.assertIn("transport-io", rmcp["features"])
        self.assertEqual(len(data), int.from_bytes(body[end : end + 4], "little"))
        self.assertEqual(hashlib.sha256(body[end + 4 :]).hexdigest(), checksum)
        with self.assertRaisesRegex(ValueError, "Changed Cargo"):
            publish.cargo_payload(data + b"changed", checksum)

    def test_pypi_publishes_only_missing_wheels(self) -> None:
        _, hashes = self._make_bundle()
        wheels = release.inventory(hashes)["pypi"]
        existing = release.files(release.SOURCE)[1]
        states = iter([{existing: wheels[existing]}, wheels, wheels, wheels])
        calls: list[list[object]] = []
        with (
            patch.object(publish, "pypi_files", lambda: next(states)),
            patch.object(
                publish.subprocess, "run", lambda argv, **kwargs: calls.append(argv)
            ),
        ):
            publish.publish_pypi(wheels)
            publish.publish_pypi(wheels)
        (argv,) = calls
        self.assertEqual(argv[:4], ["uv", "publish", "--trusted-publishing", "always"])
        self.assertEqual(
            {p.name for p in argv[4:] if isinstance(p, Path)},
            wheels.keys() - {existing},
        )

    def test_cargo_delayed_visibility_and_no_blind_retry(self) -> None:
        tmp_path, hashes = self._make_bundle()
        expected = {release.CRATE: hashes[release.CRATE]}
        sent: list[bytes] = []
        with (
            patch.object(publish, "BUNDLE", tmp_path),
            patch.object(publish.time, "sleep", lambda seconds: None),
            patch.dict(os.environ, {"GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": "1"}),
            patch.object(publish, "submit_crate", sent.append),
            patch.object(publish, "cargo_files", lambda: {}),
        ):
            os.environ.pop("CARGO_RETRY", None)
            with self.assertRaisesRegex(RuntimeError, "uncertain"):
                publish.publish_cargo(expected)
            os.environ["GITHUB_RUN_ATTEMPT"] = "2"
            with self.assertRaisesRegex(RuntimeError, "uncertain"):
                publish.publish_cargo(expected)
            responses = iter([{}, {}, expected, expected])
            with patch.object(publish, "cargo_files", lambda: next(responses)):
                publish.publish_cargo(expected)
                publish.publish_cargo(expected)
            self.assertEqual(len(sent), 1)

    def test_first_cargo_upload_after_staging_failure(self) -> None:
        tmp_path, hashes = self._make_bundle()
        checksum = hashes[release.CRATE]
        expected = {release.CRATE: checksum}
        sent: list[bytes] = []
        with (
            patch.object(publish, "BUNDLE", tmp_path),
            patch.object(publish.time, "sleep", lambda seconds: None),
            patch.object(publish, "submit_crate", sent.append),
            patch.object(publish, "cargo_files", lambda: expected if sent else {}),
            patch.dict(os.environ, {"GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": "2"}),
        ):
            for approval in (
                "",
                f"8/2/{checksum}",
                f"7/1/{checksum}",
                "7/2/" + "0" * 64,
            ):
                with self.subTest(approval=approval):
                    os.environ["CARGO_RETRY"] = approval
                    with self.assertRaisesRegex(RuntimeError, "uncertain"):
                        publish.publish_cargo(expected)
                    self.assertEqual(sent, [])

            os.environ["CARGO_RETRY"] = f"7/2/{checksum}"
            publish.publish_cargo(expected)
            self.assertEqual(len(sent), 1)

    def test_cargo_conflicting_registry_checksum(self) -> None:
        _, hashes = self._make_bundle()
        row = {
            "name": "largefile",
            "vers": release.VERSION,
            "cksum": "0" * 64,
            "yanked": False,
        }
        with (
            patch.object(publish, "request", lambda url: json.dumps(row).encode()),
            self.assertRaisesRegex(ValueError, "conflicting"),
        ):
            publish.publish_cargo(release.inventory(hashes)["cargo"])

    def test_cargo_rejection_in_success_response_revokes_token(self) -> None:
        calls: list[str] = []

        def response(url: str, method: str = "GET", **kwargs: object) -> bytes:
            calls.append(method)
            return {
                "GET": b'{"value":"test"}',
                "POST": b'{"token":"test"}',
                "PUT": b'{"errors":[{}]}',
                "DELETE": b"",
            }[method]

        env = {
            "ACTIONS_ID_TOKEN_REQUEST_URL": "https://example.invalid/?",
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "test",
        }
        with (
            patch.dict(os.environ, env),
            patch.object(publish, "request", response),
        ):
            with self.assertRaisesRegex(ValueError, "rejected"):
                publish.submit_crate(b"payload")
        self.assertEqual(calls, ["GET", "POST", "PUT", "DELETE"])

    def test_staging_never_uploads_to_a_public_release(self) -> None:
        tmp_path, hashes = self._make_bundle()
        observed = release.inventory(hashes)
        current: dict[str, object] = {"id": 1, "tag_name": release.TAG, "draft": False}
        present = hashes.copy()
        uploads: list[str] = []

        def upload(url: str, method: str, **kwargs: object) -> None:
            self.assertEqual(method, "POST")
            uploads.append(url)
            data = kwargs["data"]
            assert isinstance(data, (bytes, bytearray))
            present[release.SUMS] = hashlib.sha256(data).hexdigest()

        with (
            patch.object(publish, "pages", lambda path: [current]),
            patch.object(publish, "assets", lambda release_id: present),
            patch.object(publish, "pypi_files", lambda: observed["pypi"]),
            patch.object(publish, "cargo_files", lambda: observed["cargo"]),
            patch.object(publish, "BUNDLE", tmp_path),
            patch.dict(os.environ, {"GH_TOKEN": "test"}),
            patch.object(publish, "request", upload),
        ):
            publish.github_release(hashes, "abc", False)
            for registry in ("cargo", "pypi"):
                with (
                    self.subTest(registry=registry),
                    patch.object(publish, f"{registry}_files", lambda: {}),
                    self.assertRaisesRegex(ValueError, "missing registry files"),
                ):
                    publish.github_release(hashes, "abc", False)
            del present[release.SUMS]
            with self.assertRaisesRegex(ValueError, "public release"):
                publish.github_release(hashes, "abc", False)
            self.assertEqual(uploads, [])

            current["draft"] = True
            publish.github_release(hashes, "abc", False)
            self.assertEqual(len(uploads), 1)
            self.assertTrue(uploads[0].endswith(f"?name={release.SUMS}"))

    def test_no_final_release_before_all_registries_match(self) -> None:
        _, hashes = self._make_bundle()
        observed = release.inventory(hashes)
        updates: list[tuple[str, str, object]] = []

        def github(path: str, method: str, data: object) -> dict[str, object]:
            updates.append((path, method, data))
            return {"draft": False, "tag_name": release.TAG}

        with (
            patch.object(
                publish,
                "pages",
                lambda path: [{"id": 1, "tag_name": release.TAG, "draft": True}],
            ),
            patch.object(publish, "assets", lambda release_id: hashes),
            patch.object(publish, "pypi_files", lambda: observed["pypi"]),
            patch.object(publish, "cargo_files", lambda: {}),
            patch.object(publish, "github", github),
        ):
            with self.assertRaisesRegex(ValueError, "missing"):
                publish.github_release(hashes, "abc", True)
            self.assertEqual(updates, [])
            with patch.object(publish, "cargo_files", lambda: observed["cargo"]):
                publish.github_release(hashes, "abc", True)
            self.assertEqual(updates, [("/releases/1", "PATCH", {"draft": False})])

    def test_publish_pypi_waits_for_propagation(self) -> None:
        tmp_path, hashes = self._make_bundle()
        expected = release.inventory(hashes)["pypi"]
        partial = dict(list(expected.items())[:-1])
        sleeps: list[int] = []
        uploaded: list[object] = []
        responses = iter([{}, partial, expected])
        with (
            patch.object(publish, "BUNDLE", tmp_path),
            patch.object(publish.time, "sleep", sleeps.append),
            patch.object(
                publish.subprocess, "run", lambda cmd, **kwargs: uploaded.append(cmd)
            ),
            patch.object(publish, "pypi_files", lambda: next(responses)),
        ):
            publish.publish_pypi(expected)
            self.assertEqual(len(uploaded), 1)
            self.assertEqual(sleeps, [0, 5])

            sleeps.clear()
            with (
                patch.object(publish, "pypi_files", lambda: partial),
                self.assertRaisesRegex(ValueError, "Incomplete PyPI release"),
            ):
                publish.wait_for_pypi(expected)
            self.assertEqual(sleeps, [0, 5, 10, 20, 40, 60])

            sleeps.clear()
            name = next(iter(expected))
            with (
                patch.object(publish, "pypi_files", lambda: {name: "0" * 64}),
                self.assertRaisesRegex(ValueError, "conflicting"),
            ):
                publish.wait_for_pypi(expected)
            self.assertEqual(sleeps, [0])

    def test_check_advisories_scans_all_three_lockfiles_without_duplicates(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            (tmp_path / "smoke").mkdir()
            (tmp_path / "Cargo.lock").write_text(
                '[[package]]\nname = "largefile"\nversion = "2.0.1"\n'
                '[[package]]\nname = "serde_json"\nversion = "1.0.157"\n',
                encoding="utf-8",
            )
            (tmp_path / "smoke" / "Cargo.lock").write_text(
                '[[package]]\nname = "largefile-smoke"\nversion = "0.0.0"\n'
                '[[package]]\nname = "serde_json"\nversion = "1.0.157"\n'
                '[[package]]\nname = "sha2"\nversion = "0.11.3"\n',
                encoding="utf-8",
            )
            (tmp_path / "uv.lock").write_text(
                '[[package]]\nname = "largefile"\nversion = "2.0.1"\n'
                '[[package]]\nname = "ruff"\nversion = "0.17.7"\n',
                encoding="utf-8",
            )
            captured: list[dict[str, object]] = []

            def fake_request(url: str, method: str, data: bytes) -> bytes:
                payload = json.loads(data.decode("utf-8"))
                captured.extend(payload["queries"])
                return json.dumps(
                    {"results": [{} for _ in payload["queries"]]}
                ).encode()

            with (
                contextlib.chdir(tmp_path),
                patch.object(release, "request", fake_request),
            ):
                release.check_advisories()

            self.assertEqual(
                captured,
                [
                    {
                        "package": {"name": "maturin", "ecosystem": "PyPI"},
                        "version": "1.16.0",
                    },
                    {
                        "package": {"name": "serde_json", "ecosystem": "crates.io"},
                        "version": "1.0.157",
                    },
                    {
                        "package": {"name": "sha2", "ecosystem": "crates.io"},
                        "version": "0.11.3",
                    },
                    {
                        "package": {"name": "ruff", "ecosystem": "PyPI"},
                        "version": "0.17.7",
                    },
                ],
            )


if __name__ == "__main__":
    unittest.main()
