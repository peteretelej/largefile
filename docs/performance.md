# Largefile 2.0 performance and parity

Largefile 2.0 completed its first verified read in **9.7 ms**, down from **1,011 ms** in 1.1.0. That saves about a second each time a client starts the server. For a client that keeps a connection open, the bigger gains came from outlining code, finding matching lines in logs and receiving smaller replies.

The trade-offs depend on the task. A search across 1,025 files returned the same nine hits with 86% fewer response bytes, but took 16.5% longer. Verifying the last line of a 1 GiB log took 3.50 seconds, up from 1.66 seconds.

[Timing and memory samples](benchmarks/windows-x64.csv) · [Benchmark client](../scripts/benchmark.py) · [How to repeat the timing tests](#how-to-repeat-the-timing-tests)

## Repeated declaration queries with a saved outline

A separate local trial measured the release-mode CLI on Windows 11 x64 (build 26300, Core i7-11700F, Rust 1.98.0). The file set contained two checked-in fixtures, `tests/test_data/rust/serde-derive.rs` (116,873 raw bytes) and `tests/test_data/typescript/vscode-extension.ts` (33,108 raw bytes). Both were parsed with the default extraction policy. The saved file occupied 14,206 bytes. The output budget was 1,100 bytes per complete response.

Each timed command started a fresh process with closed stdin. Timings include process creation, operation, output transfer and exit. OS filesystem caching was enabled, without eviction or an attempt to simulate cold caches. Five independent `--version` launches had a median duration of 31.4 ms. An initial preparation and inspection ran before eight rounds of three live/saved query pairs, alternating which query mode ran first between rounds. All pages were retrieved and each pair had identical rows and logical snapshot IDs.

| Operation | Calls per query | Live bytes | Saved bytes | Live median ms | Saved median ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Name `wrap` (1 declaration) | 1 | 914 | 934 | 87.1 | 24.4 |
| TypeScript line 58 (1 enclosing range) | 1 | 1,045 | 1,065 | 83.2 | 22.0 |
| Name `deserialize_in_place_body` (2 declarations) | 2 | 1,823 | 1,863 | 170.1 | 47.5 |

The first one-shot live `wrap` lookup took 105.0 ms, and the first saved lookup took 39.1 ms after preparation. The total across all eight rounds was:

| Work | Calls | Stdout bytes | Total elapsed ms |
| --- | ---: | ---: | ---: |
| Live lookups | 32 | 30,256 | 2,794.2 |
| Preparation | 1 | 425 | 129.9 |
| Saved inspection | 1 | 424 | 27.4 |
| Saved lookups | 32 | 30,896 | 791.4 |
| Preparation, inspection and saved lookups | 34 | 31,745 | 948.7 |

For these exact queries, sharing the saved file avoided repeated source decoding and parsing. It did slightly increase the response bytes and required two additional setup calls. The client received selected declaration rows and the saved file stayed on disk. Obtaining the complete overview of both fixtures returned 170 rows in 69 calls, totaling 70,339 stdout bytes and 3,929.5 ms. The 425-byte preparation receipt plus 424-byte inspection summary delivered compact setup evidence. Overview provides a different projection of syntax information. The setup comparison measures the volume of preparation replies.

A separate case-sensitive locations-only spelling search for `wrap` across the same two files returned 67 matching lines in 11 calls, 11,805 bytes and 437.8 ms. Text matches and declaration ranges answer different questions. These bytes count JSON stdout including newline, excluding requests, client transformations, and model tokenizer overhead. No network or model execution time was measured.

To repeat the trial, build the local binary with `cargo build --release --locked`, create the following manifest in a fresh temporary directory outside the checkout and set `LARGEFILE_MAX_OUTPUT_BYTES=1100` with `LARGEFILE_MAX_OUTPUT_TOKENS` unset.

```json
{"revision":"fixture-trial","files":["tests/test_data/rust/serde-derive.rs","tests/test_data/typescript/vscode-extension.ts"]}
```

Use the checkout as `--root`, the temporary manifest as `--manifest` and an unused temporary destination as `--out`. Time `cli index` and inspect the result with `cli info --file DEST --expect-id ID`. Repeat each query below with both `cli lookup --root ROOT --manifest MANIFEST` and `cli lookup --file DEST --expect-id ID`, appending the indicated arguments.

```text
--name wrap
--path tests/test_data/typescript/vscode-extension.ts --line 58
--name deserialize_in_place_body
```

Follow each continuation with the same query and output format, count complete stdout bytes and processes, and sum wall-clock durations from before process creation through exit. Compare the concatenated rows and the snapshot ID for each pair. For the separate setup and spelling comparisons, invoke `cli overview` for each exact path and `cli search --literal wrap PATH1 PATH2 --case-sensitive --locations-only`, following their continuations as well. Use the same executable and budget throughout.

This is a small fixture trial on one host. Query scope, cache state, storage, source sizes and parser behavior influence timing and payloads. Saved inspection and lookup read and validate the stored stream on each invocation, so larger sets may cost more. Measure other workloads separately.

## Starting and navigating

The tables show elapsed milliseconds over 24 pairs of Windows x64 sessions. Each pair ran both servers. The final column counts pairs in which 2.0.0 finished sooner. The 95th percentile (p95) shows slower observations.

| Task | 1.1.0 median | 2.0.0 median | 1.1.0 p95 | 2.0.0 p95 | 2.0.0 faster |
| --- | ---: | ---: | ---: | ---: | ---: |
| Launch through first checked read | 1010.98 | 9.67 | 1278.07 | 12.08 | 24/24 |
| Repeat the two-line read | 1.24 | 0.68 | 1.80 | 0.76 | 24/24 |
| Outline 32 Python functions | 8.90 | 1.46 | 10.07 | 1.67 | 24/24 |
| Read the function around line 53 | 1.78 | 1.17 | 2.44 | 1.48 | 23/24 |

The first native launch was also the slowest at 148.8 ms. The fastest Python launch took 928.2 ms. Both are in the data. Repeating the same read on a live connection saved about half a millisecond.

## Searching and editing

| Task | 1.1.0 median | 2.0.0 median | 1.1.0 p95 | 2.0.0 p95 | 2.0.0 faster |
| --- | ---: | ---: | ---: | ---: | ---: |
| Find eight lines containing `WARN` in 8 MiB | 75.29 | 31.29 | 128.35 | 38.96 | 24/24 |
| Find four lines containing `Ωmega` in 8 MiB | 69.86 | 28.27 | 90.55 | 40.19 | 24/24 |
| Count 65,536 matching lines in 8 MiB | 92.77 | 37.43 | 122.38 | 50.01 | 24/24 |
| Count an absent literal in 8 MiB | 39.54 | 34.62 | 55.88 | 45.32 | 18/24 |
| Count an absent literal in 128 MiB | 533.79 | 537.66 | 656.99 | 621.29 | 14/24 |
| Search three roots by regex, 1,025 files | 389.26 | 453.50 | 709.61 | 601.41 | 4/24 |
| Preview one exact replacement | 1.70 | 0.88 | 2.81 | 1.16 | 24/24 |
| Apply the replacement with backup | 7.19 | 9.72 | 10.01 | 11.43 | 3/24 |
| Restore by backup ID | 9.04 | 9.42 | 11.44 | 10.75 | 9/24 |

Median times for sparse, Unicode and dense searches fell by more than half. Searching the larger log for an absent literal took roughly the same time. Preview got faster, while writing the file and saving a backup took another 2.5 ms at the median.

### How much data reaches the client

| Median response size in bytes | 1.1.0 | 2.0.0 |
| --- | ---: | ---: |
| Tool discovery | 15,557 | 7,289 |
| Outline | 5,720 | 1,467 |
| Eight sparse results | 3,500 | 1,364 |
| Dense count | 254 | 287 |
| Three-root search | 4,280 | 592 |
| All matched tool calls in a main session | 20,781 | 7,724 |

The three-root query needed three calls in 1.1.0 and one in 2.0.0. Across matched tasks, the client made 17 calls and 15 calls respectively and received 63% fewer bytes. Each size includes the JSON-RPC response and newline. The total excludes initialization, discovery, long-line recovery and the additional fast tail. Request bytes, client-side formatting and model token counts were outside this measurement.

## Reading the end of a log

Default tail reads verify the whole file. Both versions returned the same final line, line number and raw hash for each fixture.

| Task | 1.1.0 median | 2.0.0 median | 1.1.0 p95 | 2.0.0 p95 | 2.0.0 faster |
| --- | ---: | ---: | ---: | ---: | ---: |
| 4,500,001 short lines, 54,000,010 bytes | 540.72 | 182.46 | 735.88 | 222.88 | 24/24 |
| 128 MiB of 128-byte lines plus an 11-byte final line | 294.70 | 415.57 | 617.48 | 481.42 | 3/24 |

The separate 1 GiB file contained 1,048,576 lines of 1 KiB each. All four verified reads took longer on 2.0.0. With four pairs, the table gives ranges instead of percentiles.

| 1 GiB final line, verified | Median | Range |
| --- | ---: | ---: |
| Python 1.1.0 | 1.662 s | 1.543 to 2.104 s |
| Rust 2.0.0 | 3.501 s | 3.277 to 3.872 s |

File size, line width and line count varied together. These tests cannot isolate which factor explains the reversal.

For a quick look at a growing log, [`read_content` with `fast=true`](API.md#read_content) checks only the window it returns. It omits the whole-file hash and total line count. The 2.0.0 median was 0.76 ms on the 128 MiB fixture and 0.88 ms on the 1 GiB fixture. One of the four 1 GiB window reads took 80 ms. These requests ran immediately after a verified read on the same file. Use the default mode when you need a hash for an edit.

## Memory during a scan

A separate eight-pair run measured peak committed memory across the server process tree. Each row is the median cumulative peak so far, in MiB.

| After completing | 1.1.0 | 2.0.0 |
| --- | ---: | ---: |
| Launch, discovery and first checked read | 46.50 | 1.34 |
| Verified tail of the 128 MiB log | 46.51 | 1.37 |
| Count an absent literal in that log | 563.26 | 1.71 |

The last scan took about the same time on both servers despite the difference in memory. The probe assigned each launcher to a new Windows Job Object, read `PeakJobMemoryUsed` after each operation and checked the job's process count after exit. The reference launcher and interpreter accounted for three processes and the native executable for one. This measures commit charge. Resident memory, shared pages, filesystem cache and the client have different accounting. The probe ran separately from the timing client.

## What parity means here

The client checks each result against the same expected answer. The two versions have different tools and response formats. This study measures the tasks they share and calls out differences that change what a client can recover.

- **Navigation.** The two-line read must return the exact text on lines 52 and 53. The outline must identify all 32 functions and their bounds. The enclosing read must return the expected function. All three carry the raw SHA-256.
- **Search.** An 8 MiB log has eight sparse hits and four lines with `Ωmega`. The client checks the line numbers and full matching text. Each of the 65,536 lines contains `unit=` twice. The expected count is 65,536 matching lines. The absent literal must return zero on both the 8 MiB and 128 MiB inputs. Across two directories and one file, a regex must locate the same nine matching lines in 1,025 files.
- **Edits.** Preview must leave the file unchanged. Apply must produce the expected bytes. Restore by explicit backup ID must recover the exact original, including UTF-8 accents and CRLF endings.
- **Tails.** Each verified read checks the last line, its absolute line number, total lines and the hash of the entire file. The fast mode has a separate check for the returned text and the absence of a global hash and line count.

A separate long-line case exposed a difference in capability. Version 1.1.0 returned a clipped prefix without a next offset. The 2.0.0 client reconstructed all 32,004 bytes of the UTF-8 line, including the final `END` marker, in five calls. Each native reply stayed within 8,000 serialized bytes. Comparing the prefix with the full line as a speedup would be misleading.

## Test conditions

These are local measurements on a single Windows 11 Pro x64 host (build 26300, Core i7-11700F, 8 cores, 16 logical processors, 64 GiB RAM). The client and Python server used CPython 3.11.14. The Python MCP library was 1.30.0. The native executable was built with Rust 1.98.0 in release mode for `x86_64-pc-windows-msvc`.

Each pair started both servers in succession with identical input files and separate backup directories. Python ran first on odd pairs and Rust on even pairs. The operating system file cache stayed enabled. Within a session, the client issued tasks in a fixed order. Every observation is included. The main run covered 48 launches and 1,032 checked replies. The separate 1 GiB run covered eight launches and 28 checked replies.

The launch timer starts before process creation and stops after initialization, discovery and validation of the first read. Other timings begin with the request write and end at the response newline, before parsing. Multi-call tasks sum round trips within each session. The three-root query summed the two directory searches and one file search in 1.1.0.

Installation, package resolution, model inference and client decisions fall outside these timings. Fresh processes measure the cost paid when connecting. A client that keeps the server open pays that cost once. The reported p95 is the 23rd sorted observation of 24. With this sample size it describes variation in this run, with limited predictive value for the next machine.

The client sets a 60-second timeout per request. The stress run sets `LARGEFILE_SEARCH_TIMEOUT=30` so the native verified tail can complete on a slower machine. The 1.1.0 server uses this setting only for searches.

## How to repeat the timing tests

Use the [build prerequisites](CONTRIBUTING.md#build-and-test), Python 3.11 or later and the [benchmark client](../scripts/benchmark.py). These PowerShell commands create an isolated reference installation. Use a fresh output filename for each run. The stress run needs space for a 1 GiB temporary file.

```powershell
uv venv --python 3.11 .venv-v1
uv pip install --python .venv-v1/Scripts/python.exe "largefile==1.1.0"
cargo build --release --locked
$old = ".venv-v1/Scripts/largefile-mcp.exe"
$new = "target/release/largefile-mcp.exe"
.venv-v1/Scripts/python.exe scripts/benchmark.py $old $new --pairs 24 --output main.json
.venv-v1/Scripts/python.exe scripts/benchmark.py $old $new --stress --pairs 4 --output stress.json
```

The local 1.1.0 build matched the [published wheel](https://pypi.org/project/largefile/1.1.0/#files) byte for byte across all 14 Python source modules and the entry point. Dependency declarations matched too. The package description differed. The Python server reports its MCP library version during initialization, so the benchmark checks the installed package version separately. Compare the resolved dependency versions in your JSON when interpreting differences.

The JSON stores executable and fixture hashes, installed reference packages, per-call timings, response sizes and summaries. The [per-session measurements](benchmarks/windows-x64.csv) include both timing runs and the separate memory experiment. `order` gives the starting position within the pair. Columns ending in `_ns` are nanoseconds. Byte counts cover responses or, for `peak_` columns, cumulative memory commitment. Blank fields indicate tasks outside that session.
