# Contributing

## Build and test

To build the native server, install Rust with Cargo and a C/C++ toolchain for the parsers. Use Visual Studio with the matching MSVC tools and Windows SDK, Xcode command line tools on macOS, or GCC and G++ on Linux.

For development, also install rustfmt, Clippy, Git, Bash, uv and Python 3.11 or later. Enable symlink creation on Windows and use Git Bash. Run permission tests as an ordinary user. Start in a checkout of the 2.0 source.

```bash
cargo build --locked
uv sync --locked --dev
bash scripts/pre-push
```

The script runs Rust formatting, a locked build, Clippy, and Rust unit and integration tests for the server and the smoke companion crate, followed by uv lock and sync checks, Ruff, and Python packaging unit tests (`python -m unittest`). It uses a fresh backup directory even if you set `LARGEFILE_BACKUP_DIR` and removes that directory on exit.

When running individual tests, set your own disposable backup directory.

```bash
export LARGEFILE_BACKUP_DIR="$(mktemp -d)"
cargo test --locked
cargo test --manifest-path smoke/Cargo.toml --locked
uv run python -m unittest discover -s tests/unit -p "test_*.py" -v
```

## Check local packages

Use a disposable checkout with a clean `dist` directory. The build below should produce one wheel for the host.

1. Set `builders` to a directory containing only the matching published maturin 1.16.0 wheel. Verify its SHA-256 against [the inventory](../scripts/release_inventory.py).
2. On Linux, export the matching `MATURIN_PEP517_ARGS` from the matrix. On macOS, export `MACOSX_DEPLOYMENT_TARGET=11.0`.

```bash
cargo clean
cargo build --locked
cargo package --locked
cargo build --release --locked
UV_NO_INDEX=1 UV_FIND_LINKS="$builders" UV_CACHE_DIR=target/build-cache uv build --wheel
python scripts/package_smoke.py --local --receipt target/smoke.json
```

This checks a native ZIP, Cargo installation from the extracted crate, pip, uv tool and uvx outside the checkout. It connects, discovers the tools, reads a known line and checks shutdown. The migration test installs the wheel into an isolated virtual environment, restores a legacy 1.1.0 decimal backup, creates a native `lf2.*` backup, uninstalls the wheel, and recovers using the standalone native executable. Requesting a new receipt also runs the Rust integration test suite against the extracted ZIP executable (`LARGEFILE_TEST_BINARY`). The receipt is created only on success. Keep the previous evidence separately before repeating the check.

On Windows, the package check also asks uv to generate the 1.1.0 launcher from a minimal offline wheel. It keeps that launcher running during an upgrade, connects through the public command, then verifies that a forced reinstall restores direct native launch. Only Windows wheels contain the compatibility module and its path-only `.pth` file.

Run the [Smokepod black-box checks](../smoke/README.md) against an installed server to verify the public tool contract on disposable files.

## Changes and review

Open an issue for major changes, use a feature branch and describe the effect and tests in the pull request. Keep code simple, test new behavior, document interface changes and use environment variables for configuration. Run the pre-push checks before submitting. Contributions are licensed under the [MIT License](../LICENSE).

## Release prerequisites

The [CI workflow](../.github/workflows/ci.yml) runs the pre-push gate with Python 3.11 and requires the following native builds on main and on release tags. The release workflow calls the same CI workflow at the tagged commit. A pull request run or cross-build alone cannot qualify a release.

| Host | Native ZIP target | Wheel platform |
| --- | --- | --- |
| Windows x64 | `x86_64-pc-windows-msvc` | `win_amd64` |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `win_arm64` |
| macOS Intel | `x86_64-apple-darwin` | `macosx_11_0_x86_64` |
| macOS Apple silicon | `aarch64-apple-darwin` | `macosx_11_0_arm64` |
| Linux x64, glibc | `x86_64-unknown-linux-gnu` | `manylinux_2_35_x86_64` |
| Linux ARM64, glibc | `aarch64-unknown-linux-gnu` | `manylinux_2_35_aarch64` |
| Linux x64, musl | `x86_64-unknown-linux-musl` | `musllinux_1_2_x86_64` |

Native jobs require Rust 1.98.0, Python 3.13 and uv 0.9.24. CI builds the Cargo archive once and each native job installs that archive. All seven receipts must match the SHA-256 of the archive in the release bundle.

