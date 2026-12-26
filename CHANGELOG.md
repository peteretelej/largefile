# Changelog

Notable changes to the Largefile MCP Server are documented here. For versions
0.1.0-0.3.0, see the [GitHub release notes](https://github.com/peteretelej/largefile/releases).

## 3.0.0 (2026-12-26)

- Source locations now count LF boundaries. CRLF displays as LF, and a lone CR stays in the line. This changes line numbers for files with bare CR across reads, search, navigation, edit previews and saved declaration lookups.
- Restart paged requests and rebuild saved outlines. The CLI uses response version 2 and extractor `outline-4` with snapshot format 2.
- Pass `encoding` to MCP reads, navigation and single-file search. The same strict source decoders serve both interfaces. Edit and restore still reject encoding overrides.
- Search and declaration lookup report incomplete evidence for inferred encodings. A missing literal under a guessed decoding no longer establishes absence. Search also flags skipped files with ambiguous NUL bytes.

## 2.1.1 (2026-12-26)

- Pass `--encoding NAME` on CLI `read`, `overview`, `enclosing`, and single-file `search` to decode source files deterministically when the encoding is known, while keeping automatic detection as the default and leaving MCP schemas, MCP responses, and `edit`/`revert` unchanged.
- Report `encoding_source` (`declared`, `bom`, `detected`, or `inferred`) alongside canonical `encoding` and `encoding_warning`, bind declared encodings into continuations, and fail explicitly on unknown or misleading aliases, conflicting byte order marks, and strict decode errors.
- Support optional per-member `encodings` in `lookup` and `index` manifests, record encoding provenance in saved outlines (snapshot format 2, extractor `outline-3`), and advertise explicit-encoding capabilities in `cli info`.

## 2.1.0 (2026-12-23)

- Run `largefile-mcp cli` to read, search, list, find, navigate, edit and restore files from scripts and command-line clients. Running without arguments still starts the MCP server.
- Look up declarations and enclosing ranges across a named source set, or save a structured outline for reuse across independent processes. Saved lookups check the snapshot identity and report coverage and omissions.
- Preserve partial search and discovery results under byte limits and handle CLI argument and file errors consistently.
- Keep `largefile-mcp` working on Windows when `uv` upgrades the server but cannot replace a running 1.x launcher.

## 2.0.1 (2026-12-20)

- Keep `search_content` as a temporary deprecated single-file alias delegating to `search` (`regex` maps to `mode`, explicit `fuzzy=true` returns a clear error, directories point to `search`) so existing prompts and repo instructions keep working while migrating to `search`. `search_directory` remains retired.
- Poll PyPI JSON propagation after wheel upload during release publishing so CDN lag does not fail the publish job.

## 2.0.0 (2026-12-19)

- Run `largefile-mcp` as a native Rust executable without a Python runtime. Native ZIPs, platform wheels and Cargo provide the same command.
- Start and complete the first verified read in a median 9.7 ms, down from 1,011 ms in 24 paired Windows x64 runs. See the [performance comparison with 1.1.0](docs/performance.md) for search, memory and cases where 1.1.0 was faster.
- Search files and directories together. Get matching line counts or locations, check which paths were scanned and continue where the reply stopped.
- Read the head or tail of a growing log with `fast=true` for local checks only. Default reads still verify the whole file and return its raw SHA-256 hash.
- Preview exact edits, guard the write with `expected_hash` and undo by `backup_id`. Restoring a backup also saves the displaced bytes.

### Breaking changes

Reconnect and refresh the eight tools. Replace `search_content` and `search_directory` with `search`, absolute `paths` and an explicit `literal` or `regex` mode. Read positioning uses case-sensitive literal text. Edits require one exact match per change. Remove fuzzy and replace-all options. See [migrating saved requests](docs/API.md#migrating-saved-requests).

[Tool replies](docs/API.md#reading-status) now use compact text and continuations. The [default budget](docs/configuration.md#reply-size) is 8,000 serialized bytes. Keep a native executable for [recovery after rollback](docs/examples.md#restore-saved-bytes). Python cannot restore native backups.

## 1.1.0 (2026-12-14)

### Features

- Content hashes on text reads: `get_overview`, `read_content` (all modes), and
  `read_enclosing` now return `content_hash` (full 64-character lowercase
  SHA-256 hex digest of raw on-disk bytes) so callers can verify cached line
  ranges against disk. Binary `get_overview` responses return
  `content_hash: null` and explain why in `warning`.
- Markdown section bounds and enclosing reads: `get_overview` sets `end_line`
  on ATX Markdown heading sections through the line before the next equal or
  higher heading (or EOF), enabling `changed_lines` diff marking on Markdown
  files; `read_enclosing` now supports `.md` and `.markdown` files with
  heading-level `depth` walking.
- TSX grammar support: `.tsx` files now parse with `tree-sitter-typescript`'s
  TSX grammar instead of the plain TypeScript grammar, fixing JSX component
  outlines, diff marking, and `read_enclosing`.

### Reliability and correctness fixes

- Multi-line edits and CRLF fidelity: LF-separated search/replace snippets adapt
  cleanly to CRLF files, and multi-line fuzzy edits match sliding N-line windows
  instead of single lines so trailing lines are never duplicated or mixed with
  bare LF.
- Symlink and backup safety: atomic writes and restores resolve symlinks before
  `os.replace` so symlinks stay intact; `revert_edit` defers backup pruning
  until after restore succeeds so reverting to the oldest backup (or with
  `LARGEFILE_MAX_BACKUPS=1`) never deletes it first; backup lookups escape glob
  metacharacters (such as `[id].tsx`) and normalize Windows path casing; failed
  writes to read-only targets on Windows clean up temporary files without
  masking errors.
- Preview parity and input validation: `edit_content(..., preview=True)` now
  returns `success: false` when any change fails (matching apply semantics),
  rejects non-string `search`/`replace` and non-boolean `fuzzy` fields, and
  honors `LARGEFILE_SIMILAR_MATCH_LIMIT`.
- Search, read, and directory fixes: inverted fuzzy search excludes lines
  literally containing the pattern; `search_directory` skips binary files;
  `search_directory` and `find_files` raise errors on unreadable root
  directories; `list_directory` filters hidden/ignored entries before applying
  `max_entries`, excludes gitignored children from `child_count`, enforces
  `max_entries <= 1000`, and applies `LARGEFILE_MAX_OUTPUT_TOKENS` with
  `estimated_tokens`; `context_lines` is bounded to `0-50` on search tools;
  past-EOF reads no longer return negative `lines_returned` or out-of-range
  `next_offset`; `read_enclosing` surfaces `encoding_warning`; BOM-prefixed
  `.gitignore`/`.ignore` files honor their first rule.
- Encoding, binary detection, and parser fixes: short ASCII magic prefixes
  (`BM`, `MZ`, `ID3`, `RIFF`, `BZh`) require binary header validation so plain
  text is not misclassified as binary; `head`/`tail` reads no longer emit false
  fallback warnings on BOM-prefixed UTF-16/32 files; empty or truncated files
  fall back cleanly on mmap reads; C/C++/C# declarations immediately following
  preprocessor directives keep enclosing context; C++ reference/parenthesized
  declarators, Kotlin property names, CommonMark inline backtick spans, and
  form-feed/Unicode line splits are handled accurately.
- Configuration hardening: invalid or out-of-range numeric environment variables
  fall back to defaults or clamp to safe bounds instead of crashing startup;
  removed unused `LARGEFILE_CONTEXT_LINES`.

### Python support and tooling

- Dropped end-of-life Python 3.10 (`requires-python = ">=3.11"`) and added CI
  and classifier support for Python 3.13 and 3.14.
- Removed unused `click` and `pytest-asyncio` dependencies, refreshed
  `uv.lock`, moved GitHub Actions workflows to Node 24 runtimes, and added
  `server.json` version validation to the release workflow.

## 1.0.0 (2026-11-29)

### Fidelity fixes

- UTF-16/32 files keep their byte order through edits: a BOM'd UTF-16BE file
  used to be rewritten in platform (little-endian) byte order, changing the
  file's byte identity. BOM'd UTF-16/32 files now decode under their
  explicit-endian codec and write back with the original BOM and order.
- Encoding detection and decoding share one byte snapshot: the detector
  previously re-read the file separately from the decode, so a file swapped
  between the two reads could be decoded with a stale codec guess (mojibake).
- Regex search deadlines hold their budget: the SIGALRM itimer is armed
  slightly under `search_timeout` so alarm delivery latency under load no
  longer pushes actual elapsed past the configured timeout.
- Markdown outline fixes: ATX headings indented 1-3 spaces are recognized
  (4+ spaces stay indented code), a closing hash sequence is only stripped
  when preceded by whitespace (`# C#` now extracts the title `C#`), a fence
  line with an info string (` ```python `) no longer closes an open backtick
  fence, and 4+-space-indented fence lines are content rather than fences.
- Removed the dead single-edit path (`atomic_edit_file`/`replace_content`);
  `edit_content` (batch) is the only edit tool and now handles all encoding
  cases the dead path covered.

### Agent experience

- File discovery and gitignore filtering: a new `find_files` tool finds files
  by name glob across a directory tree, newest-first with size and modification
  metadata, budget-fitted like every other response. Nested `.gitignore` and
  `.ignore` files are now honored by default in `find_files`, `list_directory`,
  and `search_directory` (ignored directories pruned during descent, ignored
  files skipped), with a per-call `respect_gitignore` override and a
  `LARGEFILE_RESPECT_GITIGNORE` env default (true). Patterns anchor to their
  own ignore-file directory, `.ignore` overrides `.gitignore`, and deeper files
  override shallower ones; the static `LARGEFILE_IGNORED_DIR_PATTERNS` list
  stays active on top. Directory tools stop drowning budgets in generated files.
- Token-aware response budgets: `LARGEFILE_MAX_OUTPUT_TOKENS` (default 4000) now
  caps read/search responses by estimated tokens (4 ASCII chars per token,
  non-ASCII code points ~1 token each), and budgeted responses report
  `estimated_tokens`. `LARGEFILE_MAX_OUTPUT_BYTES` is deprecated and honored
  only as a fallback (converted at 4 bytes per token, ceiling); when both are
  set the token variable wins. CJK-heavy output is no longer under-priced ~4x
  against host context limits.
- Budget-accuracy fixes carried into the token unit: the always-include-first-
  result guards on `search_content` and `search_directory` are preserved (and
  pinned by tests), and the single-line cap now measures the tokens of what it
  actually emits instead of assuming 4 bytes per character.
- Server instructions: the initialize handshake now carries a short usage
  contract (overview -> search -> read -> preview-edit flow, `truncated` +
  `next_offset` continuation, absolute-path requirement, backup safety model).
- Absolute paths required: relative paths to file/directory tools are rejected
  with an actionable error instead of silently resolving against the server
  process CWD (`~/...` forms keep working).
- Recovery-oriented errors: missing-file and permission errors append a hint
  (`verify the path (list_directory) or use get_overview`); invalid regex
  errors name the offending pattern alongside the regex engine's message.

### Docs and registry

- `docs/examples.md` re-executed against the current API: examples updated to
  the `changes=[{search, replace}]` edit API, real `read_content` signature,
  dict-shaped results, and regex mode for alternation patterns; one change
  per occurrence and byte-budget continuation are documented as they behave.
  The full example set was re-executed once more against the final 1.0.0
  behavior (release gate) covering the token budget, gitignore-aware
  discovery, and fidelity fixes; no drift found.
- Official registry artifacts: `server.json` (schema 2025-12-11), the
  `mcp-name` ownership marker in `README.md`, and ready-to-paste directory
  listings (`docs/3rd-party/listings.md`).

### Packaging

- Grammar floors for the 0.5.0 languages raised to their behavior-verified
  versions: c-sharp 0.24.0, powershell 0.26.4, bash 0.25.1, c 0.24.2,
  cpp 0.23.4, ruby 0.23.1, php 0.25.2, kotlin 1.1.0. Older grammars keep
  their `>=0.21.0` floors.
- PyPI publishing switched to Trusted Publishing (OIDC): the workflow
  exchanges a short-lived token via `uv publish --trusted-publishing
  automatic` instead of a long-lived `PYPI_API_TOKEN`, scoped to the publish
  job only. Owners retire the legacy token after the first OIDC release.
- Test suite consolidated (~50 fewer tests, all regression pins kept; the
  sleep-driven backup tests now run instantly) with every `docs/examples.md`
  example re-verified against final behavior.

## 0.5.0

### Languages

- Semantic code navigation (outlines, semantic context, and `read_enclosing`) extended to C# (`.cs`), PowerShell (`.ps1`/`.psm1`), Bash (`.sh`/`.bash`), C/C++ (`.c`/`.h`, `.cpp`/`.cc`/`.cxx`/`.hpp`/`.hh`/`.hxx`), Ruby (`.rb`), PHP (`.php`), and Kotlin (`.kt`/`.kts`) via Tree-sitter. Bodyless C/C++ `struct`/`enum`/`class` type references are excluded from outlines and enclosing lookups; keyword-token node entries (`struct`, `impl`) that matched non-definitions were removed from `DEFINITION_NODE_TYPES` (Rust keeps its real `struct_item`/`impl_item` entries). Kotlin interfaces and PHP traits are outlined under their native kinds.
- JavaScript/TypeScript class methods now appear in outlines and semantic context with their names (`method_definition` name extraction accepted only `identifier`, but the grammars use `property_identifier`); outline, semantic context, and `read_enclosing` labels now agree for JS/TS methods.

### Name extraction fixes

- Definition names now come from the grammar's `name` field first, with the child-order scan kept as a fallback. This fixes labels that picked up the wrong identifier: C#/Java method outlines showed the return type instead of the method name (`public User Load()` outlined as `User()`), C# properties showed the property type (`property User`), and Ruby qualified names (`class A::B`, `module M::N`) and Ruby setter/operator methods (`def value=`, `def []`) were missing from outlines entirely.
- Ruby singleton methods keep their receiver: `def worker.run` no longer labels as `def self.worker`.
- Anonymous keyword tokens (node type `class`/`module`/`impl`) can no longer pass as definitions: `read_enclosing` on a Ruby or C# class declaration line now returns the whole class, not a one-line keyword, and Rust outlines no longer emit phantom `impl block` entries from keyword tokens.
- Kotlin member properties (`val created: Int = 0`) appear in outlines and enclosing lookups; function-local `val`/`var` declarations stay out and no longer hijack `read_enclosing` (it returns the enclosing function instead).
- C/C++ `typedef` blocks are outlined (`typedef Point`, including anonymous typedef'd structs), and header files list function prototypes in outlines (`count()`); function-pointer variables are excluded from both.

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
