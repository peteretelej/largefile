# Largefile MCP Server

<!-- mcp-name: io.github.peteretelej/largefile -->

Navigate, search, and edit large codebases, logs, and data files that exceed AI context limits.

[![CI](https://img.shields.io/github/actions/workflow/status/peteretelej/largefile/ci.yml?branch=main&logo=github)](https://github.com/peteretelej/largefile/actions/workflows/ci.yml) [![PyPI version](https://img.shields.io/pypi/v/largefile.svg)](https://pypi.org/project/largefile/) [![Python 3.11+](https://img.shields.io/badge/python-3.11+-blue.svg)](https://www.python.org/downloads/) [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

## Why Largefile?

- **Go beyond context limits** - Read, search, and edit files too large to fit in AI context windows
- **Semantic code navigation** - Tree-sitter extracts functions/classes for Python, JS/TS, Rust, Go, Java, C#, PowerShell, Bash, C/C++, Ruby, PHP, Kotlin
- **Fewer LLM errors** - Search/replace editing eliminates line number mistakes common with line-based edits
- **Smart search** - Fuzzy matching, regex, case-insensitive, inverted, and count-only modes
- **No size limits** - Handles multi-GB files via tiered memory strategy (RAM → mmap → streaming)

## Quick Start

Install [uv](https://docs.astral.sh/uv/getting-started/installation/), then add `largefile` to your MCP client config:

```json
{
  "mcpServers": {
    "largefile": {
      "command": "uvx",
      "args": ["--from", "largefile", "largefile-mcp"]
    }
  }
}
```

### Faster Startup

`uvx` has a slow cold start, especially on Windows. Install `largefile` once so your MCP client runs `largefile-mcp` directly instead of going through `uvx`:

```bash
# Install with uv (adds largefile-mcp to PATH)
uv tool install largefile

# Or install with pip
pip install largefile
```

Then update your MCP client config to call `largefile-mcp` directly:

```json
{
  "mcpServers": {
    "largefile": {
      "command": "largefile-mcp"
    }
  }
}
```

## Tools

| Tool               | Use For                                                |
| ------------------ | ------------------------------------------------------ |
| `get_overview`     | File structure and semantic outline before diving in   |
| `search_content`   | Finding patterns, counting occurrences, regex matching |
| `read_content`     | Reading specific sections; tail/head modes for logs    |
| `read_enclosing`   | Full function, class, or Markdown section for a line   |
| `edit_content`     | Safe search/replace with automatic backups             |
| `revert_edit`      | Recovering from bad edits                              |
| `list_directory`   | Browse directory trees with recursive depth control    |
| `search_directory` | Search patterns across all files in a directory        |
| `find_files`       | Find files by name, honoring .gitignore rules          |

## When to Use Largefile

**Use when:**

- File exceeds ~1000 lines or 100KB (supports multi-GB files)
- Navigating large codebases with semantic structure
- Analyzing log files (especially recent entries with tail mode)
- Making search/replace edits across large files
- Counting occurrences without loading full content

**Don't use for:**

- Small files that fit in context (AI doesn't need help with those)
- Binary files (images, executables, compressed)

## Usage Examples

### Large Codebase Navigation

```python
# Get semantic structure of a large Python file
overview = get_overview("/path/to/large_module.py")
# Returns: 2,847 lines, 15 classes, function outline via Tree-sitter

# Find all class definitions
classes = search_content("/path/to/large_module.py", "class ", fuzzy=False)

# Read the class containing a specific line
code = read_enclosing("/path/to/large_module.py", line=412)
```

### Batch Refactoring

```python
# Preview rename across file
preview = edit_content(
    "/path/to/api.py",
    changes=[
        {"search": "process_data", "replace": "transform_data"},
        {"search": "old_endpoint", "replace": "new_endpoint"},
    ],
    preview=True,
)

# Apply changes (creates automatic backup)
result = edit_content("/path/to/api.py", changes=[...], preview=False)

# Undo if needed
revert_edit("/path/to/api.py")
```

### Log Analysis

```python
# Get log file overview
overview = get_overview("/var/log/app.log")
# Returns: 150,000 lines, 2.1GB

# Read last 500 lines efficiently
recent = read_content("/var/log/app.log", limit=500, mode="tail")

# Count errors without loading content
error_count = search_content("/var/log/app.log", "ERROR", count_only=True, fuzzy=False)

# Find errors with regex
errors = search_content("/var/log/app.log", r"ERROR.*timeout", regex=True)
```

## Supported Languages

Tree-sitter semantic analysis for: **Python**, **JavaScript/JSX**, **TypeScript/TSX**, **Rust**, **Go**, **Java**, **C#**, **PowerShell**, **Bash**, **C/C++**, **Ruby**, **PHP**, **Kotlin**

Other file types use text-based analysis with graceful fallback.

## File Size Handling

| Size     | Strategy                                |
| -------- | --------------------------------------- |
| < 50MB   | Full memory loading                     |
| 50-500MB | Memory-mapped access                    |
| > 500MB  | Streaming (tail/head modes recommended) |

## Configuration

Environment variables for tuning (see the [Configuration Guide](docs/configuration.md) for the full list):

```bash
LARGEFILE_MEMORY_THRESHOLD_MB=50      # RAM loading limit
LARGEFILE_MMAP_THRESHOLD_MB=500       # Memory mapping limit
LARGEFILE_FUZZY_THRESHOLD=0.8         # Match sensitivity (0.0-1.0)
LARGEFILE_MAX_OUTPUT_TOKENS=4000      # Response token budget per tool call
LARGEFILE_BACKUP_DIR=~/.largefile/backups
LARGEFILE_MAX_BACKUPS=10              # Backups kept per file
LARGEFILE_SEARCH_TIMEOUT=5            # Regex search time budget (seconds)
```

## Documentation

- [API Reference](docs/API.md) - Detailed tool documentation
- [Configuration Guide](docs/configuration.md) - All environment variables
- [Examples](docs/examples.md) - More workflow examples
- [Design Document](docs/design.md) - Architecture details
- [Black-box tests](smoke/README.md) - [Smokepod](https://github.com/peteretelej/smokepod) verifies MCP responses and file changes on disk
- [Contributing](docs/CONTRIBUTING.md) - Development setup
