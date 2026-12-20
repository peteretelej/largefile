# Largefile black-box checks

Run customer workflows over standard input and output against a built or installed `largefile-mcp` executable. The [declarative suite](v2/suite.json) runs through [Smokepod 1.4.0](https://github.com/peteretelej/smokepod/releases/tag/v1.4.0), and the standalone Rust companion driver in [Cargo.toml](Cargo.toml) ([src/main.rs](src/main.rs)) stages the target binary and verifies discovery and directory operations that Smokepod cannot express declaratively.

| Component | Path | Runner | Scope |
| --- | --- | --- | --- |
| File and workflow contract | [v2/suite.json](v2/suite.json) | Smokepod 1.4.0 (`smokepod check`) | 27 cases (280 steps) covering single-file and multi-file MCP calls, captures, external writes, restarts and byte-exact file assertions |
| Staging and directory companion | [src/main.rs](src/main.rs) | Cargo (`smoke/Cargo.toml`) | `tools/list` schema and annotation contract, directory walks, gitignore variants, directory pagination and retired/unlisted tool diagnostics |

## Run locally

Install the Rust toolchain (1.90 or later) and download the [Smokepod 1.4.0 release](https://github.com/peteretelej/smokepod/releases/tag/v1.4.0). Verify the Smokepod binary against the release checksums. Place `smokepod` on `PATH` or pass `--smokepod <path>`. Run the driver from this checkout even when testing an executable built elsewhere.

```sh
cargo build --release --locked --bin largefile-mcp
cargo run --locked --manifest-path smoke/Cargo.toml -- check target/release/largefile-mcp
```

Both `check` and `directories` also accept an optional legacy `v2` positional argument before `<target>` (`check v2 <target>`, `directories v2 <target>`). Supply the actual regular executable file and resolve symbolic links first.

On Windows, include the `.exe` extension and pass `--smokepod` when `PATH` does not point to Smokepod 1.4.0.

```powershell
cargo build --release --locked --bin largefile-mcp
cargo run --locked --manifest-path smoke/Cargo.toml -- check target\release\largefile-mcp.exe --smokepod .\build\smokepod.exe
```

Cargo hard-links release outputs into `target/release/deps`, while Smokepod requires a single-link target binary. The `check` subcommand verifies the `smokepod version 1.4.0` banner, copies the target executable into a disposable temporary directory, runs `smokepod check --suite smoke/v2`, verifies that the executable SHA-256 did not change, and runs the companion `directories` checks even if the file suite exits with code `1`. Use `--suite <dir>` with `check` to test a private copy of the suite directory. Use only trusted local executables. Smokepod does not provide an operating-system security sandbox.

## Reproduce a failure

For a direct Smokepod invocation, copy the Cargo binary to a single-link path first. Pass `--case <id>` to isolate one declarative case without running the rest of the suite or the directory companion. Save a JSON report to inspect step previews and digests.

```sh
mkdir -p build
cp target/release/largefile-mcp build/largefile-mcp
smokepod check --suite smoke/v2 --target ./build/largefile-mcp --case edit.preview-conflict
smokepod check --suite smoke/v2 --target ./build/largefile-mcp --json --summary > report.json
cargo run --locked --manifest-path smoke/Cargo.toml -- directories ./build/largefile-mcp
```

Both Smokepod and the Rust driver return `0` on full pass, `1` on an observed contract mismatch, `2` on CLI or configuration errors, and `3` on execution, transport or target-immutability errors. Smokepod stops the remaining steps of a case on mismatch. The summary on standard error names the failing case, tool and step, counts the remaining unrun steps and compares file sizes when relevant. The JSON report on standard output includes previews and hashes. Keep the streams separate.

## Coverage inventory

Together, `smoke/v2/suite.json` and `smoke/src/main.rs` exercise every advertised Model Context Protocol (MCP) tool (`2025-11-25`) over stdio. Companion checks in `smoke/src/main.rs` are grouped by Smokepod's three declarative boundaries (`gap_tools_list_contract`, `gap_directory_workspaces` and `gap_undiscovered_and_unordered_protocol`) so cases can graduate into `suite.json` as Smokepod gains directory and schema matchers.

| Customer task | Checks | What a regression would change |
| --- | --- | --- |
| Inspect and navigate source | `navigation.changed-symbols`, both `navigation.grammars-*` cases | Changed ranges, symbol names, kinds, enclosing boundaries, nested depths and context fallback across all 16 language samples (including Go structs/interfaces and Rust enums/traits). |
| Read and research documentation | `navigation.markdown`, `workflow.markdown-multi-doc-research` | Headings inside backtick and tilde fences, line-leading inline backticks, 4-space indented non-headings, skipped heading levels, multi-doc search, nested section reads and semantic section edits. |
| Read a growing log | `read.log-ranges`, `read.invalid-recovery` | Line offsets and limits, head and tail, fast windowed reads, empty files, mixed newlines, literal patterns, hashes after external appends, invalid arguments and recovery reads. |
| Identify encoding and resume | `read.encoding-and-hash`, `read.unicode-continuation`, `navigation.continuation` | Binary detection, byte order marks, BOM-less inferred encodings, raw SHA-256 hashes, 8 KiB multibyte clipping, continuation cursors and stale cursor rejection. |
| Search text and deprecated alias | `search.lines`, `search.invalid`, `search.resume`, `search.deprecated-alias`, `workflow.multi-file-search-paginate-and-refactor` | Literal and regex search, character columns, case sensitivity, context, inversion, overlap deduplication, `include_pattern`, multi-file cursor pagination and full `search_content` alias compatibility (including `.hidden.log` direct-file override and `fuzzy: false`). |
| Recover incomplete search results | `search.interrupted` | Overlong (>256 KiB) lines interrupting regex scanning with provisional evidence, omitted-hit reporting, direct `read_content` follow-up and complete literal recovery. |
| List, find and search directories | `smoke/src/main.rs` (`directories`), `search.literal-braces.{plain,mixed,bom-gitignore}` | Exact path sets for plain, glob-mixed and UTF-8 BOM `.gitignore` files, hidden files, nested `.ignore` overrides, static `node_modules` exclusion, fuzzy filenames, `newest_first` mtime ordering, directory `search` continuation across pages, directory-path `search_content` `-32602` rejection and retired `search_directory` migration diagnostics. |
| Navigate, preview and edit safely | `edit.preview-conflict`, `edit.atomic-failures`, `edit.utf8-bom-crlf-batch`, `edit.line-ending-guards`, `edit.encoding-guards-and-roundtrip`, `workflow.navigate-preview-edit-verify` | Chained `get_overview` hash capture into `edit_content(expected_hash=...)`, zero-byte-change previews, stale hash refusals, atomic batch rollback, line-ending merge guards, read-only/decode refusal on non-BOM legacy encodings (`windows-1252` and BOM-less `UTF-16LE`), and byte-exact BOM round-trips (`UTF-8`, `UTF-16LE`, `UTF-16BE`, `UTF-7`). |
| Restore a specific version | `restore.path-isolation`, `restore.oldest-at-limit` | Server restart persistence, cross-file `backup_id` isolation on bracketed/spaced paths, undo/redo chains and eviction at the 10-backup retention limit. |

Keep host-coupled OS checks (live Windows file locks, NTFS alternate data streams, symlinks, historical `1.1.0` backup writers, low memory/walk caps and permissions), release archive verification, parser internals, exact wire-byte budget tests and benchmarks in their dedicated Rust and packaging test suites.

## Continuous integration

[Smokepod gate](../.github/workflows/smokepod.yml) runs on pull requests and pushes targeting `main`, and on manual dispatch. Each Linux (`ubuntu-24.04`) and Windows (`windows-2025`) x64 job builds `largefile-mcp --release --locked`, stages a single-link copy, records its SHA-256 before launch, runs the approved base `smoke/v2` contract, and runs the base companion directory verifier. When `smoke/` changes in a pull request, the proposed `candidate/smoke/v2` suite and `candidate/smoke/Cargo.toml` directory verifier also run separately.

The `Smokepod gate` collector verifies both Linux and Windows reports against the selected suite and target SHA-256 digests via `smokepod reports`, failing if any job, report, digest or directory check fails.

The check and collector step logs omit value previews. Open the job summary for a focused rerun command and escaped previews. The `report-linux` and `report-windows` artifacts contain the full JSON reports for the selected contract. If report validation fails, open `collection.json` in the `smokepod-collection` artifact for the errors. Keep secrets out of fixtures and output.

## Add a scenario

Choose a small fixture with deterministic outputs. Put portable file and multi-file tool workflows in `smoke/v2/suite.json` first; add checks to `smoke/src/main.rs` only when a scenario requires directory path arguments, `tools/list` schema inspection or unlisted tool calls. Preserve raw fixture bytes and strict LF (`\n`) line endings in `smoke/v2/suite.json`. Keep each case within Smokepod's 32-step and 10-second limits, run the full `check` command, and verify a deliberate mismatch against a temporary copy of `suite.json`.
