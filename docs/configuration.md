# Configuration

Set environment variables on the process that launches `largefile-mcp`. Reconnect after changes. The server reads settings at startup. Use an absolute backup directory outside the project and protect it like the files being edited.

## Reply size

With neither variable set, ordinary tool results have an 8,000-byte budget. This includes the serialized response envelope, request ID, escaped text, status, error information and newline. Initialization and discovery are separate. A client may impose its own display limit.

1. A valid `LARGEFILE_MAX_OUTPUT_TOKENS` takes precedence. Each unit grants four bytes. This estimates size without counting model tokens.
2. Otherwise `LARGEFILE_MAX_OUTPUT_BYTES` sets an exact byte budget. The Python server rounded this up to four-byte units.
3. If neither value is usable, the default applies. Integer values below one clamp to one unit. Unparseable values and conversion overflow fall through.

For example, an existing setting of 4,000 tokens selects 16,000 bytes even if the byte variable is set to 8,000. Remove the token variable to use the byte value. Remove both for the new default. With a tiny budget or a long request ID even mandatory status may not fit. Shorten the ID or raise the budget. A minimal protocol error may exceed an impossible limit.

## Server settings

| Variable | Default | Effect |
| --- | --- | --- |
| `LARGEFILE_BACKUP_DIR` | `.largefile/backups` in the user's home | Store for edit and revert backups. Use a real directory, with no symlink at its leaf |
| `LARGEFILE_MAX_BACKUPS` | 10 | Retained backups per target. A restore also creates a backup |
| `LARGEFILE_MAX_BATCH_CHANGES` | 50 | Maximum changes in one edit |
| `LARGEFILE_SEARCH_TIMEOUT` | 5 | Seconds for regex search, reads, navigation and mutations. Literal search and directory discovery do not use this deadline |
| `LARGEFILE_MAX_DIR_SEARCH_FILES` | 10,000 | File cap for search and name discovery. Check scan coverage when reached |
| `LARGEFILE_MAX_DIR_SEARCH_RESULTS` | 100 | Default row limit for multi-file search and name discovery, capped at 500 |
| `LARGEFILE_MAX_DIR_ENTRIES` | 200 | Default listing limit, capped at 1,000 |
| `LARGEFILE_RESPECT_GITIGNORE` | true | Default for nested `.gitignore` and `.ignore` rules |
| `LARGEFILE_IGNORED_DIR_PATTERNS` | `__pycache__,node_modules,.git` | Comma-separated directory names. Empty clears the static exclusions |
| `LARGEFILE_FUZZY_THRESHOLD` | 0.8 | Similarity threshold for optional fuzzy filename matching, clamped to 0 through 1 |
| `LARGEFILE_TRUNCATE_LENGTH` | 500 | Search snippet character limit, also bounded by 8,192 and the reply budget |
| `LARGEFILE_ENABLE_TREE_SITTER` | true | Parse supported code. Markdown navigation works independently |
| `LARGEFILE_MAX_LINE_LENGTH` | 1,000 | Long-line threshold for overview, in characters before the newline |

Positive integer settings clamp to at least one. For the two boolean settings, only `true` (case-insensitive) enables the feature when explicitly set.

## Moving from Python

The native reader streams data. `LARGEFILE_MEMORY_THRESHOLD_MB`, `LARGEFILE_MMAP_THRESHOLD_MB` and `LARGEFILE_STREAMING_CHUNK_SIZE` no longer select a read strategy. `LARGEFILE_SIMILAR_MATCH_LIMIT`, `LARGEFILE_SIMILAR_MATCH_THRESHOLD` and `LARGEFILE_LOG_LEVEL` have no native effect. Fuzzy filename matching never enables fuzzy edits or fuzzy content search.

Preserve the original store and target paths when upgrading. A new directory starts a separate history. After rollback use the saved native executable to [restore native backups](examples.md#restore-saved-bytes).
