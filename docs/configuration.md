# Configuration Guide

Environment-based configuration for the Largefile MCP Server.

## Overview

Largefile uses environment variables for all configuration to keep MCP tool signatures clean and simple. Set these variables before starting your MCP client.

Note: `context_lines` and `max_results` are per-call tool parameters, not environment variables - pass them on each `search_content` / `search_directory` call (`read_enclosing` takes `context_lines` but not `max_results`). `read_content` takes neither; its response size is bounded by `limit` in lines, head, and tail modes (semantic mode is bounded by the selected semantic chunk), and by the server's output token budget (`LARGEFILE_MAX_OUTPUT_TOKENS`) in all modes.

## File Processing

### Memory Thresholds

Control how files are accessed based on size:

```bash
# Memory loading threshold (default: 50MB)
LARGEFILE_MEMORY_THRESHOLD_MB=50

# Memory mapping threshold (default: 500MB)  
LARGEFILE_MMAP_THRESHOLD_MB=500
```

**File Access Strategy:**
- **< 50MB**: Loaded into memory
- **50-500MB**: Memory-mapped access
- **> 500MB**: Chunk-based streaming processing

### Line Handling

Configure long-line reporting and search output truncation:

```bash
# Threshold for get_overview long_lines statistics (default: 1000)
LARGEFILE_MAX_LINE_LENGTH=1000

# Display truncation length for search match and context lines (default: 500)
LARGEFILE_TRUNCATE_LENGTH=500
```

**Behavior:**
- `LARGEFILE_MAX_LINE_LENGTH` sets the `long_lines.threshold` metric reported by `get_overview`
- `LARGEFILE_TRUNCATE_LENGTH` truncates long match and context lines in search results
- Original file content is never modified; full lines remain available via `read_content`

### Response Token Budget

Cap how much data the search and read tools may return, measured in estimated tokens:

```bash
# Response token budget for search/read tools (default: 4000)
LARGEFILE_MAX_OUTPUT_TOKENS=4000
```

When a response would exceed this budget, results stop early and `truncated` is set (plus `next_offset` where the read can be resumed). Budgeted responses also report `estimated_tokens`, the estimated token count of the returned payload. The budget applies to `search_content` results, `read_content` windows, `get_overview` outlines, `read_enclosing` output, `list_directory` entries, `search_directory` per-file results, and `find_files` results.

Token counts use a documented approximation: 4 ASCII characters per token (ceiling), and each non-ASCII code point (CJK characters, emoji) counted as ~1 token. This keeps CJK-heavy output from silently overflowing host context limits, which a pure byte budget under-counts.

**Deprecated: `LARGEFILE_MAX_OUTPUT_BYTES`**

```bash
# Deprecated: converted to tokens at 4 bytes per token (ceiling), and
# ignored when LARGEFILE_MAX_OUTPUT_TOKENS is set
LARGEFILE_MAX_OUTPUT_BYTES=16000
```

The old byte-budget variable is honored only as a fallback: it is converted to tokens with `(bytes + 3) // 4`, so `16000` still behaves like the previous default. `LARGEFILE_MAX_OUTPUT_TOKENS` always wins when both are set; invalid values fall through to the next rule, and with neither variable set the default is 4000 tokens.

## Search Configuration

### Fuzzy Matching

Control fuzzy search sensitivity:

```bash
# Minimum similarity score for fuzzy matches (default: 0.8)
LARGEFILE_FUZZY_THRESHOLD=0.8
```

**Fuzzy Threshold Values:**
- `1.0`: Exact matches only
- `0.9`: Very strict fuzzy matching
- `0.8`: Balanced (default) - handles typos and formatting
- `0.7`: Loose matching - more results, lower precision
- `< 0.7`: Not recommended - too many false positives

### Regex Search Timeout

```bash
# Time budget for regex search execution, in seconds (default: 5)
LARGEFILE_SEARCH_TIMEOUT=5
```

Regex searches are bounded by this budget so pathological patterns cannot hang a session. The interrupting timer is available on POSIX platforms on the main thread (how the MCP server dispatches tools); in other embedders - worker threads or Windows - the budget is best-effort, checked between lines. When the budget is exhausted the search raises an error (`Search timed out after Ns ...`); it does not return a truncation flag. Values below 1 are clamped to 1.

