# API Reference

Detailed documentation for the Largefile MCP Server tools.

## Overview

The Largefile MCP Server provides 9 tools for working with large text files:

| Tool | Purpose |
|------|---------|
| **get_overview** | File structure analysis with Tree-sitter semantic outline |
| **search_content** | Pattern search with fuzzy, regex, and invert matching |
| **read_content** | Targeted reading by offset, pattern, tail, or head mode |
| **read_enclosing** | Complete enclosing function, class, or Markdown section for a given line |
| **edit_content** | Batch search/replace editing with automatic backups |
| **revert_edit** | Recover from bad edits via backup restoration |
| **list_directory** | List directory contents with recursive depth and filtering |
| **search_directory** | Multi-file pattern search across directory trees |
| **find_files** | Find files by name glob across directory trees |

All tools require absolute file paths and support auto-detected text encoding.

## Tools

### get_overview

Analyze file structure with semantic outline and search hints.

**Signature:**
```python
def get_overview(
    absolute_file_path: str,
    changed_lines: list[list[int | str]] | None = None,
) -> dict
```

**Parameters:**
- `absolute_file_path`: Absolute path to the file (required)
- `changed_lines` (optional): List of changed line ranges from a diff. Each entry is `[start, end]` or `[start, end, type]` where `type` is `"added"`, `"modified"`, or `"removed"`. Defaults to `"modified"` when type is omitted. Example: `[[10, 15, "added"], [45, 52]]`.

**Returns:** Dictionary with:
- `line_count`: Total lines in file
- `file_size`: File size in bytes
- `encoding`: Auto-detected file encoding (or `None` for binary)
- `content_hash`: Full 64-character lowercase SHA-256 hex digest of raw file bytes on disk (or `None` for binary files)
- `is_binary`: `True` if file appears to be binary
- `binary_hint`: Hint about binary type (e.g., "image", "compressed") or `None`
- `long_lines`: Object with detailed long line statistics
- `outline`: Flat list of definitions via Tree-sitter (or ATX heading sections for Markdown, with `end_line` running through the line before the next equal/higher heading or EOF), sorted by line number
- `outline_status`: `"ok"` (a semantic outline was produced - Tree-sitter parse and extraction, or the Markdown heading extractor), `"parse_failed"` (the semantic parse failed, e.g. the file has syntax errors, and a plain-text fallback outline was returned), or `"unsupported_language"` (no parser or heading extractor for this file type)
- `search_hints`: Suggested search patterns for exploration
- `warning` (binary files only): Message noting that text operations may not work correctly
- `encoding_warning` (when present): Warning when fallback decoding was used (e.g. `cp1252` or UTF-8 replacement characters)
- `changed_symbols` (int, when `changed_lines` provided for a supported language): Number of outline symbols that overlap with changed lines
- `changed_lines_status` (when `changed_lines` provided for an unsupported language): `"unsupported"` (`changed_symbols` is omitted)
- `truncated` + `outline_truncated` (when present): The outline list hit the response token budget and was cut short; `outline` reflects only the items returned
- `estimated_tokens`: Estimated tokens of the returned payload (the outline is budget-fitted)

For binary files the response returns early: `line_count` is 0, `encoding` and `content_hash` are `None`, `outline` and `search_hints` are empty, and a `warning` key explains the detection and why `content_hash` was not computed. Passing `changed_lines` on a binary file raises a tool error.

When `changed_lines` is provided, each outline item gains a `changes` field: `"added"`, `"modified"`, `"removed"`, or `null`.

**Long Lines Object:**
```python
{
    "has_long_lines": True,  # Any line exceeds threshold
    "count": 47,  # Number of long lines
    "max_length": 15000,  # Longest line length
    "threshold": 1000,  # Configured threshold
}
```

**Example:**
```python
overview = get_overview("/path/to/large_file.py")
print(f"File has {overview['line_count']} lines")

# Check for binary file
if overview["is_binary"]:
    print(f"Binary file detected: {overview['binary_hint']}")
else:
    for item in overview["outline"]:
        print(f"{item['type']}: {item['name']} at line {item['line_number']}")

# Check for long lines
if overview["long_lines"]["has_long_lines"]:
    print(
        f"Warning: {overview['long_lines']['count']} lines exceed {overview['long_lines']['threshold']} chars"
    )
```

