# Largefile MCP tools

Run `largefile-mcp` over standard input and output. Send `initialize`, then `notifications/initialized` and `tools/list`. Check the server version and rediscover the tools after changing versions. Each tool describes its input schema. Six are read-only. `edit_content` and `revert_edit` can modify files. None declares an `outputSchema`.

Use `tools/call` with a name and arguments. Supply absolute paths on the server host. Omit unused options. Unknown fields and explicit nulls can cause argument errors. Positions, inclusive line ranges and root numbers start at one. Check JSON-RPC errors and the tool result's `isError` flag. Display the text in `content`. Successful replies can still report partial work.

## Reading status

The first line gives status followed by text or grouped rows. Quoted paths and labels can include spaces. Ordinary replies have a [serialized byte budget](configuration.md). Discovery has a separate size.

| Evidence | Meaning | What to do |
| --- | --- | --- |
| `scope=complete` | The requested scan finished within its selection rules | Check exclusions and delivery before using the evidence |
| `scope=incomplete` | Work remains unchecked | Inspect the reason, counts and unchecked path or root. Resolve access errors, narrow the scope or follow a continuation |
| `scope=suffix` | A resumed search finished from its cursor | Use only the suffix counts. Pages may overlap the previous scan |
| `scope=window` or `scope=sample` | Only local evidence is available | Request a verified text read if whole-file identity matters |
| `slice=complete` | The requested read slice was delivered | More lines may exist outside it |
| `delivery=clipped` | Requested evidence did not fit | Repeat the same arguments with the returned `continuation`, or follow the narrowing advice |

Keep continuation strings opaque. On a stale token, restart without it. A read can place the clipped marker on its own line before the body. Append just the returned body, preserving whitespace. A page can end inside a line. `next_byte` counts UTF-8 bytes in the normalized slice, independent of the file's on-disk encoding. A client can impose additional display limits.

## read_content

Require `absolute_file_path`. Use a positive `offset` (default 1) and `limit` (default 100). A direct read needs no prior overview.

- `mode="lines"` reads from the offset. A nonempty single-line `pattern` instead selects the first case-sensitive literal match, with up to five preceding lines.
- `mode="head"` or `"tail"` reads the first or last lines, ignoring offset. Use `fast=true` only here. A fast window is bounded by the observed end and reports local validation. Whole-file hash, total lines and absolute numbering are unavailable. A distant modification can escape the local fingerprint.
- `mode="semantic"` selects the definition or Markdown section at the offset or literal match. It ignores limit and falls back to a centered window of up to 21 lines.

Verified reads return `content_hash` (SHA-256 over raw bytes) and line metadata. Text uses LF endings. A terminal line need not end in LF. Binary input and unsafe decoding can produce errors. Inferred legacy encodings and inferred UTF-16 without a byte order mark are read-only.

## get_overview

Require `absolute_file_path`. Inspect encoding, size, line count, long lines, search hints and the outline. Text includes the raw hash. Binary sampling can report a signature with unknown encoding and line count. Pass `changed_lines` as inclusive ranges such as `[[5,9],[14,14,"added"]]`. Types are `added`, `modified` (default) and `removed`. These ranges come from the caller.

Outline rows give the range, type, change and symbol name. Inspect `outline_status` and fallback information. Syntax analysis is limited to 2 MiB of decoded, LF-normalized UTF-8 and 50,000 symbols. Text fallback can miss definitions. Use `continuation` to resume clipped outlines.

## read_enclosing

Require `absolute_file_path` and a positive `line`. `depth` defaults to 1 for the innermost definition or Markdown section. Increase it to request a parent. `context_lines` defaults to 40 for a centered fallback. The span describes the whole region. Page line numbers describe delivered text. Repeat with `continuation` when clipped.

Tree-sitter covers Python, JavaScript and JSX, TypeScript and TSX, Rust, Go, Java, C#, PowerShell, Bash, C, C++, Ruby, PHP and Kotlin. Markdown heading navigation skips fenced code.

## search

Require a nonempty array of absolute `paths`, a `pattern` of 1 to 8,192 characters and an explicit `mode`. Combine files and directories in one request. Use `literal` for exact punctuation or `regex` for Rust regular expressions. Backreferences and look-around are unsupported. Invalid expressions fail even on empty trees. A decoded regex line over 256 KiB can interrupt coverage. Use literal search or a direct read there.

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