### Performance Settings

```bash
# Chunk size for streaming large files (default: 8192 bytes)
LARGEFILE_STREAMING_CHUNK_SIZE=8192
```

## Tree-sitter Configuration

Control semantic analysis features:

```bash
# Enable/disable Tree-sitter parsing (default: true)
LARGEFILE_ENABLE_TREE_SITTER=true
```

**When to Disable Tree-sitter:**
- Working primarily with non-code text files
- Memory constraints in containerized environments
- Language not supported (falls back to text-based analysis)

## Backup and Safety

Configure automatic backup behavior:

```bash
# Directory for edit backups (default: ~/.largefile/backups)
LARGEFILE_BACKUP_DIR="/path/to/backups"

# Maximum number of backups to keep per file (default: 10)
LARGEFILE_MAX_BACKUPS=10
```

**Backup Behavior:**
- Automatic backup created before every edit operation (and before each revert)
- Backups named: `{filename}.{path_hash}.{id}` for uniqueness
- Old backups automatically cleaned up based on `MAX_BACKUPS`
- Use `revert_edit` tool to restore any backup

**Backup Naming Convention:**
```
example.py.a1b2c3d4.1764316000
│         │        │
│         │        └── Backup ID (Unix epoch; unique, subsecond resolution)
│         └── Path hash (first 8 chars of MD5 of the absolute path)
└── Original filename
```

## Error Recovery

Configure enhanced error messages when edits fail:

```bash
# Maximum similar matches to show on edit failure (default: 3)
LARGEFILE_SIMILAR_MATCH_LIMIT=3

# Minimum similarity score to include in suggestions (default: 0.6)
LARGEFILE_SIMILAR_MATCH_THRESHOLD=0.6
```

**Error Recovery Behavior:**
- When `edit_content` fails to find a pattern, it searches for similar lines
- Returns up to `SIMILAR_MATCH_LIMIT` suggestions with similarity scores
- Only shows matches above `SIMILAR_MATCH_THRESHOLD` (0.0-1.0 scale)
- Suggestions are actionable, e.g. "Found 2 similar pattern(s). Use one as your search text."

## Batch Editing

Configure batch edit limits:

```bash
# Maximum changes per batch edit call (default: 50)
LARGEFILE_MAX_BATCH_CHANGES=50
```

**Batch Editing Behavior:**
- Prevents excessively large batch operations
- All changes in a batch share a single backup
- All-or-nothing: if any change fails, nothing is written and the tool raises an error with per-change details
- Each edit creates an automatic backup, and `revert_edit` restores it

## Logging

Control logging output (logs go to stderr):

```bash
# Log level: DEBUG, INFO, WARNING, ERROR (default: WARNING)
LARGEFILE_LOG_LEVEL=WARNING
```

## Example Configurations

### High-Performance Setup

For fast machines with plenty of memory:

```bash
# Larger memory thresholds
LARGEFILE_MEMORY_THRESHOLD_MB=200
LARGEFILE_MMAP_THRESHOLD_MB=2000

# Looser fuzzy matching
LARGEFILE_FUZZY_THRESHOLD=0.7

# Larger chunks for streaming
LARGEFILE_STREAMING_CHUNK_SIZE=65536

# Longer regex search budget
LARGEFILE_SEARCH_TIMEOUT=10
```

### Memory-Constrained Environment

For containers or low-memory systems:

```bash
# Conservative memory usage
LARGEFILE_MEMORY_THRESHOLD_MB=10
LARGEFILE_MMAP_THRESHOLD_MB=50

# Smaller chunks
LARGEFILE_STREAMING_CHUNK_SIZE=4096
```

### Text-Only Processing

For non-code files or when Tree-sitter isn't needed:

```bash
# Disable semantic features
LARGEFILE_ENABLE_TREE_SITTER=false

# Focus on text search performance
LARGEFILE_FUZZY_THRESHOLD=0.8
```

### Development and Testing

For debugging and development:

```bash
# Verbose logging
LARGEFILE_LOG_LEVEL=DEBUG

# Preserve more history
LARGEFILE_MAX_BACKUPS=100

# Detailed truncation
LARGEFILE_MAX_LINE_LENGTH=500
LARGEFILE_TRUNCATE_LENGTH=200
```