**Diff-Aware Overview Example:**
```python
# Pass changed line ranges from a diff to highlight affected symbols
overview = get_overview(
    "/path/to/src/auth.py", changed_lines=[[10, 15, "added"], [45, 52, "modified"]]
)
print(f"{overview['changed_symbols']} symbols affected by changes")

# Each outline item includes a "changes" field when changed_lines is provided
for item in overview["outline"]:
    if item["changes"]:
        print(f"{item['name']} ({item['type']}): {item['changes']}")
# Output:
# 2 symbols affected by changes
# create_session (function): added
# validate_token (function): modified
```

### search_content

Find patterns with fuzzy matching, regex, and semantic context.

**Signature:**
```python
def search_content(
    absolute_file_path: str,
    pattern: str,
    max_results: int = 20,
    context_lines: int = 2,
    fuzzy: bool | None = None,
    regex: bool = False,
    case_sensitive: bool = False,
    invert: bool = False,
    count_only: bool = False,
) -> dict
```

**Parameters:**
- `absolute_file_path`: Absolute path to the file (required)
- `pattern`: Search pattern - exact text, fuzzy match, or regex (required)
- `max_results`: Maximum number of results to return, 1-500 (default: 20)
- `context_lines`: Number of context lines before/after match, 0-50 (default: 2)
- `fuzzy`: Enable fuzzy matching (default: `null` = auto: on for text search, off for regex)
- `regex`: Enable Python regex pattern matching (default: False)
- `case_sensitive`: Case-sensitive matching for exact and regex modes (default: False). In fuzzy mode, exact matches honor this setting too; fuzzy similarity scoring is inherently case-sensitive, so case differences lower the score.
- `invert`: Return non-matching lines like `grep -v` (default: False)
- `count_only`: Return only match count, not content (default: False)

**Note:** `regex` and `fuzzy` are mutually exclusive. `regex=True` disables fuzzy automatically. If `fuzzy=True` is passed explicitly alongside `regex=True`, fuzzy is ignored and the response carries a `warnings` entry explaining the override.

**Note:** Regex searches run under a time budget (`LARGEFILE_SEARCH_TIMEOUT`, default 5 seconds) so pathological patterns cannot hang the search; see the [Configuration Guide](configuration.md).

Match and context lines are capped at 500 characters each; truncated lines carry a `truncated: true` flag. Responses are also capped by an overall token budget (`LARGEFILE_MAX_OUTPUT_TOKENS`): when the budget truncates a response, `truncated` is set (and `next_offset` is provided where the read can be resumed).

**Returns (Standard Mode):** Dictionary with:
- `results`: List of search results (see below)
- `total_matches`: Total matches found
- `pattern`: The search pattern used
- `fuzzy_enabled`, `regex_enabled`, `case_sensitive`, `inverted`: Search options used (effective values after auto-resolution)
- `warnings`: Array of warnings (if any, e.g. explicit `fuzzy=true` ignored under regex)
- `encoding_warning` (when present): Warning when fallback decoding was used
- `estimated_tokens`: Estimated tokens of the returned payload (the results list is budget-fitted)

**Returns (count_only Mode):** Dictionary with:
- `count`: Number of matches found
- `pattern`: The search pattern used
- `fuzzy_enabled`, `regex_enabled`, `case_sensitive`, `inverted`: Search options used (effective values)
- `warnings`: Array of warnings about ignored parameters (if any)

**Search Result Object:**
- `line_number`: Line where match was found
- `match`: The matching text (truncated if >500 chars)
- `context_before`: Lines before the match (each capped at 500 chars)
- `context_after`: Lines after the match (each capped at 500 chars)
- `semantic_context`: Tree-sitter context (e.g., "inside function foo()")
- `similarity_score`: Fuzzy match score (0.0-1.0, 1.0 for exact matches)
- `truncated`: True if match text was truncated for display
- `match_type`: "exact", "fuzzy", or "regex" (with an `_inverted` suffix, e.g. "exact_inverted", when `invert=True`)

