# Largefile MCP Server

<!-- mcp-name: io.github.peteretelej/largefile -->

**Navigate, search, and edit large codebases, logs, and data files without blowing AI context limits.**

[![CI](https://img.shields.io/github/actions/workflow/status/peteretelej/largefile/ci.yml?branch=main&logo=github)](https://github.com/peteretelej/largefile/actions/workflows/ci.yml) [![PyPI version](https://img.shields.io/pypi/v/largefile.svg)](https://pypi.org/project/largefile/) [![crates.io](https://img.shields.io/crates/v/largefile.svg)](https://crates.io/crates/largefile) [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Largefile is a local Model Context Protocol (MCP) server that gives AI coding assistants eight tools for reading, searching, and editing files too large to paste into a prompt. It runs as a native Rust executable with Tree-sitter code outlines, streaming search, and bounded replies so multi-gigabyte logs and repositories stay within context budgets. Cold start to the first verified read takes a median 9.7 ms (down from 1,011 ms in Python 1.1.0), peak scan memory stays under 2 MiB, and every edit saves a reversible backup before writing to disk ([benchmarks](docs/performance.md)).

## Quick Start

Install [uv](https://docs.astral.sh/uv/getting-started/installation/), then add `largefile` to your MCP client config:

```json
{
  "mcpServers": {
    "largefile": {
      "command": "uvx",
      "args": ["--from", "largefile>=2.0.0", "largefile-mcp"]
    }
  }
}
```

### Faster Startup

`uvx` adds launcher overhead on every connection. Install `largefile` once so your MCP client runs the native Rust `largefile-mcp` binary directly:

```bash
# Install with uv (adds largefile-mcp to PATH)
uv tool install "largefile>=2.0.0"

# Or install with pip (Python 3.11+)
python -m pip install "largefile>=2.0.0"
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

Keep the `>=2.0.0` pin so unsupported platforms fail clearly instead of falling back to the legacy 1.1.0 Python wheel. Prebuilt wheels cover Windows (x64, ARM64), macOS 11+ (Intel, Apple silicon), and Linux (x64/ARM64 glibc 2.35+, x64 musl 1.2+).

### Without Python

```bash
# Install from crates.io (requires Rust 1.90+, Cargo, and a C/C++ toolchain)
cargo install --locked --version 2.0.0 largefile
```

Prebuilt standalone archives are also published on [GitHub Releases](https://github.com/peteretelej/largefile/releases).

## Tools

| Tool | Use for |
| --- | --- |
| [`get_overview`](docs/API.md#get_overview) | File encoding, long-line check, raw SHA-256 hash, and code or Markdown outline |
| [`search`](docs/API.md#search) | Literal or regex search across files and directories with counts and line locations |
| [`read_enclosing`](docs/API.md#read_enclosing) | Full function, class, or Markdown section containing a line |
| [`read_content`](docs/API.md#read_content) | Line range, literal match with context, semantic section, or head/tail window (`fast=true` for logs) |
| [`edit_content`](docs/API.md#edit_content) | Preview or apply exact replacements guarded by `expected_hash` with automatic backup |
| [`revert_edit`](docs/API.md#revert_edit) | Restore saved bytes by `backup_id` or from the most recent backup |
| [`list_directory`](docs/API.md#list_directory) | Browse directory trees with depth control and `.gitignore` filtering |
| [`find_files`](docs/API.md#find_files) | Match filenames by glob or optional fuzzy matching |

Tree-sitter outlines cover Python, JavaScript/JSX, TypeScript/TSX, Rust, Go, Java, C#, PowerShell, Bash, C, C++, Ruby, PHP, and Kotlin, plus Markdown heading sections and line-based fallback for other files.

## Upgrade from 1.1.0

```bash
# Upgrade an existing uv tool install
uv tool install --force "largefile>=2.0.0"

# Or roll back to the 1.1.0 Python server
uv tool install --force "largefile==1.1.0"
```

- Reconnect your MCP client after upgrading to refresh the eight tools.
- Replace `search_content` and `search_directory` with `search`, remove fuzzy and replace-all edit options, and handle compact text replies with continuation tokens (8,000-byte default budget). See [migrating saved requests](docs/API.md#migrating-saved-requests).
- Python 1.1.0 cannot restore native `lf2.` backups; keep a 2.0 executable if you need to [restore a 2.0 backup](docs/examples.md#restore-saved-bytes).

## Documentation

- [API Reference](docs/API.md) - Tool parameters, response fields, and migration notes
- [Examples](docs/examples.md) - Multi-step navigation, editing, log tailing, and recovery flows
- [Configuration](docs/configuration.md) - Environment variables and reply size budgets
- [Performance](docs/performance.md) - Paired 1.1.0 vs. 2.0.0 startup, search, tail, and memory benchmarks
- [Design](docs/design.md) - Server architecture, safety invariants, and backup format
- [Black-box Tests](smoke/README.md) - [Smokepod](https://github.com/peteretelej/smokepod) contract verification
- [Contributing](docs/CONTRIBUTING.md) - Local build, test, and release process
- [Changelog](CHANGELOG.md) - Release history
