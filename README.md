# Largefile MCP Server

<!-- mcp-name: io.github.peteretelej/largefile -->

**Navigate, search, and edit large codebases, logs, and data files without blowing AI context limits.**

[![CI](https://img.shields.io/github/actions/workflow/status/peteretelej/largefile/ci.yml?branch=main&logo=github)](https://github.com/peteretelej/largefile/actions/workflows/ci.yml) [![PyPI version](https://img.shields.io/pypi/v/largefile.svg)](https://pypi.org/project/largefile/) [![crates.io](https://img.shields.io/crates/v/largefile.svg)](https://crates.io/crates/largefile) [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Largefile is a local Model Context Protocol (MCP) server that lets AI agents and coding harnesses work on large files and repositories without dumping them into context. That cuts token costs and avoids context bloat: agents inspect code outlines, read a single function or log tail, and search across directories with size-capped, paginated replies. They also preview and apply hash-checked edits with automatic backups and undo instead of rewriting whole files.

The core is written in Rust as a standalone native binary. See the [Python-to-Rust benchmarks](docs/performance.md) for startup, memory, and reply-size improvements.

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

Prebuilt wheels cover Windows (x64, ARM64), macOS 11+ (Intel, Apple silicon), and Linux (x64/ARM64 glibc 2.35+, x64 musl 1.2+); unsupported platforms fall back to Python 1.1.0 unless pinned to `largefile>=2.0.0`.

### Without Python

```bash
# Install from crates.io (requires Rust 1.90+, Cargo, and a C/C++ toolchain)
cargo install --locked largefile
```

Prebuilt standalone archives are also published on [GitHub Releases](https://github.com/peteretelej/largefile/releases).

### One-shot commands

Run the native binary directly for machine-readable discovery and source reads without an MCP connection.

```bash
largefile-mcp cli info
largefile-mcp cli read README.md --limit 20
```

For repeated declaration queries, prepare a caller-owned outline from an explicit file manifest with `cli index`. Use the returned snapshot ID to inspect or look up historical declarations from separate processes, even after the source checkout is unavailable.

See the [CLI reference](docs/CLI.md) for output, paging and exit status.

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

## Documentation

- [API Reference](docs/API.md) - Tool parameters, response fields, and migration notes
- [CLI Reference](docs/CLI.md) - One-shot commands and response format
- [Examples](docs/examples.md) - Multi-step navigation, editing, log tailing, and recovery flows
- [Configuration](docs/configuration.md) - Environment variables and reply size budgets
- [Performance](docs/performance.md) - Paired 1.1.0 vs. 2.0.0 startup, search, tail, and memory benchmarks
- [Design](docs/design.md) - Server architecture, safety invariants, and backup format
- [Black-box Tests](smoke/README.md) - [Smokepod](https://github.com/peteretelej/smokepod) contract verification
- [Contributing](docs/CONTRIBUTING.md) - Local build, test, and release process
- [Changelog](CHANGELOG.md) - Release history
