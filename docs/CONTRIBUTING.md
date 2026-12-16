# Contributing

## Build and test

Install Rust with Cargo, rustfmt and Clippy, Git, Bash, uv, and Python 3.11 or later. The native parsers need a C and C++ toolchain. Use Visual Studio with the matching MSVC tools and Windows SDK, Xcode command line tools on macOS, or GCC and G++ on Linux. Enable symlink creation on Windows and use Git Bash. Run permission tests as an ordinary user.

```bash
git clone https://github.com/peteretelej/largefile.git
cd largefile
cargo build --locked
uv sync --dev
bash scripts/pre-push
```

The script runs Rust formatting, a locked build, Clippy, Rust tests, uv lock and sync checks, Ruff, mypy for the host and Windows, and pytest with coverage. Use a disposable backup directory when running individual tests. The Python implementation and its dependencies remain available for comparison. The current server is the Rust executable.

```bash
export LARGEFILE_BACKUP_DIR="$(mktemp -d)"
cargo test --locked
uv run pytest tests/integration/test_native.py
uv run pytest tests/unit/test_release_inventory.py -q
```

For a clean package check, use a disposable checkout, one host wheel in `dist`, and a directory containing only the matching published maturin 1.16.0 wheel verified against the SHA-256 in [the inventory](../scripts/release_inventory.py). Set `builders` to that directory and `baseline` to the original [1.1.0 wheel](https://pypi.org/project/largefile/1.1.0/#files) with SHA-256 `5544f25f6544410d7dc47da916dc781a83d5852ddd8b3dbed0734554c25ca9ff`. On Linux use the matching `MATURIN_PEP517_ARGS` from the matrix. Set `MACOSX_DEPLOYMENT_TARGET=11.0` on macOS.

```bash
cargo clean
cargo build --locked
cargo package --locked
cargo build --release --locked
UV_NO_INDEX=1 UV_FIND_LINKS="$builders" UV_CACHE_DIR=target/build-cache uv build --wheel
uv run python scripts/package_smoke.py --local --baseline-wheel "$baseline" --receipt target/smoke.json
```

This checks a native ZIP, Cargo installation from the extracted crate, pip, uv tool and uvx outside the checkout. It connects, discovers the tools, reads a known line and checks shutdown. The migration test reconnects, restores a legacy backup, rolls back, uninstalls and recovers with the saved executable. Requesting a new receipt also runs the native integration suite against the extracted ZIP. The receipt is created only on success. Keep the previous evidence separately before repeating the check.

Run the [Smokepod black-box checks](../smoke/README.md) against an installed server to verify the public tool contract on disposable files.

## Changes and review

Open an issue for major changes, use a feature branch and describe the effect and tests in the pull request. Keep code simple, test new behavior, document interface changes and use environment variables for configuration. Run the pre-push checks before submitting. Contributions are licensed under the [MIT License](../LICENSE).

## Release prerequisites

The [CI workflow](../.github/workflows/ci.yml) tests Python 3.11 through 3.14 and requires the following native builds on main and on release tags. The release workflow calls the same CI workflow at the tagged commit. A pull request run or cross-build alone cannot qualify a release.

| Host | Toolchain | Wheel platform |
| --- | --- | --- |
| Windows x64 and ARM64 | Native MSVC | win_amd64, win_arm64 |
| macOS Intel and Apple silicon | Clang | macosx_11_0_x86_64, macosx_11_0_arm64 |
| Linux x64 and ARM64 | GCC, glibc | manylinux_2_35_x86_64, manylinux_2_35_aarch64 |
| Linux x64 | GCC, musl | musllinux_1_2_x86_64 |

Native jobs require Rust 1.98.0, Python 3.13 and uv 0.9.24. CI builds the Cargo archive once and each native job installs that archive. All seven receipts must match the SHA-256 of the archive in the release bundle.

The musl job runs on a GitHub-hosted x64 Ubuntu 24.04 runner. Docker builds the [Alpine environment](../scripts/musl.Dockerfile) and runs the [same native checks](../scripts/native-build) with musl Python and Rust. The build user matches the runner's user and group IDs so permission tests run without root and the host can upload the verified files from the mounted checkout. Missing receipts, incompatible wheels or unavailable verification services block release.

1. Set the same version in Cargo.toml, pyproject.toml and both server.json locations. Refresh both lockfiles. Check license files and third-party notices against all target graphs. Review any advisory before proceeding. CI queries [OSV](https://google.github.io/osv.dev/post-v1-querybatch/) for the locked versions and the wheel builder.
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

- Re-run **failed jobs** on the original run. Check that the same digest and approval gates apply. GitHub staging and PyPI each skip matching files and upload only missing ones. One existing wheel leaves the other wheels pending. A failed registry does not erase a completed sibling.
- After a Cargo timeout, check the registry and allow the index to catch up. Re-runs poll without resubmitting. A matching checksum completes the job. If the registry independently confirms that submission never succeeded, authorize one new attempt by setting the protected cargo environment variable `CARGO_RETRY` to `<run-id>/<next-attempt>/<crate-sha256>` before re-running failed jobs. Clear it afterwards. A digest mismatch requires investigation.
- If only final publication failed, re-run that job after verifying all three inventories. A complete repeat should request no uploads. Keep the receipts and verification results with the release record.
