# Largefile command-line interface

Run `largefile-mcp cli COMMAND` to execute one command locally and exit. Run `largefile-mcp` without arguments to start the MCP server. Use `--version`, `--help`, `cli --help` or `cli COMMAND --help` for human-facing discovery.

## Discovery

```bash
largefile-mcp cli info
```

```json
{"response_version":1,"command":"info","result":{"package_version":"2.2.0","commands":["info","read","list","find","search","overview","enclosing","edit","revert","lookup","index"],"readable_snapshot_formats":[2],"writable_snapshot_formats":[2],"extractor_compatibility":"outline-4","compatible_extractors":["outline-4"],"extractor_policy":{"extractor_compatibility":"outline-4","path_convention":"windows","tree_sitter":true,"max_syntax_bytes":2097152,"max_symbols":50000,"file_timeout_seconds":5},"explicit_encoding":{"legacy_decoder":"encoding_rs","flag":"--encoding","commands":["read","overview","enclosing","search"],"search_scope":"single_file","manifest_field":"encodings","manifest_commands":["lookup","index"]}}}
```

`response_version` is an integer identifying the machine-readable response contract. `package_version` is the native application's version string. Check the list of supported command names and the response version before depending on a command's JSON. `extractor_compatibility` identifies the extraction semantics and `extractor_policy` reports the effective local settings. Snapshot storage format numbers and compatible extractor identifiers describe what saved data can be written and read independently of the current live settings. `explicit_encoding` advertises explicit source encoding support: the single-file CLI `flag` (`--encoding`), supported `commands` (`read`, `overview`, `enclosing`, `search`), `search_scope` (`single_file`), and the optional manifest `manifest_field` (`encodings`) accepted by `manifest_commands` (`lookup`, `index`).

The `outline-4` extractor and storage format 2 record per-member encoding provenance (`encoding_source` and `encoding_warning`) in member identity and `snapshot_id`. The extractor now counts LF boundaries for source locations. Rebuild earlier snapshots, including `outline-3` files, from the original sources. Restart requests without old continuation tokens.

## Look up declarations in a named file set