## Configuration Validation

Check your configuration:

```bash
# Verify environment variables are set
env | grep LARGEFILE_

# Test with a sample file
echo "test content" > test.txt
# Use get_overview tool to verify settings are working
```

**Common Issues:**
- **Memory errors**: Reduce `MEMORY_THRESHOLD_MB`
- **Slow performance**: Increase chunk sizes or disable Tree-sitter
- **Too many/few search results**: Tune `FUZZY_THRESHOLD`, or pass `max_results` per call
- **Backup failures**: Check `BACKUP_DIR` permissions

## Performance Tuning

### Memory Optimization

1. **Profile your typical file sizes** - set thresholds appropriately
2. **Use streaming** - for files that don't need semantic analysis
3. **Lower `LARGEFILE_TRUNCATE_LENGTH`** - smaller responses, less context window usage

### Search Optimization

1. **Tune fuzzy threshold** - balance precision vs recall
2. **Limit context lines** - pass a smaller `context_lines` per call
3. **Use exact matching** - `fuzzy=false` per call for fastest results
4. **Narrow directory searches** - use `include_pattern` before searching large trees

### File Handling

1. **SSD storage** - dramatically improves memory-mapped performance
2. **Backup location** - use fast storage for `LARGEFILE_BACKUP_DIR`
3. **Cleanup** - adjust `LARGEFILE_MAX_BACKUPS` based on usage

## Directory Listing Configuration

Control the `list_directory` tool behaviour:

```bash
# Maximum total entries returned by list_directory (default: 200)
LARGEFILE_MAX_DIR_ENTRIES=200

# Comma-separated directory names that are always skipped (default shown)
LARGEFILE_IGNORED_DIR_PATTERNS=__pycache__,node_modules,.git

# Honor nested .gitignore/.ignore files in directory tools (default: true)
LARGEFILE_RESPECT_GITIGNORE=true
```

**Notes:**
- `LARGEFILE_MAX_DIR_ENTRIES` is a hard cap across all recursion depths combined.
- `LARGEFILE_IGNORED_DIR_PATTERNS` matches exact directory *names* (not paths or globs).
  Hidden directories (e.g. `.git`) are filtered independently by `include_hidden`.
- Entries are always listed directories-first, then files, each group sorted alphabetically.
- `LARGEFILE_RESPECT_GITIGNORE` composes with `LARGEFILE_IGNORED_DIR_PATTERNS`: the
  static list always applies, gitignore filtering is layered on top. When enabled,
  ignored directories are pruned during descent and ignored files skipped. Patterns
  anchor to the directory containing their ignore file (a `/cache` rule in `sub/.gitignore`
  matches `sub/cache`, not a root-level `cache`), `.ignore` overrides `.gitignore`, and
  deeper files override shallower ones. Set it to `false` (or pass
  `respect_gitignore=false` per call) to include generated files in listings and searches.

## Directory Search Configuration

Control the `search_directory` tool behaviour:

```bash
# Maximum total matches returned by search_directory (or files returned by find_files) (default: 100)
LARGEFILE_MAX_DIR_SEARCH_RESULTS=100

# Maximum number of files visited by search_directory / find_files before stopping (default: 10000)
# Prevents runaway walks on very large directory trees (e.g. searching /)
LARGEFILE_MAX_DIR_SEARCH_FILES=10000
```

**Notes:**
- `LARGEFILE_MAX_DIR_SEARCH_RESULTS` is a hard cap on *total matches* in `search_directory` (and default `max_results` in `find_files`).
  When reached, `truncated=True` and `truncated_at` indicates where scanning stopped.
- `LARGEFILE_MAX_DIR_SEARCH_FILES` is a hard cap on *files visited* (not matches).
  Protects against very deep or wide trees; `truncated=True` is set when triggered.
  `find_files` uses the same cap during its walk.
- `LARGEFILE_IGNORED_DIR_PATTERNS` is shared by `list_directory`, `search_directory`,
  and `find_files`.
- `LARGEFILE_RESPECT_GITIGNORE` is shared by `list_directory`, `search_directory`,
  and `find_files`; each tool accepts a per-call `respect_gitignore` override.
- `fuzzy=False` is the default for `search_directory`; enabling it on large trees
  can be slow. Use `include_pattern` to narrow the scope first.
