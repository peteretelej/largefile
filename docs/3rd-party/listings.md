# Directory Listing Copy

Ready-to-paste entries for the MCP directory listings. **All submissions are
owner actions**: submit these from the project owner's accounts after
publishing to PyPI and the official registry (`docs/owner-release-steps.md`).

## Tagline (one line)

Navigate, search, and edit files too large for AI context windows.

## Description (~50 words)

Largefile is an MCP server that lets AI assistants navigate, search, and edit
files that exceed their context windows. It returns semantic outlines via
Tree-sitter, streams matches with context, and edits by search/replace with
fuzzy matching, automatic backups, and one-call revert, handling multi-GB
logs, codebases, and data files without loading them whole.

## Install snippet

Matches the README Quick Start (requires [uv](https://docs.astral.sh/uv/getting-started/installation/)):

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

## Language support

Tree-sitter semantic analysis for: Python, JavaScript/JSX, TypeScript/TSX,
Rust, Go, Java, C#, PowerShell, Bash, C/C++, Ruby, PHP, Kotlin. Other file
types use text-based analysis with graceful fallback.

## PulseMCP

- **Name:** Largefile MCP Server
- **Tagline:** Navigate, search, and edit files too large for AI context windows.
- **Description:** (use the ~50-word description above)
- **Install:** (use the install snippet above)
- **Category:** Developer Tools / File Management
- **Submit at:** <https://pulsemcp.com/add-server>

## Glama

- **Name:** largefile
- **Tagline:** Navigate, search, and edit files too large for AI context windows.
- **Description:** (use the ~50-word description above)
- **Install:** (use the install snippet above)
- **Source:** <https://github.com/peteretelej/largefile>
- **Listing:** <https://glama.ai/mcp/servers> (submit via the GitHub repo; Glama indexes from source)

## Smithery

- **Name:** largefile
- **Tagline:** Navigate, search, and edit files too large for AI context windows.
- **Description:** (use the ~50-word description above)
- **Install:** (use the install snippet above)
- **Config:** `server.json` at the repo root follows the official registry schema
- **Submit at:** <https://smithery.ai/docs>