The musl job runs on a GitHub-hosted x64 Ubuntu 24.04 runner. Docker builds the [Alpine environment](../scripts/musl.Dockerfile) and runs the [same native checks](../scripts/native-build) with musl Python and Rust. The build user matches the runner's user and group IDs so permission tests run without root and the host can upload the verified files from the mounted checkout. Missing receipts, incompatible wheels or unavailable verification services block release.

1. Set the same version in Cargo.toml, pyproject.toml and both server.json locations. Refresh Cargo.lock, smoke/Cargo.lock and uv.lock. Check license files and third-party notices against all target graphs. Review any advisory before proceeding. CI queries [OSV](https://google.github.io/osv.dev/post-v1-querybatch/) for the locked versions and the wheel builder.
2. Protect main, version tags and the `github-release`, `pypi` and `cargo` environments. Require reviewers and restrict deployments to approved version tags. Configure PyPI and crates.io trusted publishers for this repository's `release.yml` and the respective environment. Keep publishing credentials out of builds.
3. Obtain explicit release authorization. Require a successful main push CI run at the exact commit before creating and pushing its `v<version>` tag. A tag triggers the [release workflow](../.github/workflows/release.yml). Never retarget a release.
4. Before authorizing publication, retain the run ID, commit, original `verified-<commit>` artifact and the digest of its `SHA256SUMS`. Check that digest against the build output and run `sha256sum -c SHA256SUMS` inside the extracted bundle. Inspect `provenance.json` for the commit, lock hashes, toolchains, builders, installed receipts and matching file hashes. Expect one Cargo archive, seven native ZIPs, seven wheels, LICENSE, THIRD_PARTY_NOTICES.txt, provenance.json and SHA256SUMS.
5. Approve staging into a draft, then the registry jobs. Each job verifies the same bundle against the build digest. The Cargo job submits the exact tested bytes via the [registry API](https://doc.rust-lang.org/cargo/reference/registry-web-api.html#publish), avoiding regeneration by Cargo. Confirm the [index checksum](https://index.crates.io/la/rg/largefile), all [PyPI file hashes](https://docs.pypi.org/api/json/) and GitHub assets before final approval. The final job reconciles every destination before publishing the draft.

## Recover a partial release

Keep the original run and artifacts. Do not rebuild, overwrite files, move the tag or repeat the whole workflow. For a read-only rehearsal, provide a JSON object mapping every bundle filename to its lowercase SHA-256, including the checksum file itself. Supply a second object with `github`, `pypi` and `cargo` keys, each mapping observed filenames to their SHA-256. Use an empty object only for confirmed absence. For example, an empty new version has `{"github": {}, "pypi": {}, "cargo": {}}`.

```bash
uv run python -m scripts.release_inventory compare manifest.json observed.json
```

Review the missing names per destination. Stop for conflicting hashes, yanked files, incomplete responses, changed source, expired artifacts or unexpected members. Resolve the discrepancy with the registry before authorizing recovery. If the original build cannot be authenticated, plan a separate version.

- Before re-running **failed jobs** on the original run, check crates.io and the job history for all attempts. GitHub increments [`GITHUB_RUN_ATTEMPT`](https://docs.github.com/en/actions/reference/workflows-and-actions/variables#default-environment-variables) for the whole workflow. If staging failed and Cargo was skipped, even its first upload needs `CARGO_RETRY` on the re-run.
- If an upload may have started, including after a timeout, leave `CARGO_RETRY` unset. Re-runs poll the index without submitting. A matching checksum completes the job. Stop on a mismatch. An absent index entry alone cannot rule out a pending upload.
- Authorize one upload only if the version is absent and either the logs show no submission was attempted or the registry independently confirms it failed. Before re-running failed jobs, set `CARGO_RETRY` in the protected `cargo` environment to `<run-id>/<next-attempt>/<crate-sha256>`. Use the original run ID, the latest workflow attempt plus one and the `.crate` hash from the verified `SHA256SUMS`. Clear the variable after that attempt, even if staging fails again.
- Check that the same digest and approval gates apply. PyPI skips matching wheels and uploads only missing ones. A failed registry does not erase a completed sibling.
- GitHub staging uploads missing assets only to a draft. For a public release, staging succeeds without writes only when GitHub, PyPI and Cargo all match. If any files are missing, inspect the release and original bundle before planning recovery. Repeating staging cannot repair a public release.
- If only final publication failed, re-run that job after verifying all three inventories. A complete repeat should request no uploads. Keep the receipts and verification results with the release record.
