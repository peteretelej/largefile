# Largefile 2.0 performance and parity

Largefile 2.0 completed its first verified read in **9.7 ms**, down from **1,011 ms** in 1.1.0. That saves about a second each time a client starts the server. For a client that keeps a connection open, the bigger gains came from outlining code, finding matching lines in logs and receiving smaller replies.

The trade-offs depend on the task. A search across 1,025 files returned the same nine hits with 86% fewer response bytes, but took 16.5% longer. Verifying the last line of a 1 GiB log took 3.50 seconds, up from 1.66 seconds.

[Timing and memory samples](benchmarks/windows-x64.csv) · [Benchmark client](../scripts/benchmark.py) · [How to repeat the timing tests](#how-to-repeat-the-timing-tests)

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