Groups identify the input root by number and show a relative path. Locations use line and character column. A matching line counts once even with repeated hits. Overlapping paths do not widen the search to a common parent. Inspect overlap and skip counters. A shortened snippet can omit surrounding text even when all rows fit.

`total_matches=7 shown=4` indicates seven matching lines in a complete scan with four rows shown. `observed_matches=4` with incomplete coverage cannot establish a total. A timeout can restart the current file. Verified cursors check the file and query, but the directory tree remains live. Do not add resumed counts to previously reported totals.

If a file changes during verification, `issue=changed` indicates incomplete coverage. If a line exceeds the regex limit, `evidence=provisional` marks observations from completed lines of the interrupted file. `checked_lines` gives their range or `none`. The file contributes to `observed_matches` but stays out of `files_searched`. Use a literal search or read from `restart_line` to inspect the unchecked portion.

When delivery clips provisional rows, use `omitted_line` as the `read_content` offset for the first omitted row before inspecting `restart_line`. Both positions refer to the input numbered by `unchecked_root`. For a directory input, append the JSON-quoted relative path in `unchecked` after decoding it. An omitted per-file count starts at line 1. A `continuation` on the same page recovers earlier verified rows.

## Directory selection

`search`, `list_directory` and `find_files` exclude hidden entries by default. Set `include_hidden=true` to include them. Nested `.gitignore` and `.ignore` rules apply by default. Set `respect_gitignore=false` to disable these rules explicitly. Static directory exclusions remain independent. Narrow the walk if an ignore file exceeds 1 MiB. Directory walks do not follow symbolic links.

In filename globs and ignore rules, `?` matches one Unicode character. In `find_files` patterns and `search` filename filters, braces and unmatched opening brackets are literal. On Windows these filename filters normalize case before interpreting ranges, so `[a-Z]` matches the same letters as `[a-z]`. Other platforms match case exactly.

### list_directory

Require `absolute_dir_path`. `max_depth` defaults to 1. Set `max_entries` from 1 to 1,000 (default 200). Lists directories first, with types, child counts or sizes. For incomplete or clipped listings, narrow to a subdirectory.

### find_files

Require `absolute_dir_path` and a filename glob `pattern` (1 to 8,192 characters). Optional `fuzzy=true` also accepts similar filenames with a pattern up to 512 characters. Omit `max_depth` for recursive discovery. `max_results` is 1 to 500 (default 100). Complete scans sort newest first using `modified_unix_ns`. Partial scans use traversal order. Narrow the directory or pattern for missing rows.

## edit_content

Require `absolute_file_path` and a nonempty `changes` array of objects with `search` and `replace` strings. Every nonempty search must occur exactly once in the original file. No overlaps or cascading changes. Use an empty replacement for deletion. Identical search and replacement strings, unchanged output, unsupported conversions, ambiguous matches and stale preconditions fail the batch.

Use LF to match the normalized read view. A search containing CR must match the original line endings exactly. LF in a replacement adapts to local endings. If joining fragments would merge two line breaks, the edit fails. Include more surrounding text in the change and preview again.

Set `preview=true` for a dry run. Compare the diff and use the original `content_hash` as `expected_hash` (64 lowercase hex characters) on apply. `proposed_hash` describes the prospective bytes. Omitting preview applies immediately. A commit returns `committed=true`, `backup_id` and the new raw hash, even if the diff is clipped.

## revert_edit

Require `absolute_file_path`. Pass the complete native `backup_id` or a 1.1.0 decimal timestamp string. Omit the ID only when the most recent available backup is intended. Restore saves the current bytes as a new backup. Retention applies per target, including after restore. Keep backups private and use the original path and store.

Check `committed` even on errors. Directory sync or retention can fail after replacement. Other processes can race the last check. On interruption, inspect current bytes, hash and available backups before any further change. Never replay an uncertain write automatically.

## Migrating saved requests

In 1.1.0, `search_content` accepted a file and `search_directory` accepted a directory. Replace either with `search`, wrap the old target in `paths` and choose an explicit mode. Content search and read positioning have no fuzzy mode. Remove `fuzzy` even when false from edits and individual changes. Replace scripts that parse the old JSON text, line-only `next_offset` or `backup_created` path with handling for status, continuations and backup IDs. See [upgrade and rollback](../README.md#upgrade-from-110).