**Examples:**
```python
# Exact search (disable fuzzy for precise matching)
results = search_content("/path/to/file.py", "def process_data", fuzzy=False)

# Fuzzy search handles typos and variations
results = search_content("/path/to/file.py", "proces_data", fuzzy=True)
for r in results["results"]:
    print(f"Line {r['line_number']}: {r['match']} (score: {r['similarity_score']})")

# Regex search for IP addresses
results = search_content(
    "/path/to/server.log",
    r"\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}",
    regex=True,
    fuzzy=False,
)

# Count errors without returning content (efficient for large files)
result = search_content("/path/to/app.log", "ERROR", count_only=True, fuzzy=False)
print(f"Found {result['count']} errors")

# Case-insensitive search
results = search_content("/path/to/file.py", "error", case_sensitive=False, fuzzy=False)

# Find non-DEBUG lines (invert matching like grep -v)
results = search_content("/path/to/app.log", "DEBUG", invert=True, fuzzy=False)
```

### read_content

Read targeted content by line offset, search pattern, or from file ends.

**Signature:**
```python
def read_content(
    absolute_file_path: str,
    offset: int = 1,
    limit: int = 100,
    pattern: str | None = None,
    mode: str = "lines",
) -> dict
```

**Parameters:**
- `absolute_file_path`: Absolute path to the file (required)
- `offset`: Starting line number, 1-indexed (default: 1)
- `limit`: Maximum lines to return (default: 100)
- `pattern`: Optional search pattern to locate starting position
- `mode`: Reading mode (default: "lines")

**Reading Modes:**
| Mode | Description | Uses offset | Uses limit | Uses pattern |
|------|-------------|-------------|------------|--------------|
| `"lines"` | Read from specific line offset | Yes | Yes | Optional |
| `"semantic"` | Read complete semantic blocks via Tree-sitter | As start hint | No | Optional |
| `"tail"` | Read last N lines from end (efficient for logs) | Ignored | Yes (N lines) | No |
| `"head"` | Read first N lines from start | Ignored | Yes (N lines) | No |

**Returns:** Dictionary with:
- `content`: The requested content string
- `start_line`, `end_line`: Line range of returned content
- `lines_returned`: Number of lines returned
- `total_lines`: Total lines in file
- `mode`: The mode used
- `content_hash`: Full 64-character lowercase SHA-256 hex digest of raw file bytes on disk (present across all modes so callers can verify cached line ranges still match disk)
- `truncated`: True if more content exists beyond limit (lines mode), or if the response hit the token budget
- `next_offset`: Line to resume from when a token budget truncated the response (all modes)
- `estimated_tokens`: Estimated tokens of the returned payload (the content window is budget-fitted)
- `encoding_warning`: Present when the file had to be decoded with a fallback encoding (e.g. non-UTF-8 bytes); names the encoding used
- `warnings`: Array of warnings about ignored parameters (if any)
- Pattern match info (if pattern used): `pattern`, `match_line`, `similarity_score`

**Examples:**
```python
# Read from specific line offset
content = read_content("/path/to/file.py", offset=100, limit=50)
# Returns lines 100-149

# Read first 200 lines (head mode)
content = read_content("/path/to/file.py", limit=200, mode="head")

# Read last 500 lines of a log file (tail mode - efficient, no full scan)
content = read_content("/path/to/production.log", limit=500, mode="tail")
# Returns: {"content": "...", "start_line": 149501, "end_line": 150000, ...}

# Read around a search pattern
content = read_content("/path/to/file.py", pattern="def main", limit=50)
# Returns 50 lines starting near the match

# Read complete function using semantic mode
content = read_content("/path/to/file.py", pattern="def process_data", mode="semantic")
# Returns the entire function definition
```

### read_enclosing

Find the complete enclosing function, class, or Markdown section for a specific line number.

**Signature:**
```python
def read_enclosing(
    absolute_file_path: str,
    line: int,
    depth: int = 1,
    context_lines: int = 40,
) -> dict
```

**Parameters:**
- `absolute_file_path`: Absolute path to the file (required)
- `line`: Line number to find the enclosing definition for, 1-indexed (required)
- `depth`: Nesting depth - 1 = innermost definition/section, 2 = parent (e.g., the class containing a method, or `h2` containing `h3`). If depth exceeds the available nesting, the outermost definition/section found is returned (default: 1)
- `context_lines`: Lines of context for the fallback window when no enclosing definition exists (default: 40)

