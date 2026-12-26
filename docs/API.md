# Largefile MCP tools

Run `largefile-mcp` over standard input and output. Send `initialize`, check `result.serverInfo.version`, then send `notifications/initialized` and `tools/list`. Rediscover the tools after changing versions. Each tool describes its input schema. Seven are read-only (including the temporary deprecated `search_content` alias). Only [`edit_content`](#edit_content) and [`revert_edit`](#revert_edit) can modify files.

Pass a `name` and `arguments` to `tools/call`. Use absolute paths on the server host. Lines, columns and root numbers start at one. Line ranges include both endpoints. Omit unused options. Unknown fields and explicit null arguments fail validation.

See the [worked examples](examples.md) for calls to the eight primary tools (plus the temporary deprecated `search_content` alias) and [migrating saved requests](#migrating-saved-requests) for changes since 1.1.0.

## Reading status

Check for a JSON-RPC `error` first. If a result arrived, inspect `result.isError` and read `result.content[0].text`. No tool declares an `outputSchema`. A successful call can return partial results.

The first line contains status fields. Quoted paths and labels can include spaces. Check what the server examined (`scope`), how much of the requested read it returned (`slice`) and what fit in the [reply budget](configuration.md#reply-size) (`delivery`).

| Evidence | Meaning | What to do |
| --- | --- | --- |
| `scope=complete` | The requested scan finished within its selection rules | Check exclusions and delivery before using the evidence |
| `scope=incomplete` | Work remains unchecked | Inspect the reason, counts and unchecked path or root. Resolve access errors, narrow the scope or follow a continuation |
| `scope=suffix` | A resumed search finished from its cursor | Counts cover the remainder. Do not add them to earlier counts |
| `scope=window` or `scope=sample` | Only local evidence is available | Request a verified text read if whole-file identity matters |
| `slice=complete` | The requested read slice was delivered | More lines may exist outside it |
| `delivery=clipped` | Some text or rows did not fit | Follow a continuation if present, or narrow the request |

### Continue a page

`read_content`, `get_overview`, `read_enclosing` and `search` accept `continuation`. Copy the returned token unchanged into the same arguments. On a stale token, restart without it. For a search, check for a token even when `delivery=complete`. A file can remain unchecked after all observed matches have been delivered.

A clipped read puts `delivery=clipped` on a separate line between the status and body. Join only the bodies, preserving whitespace. A page may end inside a line. `next_byte` counts UTF-8 bytes in the normalized slice, independent of on-disk encoding. A client may impose additional display limits.

## Source lines and encodings

Source lines are counted at decoded LF characters. CRLF displays as LF. A lone CR stays in the text and counts as one character in a search column. Use these coordinates for reads, search, enclosing definitions and `changed_lines`. For example, `a\rb\nc` has two lines and `c` starts line 2. Discard saved continuations and recompute ranges from earlier versions.

These line numbers match Git when the same file bytes and LF boundaries are used. Check both sides of a change separately. Text conversion filters and encodings such as UTF-16 can change the relationship between raw bytes and decoded lines. A leading byte order mark is omitted from the text. A mark alone yields zero decoded lines. Hashes always cover the original bytes.

Use an optional `encoding` string on `read_content`, `get_overview`, `read_enclosing` and single-file `search` or `search_content`. For example, pass `"encoding":"shift_jis"` when the source uses that mapping. Declare it again on each page and each subsequent tool call. The result reports the effective `encoding` and `encoding_source=declared`. A declaration controls decoding for that request only. Invalid labels, conflicting marks, binary signatures and malformed input fail. Use verified tail reads for ISO-2022-JP.

See [decoder mappings and limitations](CLI.md#explicit-source-encodings). A successful decode cannot establish the intended encoding. When automatic detection returns `encoding_warning=inferred-read-only`, verify the mapping with the producer before relying on the text. A literal miss under that inference has incomplete scope. Neither write tool accepts an encoding override.

## read_content

Supply `absolute_file_path`. Use a positive `offset` (default 1) and `limit` (default 100). A direct read needs no prior overview.

- `mode="lines"` (default) reads from the offset. A nonempty single-line `pattern` overrides the offset and selects the first case-sensitive literal match. The limit includes up to five preceding lines. Use `limit=1` for just the matching line.
- `mode="head"` or `"tail"` reads the first or last lines, ignoring offset. Use `fast=true` only here. A fast window is bounded by the observed end and reports local validation. Whole-file hash, total lines and absolute numbering are unavailable. A distant modification can escape the local fingerprint.
- `mode="semantic"` selects the definition or Markdown section at the offset or literal match. It ignores limit and falls back to a centered window of up to 21 lines.

Verified reads return `content_hash` (SHA-256 over raw bytes) and line metadata. Text uses LF endings. A terminal line need not end in LF. Binary input and unsafe decoding can produce errors. Inferred legacy encodings and inferred UTF-16 without a byte order mark are read-only.

## get_overview

Supply `absolute_file_path` to inspect encoding, size, line count, long lines, search hints and the outline. Text includes the raw hash. Binary sampling can report a signature with unknown encoding and line count. To mark affected symbols, pass `changed_lines` as inclusive ranges such as `[[5,9],[14,14,"added"]]`. Types are `added`, `modified` (default) and `removed`. The caller supplies these ranges.

Outline rows give the range, type, change and symbol name. Inspect `outline_status` and fallback information. Syntax analysis is limited to 2 MiB of decoded, LF-normalized UTF-8 and 50,000 symbols. Text fallback can miss definitions. Use `continuation` to resume clipped outlines.

## read_enclosing

Supply `absolute_file_path` and a positive `line`. `depth` defaults to 1 for the innermost definition or Markdown section. Increase it to request a parent. If the server cannot identify the requested region, it returns `mode=context_window` and a centered excerpt (`context_lines` defaults to 40). The `span` describes the whole region. Page line numbers describe delivered text. Repeat with `continuation` when clipped.

Tree-sitter covers Python, JavaScript and JSX, TypeScript and TSX, Rust, Go, Java, C#, PowerShell, Bash, C, C++, Ruby, PHP and Kotlin. Markdown heading navigation skips fenced code.

## search

Supply a nonempty array of absolute `paths`, a `pattern` of 1 to 8,192 characters and an explicit `mode`. Combine files and directories in one request. Use `literal` for exact punctuation or `regex` for Rust regular expressions. Backreferences and look-around are unsupported. Invalid expressions fail even on empty trees. A decoded line over 256 KiB can interrupt a regex search. Use literal search or a direct read there.

| Option | Behavior |
| --- | --- |
| `case_sensitive` | Default false in both modes |
| `invert` | Select nonmatching lines, default false |
| `include_pattern` | Filename glob, default `*` |
| `context_lines` | 0 to 50 on each side. Defaults to 2 for one file and 0 otherwise |
| `max_results` | 1 to 500. Defaults to 20 for one file and the configured limit otherwise |
| `locations_only` | Omit snippets and context |
| `count_only` | Show per-file matching line counts. Mutually exclusive with `locations_only` |
| `include_hidden`, `respect_gitignore` | Use the directory selection rules below |
| `continuation` | Resume omitted rows or an unchecked file |

### Read counts and locations

Groups identify the input root by number and show a relative path. Locations use line and character column. A matching line counts once even with repeated hits. Overlapping inputs use the first selected path. Inspect `overlaps`, `excluded` and the skip counters. A shortened snippet can omit surrounding text even when all rows fit.

For example, `total_matches=7` and `shown=4` indicate seven matching lines in a complete scan with four rows shown. In `count_only` mode, each row represents a file with matches. In other modes, each row represents one matching line.

### Recover from incomplete coverage

For `issue=ambiguous_nul`, the search skipped a file whose NUL bytes could indicate unmarked text or binary data. Retry with a known `encoding` if it is text.

For `issue=inferred_encoding`, repeat the search on the named file with a known `encoding`. Hits reflect the guessed decoding. Even zero observed matches cannot establish absence. Directory searches continue through other files and report the first issue.

`observed_matches=4` with incomplete coverage cannot establish a total. A timeout can restart the current file. Verified cursors check the file and query, but the directory tree remains live. Do not add resumed counts to previously reported totals.

If a file changes during verification, `issue=changed` indicates incomplete coverage. If a line exceeds the regex limit, `evidence=provisional` marks observations from completed lines of the interrupted file. `checked_lines` gives their range or `none`. The file contributes to `observed_matches` but stays out of `files_searched`. Use a literal search or read from `restart_line` to inspect the unchecked portion.

When delivery clips provisional rows, use `omitted_line` as the `read_content` offset for the first omitted row before inspecting `restart_line`. Both positions refer to the input numbered by `unchecked_root`. For a directory input, append the JSON-quoted relative path in `unchecked` after decoding it. An omitted per-file count starts at line 1. A `continuation` on the same page recovers earlier verified rows.

## Directory selection

`search`, `list_directory` and `find_files` exclude hidden entries by default. Set `include_hidden=true` to include them. Nested `.gitignore` and `.ignore` rules apply by default. Set `respect_gitignore=false` to disable these rules explicitly. Static directory exclusions remain independent. Narrow the walk if an ignore file exceeds 1 MiB. Directory walks do not follow symbolic links.

In filename globs and ignore rules, `?` matches one Unicode character. In `find_files` patterns and `search` filename filters, braces and unmatched opening brackets are literal. On Windows these filename filters normalize case before interpreting ranges, so `[a-Z]` matches the same letters as `[a-z]`. Other platforms match case exactly.

### list_directory

Supply `absolute_dir_path`. `max_depth` defaults to 1. Set `max_entries` from 1 to 1,000 (default 200). The listing shows directories first, with child counts for directories and sizes for files. For incomplete or clipped listings, narrow to a subdirectory.

### find_files

Supply `absolute_dir_path` and a filename glob `pattern` (1 to 8,192 characters). Optional `fuzzy=true` also accepts similar filenames with a pattern up to 512 characters. Omit `max_depth` for recursive discovery. `max_results` is 1 to 500 (default 100). Complete scans sort newest first using `modified_unix_ns`. Partial scans use traversal order. Narrow the directory or pattern for missing rows.

## edit_content

Supply `absolute_file_path` and a nonempty `changes` array of objects with `search` and `replace` strings. Each search must be nonempty and occur exactly once in the original file. No overlaps or cascading changes. Use an empty replacement for deletion. Identical search and replacement strings, unchanged output, unsupported conversions, ambiguous matches and stale preconditions fail the batch.

Preview headers use the same LF line numbers as source reads. Edit matching treats LF as a local line ending, including bare CR. A search containing CR must match the original line endings exactly. When the read view contains both bare CR and folded CRLF, use exact original endings or a smaller unambiguous match. LF in a replacement adapts to local endings. If joining fragments would merge two line breaks, the edit fails. Include more surrounding text in the change and preview again.

Set `preview=true` for a dry run. Compare the diff and use the original `content_hash` as `expected_hash` (64 lowercase hex characters) on apply. `proposed_hash` describes the prospective bytes. Omitting preview applies immediately. A commit returns `committed=true`, `backup_id` and the new raw hash, even if the diff is clipped.

## revert_edit

Supply `absolute_file_path`. Pass the complete native `backup_id` or a 1.1.0 decimal timestamp string. Omit the ID only when the most recent available backup is intended. Restore saves the current bytes as a new backup. Retention applies per target, including after restore. Keep backups private and use the original path and store.

### Check the outcome of either write

On Windows, edits and restores refuse to replace files with named data streams or files whose streams cannot be checked. On Linux and macOS, they refuse to replace files with user extended attributes or resource forks, or files whose attributes cannot be checked. Backups contain only the main file data. You can still read the file and preview an edit.

Check `committed` even on errors. A reply can contain `committed=true` and `sync=failed` or `retention=incomplete` if a later step failed. Other processes can race the last check. On interruption, inspect current bytes, hash and available backups before any further change. Never replay an uncertain write automatically.

## Migrating saved requests

| 1.1.0 | 2.0 |
| --- | --- |
| `search_content` with `absolute_file_path` | Remains temporarily as a deprecated single-file alias delegating to `search` (`regex` maps to `mode`, explicit `fuzzy=true` fails). Prefer `search` with `paths` and `mode` |
| `search_directory` with `absolute_dir_path` | Call `search` and put the directory in `paths`. Set `context_lines=2` to retain the old directory default |
| `regex` boolean or fuzzy content match | Replace the boolean with `mode="literal"` or `mode="regex"`. Remove `fuzzy`. Only `find_files` supports fuzzy matching |
| `read_content` with `pattern` | Use case-sensitive literal text in `lines` or `semantic` mode |
| Ordered or fuzzy edits | Match each change once against the original. Remove `fuzzy` and `replace_all`, even when false, from the request and individual changes |
| JSON text and `next_offset` | Read [status and text](#reading-status) and resume with `continuation`, including for a split line |
| `backup_created` path | Save the new `backup_id` for [restore](examples.md#restore-saved-bytes) |

See [backup storage](configuration.md#backup-storage) for backup compatibility and [restore saved bytes](examples.md#restore-saved-bytes) for recovery.