Create `files.json` as a JSON object with required `revision` and `files` fields and an optional `encodings` field. Supply a nonempty string for `revision` and an array of exact root-relative UTF-8 paths for `files`. When present, `encodings` is a JSON object mapping exact root-relative member keys from `files` to explicit encoding labels (see [Explicit source encodings](#explicit-source-encodings)). Both `lookup` and `index` reject duplicate top-level or member keys, unknown or out-of-set encoding keys, invalid encoding labels, non-object `encodings`, and positional arrays; manifest validation fails with exit 1 and leaves `--out` uncreated. The following example uses a copy of the TypeScript test fixture.

```json
{"revision":"example","files":["fixture.ts"]}
```

To declare encodings for specific members of a mixed-encoding set while leaving others on automatic detection, include `encodings`:

```json
{"revision":"example","files":["fixture.ts","legacy.rs"],"encodings":{"legacy.rs":"shift_jis"}}
```

```bash
largefile-mcp cli lookup --root . --manifest files.json --name wrap
largefile-mcp cli lookup --root . --manifest files.json --name wrap --path fixture.ts
largefile-mcp cli lookup --root . --manifest files.json --path fixture.ts --line 52
```

The first command on a Windows checkout with the default extraction settings returns:

```json
{"response_version":1,"command":"lookup","result":{"continuation":null,"delivery":"complete","match_status":"matched","observed_matches":1,"omission_counts":{},"omitted":0,"parsed":1,"path":null,"path_identity":null,"path_omission":null,"path_status":null,"policy":{"extractor_compatibility":"outline-4","file_timeout_seconds":5,"max_symbols":50000,"max_syntax_bytes":2097152,"path_convention":"windows","tree_sitter":true},"requested":1,"revision":"example","scope":"complete","shown":1,"snapshot_id":"f4731f0ecc1b1f377ca7663ae4fe3515a083868d923d98bc7216c9bace9b31f6","total_matches":1,"rows":[{"content_hash":"7ac2fede97b1a6a41770b20dbf6ce8c297c862a632b80544130678b741a75012","encoding":"UTF-8","encoding_source":"detected","encoding_warning":null,"first":45,"kind":"function","last":56,"name":"wrap","parent":{"first":39,"kind":"anonymous","last":60,"name":null},"path":"fixture.ts","raw_size":33108,"total_lines":611}]}}
```

For a second example, include a missing member and query an absent declaration.

```json
{"revision":"example","files":["fixture.ts","missing.rs"]}
```

```bash
largefile-mcp cli lookup --root . --manifest files.json --name missing
```

```json
{"response_version":1,"command":"lookup","result":{"continuation":null,"delivery":"complete","match_status":"unknown","observed_matches":0,"omission_counts":{"missing":1},"omitted":1,"parsed":1,"path":null,"path_identity":null,"path_omission":null,"path_status":null,"policy":{"extractor_compatibility":"outline-4","file_timeout_seconds":5,"max_symbols":50000,"max_syntax_bytes":2097152,"path_convention":"windows","tree_sitter":true},"requested":2,"revision":"example","scope":"incomplete","shown":0,"snapshot_id":"c7f7ce9f3245c2da05fef9565f2650dba59071b634d471a3a0c3c77171f4536c","total_matches":null,"rows":[]}}
```

- Supply either an exact case-sensitive `--name` with an optional `--path`, or `--path` and a positive `--line`. Named declarations include prototypes. Line selection returns the innermost containing definition or Markdown section using source order for competing siblings. Every result includes the immediate parent when present, including anonymous parents.
- The manifest can have an empty file array. Member keys use forward slashes, with no empty, dot or parent components, drive prefixes or absolute paths. On Windows keys also reject backslashes and native filename aliases such as trailing dots, alternate data streams and device names. POSIX internal backslashes are literal filename characters. Duplicate keys and opened physical aliases fail the operation. Paths are sorted by exact UTF-8 bytes, followed by source order within each file.
- The root is a stable directory supplied by the caller. Explicit hidden and ignored files are eligible. On Unix, a readable file can be named through directories with search permission alone. Links, reparse points, nonregular entries and inaccessible or unparseable files are omitted. Per-member decode failures or conflicting BOMs under a declared encoding record `undecodable` omissions, and binary magic signatures record `binary` omissions. The revision is a caller label. Source files are observed sequentially, without verifying a repository pin or producing an atomic view of concurrent writes.
- A verified result uses raw byte size and SHA-256, decoded encoding, `encoding_source`, `encoding_warning`, and one-based inclusive lines. LF ends a line, CRLF displays as LF and lone CR stays in the line. An unterminated final line counts, while an empty file has zero lines. With a path query, `path_status` reports parsed, omitted or out_of_set. `path_identity` contains the verified identity when available, and `path_omission` reports the specific omission. A line beyond the last line in a parsed file fails the operation.
- The scope is complete only when every member was parsed, including recognized empty syntax. Examine `omitted` and `omission_counts` even when delivery is complete. A zero-match result with incomplete scope and no selected path is unknown. If a queried member has an inferred encoding, lookup reports `scope=incomplete` and `encoding_warning=inferred-read-only`. A miss has `match_status=unknown`. Supply its encoding in the manifest and rebuild saved outlines to verify. An omitted or out-of-set path has unavailable evidence.
- Each live invocation recomputes source-set identity from the revision, sorted keys, verified metadata (including decoded encoding, `encoding_source` and `encoding_warning`), semantic outcomes and exact syntax facts using the recorded policy. Changes to line normalization, decoder, declared encoding, grammar, extraction or effective limits require compatible policy or a new extraction compatibility identifier. Changes to output format or budget do not change `snapshot_id`.
- For clipped results, repeat the query and output format with the unchanged `--continuation`. Each live page re-observes the set and verifies the cursor against `snapshot_id`. If one complete row cannot fit, raise the byte budget. `--text` renders status followed by JSON rows.

Before relying on a result on any page, compare its `content_hash` with a verified read of its exact path and requested range. For the first example:

```bash
largefile-mcp cli read fixture.ts --offset 45 --limit 12
largefile-mcp cli search --literal wrap fixture.ts --case-sensitive --locations-only
```

The spelling search answers where text matches occur. Declaration lookup identifies recognized syntax ranges and parent relationships. Neither resolves references.

## Save and reopen declaration facts

Use a caller-owned destination directory with appropriate permissions. The saved file contains source metadata, including exact paths and declaration names. The format is private to Largefile. A content hash detects accidental corruption of trusted local data and does not authenticate its producer.

The following example uses Git Bash from the checkout and a fresh temporary directory. The revision label in the manifest is caller supplied. Substitute the actual revision label for your own source set and keep the source stable during preparation.

```bash
workdir=$(mktemp -d)
cp tests/test_data/typescript/vscode-extension.ts "$workdir/fixture.ts"
printf '%s\n' '{"revision":"example","files":["fixture.ts","missing.rs"]}' > "$workdir/files.json"
largefile-mcp cli info
largefile-mcp cli index --root "$workdir" --manifest "$workdir/files.json" --out "$workdir/outline" > "$workdir/receipt.json"
id=$(python -c 'import json,sys; print(json.load(open(sys.argv[1],encoding="utf-8"))["result"]["snapshot_id"])' "$workdir/receipt.json")
largefile-mcp cli info --file "$workdir/outline" --expect-id "$id"
largefile-mcp cli info --file "$workdir/outline" --expect-id "$id" --omissions
largefile-mcp cli lookup --file "$workdir/outline" --expect-id "$id" --name wrap
largefile-mcp cli lookup --file "$workdir/outline" --expect-id "$id" --path fixture.ts --line 58
largefile-mcp cli read "$workdir/fixture.ts" --offset 45 --limit 12
```

For the Windows fixture and policy in the preceding live example, the preparation command returns the following receipt.

```json
{"response_version":1,"command":"index","result":{"omission_counts":{"missing":1},"omitted":1,"parsed":1,"policy":{"extractor_compatibility":"outline-4","file_timeout_seconds":5,"max_symbols":50000,"max_syntax_bytes":2097152,"path_convention":"windows","tree_sitter":true},"requested":2,"revision":"example","scope":"incomplete","snapshot_format":2,"snapshot_id":"c7f7ce9f3245c2da05fef9565f2650dba59071b634d471a3a0c3c77171f4536c"}}
```

Inspection returns the same summary with command `info`. With `--omissions`, it also returns `rows` containing `{"path":"missing.rs","reason":"missing"}`, along with `shown`, `delivery`, and `continuation`. If delivery is clipped, pass the token to the same inspection command and preserve the format.

Saved lookup returns the same result fields as live lookup, plus `snapshot_format`. The producer's path convention applies to `--path`, even for an empty snapshot. An invalid query path is a usage error (exit 2). A damaged snapshot is an operational failure (exit 1). Here is the result for the saved name query.

```json
{"response_version":1,"command":"lookup","result":{"continuation":null,"delivery":"complete","match_status":"matched","observed_matches":1,"omission_counts":{"missing":1},"omitted":1,"parsed":1,"path":null,"path_identity":null,"path_omission":null,"path_status":null,"policy":{"extractor_compatibility":"outline-4","file_timeout_seconds":5,"max_symbols":50000,"max_syntax_bytes":2097152,"path_convention":"windows","tree_sitter":true},"requested":2,"revision":"example","scope":"incomplete","shown":1,"snapshot_format":2,"snapshot_id":"c7f7ce9f3245c2da05fef9565f2650dba59071b634d471a3a0c3c77171f4536c","total_matches":null,"rows":[{"content_hash":"7ac2fede97b1a6a41770b20dbf6ce8c297c862a632b80544130678b741a75012","encoding":"UTF-8","encoding_source":"detected","encoding_warning":null,"first":45,"kind":"function","last":56,"name":"wrap","parent":{"first":39,"kind":"anonymous","last":60,"name":null},"path":"fixture.ts","raw_size":33108,"total_lines":611}]}}
```

The line query for line 58 selects the enclosing anonymous range 39-60. After preparation exits, both queries and inspection depend only on the saved file. Pass the received ID on every invocation. Saved lookup and omission continuations are separate from each other and from live lookup, and bind the query, response version, storage format, output format, snapshot ID and position.

Inspect and lookup validate the entire saved file, including its integrity and logical identity, before returning any results. Each page uses recorded producer settings, even if the reader's parser is disabled. Invalid data, incompatible extraction or storage, an unexpected ID, or a changed cursor fails. A complete file may record incomplete source coverage. A storage record over 64 MiB fails explicitly. Use a smaller or different named set if preparation exceeds your environment's resources.

`index` rejects an occupied destination, including a dangling link, before scanning the source set. It writes and verifies a sibling temporary file, reserves room for the receipt and publishes without replacing an existing destination. A failure to deliver the receipt can occur after publication. Inspect the destination before retrying. Filesystem durability depends on the host. Interruption may leave an unfinished temporary file, which must pass the complete validation to be used.

To rely on historical ranges for live source, compare the recorded raw SHA-256 with the hash on **every** verified read page for that exact path. Reject a mismatch even if lines look unchanged. Equal file bytes at two revisions alone do not establish an identical set, producer policy, extraction semantics or pin. Prepare explicitly at a fresh destination for a new snapshot. Retain existing files when downgrading and use a compatible reader or rebuild from the intended source set.

### Adoption check for a released launcher

Before relying on this interface in another workflow, verify the exact authorized release's platform package digest against its recorded release checksums and provenance. Run the actual pinned consumer launcher with stdin closed and a timeout. Require exit zero and parseable `cli info` with compatible response version, commands, format numbers and extractor identifiers. Run preparation on a known fixture, let the producer exit, then inspect and query the file in distinct consumer processes using the receipt ID. Reject silence, a timeout, an incompatible response, or an older launcher even if its version string looks plausible. The local CLI contract alone cannot establish that a published launcher has it.

## Read text

```bash
largefile-mcp cli read src/main.rs --offset 45 --limit 12
largefile-mcp cli read src/main.rs --pattern 'fn main' --limit 10
largefile-mcp cli read src/main.rs --mode semantic --pattern 'fn main'
largefile-mcp cli read legacy.txt --encoding shift_jis --limit 20
largefile-mcp cli read application.log --mode tail --limit 50 --fast --text
```

`PATH` can be absolute or relative to the invocation directory. Quote paths with spaces in your shell. Place options before `--` and the operand after it if the path starts with a dash. Literal tildes have no special meaning to the CLI.

| Option | Effect |
| --- | --- |
| `--encoding NAME` | Strict explicit source encoding with no automatic fallback (see [Explicit source encodings](#explicit-source-encodings)) |
| `--offset N` | Positive one-based line number (default 1) |
| `--limit N` | Positive maximum lines (default 100) |
| `--mode lines` | Default, read from the offset or a literal match |
| `--mode head` / `--mode tail` | First or last lines, ignoring offset |
| `--mode semantic` | Definition or Markdown section enclosing a line or literal match, or a centered window of up to 21 lines. Ignores limit |
| `--pattern TEXT` | Nonempty, case-sensitive single-line literal in lines or semantic mode. Overrides offset. Lines mode includes up to five lead-in lines within the limit |
| `--fast` | Only in head or tail mode. Limits verification to a local window and observed end. Rejects stateful `ISO-2022-JP` in tail mode |
| `--continuation TOKEN` | Repeat the same command, encoding and output format, resuming the normalized text slice |
| `--text` | Human-readable status and body instead of JSON |

For example, reading a single line of the TypeScript test fixture from a Windows checkout with CRLF line endings:

```bash
largefile-mcp cli read tests/test_data/typescript/vscode-extension.ts --offset 45 --limit 1
```

```json
{"response_version":1,"command":"read","result":{"encoding":"UTF-8","encoding_source":"detected","encoding_warning":null,"scope":"complete","content_hash":"7ac2fede97b1a6a41770b20dbf6ce8c297c862a632b80544130678b741a75012","total_lines":611,"observed_end":33108,"validation":"verified","match_line":null,"offset_ignored":false,"span":[45,45],"mode":"lines","enclosing_symbol":null,"fallback":null,"slice":"complete","delivery":"complete","start_line":45,"end_line":45,"next_byte":null,"continuation":null,"text":"\t\t\tfunction wrap(symbol: languages.DocumentSymbol): types.SymbolInformationAndDocumentSymbol {\n"}}
```

The actual raw hash and size depend on the checkout's bytes. The read response includes these fields:

| Field | Type and interpretation |
| --- | --- |
| `scope` | `complete` for a verified scan, `window` for a fast read |
| `encoding`, `encoding_source`, `encoding_warning` | Canonical encoding name, provenance (`declared`, `bom`, `detected` or `inferred`), and optional `inferred-read-only` warning |
| `content_hash`, `total_lines` | Hex SHA-256 of the entire raw file and integer line count, or null for fast reads |
| `observed_end`, `validation` | Raw observed byte length and `verified` or `local-only`. Fast validation can miss distant changes |
| `mode`, `enclosing_symbol`, `fallback` | Effective mode string (including `context_window`), optional symbol name and optional fallback reason |
| `match_line`, `offset_ignored` | Optional integer literal match line and boolean indicating offset precedence |
| `span` | Two inclusive one-based line numbers for the selected slice, or null for fast or empty slices |
| `start_line`, `end_line` | Inclusive line numbers of delivered text, or null without verified absolute numbering or delivered text |
| `slice`, `delivery` | `complete`/`incomplete` for the selected text and `complete`/`clipped` for actual delivery |
| `next_byte`, `continuation` | Next normalized UTF-8 byte position and opaque resume token, or null after complete delivery |
| `text` | LF-normalized string, which may end inside a long line on a clipped page |

LF ends a line. CRLF displays as LF. A lone CR remains part of the line and counts as one character in search columns. An unterminated final line counts once and a terminal newline does not create a fictitious extra line.

## Explicit source encodings

The [source line and encoding rules](API.md#source-lines-and-encodings) apply to both interfaces. A declaration selects a decoder. A matching raw hash proves byte identity but cannot establish which text the producer intended.

The CLI reports `explicit_encoding.legacy_decoder=encoding_rs`. Other runtimes can use different mappings for the same label. Cross-runtime equivalence is unsupported for legacy labels alone. For example, Largefile accepts `cp932` as a selection of the same native `Shift_JIS` mapping as `shift_jis`. This does not establish that the input uses CP932. The following values are hexadecimal bytes.

| Declaration | Bytes | Largefile result | Python strict decoder |
| --- | --- | --- | --- |
| `shift_jis` | 81 60 | U+FF5E | U+301C |
| `shift_jis` | 87 40 | U+2460 | error |
| `cp932` | 81 60 and 87 40 | U+FF5E and U+2460 | U+FF5E and U+2460 |
| `windows-1252` | 80 | U+20AC | U+20AC |
| `windows-1252` | 81 | U+0081 | error |
| `gbk` | 80 | U+20AC | error |

Read-only CLI commands accept an explicit source encoding via `--encoding NAME` (`read`, `overview`, `enclosing`, single-file `search`) or per-member manifest `encodings` (`lookup`, `index`). Explicit encodings bypass automatic detection and fallback while keeping raw byte size and raw SHA-256 unchanged.

- **Accepted labels:** ASCII case-insensitive canonical names and aliases for the native decoders, including `utf-8`/`utf8`, `windows-1252`/`cp1252`/`x-cp1252`, `shift_jis`/`shift-jis`/`sjis`/`cp932`/`ms932`/`windows-31j`/`x-sjis`/`ms_kanji`/`csshiftjis`, `utf-16le`, `utf-16be`, `utf-32le`, `utf-32be`, `utf-7`, and other genuine `encoding_rs` codecs.
- **Fail-closed rejections:** Unknown names, empty or whitespace/control-padded labels, deceptive WHATWG aliases (`ascii`, `latin1`, `iso-8859-1`, `iso-8859-9`, `latin5`, `iso-8859-11`, `tis-620`, bare `utf-16`, `ucs-2`, `unicode`, `utf-32`), and dummy or private-use codecs (`replacement`, `x-user-defined`) are usage errors (exit 2 on CLI flags; exit 1 during manifest validation). Binary magic signatures, conflicting BOMs, and invalid or incomplete byte sequences fail closed without emitting replacement characters (exit 1 on single-file commands; `binary` or `undecodable` omissions in manifests). A matching BOM is stripped from decoded text while keeping the raw byte length and raw SHA-256 intact.
- **Provenance (`encoding_source`) and warnings (`encoding_warning`):** `encoding_source` is `declared` when supplied via `--encoding` or manifest `encodings` (`encoding_warning: null`), `bom` when selected from an automatic BOM (`encoding_warning: null`), `detected` for automatic UTF-8 (`encoding_warning: null`) or heuristic charset detection (`encoding_warning: "inferred-read-only"`), `inferred` for automatic `windows-1252` fallback (`encoding_warning: "inferred-read-only"`), or `null` on automatic binary-sample `overview` responses.
- **Command boundaries:** `read --mode tail --fast` rejects stateful `ISO-2022-JP` (exit 2). `search --encoding` accepts a single regular file only (multi-path operands exit 2; directories exit 1). `overview --encoding` fails closed instead of returning a binary sample. `edit` and `revert` do not accept `--encoding` and keep inferred files read-only. Continuations bind declared encoding and provenance; changing encoding or switching between declared and automatic decoding invalidates the cursor.

## Navigate source

```bash
largefile-mcp cli overview tests/test_data/typescript/vscode-extension.ts --changed-lines '[[45,56,"modified"]]'
largefile-mcp cli enclosing tests/test_data/typescript/vscode-extension.ts --line 52
largefile-mcp cli enclosing tests/test_data/typescript/vscode-extension.ts --line 52 --depth 2
```

`overview` takes a file and accepts `--encoding NAME` and `--changed-lines JSON`, an array of ordered, positive, inclusive ranges such as `[[5,9],[14,14,"added"]]`. The optional kind is `added`, `modified` (default) or `removed`. It returns metadata and source-ordered `rows`. Each row has `index` (zero-based index within the entire outline), `kind`, `name` (full exact selected source spelling or null), `label` (short display label), `first` and `last` (one-based inclusive line numbers), `parent` (immediate enclosing row index or null), and `change` (marked kind or null).

The result includes `scope`, `validation`, `content_hash` (raw byte SHA-256), `encoding`, `encoding_source`, `encoding_warning`, `file_size` in bytes, `total_lines`, `max_length` and `threshold` in characters, `has_long_lines`, `long_lines`, `search_hints`, `symbols` and `changed_symbols` (including anonymous containers). A binary sample has `scope=sample`, a `binary_hint`, and null hash, `encoding_source`, encoding warning and line counts. Passing `--encoding` to `overview` fails closed on binary signatures, conflicting BOMs and decode errors rather than returning a binary sample.

`outline_status=ok` identifies recognized syntax or Markdown headings. `unsupported_language` and `parse_failed` include a `fallback` reason such as `unsupported_language`, `disabled`, `syntax_error`, `size_limit` or `symbol_limit` when text fallback was used. Fallback rows have kind `text`, no names, and only cover the reported `fallback_line_limit`. Imports, anonymous and synthetic containers also lack lookup names. Prototypes retain their own kind and name and are excluded from enclosure. A C or C++ declaration such as `int first(void), (*callback)(void), second(void);` yields `first` and `second` in source order with the same declaration span. The function pointer variable is excluded. Syntactic declaration names and literal text matches are source facts. Neither establishes resolved references.

`enclosing` accepts `--encoding NAME`, a positive `--line N`, `--depth N` (default 1, enclosing parent depth) and `--context-lines N` (default 40 for fallback). It returns the same fields as `read`, with command `enclosing`. In the TypeScript fixture above, line 52 selects `function wrap()` at span `[45,56]`; depth 2 selects span `[39,60]`. Line 58 also selects `[39,60]`. A context window has `mode=context_window` and a fallback reason. `read --mode semantic` retains its independent 21-line fallback.

Both commands accept `--continuation TOKEN` and `--text`. The CLI measures the actual serialized response. Overview delivers whole rows and continues with the first undelivered index; a row that cannot fit requires an increased budget. Enclosing resumes normalized text at the returned UTF-8 byte position, which may fall within a line. Repeat all selection arguments, any `--encoding` and the same output format. Changed source, changed encoding or provenance, or changed selection invalidates the continuation.

## Discover files

```bash
largefile-mcp cli list src --max-depth 2
largefile-mcp cli find src --pattern '*.rs' --max-results 20
largefile-mcp cli find src --pattern 'config.r' --fuzzy --text
```

`list` accepts `--max-depth N` (default 1) and `--max-entries N` (1 to 1000, configured default 200). `find` requires `--pattern GLOB`, accepts `--fuzzy`, `--max-depth N` (default recursive) and `--max-results N` (1 to 500, configured default 100). Each takes one relative or absolute directory. Both use the same [selection rules](API.md#directory-selection) as MCP, including `--include-hidden` and `--respect-gitignore true|false`, inherited and nested ignore rules, static exclusions and link policy. Directory discovery has no search deadline.

The `rows` contain `path`, `type` (`dir`, `file` or `link`), `size_bytes`, `child_count` and `modified_unix_ns` (nanoseconds since the Unix epoch). Unknown or inapplicable metadata is null. List paths are relative to the selected directory and find paths are absolute. Paths retain native separators and JSON escaping. List uses directory-first traversal. Complete find results use `order=newest_first` and partial find results use `order=traversal`. `total_matches` or `observed_matches` count matching files for find. A directory cap or access issue can leave `scope=incomplete`, while a delivery cap can leave `delivery=clipped` even on a complete scan. For either, narrow the directory or pattern and inspect `report.unchecked` when present. Neither command has a continuation.

## Search text

```bash
largefile-mcp cli search --literal wrap tests/test_data/typescript/vscode-extension.ts --locations-only
largefile-mcp cli search --regex 'fn [a-z_]+' src tests --include-pattern '*.rs' --context-lines 1
largefile-mcp cli search --literal TODO src --count-only
```

Supply one of `--literal PATTERN` and `--regex PATTERN` with one or more ordered path operands. Options are `--encoding NAME`, `--case-sensitive`, `--invert`, `--include-pattern GLOB`, `--context-lines N` (0 to 50), `--max-results N` (1 to 500), `--locations-only`, `--count-only`, `--include-hidden`, `--respect-gitignore true|false` and `--continuation TOKEN`. `--encoding` accepts a single regular file only (multiple path operands exit 2; directories exit 1) and fails closed with exit 1 on binary signatures, conflicting BOMs, or decode errors. The defaults match [MCP search](API.md#search), including two context lines and 20 results for one file, zero context and the configured result limit for multiple paths. Count and location modes are mutually exclusive. Regex search uses a deadline and a 256 KiB decoded line limit. Literal search has no search deadline.

The first command above returns this JSON:

```json
{"response_version":1,"command":"search","result":{"continuation":null,"delivery":"complete","encoding":"UTF-8","encoding_source":"detected","encoding_warning":null,"files_searched":1,"follow_up":null,"incomplete":null,"observed_matches":null,"omitted_line":null,"report":{"absent":0,"binary":0,"denied":0,"excluded":0,"first_binary":null,"first_excluded":null,"first_link":null,"issue":null,"links":0,"overlaps":0,"skipped":0,"unchecked":null,"visited":1},"rows":[{"column":13,"line":45,"path":"vscode-extension.ts","provisional":false,"root":1},{"column":44,"line":54,"path":"vscode-extension.ts","provisional":false,"root":1},{"column":21,"line":58,"path":"vscode-extension.ts","provisional":false,"root":1}],"scope":"complete","shown":3,"snippets":null,"total_matches":3,"tree":"live"}}
```

With `--text`, the same search writes a status line and one JSON object per delivered row:

```text
response_version=1 command=search delivery="complete" encoding="UTF-8" encoding_source="detected" files_searched=1 report={"absent":0,"binary":0,"denied":0,"excluded":0,"first_binary":null,"first_excluded":null,"first_link":null,"issue":null,"links":0,"overlaps":0,"skipped":0,"unchecked":null,"visited":1} scope="complete" shown=3 total_matches=3 tree="live"
{"column":13,"line":45,"path":"vscode-extension.ts","provisional":false,"root":1}
{"column":44,"line":54,"path":"vscode-extension.ts","provisional":false,"root":1}
{"column":21,"line":58,"path":"vscode-extension.ts","provisional":false,"root":1}
```

`root` is the one-based input number. For directory roots append the native relative `path` to that input. For explicit file roots use the input itself. Overlaps belong to the first eligible root. Lines and character columns are one-based and refer to the first hit on a matching line, or column 1 for an inverted match. Each matching line counts once, regardless of how many occurrences it contains. Normal rows also include `snippet` and any nonmatching `context` lines, each with `line` and `text`. An ellipsis indicates that surrounding text did not fit the snippet limit. Location rows omit snippet and context. Count rows have `matches` instead of line and column, representing matching lines in one file.

### Search coverage and delivery

Single-file scans report `encoding`, `encoding_source` and `encoding_warning`. When a file uses inferred decoding, the search keeps observed hits and reports incomplete scope. If `report.issue` names `inferred_encoding`, rerun that file with a known `--encoding`. Repeating the same guessed mapping cannot confirm a miss. An `ambiguous_nul` issue means search skipped a file with NUL bytes of uncertain origin. If it is text, retry with the known encoding.

- `scope=complete` establishes `total_matches` for the selected tree. `scope=incomplete` and `scope=suffix` report only `observed_matches`; they cannot establish a whole-query total. A resumed count covers only the suffix, so do not add it to earlier counts. `files_searched` includes only fully verified files.
- The `report` object contains visit, exclusion, link, skip, absent, denied, binary and overlap counts, plus `first_excluded`, `first_link`, `first_binary` and the first `issue` as `[reason, path]` when applicable. The `unchecked` field records the first unchecked directory entry for list or find. List, find and search skip entries with non-UTF-8 names, count them in `skipped` and report `["non_utf8_path", parent_directory]` if this is the first issue. Results for readable siblings remain available with `scope=incomplete`.
- `shown` counts actual delivered rows. If `continuation` is present, repeat the same effective search arguments and output format with `--continuation TOKEN`, even if `delivery=complete`. The cursor may start at an unchecked file or the first omitted verified row. It checks the query and verified file identity where available, but other files can change between pages. Keep the tree stable or restart the search when you need complete current evidence. Restart without the token on a stale cursor. CLI read, search, MCP, JSON and text cursor domains are distinct.
- `incomplete` describes an interrupted scan with `reason`, `unchecked_root`, `unchecked` (relative path when known), `retry`, `restart_line` and `checked_lines` (inclusive range or null). A regex line-limit interruption may have rows marked `provisional=true` for checked lines. Read from `omitted_line` if present, then inspect `restart_line` using `read` or literal search. A verified cursor on the same page may still recover earlier omitted rows.
- Compact fallback returns a location when the first full snippet cannot fit. `snippets=omitted`, `follow_up=read` and `delivery=clipped` signal the missing text. Use a direct read at that location. Raise the byte budget when even one complete row cannot fit.

## Preview, edit and restore

Save exact search and replacement pairs in a UTF-8 JSON file such as `changes.json`. The local `--changes` path accepts native filenames, including non-UTF-8 names on Unix.

```json
[{"search":"old value","replace":"new value"}]
```

```bash
largefile-mcp cli edit notes.txt --changes changes.json
largefile-mcp cli edit notes.txt --changes changes.json --apply --expected-hash "$before_hash"
largefile-mcp cli revert notes.txt --backup-id "$backup_id" --apply --expected-hash "$after_hash"
```

Edit defaults to preview. Diff headers count LF boundaries in the original file. The first command returns the original raw SHA-256 in `content_hash`, the prospective raw SHA-256 in `proposed_hash`, a diff and `committed=false`. It leaves the target and backup store untouched. The changes file must contain 1 to `LARGEFILE_MAX_BATCH_CHANGES` (default 50) objects, each with exactly two string fields `search` and `replace`. Matching and encoding safeguards are shared with [MCP edit](API.md#edit_content). Neither `edit` nor `revert` accepts `--encoding`, and files with inferred encodings remain read-only. A verified live `read` can also supply the original hash.

For the second command, set `before_hash` to the verified original hash. Edit and revert both require explicit `--apply` and a 64-character lowercase hex `--expected-hash` for any write. An expected hash alone leaves edit in preview mode. If an editor saves different bytes after preview or read, the write fails. Read the target again and review the changes before trying again.

After an edit, set `backup_id` to the returned full native backup ID and `after_hash` to the returned resulting hash. Revert also accepts an exact legacy decimal timestamp ID. It requires an explicit ID and validates the current target hash before restoring the selected backup's bytes. A restore saves the displaced bytes in another backup and returns its ID for undo. Retention applies per target after either write.

For example, applying `before` to `after` can return this receipt (the backup ID depends on the target and time):

```json
{"response_version":1,"command":"edit","result":{"backup_id":"lf2.<path-digest>.<timestamp>.<before-hash>","committed":true,"content_hash":"<after-hash>","delivery":"complete","diff":"@@ line 1 @@\n-before\n+after\n","preview":false,"proposed_hash":null,"retention":"complete","sync":"complete"}}
```

`--text` emits the same metadata as JSON-valued status fields followed by the diff and a framing newline. `delivery=clipped` means some or all of the diff exceeded the output budget. A write is refused before replacement when any mandatory success or committed-error receipt cannot fit. If replacement occurred but syncing failed, the result has `committed=true`, `sync=failed` and `retention=skipped`. Incomplete backup retention has `committed=true`, `sync=complete` and `retention=incomplete`. Both exit with status 1 and carry the resulting raw hash and displaced-bytes backup ID. An operational failure before replacement instead has a `failure` record when the budget permits.

Other processes can still race a write's final replacement. If the command is interrupted or output delivery fails, verify the actual raw hash and backups before retrying. Keep backup IDs and use the same path and private backup store for restoration.

## Responses and paging

JSON commands write one compact UTF-8 object and a newline to stdout. A successful response has `response_version`, `command` and `result`. An operational failure, when the budget permits, has `response_version`, `command` and `failure` with string fields `message` and `scope`. A verified missing read literal reports `scope=complete` unless decoding was inferred. Other failures report incomplete scope. Successful read text responses use a status line with JSON-valued metadata, followed by the raw normalized body and a final framing newline. Successful list, find and search text responses write JSON-valued status fields and one complete JSON object per delivered row. Null status metadata fields are omitted in text output.

| Exit | Meaning |
| --- | --- |
| 0 | Delivered result, including explicit partial scope or delivery |
| 1 | Failed operation, insufficient output budget or failed output stream |
| 2 | Invalid command, operand syntax or option, or malformed change objects |

On Windows, all filesystem arguments, including `--root`, `--manifest`, `--out` and `--file`, accept ordinary relative paths and fully qualified drive or UNC paths, including their verbatim forms (`\\?\C:\…` and `\\?\UNC\server\share\…`). Device paths (`\\.\…`) and other unsupported namespaces are usage errors (exit 2) before any file operation.

Filesystem checks happen during execution. Passing a regular file to `list` or `find`, passing a directory to `search --encoding`, or failing to open or read `--changes`, returns 1 with a failure record when it fits. A stale continuation also returns 1. Invalid search expressions, empty or overlong `--include-pattern` globs (allowed length 1 to 8,192 characters) and invalid changes JSON return 2. A failed changes-file read or validation leaves the target and backup store untouched.

Diagnostics go to stderr. Usage errors and responses that cannot fit mandatory fields or forward progress leave stdout empty.

On Windows the CLI checks for a missing or invalid stdout handle before running a command. Redirect stdout to a file or pipe when launching without a console. If the stream fails during delivery, a write may already have completed. Check stderr for a backup ID or snapshot ID and verify the destination before retrying.

Use the same [configuration variables](configuration.md#reply-size) as the MCP server. A valid `LARGEFILE_MAX_OUTPUT_TOKENS` takes precedence over `LARGEFILE_MAX_OUTPUT_BYTES`, with the default 8,000 bytes. The complete serialized CLI response, including the newline and JSON escaping, must fit the effective budget. Help and version are separate human-facing output. The existing search timeout applies to reads.

When `continuation` is present, repeat the read with the same effective arguments (including any `--encoding`) and output format, adding `--continuation TOKEN`. Append only each decoded `text` or raw text body (excluding the framing newline), with no trimming or inserted separators. Check `content_hash` on every verified page. Fast windows do not provide a whole-file hash. A stale token requires restarting the request. CLI tokens bind declared encoding and provenance, and cannot resume MCP requests or switch between JSON and text.
