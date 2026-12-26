# Contributing

## Build and test

Install Rust with Cargo, rustfmt and Clippy, plus Git, Bash, uv and Python 3.11+. Run tests as a regular user.

| Platform | Build tools |
| --- | --- |
| Windows | Visual Studio MSVC, Windows SDK and Git Bash. Enable symlinks. |
| macOS | Xcode command line tools |
| Linux | GCC and G++ |

```bash
cargo build --locked
bash scripts/pre-push
```

For individual tests, isolate backups in a fresh shell.

```bash
export LARGEFILE_BACKUP_DIR="$(mktemp -d)"
cargo test --locked
cargo test --locked --manifest-path smoke/Cargo.toml
uv run --locked python -m unittest discover -s tests/unit -p "test_*.py"
```

## Check local packages

Use a clean, disposable checkout with an empty `dist/`.

- Set `builders` to a directory containing only the host's maturin 1.16.0 wheel. Check its SHA-256 against the [build inventory](../scripts/release_inventory.py).
- On Linux, export `MATURIN_PEP517_ARGS` from the target's matrix options. On macOS, export `MACOSX_DEPLOYMENT_TARGET=11.0`.

```bash
cargo clean
cargo build --locked
cargo package --locked
cargo build --release --locked
UV_NO_INDEX=1 UV_FIND_LINKS="$builders" UV_CACHE_DIR=target/build-cache uv build --wheel
python scripts/package_smoke.py --local --receipt target/smoke.json
```

The receipt covers ZIP, wheel and Cargo installs. Run [Smokepod](../smoke/README.md) against the installed server.

## Changes and review

- Open an issue for major changes. Work on a feature branch.
- Test new behavior, document interface changes and run `bash scripts/pre-push`.
- Summarize the impact and tests in the pull request. The [MIT License](../LICENSE) applies.

## Release prerequisites

1. Match the version in `Cargo.toml`, `pyproject.toml` and both entries in `server.json`. Refresh lockfiles and the changelog. Check licenses, notices and advisories.
2. Confirm [CI](../.github/workflows/ci.yml) passed on the exact commit pushed to `main`.
3. For an authorized release, push `v<version>` at that commit. Never move a release tag.

The [release workflow](../.github/workflows/release.yml) runs automatically.

| Stage | Check |
| --- | --- |
| Build | All seven native targets test the same Cargo archive. |
| Publish | Stage a GitHub draft. Publish verified packages to PyPI and crates.io via trusted publishing. |
| Finish | Publish the draft only when all three destinations match the bundle. |

## Recover a partial release

1. Keep the original run and `verified-<commit>` artifact. Match the `SHA256SUMS` digest to the build log, then run `sha256sum -c SHA256SUMS` in the bundle.
2. Stop on missing evidence, conflicting hashes or yanked files. Never rebuild or overwrite published files.
3. Check Cargo below, then **retry only failed jobs** on the original run. Matching files are skipped. GitHub can add assets only to a draft.

| Cargo status across all attempts | Action |
| --- | --- |
| Published or upload uncertain | Leave `CARGO_RETRY` unset. Retries check the index. An absent entry alone cannot rule out a pending upload. |
| Version absent and upload confirmed skipped or failed | Set `CARGO_RETRY` in the `cargo` environment to `<run-id>/<next-attempt>/<crate-sha256>` using the original run ID and verified crate hash. Clear it after that attempt. |

For an offline comparison, map filenames to lowercase SHA-256 hashes in `manifest.json`, including `SHA256SUMS`. Supply separate `github`, `pypi` and `cargo` maps in `observed.json`. Use `{}` only for confirmed absence.

```bash
uv run python -m scripts.release_inventory compare manifest.json observed.json
```