**Behavior:** Uses Tree-sitter to walk up the AST from the target line to the nearest enclosing definition (function, method, class, struct, interface, etc.) for supported code languages (Python, JavaScript/JSX, TypeScript/TSX, Rust, Go, Java, C#, PowerShell, Bash, C/C++, Ruby, PHP, and Kotlin), and walks ATX heading sections for Markdown (`.md`, `.markdown`). For unsupported languages, top-level code, or Markdown preamble before the first heading, the tool falls back to a centered context window of `context_lines` lines (shifted backward when clipped at end of file).

**Returns:** Dictionary with:
- `content`: The enclosing definition's complete text (or the fallback context window)
- `start_line`, `end_line`: Line range of returned content
- `lines_returned`: Number of lines returned
- `total_lines`: Total lines in file
- `mode`: `"enclosing"` when a definition or Markdown section was found, `"context_window"` for the fallback
- `enclosing_symbol`: Human-readable label of the enclosing definition or ATX heading (e.g. `"def process_data()"`, `"class UserModel"`, `"## Setup"`), or `null` in fallback mode
- `content_hash`: Full 64-character lowercase SHA-256 hex digest of raw file bytes on disk
- `encoding_warning` (when present): Warning when fallback decoding was used
- `truncated` + `next_offset` (when present): The returned text hit the response token budget and was cut short; `next_offset` is the line to resume from
- `estimated_tokens`: Estimated tokens of the returned payload (the content window is budget-fitted)

**Examples:**
```python
# Get the function containing line 42
result = read_enclosing("/path/to/file.py", line=42)
print(
    f"{result['enclosing_symbol']}: lines {result['start_line']}-{result['end_line']}"
)

# Get the class containing a method (walk up one more level)
result = read_enclosing("/path/to/file.py", line=42, depth=2)

# Unsupported language or top-level code: falls back to a context window
result = read_enclosing("/path/to/data.txt", line=100, context_lines=20)
# result["mode"] == "context_window"
```

### edit_content

Edit files using search/replace with fuzzy matching and automatic backups.

**Signature:**
```python
def edit_content(
    absolute_file_path: str,
    changes: list[dict],
    fuzzy: bool = True,
    preview: bool = False,
) -> dict
```

**Parameters:**
- `absolute_file_path`: Absolute path to the file (required)
- `changes`: Array of change objects (required)
- `fuzzy`: Enable fuzzy matching (default: True, can be overridden per-change)
- `preview`: Dry-run mode - show the diff without applying changes (default: False, meaning changes are applied immediately)

By default `edit_content` applies changes right away: it creates an automatic backup first, writes the file atomically, and returns the unified diff in the `preview` field so you can verify what changed (with `backup_created` set in the response). Pass `preview=true` for a dry run that shows the diff without touching the file.

**Encoding preservation:** Edits write back in the file's detected encoding: a cp1252 file stays cp1252, CRLF line endings and UTF-16/UTF-8 BOMs are preserved, and no edit transcodes a file to UTF-8 behind your back. If the file contains bytes that no supported encoding can decode, the edit is refused with an error rather than silently rewriting those bytes as replacement characters (reads surface the same condition via `encoding_warning` fields). Backups are byte-exact copies, so `revert_edit` restores the original bytes exactly.

**Validation:** Invalid input raises a tool error immediately: an empty `changes` array, more than `LARGEFILE_MAX_BATCH_CHANGES` (50) changes, or a change missing its `search` or `replace` field. A change with invalid content (empty `search`, `search` == `replace`, oversized text) fails that change and, since batches are all-or-nothing, errors the whole batch before anything is written.

**Change Object:**
```python
{
    "search": "text to find",  # Required
    "replace": "replacement text",  # Required
    "fuzzy": True,  # Optional: override global fuzzy setting
}
```

**Returns:** Dictionary with:
- `success`: True if all changes succeeded
- `changes_applied`: Count of successful changes
- `changes_failed`: Count of failed changes (always 0 on a successful write - failed batches raise an error)
- `results`: Per-change results with individual status
- `preview`: Unified diff of the changes (returned for verification even when applied)
- `backup_created`: Backup path (set when changes were applied; automatic backups make every edit reversible via `revert_edit`)

Batches are all-or-nothing: when any change fails with `preview=False` (the default), the tool raises an MCP tool error (`isError=true`) whose message summarizes applied/failed counts and lists per-change errors plus `similar_matches` so the caller can self-correct. Nothing is written to the file in that case. Preview mode (`preview=True`) always returns the result dictionary without raising.

**Per-Change Result:**
- `index`: Position in changes array
- `success`: True if this change succeeded
- `line_number`: Line where change occurred (if successful)
- `match_type`: "exact" or "fuzzy"
- `similarity`: Fuzzy match score (if used)
- `error`: Failure reason (e.g. "Pattern not found", "Overlaps with change 0")
- `similar_matches`: Suggestions if change failed (see Enhanced Errors below)

**Examples:**
```python
# Single edit - applied immediately, creates an automatic backup
result = edit_content(
    "/path/to/file.py", changes=[{"search": "old_name", "replace": "new_name"}]
)
print(result["preview"])  # unified diff of what was applied
print(f"Backup created at: {result['backup_created']}")

# Dry-run first if you want to inspect the diff before applying
result = edit_content(
    "/path/to/file.py",
    changes=[{"search": "old_name", "replace": "new_name"}],
    preview=True,
)
print(result["preview"])

# Apply the change (default preview=False: applies immediately, creates backup)
result = edit_content(
    "/path/to/file.py", changes=[{"search": "old_name", "replace": "new_name"}]
)
print(f"Backup created at: {result['backup_created']}")

# Batch edit - multiple changes atomically
result = edit_content(
    "/path/to/file.py",
    changes=[
        {"search": "old_func_1", "replace": "new_func_1"},
        {"search": "old_func_2", "replace": "new_func_2"},
        {"search": "exact_match_only", "replace": "replacement", "fuzzy": False},
    ],
)

# Check individual results
for r in result["results"]:
    status = "OK" if r["success"] else f"FAILED: {r.get('error')}"
    print(f"Change {r['index']}: {status}")
```

**Enhanced Error Messages:**

When a change cannot be matched, the batch fails as a whole: nothing is written and the tool raises an MCP tool error. The error message summarizes the failure and lists per-change errors plus similar-pattern suggestions to help fix typos (in preview mode the same information is returned as a result dictionary instead of raising):
```python
# Raises a tool error (isError=true) with a message like:
#
#   Edit failed: Batch edit failed: 1 of 2 changes failed; no changes were written.
#   - change 0: Pattern not found
#     similar at line 1 (91% match): def process_data():
#     similar at line 4 (78% match): def process_data_batch():
#
#   Suggestion: Check that the search text exists in the file
```

The similar-match suggestions include the line number, the line content (truncated to 100 chars), and a similarity score (0.0-1.0).

### revert_edit

Recover from bad edits by reverting to a previous backup state.

**Signature:**
```python
def revert_edit(
    absolute_file_path: str,
    backup_id: str | None = None
) -> dict
```

**Parameters:**
- `absolute_file_path`: Absolute path to the file to revert (required)
- `backup_id`: Backup ID to restore (optional, defaults to most recent)

**Behavior:** Failures (file missing, no backups found, unknown `backup_id`, filesystem errors) raise MCP tool errors - they are not returned as structured results. Before reverting, the current file state is saved as a new backup, so a revert is itself reversible.

**Returns:**
- `success`: True if revert succeeded
- `reverted_to`: Info about the backup that was restored
- `current_saved_as`: Info about backup created from current state (before revert)
- `available_backups`: List of all available backups for this file

**Example:**
```python
# Revert to most recent backup
result = revert_edit("/path/to/file.py")
print(f"Reverted to: {result['reverted_to']['timestamp']}")
print(f"Current state saved as: {result['current_saved_as']['id']}")

# Revert to a specific backup (use an ID from a previous response)
result = revert_edit("/path/to/file.py", backup_id="1764316000")

# Check available backups
for backup in result["available_backups"]:
    print(f"{backup['id']}: {backup['timestamp']} ({backup['size']} bytes)")
```

**Backup Info Structure:**
```python
{
    "id": "1764316000",  # Epoch-based unique backup ID for revert_edit
    "timestamp": "2025-11-28T12:26:40",  # ISO 8601 timestamp
    "size": 4523,  # File size in bytes
    "path": "/home/user/.largefile/backups/file.a1b2c3d4.1764316000",
}
```

Backup IDs are epoch-based strings (unique per backup; subsecond resolution since 0.4.0), so do not assume a fixed digit count - always take IDs from a previous response. Backup files live under `~/.largefile/backups/` (configurable via `LARGEFILE_BACKUP_DIR`) and are named `{filename}.{path_hash}.{id}`, where `path_hash` is the first 8 characters of the MD5 hash of the file's absolute path (this keeps same-named files in different directories from colliding).

### list_directory

List directory contents with optional recursive depth control.

**Signature:**
```python
def list_directory(
    absolute_dir_path: str,
    max_depth: int = 1,
    max_entries: int | None = None,
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict
```

**Parameters:**
- `absolute_dir_path`: Absolute path to the directory to list (required)
- `max_depth`: How many levels deep to recurse (default: 1 = direct children only)
- `max_entries`: Maximum total entries to return, 1-1000 (default: server config, 200)
- `include_hidden`: Include entries starting with `.` (default: False)
- `respect_gitignore`: Honor nested `.gitignore`/`.ignore` files when filtering (default: server default from `LARGEFILE_RESPECT_GITIGNORE`, true)

**Returns:** Dictionary with:
- `path`: Absolute path of the listed directory
- `entries`: List of entry objects (see below)
- `total_files`: Number of files found
- `total_dirs`: Number of directories found
- `truncated`: True if `max_entries` or the response token budget was reached before listing all entries
- `truncated_at`: Path or entry name where truncation occurred (if `truncated`)
- `estimated_tokens`: Estimated tokens of the returned payload (the entries list is budget-fitted)

**Entry Object:**
- `name`: Relative name from the listing root (e.g. `"src/utils.py"` at depth 2)
- `type`: `"file"` or `"dir"`
- `size_bytes`: File size in bytes (0 for directories)
- `child_count`: Number of visible children for directories (null for files)

**Example:**
```python
# List direct children
result = list_directory("/path/to/project")
for entry in result["entries"]:
    if entry["type"] == "dir":
        print(f"{entry['name']}/ ({entry['child_count']} children)")
    else:
        print(f"{entry['name']} ({entry['size_bytes']} bytes)")

# Recurse two levels deep
result = list_directory("/path/to/project", max_depth=2, include_hidden=True)
print(f"Found {result['total_files']} files, {result['total_dirs']} dirs")
```

Directories are listed before files, sorted alphabetically within each group. `__pycache__`, `node_modules`, and `.git` are ignored by default (configurable via `LARGEFILE_IGNORED_DIR_PATTERNS`), and nested `.gitignore`/`.ignore` rules are honored on top of that static list (disable per call with `respect_gitignore=false` or globally via `LARGEFILE_RESPECT_GITIGNORE=false`).

### search_directory

Search for a pattern across all files in a directory tree.

**Signature:**
```python
def search_directory(
    absolute_dir_path: str,
    pattern: str,
    include_pattern: str = "*",
    max_results: int | None = None,
    context_lines: int = 2,
    fuzzy: bool | None = None,
    regex: bool = False,
    case_sensitive: bool = False,
    invert: bool = False,
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict
```

**Parameters:**
- `absolute_dir_path`: Absolute path to the directory to search (required)
- `pattern`: Search pattern: exact text, fuzzy match, or regex (required)
- `include_pattern`: fnmatch glob matched against file names (default: `"*"`). Examples: `"*.py"`, `"*.md"`, `"*.ts"`
- `max_results`: Total match cap across all files, 1-500 (default: `LARGEFILE_MAX_DIR_SEARCH_RESULTS = 100`)
- `context_lines`: Lines of context before/after each match, 0-50 (default: 2)
- `fuzzy`: Enable fuzzy matching (expensive on large trees; narrow with `include_pattern` first; default: `null` = False). Explicit `fuzzy=True` alongside `regex=True` is ignored and the response carries a `warnings` entry
- `regex`: Enable Python regex matching (default: False)
- `case_sensitive`: Case-sensitive matching (default: False)
- `invert`: Return non-matching lines like `grep -v` (default: False)
- `include_hidden`: Include dot-files and dot-directories (default: False)
- `respect_gitignore`: Honor nested `.gitignore`/`.ignore` files when filtering files (default: server default from `LARGEFILE_RESPECT_GITIGNORE`, true)

**Returns:** Dictionary with:
- `results`: List of per-file result objects (see below)
- `total_matches`: Total matches across all files
- `files_searched`: Number of files actually searched
- `files_with_matches`: Number of files that had at least one match
- `truncated`: True if cap was reached before finishing
- `truncated_at`: Relative path of file where truncation occurred (if `truncated`)
- `estimated_tokens`: Estimated tokens of the returned payload (the per-file groups are budget-fitted)
- `pattern`: The search pattern used
- `include_pattern`: The file glob pattern used to filter files
- `path`: The absolute directory searched
- `warnings`: Array of warnings (if any, e.g. explicit `fuzzy=true` ignored under regex)

**Per-file Result Object:**
- `file`: Relative path from the search root (e.g. `"src/tools.py"`)
- `matches`: List of match objects, same structure as `search_content` results minus `semantic_context`

**Examples:**
```python
# Find all TODO comments in Python files
result = search_directory(
    "/path/to/project", "TODO", include_pattern="*.py", fuzzy=False
)
for file_result in result["results"]:
    print(f"{file_result['file']}: {len(file_result['matches'])} TODOs")

# Case-insensitive search (explicit)
result = search_directory(
    "/path/to/project", "error", case_sensitive=False, fuzzy=False
)

# Regex pattern across TypeScript files
result = search_directory(
    "/path/to/project",
    r"console\.(log|warn|error)",
    include_pattern="*.ts",
    regex=True,
    fuzzy=False,
)

# Find non-test files that import a specific module (invert not useful here, but invert works)
result = search_directory(
    "/path/to/src", "import React", include_pattern="*.tsx", fuzzy=False
)
print(
    f"Searched {result['files_searched']} files, found {result['total_matches']} matches"
)
print(f"Truncated: {result['truncated']}")
```

Files ignored by nested `.gitignore`/`.ignore` rules are not searched by default (`respect_gitignore=false` to include them); `__pycache__`, `node_modules`, and `.git` are always skipped via the static list.

### find_files

Find files by name across a directory tree, newest-first with metadata.

**Signature:**
```python
def find_files(
    absolute_dir_path: str,
    pattern: str,
    fuzzy: bool | None = None,
    max_depth: int | None = None,
    max_results: int | None = None,
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict
```

**Parameters:**
- `absolute_dir_path`: Absolute path to the directory to search (required)
- `pattern`: fnmatch glob matched against file names (required). Examples: `"*.log"`, `"config*.py"`
- `fuzzy`: Enable fuzzy name matching for typo'd file names (default: `null` = False). With `fuzzy=True`, names close to a literal pattern also match (`"confg.py"` finds `"config.py"`)
- `max_depth`: How many levels deep to recurse (default: unbounded, hard-capped by `LARGEFILE_MAX_DIR_SEARCH_FILES`)
- `max_results`: Maximum files returned, 1-500 (default: `LARGEFILE_MAX_DIR_SEARCH_RESULTS = 100`)
- `include_hidden`: Include dot-files and dot-directories (default: False)
- `respect_gitignore`: Honor nested `.gitignore`/`.ignore` files when filtering (default: server default from `LARGEFILE_RESPECT_GITIGNORE`, true)

**Returns:** Dictionary with:
- `results`: List of per-file objects, newest-first, each with:
  - `path`: Absolute path of the file
  - `size_bytes`: File size in bytes
  - `modified_time`: ISO 8601 modification timestamp
- `total_matches`: Number of matching files found (before result caps)
- `truncated`: True if a cap (`max_results`, the files-visited cap, or the response budget) cut the walk short
- `truncated_at`: Path where truncation occurred (if `truncated`)
- `pattern`: The glob pattern used
- `fuzzy_enabled`: Whether fuzzy name matching was active
- `path`: The absolute directory searched
- `estimated_tokens`: Estimated tokens of the returned payload

File contents are never read; only name matching and metadata are used.

**Examples:**
```python
# Find all log files (gitignored ones excluded by default)
result = find_files("/path/to/project", "*.log")
for entry in result["results"]:
    print(f"{entry['path']} ({entry['size_bytes']} bytes, {entry['modified_time']})")

# Find recently changed Python files, including ignored ones
result = find_files("/path/to/project", "*.py", respect_gitignore=False)

# Find a file with a typo'd name
result = find_files("/path/to/project", "confg.py", fuzzy=True)

# Limit depth and result count
result = find_files("/path/to/project", "*.ts", max_depth=2, max_results=20)
print(
    f"Found {result['total_matches']} files, returned {len(result['results'])} (truncated: {result['truncated']})"
)
```

## Data Models

### FileOverview
```python
{
    "line_count": 1500,
    "file_size": 45000,
    "encoding": "utf-8",
    "content_hash": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    "is_binary": False,
    "binary_hint": None,
    "long_lines": {
        "has_long_lines": True,
        "count": 47,
        "max_length": 15000,
        "threshold": 1000,
    },
    "outline": [...],
    "outline_status": "ok",
    "search_hints": [...],
}
```

Binary files return `encoding: null`, `content_hash: null`, `is_binary: true` with a `binary_hint`, an empty `outline`, and a `warning` key.

### SearchResult
```python
{
    "line_number": 42,
    "match": "def process_data(self, items):",
    "context_before": ["", "class DataProcessor:"],
    "context_after": ["    for item in items:", "        ..."],
    "semantic_context": "inside class DataProcessor",
    "similarity_score": 1.0,
    "truncated": False,
    "match_type": "exact",
}
```

### EditResult
```python
{
    "success": True,
    "changes_applied": 3,
    "changes_failed": 0,
    "results": [
        {"index": 0, "success": True, "line_number": 42, "match_type": "exact"},
        {
            "index": 1,
            "success": True,
            "line_number": 87,
            "match_type": "fuzzy",
            "similarity": 0.95,
        },
        {"index": 2, "success": True, "line_number": 156, "match_type": "exact"},
    ],
    "preview": "--- before\n+++ after\n...",
    "backup_created": "/home/user/.largefile/backups/file.a1b2c3d4.1764316000",
}
```

### BackupInfo
```python
{
    "id": "1764316000",
    "timestamp": "2025-11-28T12:26:40",
    "size": 4523,
    "path": "/home/user/.largefile/backups/file.a1b2c3d4.1764316000",
}
```

## Error Handling

On failure, tools raise MCP tool errors (responses with `isError=true`). The error message describes what went wrong and includes an actionable `Suggestion:` line (added by the shared tool error handler):

```text
File access failed: Cannot access file /path/to/file.py: [Errno 2] No such file or directory - verify the path (list_directory) or use get_overview

Suggestion: Check file path and permissions
```

**Common Error Types:**
- **File Access**: File not found (with a recovery hint), permission denied, relative path rejected (file and directory tools require absolute paths), encoding issues
- **Search**: Invalid regex (regex+fuzzy input conflicts resolve automatically with a warning, not an error)
- **Edit**: Pattern not found (with similar-match suggestions), write permission denied, backup failed, invalid change objects, failed batch (all-or-nothing: nothing is written)
- **Tree-sitter**: Parsing failed, language not supported

**Error Recovery:**
- Tools gracefully degrade when Tree-sitter is unavailable
- Fuzzy matching can be disabled for exact-only searches
- Edit operations create automatic backups before making changes
- `revert_edit` restores any backup; the pre-revert state is itself saved as a new backup
- Failed edit searches include similar matches in the error message to help identify typos

## Performance Considerations

**File Size Handling:**
- Files <50MB: Loaded into memory for fastest access
- Files 50-500MB: Memory-mapped for efficient searching
- Files >500MB: Streaming access with chunked processing

**Search Performance:**
- Exact matches: O(n) scan over file lines
- Fuzzy matches: O(n*m) with configurable similarity threshold
- Regex matches: O(n) with Python re module, under a time budget (`LARGEFILE_SEARCH_TIMEOUT`, default 5s)
- Tree-sitter parsing: fast for typical source files, with a text-based outline fallback on failure

**Memory Usage:**
- Small files: File size + parsing overhead
- Large files: Minimal memory footprint via streaming
- Responses are capped by token budgets with explicit `truncated` flags

**Configuration:**
See [Configuration Guide](configuration.md) for performance tuning options.
