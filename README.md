# Largefile MCP Server

<!-- mcp-name: io.github.peteretelej/largefile -->

Navigate, search, and edit large codebases, logs, and data files that exceed AI context limits.

[![CI](https://img.shields.io/github/actions/workflow/status/peteretelej/largefile/ci.yml?branch=main&logo=github)](https://github.com/peteretelej/largefile/actions/workflows/ci.yml) [![PyPI version](https://img.shields.io/pypi/v/largefile.svg)](https://pypi.org/project/largefile/) [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

## Run the native server

This branch describes the unreleased 2.0.0 candidate. The package is `largefile`. Its single command, `largefile-mcp`, speaks the Model Context Protocol (MCP) over standard input and output. The Rust executable runs without Python. Give it only the filesystem permissions you want the client to use.

For a local build, run `cargo install --locked --path .` from the checkout, or extract the native ZIP for your operating system and processor. Keep the executable and license files together. Use an absolute path to the executable if your client cannot find it on PATH.

```json
{
  "mcpServers": {
    "largefile": {
      "command": "largefile-mcp"
    }
  }
}
```

### Wheel installs

Use Python 3.11 or later for wheel installation. With the candidate wheel alone in a local wheelhouse, choose one of these routes. The last command starts a server that waits for protocol messages.

```bash
pip install --no-index --find-links ./wheelhouse largefile
uv tool install --no-index --find-links ./wheelhouse largefile
uvx --no-index --find-links ./wheelhouse --from largefile largefile-mcp
```

Once a compatible release is available on the package index, the existing commands remain `pip install largefile`, `uv tool install largefile` and `uvx --from largefile largefile-mcp`. Until then, an unpinned registry install can select an older server. Cargo 0.0.1 only reserves the name. Check the version in `initialize` and reconnect to refresh `tools/list`.

## Choose a tool

| Tool | Use |
| --- | --- |
| `read_content` | Read a range directly, position by case-sensitive literal text, or request a head, tail or semantic section |
| `search` | Search an explicit list of absolute file and directory paths with required `literal` or `regex` mode |
| `get_overview` | Inspect encoding, raw hash, long lines and a code or Markdown outline |
| `read_enclosing` | Read the definition or section containing a line |
| `list_directory` | List entries with a depth and entry limit |
| `find_files` | Find names by glob, optionally with fuzzy matching |
| `edit_content` | Preview or apply exact, non-overlapping replacements in one file |
| `revert_edit` | Restore saved bytes by backup ID or use the most recent backup |

For example, call `search` with these arguments, replacing the paths with your own.

```json
{
  "paths": ["/work/src", "/work/tests", "/work/README.md"],
  "pattern": "open_file|close_file",
  "mode": "regex",
  "locations_only": true
}
```

Check coverage before concluding something is absent. An incomplete scan reports observed matches. A complete scan can still have clipped delivery. Repeat the arguments with the returned `continuation` to retrieve omitted evidence. A fast log window checks local bytes and can miss distant changes. Use the default verified read for a whole-file hash.

## Upgrade from 1.1.0

1. Close existing connections. Save the original wheel, the native executable and a separate copy of important files and backups. Keep the same user, paths and backup directory. Retention can remove older versions.
2. In your existing virtual environment, run `pip install --upgrade --no-index --find-links ./wheelhouse largefile==2.0.0` with the local wheel. For a uv tool install, use `uv tool install --force --no-index --find-links ./wheelhouse largefile==2.0.0`. Reconnect your client and confirm the eight names above. No client settings are rewritten.
3. Replace saved `search_content` and `search_directory` calls with `search`. Supply `paths`, `pattern` and `mode`. Remove fuzzy and replace-all controls from edits, including nested changes. Read the [response and migration guide](docs/API.md) before automating writes.
4. Review [configuration](docs/configuration.md). Ordinary tool replies default to 8,000 serialized bytes. An explicit token setting takes precedence over a byte setting.

To stay on Python or roll back, pin `pip install largefile==1.1.0`, `uv tool install --force largefile==1.1.0` or `uvx --from largefile==1.1.0 largefile-mcp` with access to that version and its dependencies. Restart the client. Python cannot restore native `lf2.` backups. After rollback or uninstall, launch the saved native executable with the original backup directory and [restore by ID](docs/examples.md#restore-saved-bytes). Check the file before any retry. Another writer can race the final replacement.

## Documentation

- [API reference](docs/API.md)
- [Examples](docs/examples.md)
- [Configuration](docs/configuration.md)
- [Design](docs/design.md)
- [Black-box tests](smoke/README.md) - [Smokepod](https://github.com/peteretelej/smokepod) verifies MCP responses and file changes on disk
- [Contributing](docs/CONTRIBUTING.md)
- [Release history](CHANGELOG.md)
