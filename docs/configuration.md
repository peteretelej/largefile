# Configuration

The server reads environment variables at startup. Set them on the process that launches `largefile-mcp`, then reconnect. In clients that support `mcpServers` and `env`, you can set a larger reply budget and keep more backups for this server alone.

```json
{
  "mcpServers": {
    "largefile": {
      "command": "largefile-mcp",
      "env": {
        "LARGEFILE_MAX_OUTPUT_BYTES": "16000",
        "LARGEFILE_MAX_BACKUPS": "20"
      }
    }
  }
}
```

If you launch through uvx, keep your existing `command` and `args` and add just the `env` object.

## Reply size

With neither variable set, ordinary tool results have an 8,000-byte budget. This includes the serialized response envelope, request ID, escaped text, status, error information and newline. Initialization and discovery are separate. A client may impose its own display limit.

1. A valid `LARGEFILE_MAX_OUTPUT_TOKENS` takes precedence. Each unit grants four bytes. This estimates size without counting model tokens.
2. Otherwise `LARGEFILE_MAX_OUTPUT_BYTES` sets an exact byte budget. The Python server rounded this up to four-byte units.
3. If neither value is usable, the default applies. Integer values below one clamp to one unit. Unparseable values and conversion overflow fall through.

For example, a 4,000-token setting selects 16,000 bytes even if the byte variable is set to 8,000. Remove the token variable to use the byte value. Remove both for the default.

If a reply says `delivery=clipped`, [continue the page](API.md#continue-a-page) or ask for a smaller result. A tiny budget or long request ID can leave too little room for mandatory status. Shorten the ID or raise the budget. A minimal protocol error may exceed an impossible limit.

## Backup storage

The default store is `.largefile/backups` in the launching user's home directory. For a custom store, set `LARGEFILE_BACKUP_DIR` to an absolute path outside the project. Use a real directory, with no symlink at its leaf. Backups contain the original file bytes and need the same access controls as the files you edit.

Restoring a backup creates another backup and counts toward the per-file retention limit. Keep the same paths, store and user when upgrading. A new directory starts a separate history. After rollback, use the saved native executable to [restore native backups](examples.md#restore-saved-bytes).

## Server settings

| Variable | Default | Effect |
| --- | --- | --- |
| `LARGEFILE_BACKUP_DIR` | `.largefile/backups` in the user's home | Store for edit and revert backups |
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

## Moving from Python 1.1.0

The native reader streams data. You can remove `LARGEFILE_MEMORY_THRESHOLD_MB`, `LARGEFILE_MMAP_THRESHOLD_MB` and `LARGEFILE_STREAMING_CHUNK_SIZE`. The native server also ignores `LARGEFILE_SIMILAR_MATCH_LIMIT`, `LARGEFILE_SIMILAR_MATCH_THRESHOLD` and `LARGEFILE_LOG_LEVEL`. Only [filename matching](API.md#find_files) supports fuzzy search.

### Windows upgrade recovery

If you use the [uvx configuration](../README.md#quick-start), keep it unchanged.

If you installed with `uv tool install largefile` and run `largefile-mcp` directly, close all clients using Largefile before upgrading. Windows can prevent uv from replacing a running launcher (error 32). The old launcher may then report `ModuleNotFoundError: No module named 'src'` even when `uv tool list` shows 2.x.

After closing the clients, run `uv tool install --force largefile` to replace the launcher. A plain `uv tool upgrade` can report `Nothing to upgrade` while the old launcher remains. Reconnect and refresh the tool list. If the error persists, compare `where.exe largefile-mcp` with `uv tool dir --bin` to check for another installation earlier on `PATH`.
