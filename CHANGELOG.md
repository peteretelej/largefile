# Changelog

Notable changes to the Largefile MCP Server are documented here. For versions
0.1.0-0.3.0, see the [GitHub release notes](https://github.com/peteretelej/largefile/releases).

## Unreleased

### Languages

- Semantic code navigation (outlines, semantic context, and `read_enclosing`) extended to C# (`.cs`), PowerShell (`.ps1`/`.psm1`), Bash (`.sh`/`.bash`), C/C++ (`.c`/`.h`, `.cpp`/`.cc`/`.cxx`/`.hpp`/`.hh`/`.hxx`), Ruby (`.rb`), PHP (`.php`), and Kotlin (`.kt`/`.kts`) via Tree-sitter. Bodyless C/C++ `struct`/`enum`/`class` type references are excluded from outlines and enclosing lookups; keyword-token node entries (`struct`, `impl`) that matched non-definitions were removed from `DEFINITION_NODE_TYPES` (Rust keeps its real `struct_item`/`impl_item` entries). Kotlin interfaces and PHP traits are outlined under their native kinds.
- JavaScript/TypeScript class methods now appear in outlines and semantic context with their names (`method_definition` name extraction accepted only `identifier`, but the grammars use `property_identifier`); outline, semantic context, and `read_enclosing` labels now agree for JS/TS methods.

## 0.4.0

### Search and Read

- Regex and fuzzy search auto-resolution: `regex=true` disables fuzzy automatically; explicit `fuzzy=true` alongside regex is ignored with a warning in the response instead of an error.
- Regex search now runs under a time budget (`LARGEFILE_SEARCH_TIMEOUT`, default 5s, clamped to a minimum of 1) so pathological patterns cannot hang a session; the timer fires on POSIX main threads (how the server dispatches tools), elsewhere the budget is best-effort between lines. Exhaustion raises an error rather than returning a truncation flag.
- `search_content` `max_results` ceiling raised to 500.
- Documented `read_enclosing`: find the complete function/class containing a given line, with depth and context-window fallback.
- Response byte budgets: large responses are capped with explicit `truncated` flags (and `next_offset` where a read can be resumed); context and match lines are capped at 500 characters.
- UTF-8-first decoding with explicit fallback: non-UTF-8 files decode via detected encoding and surface an `encoding_warning` instead of failing.

### Edit and Safety

- Fuzzy edit fix: multi-line fuzzy replacements no longer corrupt newline handling.
- Collision-proof backups: backup names use an MD5 path hash plus a unique epoch-based timestamp, stored under `~/.largefile/backups/`.
- Atomic `revert_edit`: current state is always saved as a new backup before reverting, so a revert is itself reversible.
- Line-ending preservation: edits keep a file's existing CRLF/LF style.
- Encoding preservation: edits write back in the file's detected encoding (BOMs kept, no silent UTF-8 transcoding); files with undecodable bytes refuse the edit instead of being silently corrupted, and backups are byte-exact copies so reverts restore original bytes.
- Edit validation with loud failures: invalid change objects, failed matches, and failed batches raise tool errors instead of returning silent no-op results; batches are all-or-nothing.
- `preview` now defaults to `false`: `edit_content` applies changes immediately (with automatic backup and a unified diff in the response for verification); pass `preview=true` for a dry run.

### Outline and Platform

- Tree-sitter outline fixes for Go and Markdown, plus an `outline_status` field on `get_overview` so callers can tell semantic outlines from fallbacks: `parse_failed` means the semantic parse failed (e.g. the file has syntax errors) and a plain-text fallback outline was returned. Markdown headings inside fenced code blocks are no longer counted as headings.
- Lazy imports for faster server startup.
- Added `LICENSE` (MIT).
- CI now tests Python 3.10, 3.11, and 3.12 (matching the supported versions claimed in `pyproject.toml`).
