# Largefile command-line interface

Run `largefile-mcp cli COMMAND` to execute one command locally and exit. Run `largefile-mcp` without arguments to start the MCP server. Use `--version`, `--help`, `cli --help` or `cli COMMAND --help` for human-facing discovery.

## Discovery

```bash
largefile-mcp cli info
```

```json
{"response_version":1,"command":"info","result":{"package_version":"2.0.2","commands":["info","read"],"readable_snapshot_formats":[],"writable_snapshot_formats":[],"extractor_compatibility":null}}
```

`response_version` is an integer identifying the machine-readable response contract. `package_version` is the native application's version string. Check the list of supported command names and the response version before depending on a command's JSON. Snapshot format lists are empty and extractor compatibility is null in this implementation.

## Read text

```bash
largefile-mcp cli read src/main.rs --offset 45 --limit 12
largefile-mcp cli read src/main.rs --pattern 'fn main' --limit 10
largefile-mcp cli read src/main.rs --mode semantic --pattern 'fn main'
largefile-mcp cli read application.log --mode tail --limit 50 --fast --text
```

`PATH` can be absolute or relative to the invocation directory. Quote paths with spaces in your shell. Place options before `--` and the operand after it if the path starts with a dash. Literal tildes have no special meaning to the CLI. Windows paths must be fully qualified or ordinary relative paths.

| Option | Effect |
| --- | --- |
| `--offset N` | Positive one-based line number (default 1) |
| `--limit N` | Positive maximum lines (default 100) |
| `--mode lines` | Default, read from the offset or a literal match |
| `--mode head` / `--mode tail` | First or last lines, ignoring offset |
| `--mode semantic` | Definition or Markdown section enclosing a line or literal match, or a centered window of up to 21 lines. Ignores limit |
| `--pattern TEXT` | Nonempty, case-sensitive single-line literal in lines or semantic mode. Overrides offset. Lines mode includes up to five lead-in lines within the limit |
| `--fast` | Only in head or tail mode. Limits verification to a local window and observed end |
| `--continuation TOKEN` | Repeat the same command and output format, resuming the normalized text slice |
| `--text` | Human-readable status and body instead of JSON |

For example, reading a single line of the TypeScript test fixture from a Windows checkout with CRLF line endings:

```bash
largefile-mcp cli read tests/test_data/typescript/vscode-extension.ts --offset 45 --limit 1
```

```json
{"response_version":1,"command":"read","result":{"encoding":"UTF-8","encoding_warning":null,"scope":"complete","content_hash":"7ac2fede97b1a6a41770b20dbf6ce8c297c862a632b80544130678b741a75012","total_lines":611,"observed_end":33108,"validation":"verified","match_line":null,"offset_ignored":false,"span":[45,45],"mode":"lines","enclosing_symbol":null,"fallback":null,"slice":"complete","delivery":"complete","start_line":45,"end_line":45,"next_byte":null,"continuation":null,"text":"\t\t\tfunction wrap(symbol: languages.DocumentSymbol): types.SymbolInformationAndDocumentSymbol {\n"}}
```

The actual raw hash and size depend on the checkout's bytes. The read response includes these fields:

| Field | Type and interpretation |
| --- | --- |
| `scope` | `complete` for a verified scan, `window` for a fast read |
| `encoding`, `encoding_warning` | String encoding name and optional warning string for inferred read-only encodings |
| `content_hash`, `total_lines` | Hex SHA-256 of the entire raw file and integer line count, or null for fast reads |
| `observed_end`, `validation` | Raw observed byte length and `verified` or `local-only`. Fast validation can miss distant changes |
| `mode`, `enclosing_symbol`, `fallback` | Effective mode string (including `context_window`), optional symbol name and optional fallback reason |
| `match_line`, `offset_ignored` | Optional integer literal match line and boolean indicating offset precedence |
| `span` | Two inclusive one-based line numbers for the selected slice, or null for fast or empty slices |
| `start_line`, `end_line` | Inclusive line numbers of delivered text, or null without verified absolute numbering or delivered text |
| `slice`, `delivery` | `complete`/`incomplete` for the selected text and `complete`/`clipped` for actual delivery |
| `next_byte`, `continuation` | Next normalized UTF-8 byte position and opaque resume token, or null after complete delivery |
| `text` | LF-normalized string, which may end inside a long line on a clipped page |

CRLF, lone CR and LF each end one line. An unterminated final line counts once and a terminal newline does not create a fictitious extra line.

## Responses and paging

JSON commands write one compact UTF-8 object and a newline to stdout. A successful response has `response_version`, `command` and `result`. An operational failure, when the budget permits, has `response_version`, `command` and `failure` with string fields `message` and `scope`. A verified missing literal reports `scope=complete`. Other failures report incomplete scope. Text responses use a status line with JSON-valued metadata, followed by the raw normalized body and a final framing newline. Null metadata fields are omitted in text output.

| Exit | Meaning |
| --- | --- |
| 0 | Delivered result, including explicit partial scope or delivery |
| 1 | Failed operation, insufficient output budget or failed output stream |
| 2 | Invalid command, operand or option |

Diagnostics go to stderr. Usage errors and responses that cannot fit mandatory fields or forward progress leave stdout empty.

Use the same [configuration variables](configuration.md#reply-size) as the MCP server. A valid `LARGEFILE_MAX_OUTPUT_TOKENS` takes precedence over `LARGEFILE_MAX_OUTPUT_BYTES`, with the default 8,000 bytes. The complete serialized CLI response, including the newline and JSON escaping, must fit the effective budget. Help and version are separate human-facing output. The existing search timeout applies to reads.

When `continuation` is present, repeat the read with the same effective arguments and output format, adding `--continuation TOKEN`. Append only each decoded `text` or raw text body (excluding the framing newline), with no trimming or inserted separators. Check `content_hash` on every verified page. Fast windows do not provide a whole-file hash. A stale token requires restarting the request. CLI tokens cannot resume MCP requests or switch between JSON and text.
