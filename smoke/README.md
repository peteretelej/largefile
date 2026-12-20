# Largefile black-box checks

Run the same customer workflows against an installed server or a new build. Choose the profile explicitly. Python 1.1 and native 2.0 use different tool names, arguments and response formats.

| Profile | Server | Search tools | Response in `content[0].text` |
| --- | --- | --- | --- |
| [v1](v1/suite.json) | Python 1.1 | `search_content`, `search_directory` | JSON text |
| [v2](v2/suite.json) | Native 2.0 | `search` with an explicit mode and one or more paths | Status fields and text |

## Run locally

Use Python 3.11 or later and the [Smokepod 1.4.0 release](https://github.com/peteretelej/smokepod/releases/tag/v1.4.0). Verify the download against the release checksums. Put the CLI on PATH or append `--smokepod PATH` to either command. The driver uses only the Python standard library. Run it from this checkout even if the server lives elsewhere.

```sh
python smoke/check.py v1 /path/to/installed/largefile-mcp
python smoke/check.py v2 /path/to/native/largefile-mcp
```

To check a Python checkout, run `uv sync --locked --dev` there and point v1 at `.venv/bin/largefile-mcp`. For native source, run `cargo build --release --locked --bin largefile-mcp` there and point v2 at `target/release/largefile-mcp`. Use the actual executable file. Resolve symbolic links first. Keep the Python installation in place while the launcher runs.

On Windows, give the full filename including the extension. For example, after syncing a Python checkout and placing the verified CLI in `build`, run the following command.

```powershell
.\.venv\Scripts\python.exe smoke/check.py v1 .\.venv\Scripts\largefile-mcp.exe --smokepod .\build\smokepod.exe
```

Cargo may hard-link the binary to its build cache. The driver stages a temporary copy for files with multiple links. It runs the file suite, checks that the executable digest stayed the same, and runs discovery and directory assertions even after a completed file mismatch. All must pass. Each stage uses disposable files. Use only trusted local executables. Smokepod does not provide an operating-system security sandbox.

## Reproduce a failure

For a direct Smokepod run, use an extracted executable or make a fresh copy of the Cargo output first. Use a case ID to narrow a failure. This skips other cases and the directory client. To inspect the full run, save the JSON report even on a mismatch. Use a new output path each time.

```sh
mkdir -p build
cp target/release/largefile-mcp build/largefile-mcp
smokepod check --suite smoke/v2 --target ./build/largefile-mcp --case edit.preview-conflict
smokepod check --suite smoke/v2 --target ./build/largefile-mcp --json --summary > report.json
python -I smoke/directories.py v2 ./build/largefile-mcp
```

Smokepod returns 0 on success, 1 on an observed mismatch, 2 for configuration errors and 3 for execution or evidence errors. The summary on standard error names the failing case, tool and step, counts the remaining unrun steps and compares file sizes when relevant. The JSON report on standard output includes previews and hashes. Keep the streams separate. A directory failure identifies the tool, inputs and observed path set.

## Coverage inventory

Each profile exercises every advertised Model Context Protocol (MCP) tool over standard input and output. The file suites perform ordered calls, inspect file bytes and test recovery across server restarts. The [companion client](directories.py) checks the exact discovery inventory, read and write annotations, and directory operations. Smokepod 1.4.0 only expands file references. An absolute directory containing staged files needs a separate client.

| Customer task | Checks | What a regression would change |
| --- | --- | --- |
| Inspect and navigate source | `navigation.changed-symbols`, both `navigation.grammars-*` cases | Changed ranges, symbol names, kinds, enclosing boundaries, nested depths, context fallback. Includes all 16 language and syntax samples from Python through Kotlin. |
| Read documentation | `navigation.markdown` | Headings inside fences, empty headings, parent sections, preamble, adjacent sections and blank lines. |
| Read a growing log | `read.log-ranges`, `read.invalid-recovery` | Line offsets and limits, head and tail, empty files, mixed newlines, literal patterns, hashes after writes, invalid inputs and a successful follow-up. Native also covers fast reads. |
| Identify encoding and resume | `read.encoding-and-hash`, v1 `read.token-limits`, v2 `read.unicode-continuation` and `navigation.continuation` | Binary detection, byte order marks, raw hashes, normalized text, clipped content, page boundaries and stale cursors. |
| Search text | `search.lines`, v1 `search.fuzzy`, v2 `search.invalid` and `search.resume` | Punctuation, case, regular expressions, inversion, context, result limits, counts, character columns, overlap handling, invalid arguments and cursor reuse after rotation. |
| Recover incomplete search results | v2 `search.interrupted` | A line over 256 KiB interrupts regex scanning. Check the earlier omitted hit, restart position, direct read and literal recovery. |
| List, find and search directories | `directories.py`, v2 `search.literal-braces.*` | Compare exact files for two ignore-rule variants. Exercise hidden files, nested overrides, zero matches after scanning, caps, depth, globs, fuzzy filenames and overlapping roots. |
| Apply an edit safely | `edit.*` | Preview changes no bytes, failed batches stay atomic, unrelated editor writes survive, native stale hashes fail, and BOM and CRLF bytes survive an edit and undo. Python also tests multiline fuzzy edits. |
| Restore a specific version | `restore.path-isolation`, `restore.oldest-at-limit` | Restart, select an older backup, reject another file's ID, undo a restore and verify eviction at the default retention limit. |

Keep host-specific checks for live Windows locks, named streams, symlinks, historical writers, low resource limits and permissions. Keep release staging, parser internals, exact wire-byte reconstruction and performance measurements in their specialized tests. A passing file suite alone proves none of those properties.

## Continuous integration

[Smokepod gate](../.github/workflows/smokepod.yml) runs on pull requests and pushes targeting `main`, and by manual dispatch. Each Linux and Windows x64 job installs a fresh Python wheel with locked runtime dependencies, or builds the native executable when the candidate contains `Cargo.toml`. It records the target hash before launch. For Python, the launcher depends on the environment and imported code, so the job also records the wheel hash.

The collector requires both platform reports for the chosen suite and both jobs to succeed. A failed directory check, missing report, wrong digest or partial selection fails the gate. Use **Smokepod gate** as the required status check in repository rules.

The check and collector step logs omit value previews. Open the job summary for a focused rerun command and escaped previews. The `report-linux` and `report-windows` artifacts contain the full JSON reports for the selected contract. If report validation fails, open `collection.json` in the `smokepod-collection` artifact for the errors. Keep secrets out of fixtures and output.

On pull requests, the base revision supplies the contract. If the suite changes, the proposed checks also run separately. Initial adoption has no base suite and emits a warning. Review changes to cases and workflow together, especially removals or relaxed assertions. This workflow uses read-only repository permissions and no checkout credentials. A pull request can still change its workflow, and the tested process shares a runner identity with the verifier. Stronger enforcement requires an independently controlled workflow and execution isolation.

## Add a scenario

Choose a small fixture with independently known answers. Add a named case to each applicable suite. Preserve the raw bytes of referenced fixtures and the LF line endings of the suite files. Check the relevant fields or anchored text and inspect changed files immediately, including error paths. Group calls that share a workflow within Smokepod's 32-step and 10-second case limits. Repeat the entire profile, then verify a deliberate mismatch in a private copy.
