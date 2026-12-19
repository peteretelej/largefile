# Largefile MCP Server

<!-- mcp-name: io.github.peteretelej/largefile -->

Navigate, search, and edit large codebases, logs, and data files that exceed AI context limits.

[![CI](https://img.shields.io/github/actions/workflow/status/peteretelej/largefile/ci.yml?branch=main&logo=github)](https://github.com/peteretelej/largefile/actions/workflows/ci.yml) [![PyPI version](https://img.shields.io/pypi/v/largefile.svg)](https://pypi.org/project/largefile/) [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Largefile runs locally and gives your AI assistant eight tools over the Model Context Protocol (MCP). Search source and tests together, read just the function around a hit, or check the last lines of a growing log. Preview edits, use a hash to check for changes before writing, and keep a backup ID for undo.

**2.0.0 is unreleased.** The `largefile` package now builds `largefile-mcp` as a native Rust executable that runs without Python. [Upgrade an existing setup](#upgrade-from-110).

In 24 paired runs on Windows x64, median time from launch through the first verified read fell from 1,011 ms to 9.7 ms. [Compare startup, search, memory and slower workloads with 1.1.0](docs/performance.md).

## Quick start

### 1. Choose how to run 2.0

- **From source**, install Rust, Cargo and a [C/C++ toolchain](docs/CONTRIBUTING.md#build-and-test). Run `cargo install --locked --path .` in this checkout.
- **From a native ZIP**, extract the archive for your platform. Keep `largefile-mcp` (`largefile-mcp.exe` on Windows), `LICENSE` and `THIRD_PARTY_NOTICES.txt` together.
- **With uvx, uv tool or pip**, use a [local platform wheel](#use-a-local-wheel) and Python 3.11 or later.

The candidate targets Windows x64 and ARM64, macOS 11+ on Intel and Apple silicon, Linux with glibc 2.35+ on x64 and ARM64, and Linux with musl 1.2+ on x64. See the [platform and wheel names](docs/CONTRIBUTING.md#release-prerequisites).

### 2. Connect your MCP client

Choose standard input and output (`stdio`). In clients that use `mcpServers`, add this entry for an installed executable.

```json
{
  "mcpServers": {
    "largefile": {
      "command": "largefile-mcp"
    }
  }
}
```

For an extracted ZIP, a virtual environment or multiple installations, set `command` to the absolute path of the executable. On Windows, escape backslashes in JSON, as in `"C:\\tools\\largefile\\largefile-mcp.exe"`. The server inherits your filesystem access, including permission to write files. Restrict that access to what your client needs.

Let the client start the process. Running it in a terminal waits for protocol messages. Reconnect and check for version `2.0.0` in `initialize` and a single `search` tool in `tools/list`.

### 3. Try a search

Ask your assistant to find `open_file(` in your source and tests, then show the function around the first hit. Here are the `tools/call` parameters for the search. Substitute absolute paths on the server.

```json
{
  "name": "search",
  "arguments": {
    "paths": ["/work/src", "/work/tests"],
    "pattern": "open_file(",
    "mode": "literal",
    "case_sensitive": true,
    "locations_only": true
  }
}
```

A group labeled `[1] "app.py"` belongs to the first root, `/work/src`. For a hit at `5:12`, call `read_enclosing` with `absolute_file_path` set to `/work/src/app.py` and `line` set to `5`. [Follow the example through preview and undo](docs/examples.md).

Check `scope` before concluding something is absent. A complete search can count every matching line and still show only some results. If you see a `continuation`, repeat the same arguments with that token to get the next page.

## Choose a tool

| Tool | When to use it |
| --- | --- |
| [`search`](docs/API.md#search) | Find matching lines in files and directories with an explicit `literal` or `regex` mode |
| [`read_enclosing`](docs/API.md#read_enclosing) | Read the function, class or Markdown section containing a line |
| [`read_content`](docs/API.md#read_content) | Read a line range, a literal match with context, a semantic section, or the head or tail of a file |
| [`get_overview`](docs/API.md#get_overview) | Inspect encoding, long lines, the raw content hash and a code or Markdown outline |
| [`list_directory`](docs/API.md#list_directory) | Explore a directory to a given depth |
| [`find_files`](docs/API.md#find_files) | Match filenames by glob or optional fuzzy matching |
| [`edit_content`](docs/API.md#edit_content) | Preview or apply exact, non-overlapping replacements in one file |
| [`revert_edit`](docs/API.md#revert_edit) | Restore saved bytes by backup ID or use the most recent backup |

## Use a local wheel

Put the matching 2.0.0 wheel in `./wheelhouse`. To try it without changing an existing installation, use [uvx](https://docs.astral.sh/uv/concepts/tools/#execution-vs-installation). The version pin selects the candidate and `--isolated` prevents reuse of an installed tool.

```bash
uvx --isolated --no-index --find-links ./wheelhouse --from largefile==2.0.0 largefile-mcp
```

For a client, use the absolute wheelhouse path in the launch arguments.

```json
{
  "mcpServers": {
    "largefile": {
      "command": "uvx",
      "args": ["--isolated", "--no-index", "--find-links", "/work/wheelhouse", "--from", "largefile==2.0.0", "largefile-mcp"]
    }
  }
}
```

For a persistent install, choose one command and [connect directly](#2-connect-your-mcp-client).

```bash
uv tool install --no-index --find-links ./wheelhouse largefile==2.0.0
# Or, in a virtual environment
python -m pip install --no-index --find-links ./wheelhouse largefile==2.0.0
```

Once 2.0.0 is published, omit `--no-index --find-links ./wheelhouse` to install from PyPI, and keep an explicit version pin (`largefile==2.0.0` or `largefile>=2.0.0`). Because 2.0.0 ships platform wheels only, an unpinned install on an unsupported platform silently falls back to the universal [1.1.0 Python server](https://pypi.org/project/largefile/1.1.0/) instead of failing. For crates.io, use `cargo install --locked --version 2.0.0 largefile` after publication; the 0.0.1 crate only reserves the name.

## Upgrade from 1.1.0

1. Close existing connections. Save the old wheel, a copy of the native executable, and separate copies of important files and backups. Keep the same user, target paths and backup directory so 2.0 can find older backups.
2. For a local wheel, run `python -m pip install --upgrade --no-index --find-links ./wheelhouse largefile==2.0.0` in your existing environment or `uv tool install --force --no-index --find-links ./wheelhouse largefile==2.0.0` for a uv tool. For uvx, update the client arguments above. Reconnect to refresh the eight tools.
3. [Migrate saved calls](docs/API.md#migrating-saved-requests). Replace `search_content` and `search_directory` with `search`. Remove fuzzy and replace-all options from edits. Clients parsing the old JSON text need to handle compact text and continuations.
4. Check [configuration](docs/configuration.md). Ordinary replies default to 8,000 serialized bytes. A configured token limit takes precedence.

To stay on Python or roll back, use `python -m pip install largefile==1.1.0`, `uv tool install --force largefile==1.1.0` or `uvx --isolated --from largefile==1.1.0 largefile-mcp` with access to that version and its dependencies. Reconnect your client. Python cannot restore native `lf2.` backups. Use the saved 2.0 executable and the original backup directory to [restore by ID](docs/examples.md#restore-saved-bytes).

## Documentation

- [Examples and sample replies](docs/examples.md)
- [Tool reference and response fields](docs/API.md)
- [Configuration](docs/configuration.md)
- [Server design](docs/design.md)
- [Black-box tests](smoke/README.md) - [Smokepod](https://github.com/peteretelej/smokepod) verifies MCP responses and file changes on disk
- [Contributing](docs/CONTRIBUTING.md)
- [Release history](CHANGELOG.md)
