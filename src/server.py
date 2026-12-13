"""MCP server implementation using FastMCP."""

import logging
import sys
from typing import Annotated

from mcp.server.fastmcp import FastMCP
from mcp.types import ToolAnnotations
from pydantic import BaseModel, Field

from . import tools
from .config import config

logging.basicConfig(
    stream=sys.stderr,
    level=logging.WARNING,
    format="%(asctime)s [%(name)s] %(levelname)s: %(message)s",
)
logging.getLogger().setLevel(getattr(logging, config.log_level, logging.WARNING))

# Shown to agents at initialize time (initialize result instructions field);
# carries only what tool descriptions do not already say per tool.
INSTRUCTIONS = (
    "Largefile helps AI assistants work with files too large for their context "
    "windows: code, logs, and data files. Start with get_overview, then "
    "search_content to locate, read_content to examine (tail/head for logs), "
    "and edit_content with preview=true to dry-run before applying; "
    "revert_edit restores the automatic backup every edit creates. "
    "Budgeted responses carry truncated (and next_offset where a read can "
    "resume): continue from next_offset instead of re-reading. "
    "File and directory tools require absolute paths; every applied edit "
    "auto-creates a backup (backup_created)."
)

mcp = FastMCP("largefile", instructions=INSTRUCTIONS)


class ChangeInput(BaseModel):
    search: str
    replace: str
    fuzzy: bool | None = None


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=True, destructiveHint=False),
    structured_output=False,
)
def get_overview(
    absolute_file_path: Annotated[
        str,
        Field(
            description="Absolute path to target file (e.g., /path/to/large_module.py)"
        ),
    ],
    changed_lines: Annotated[
        list[list[int | str]] | None,
        Field(
            description="Optional list of changed line ranges from a diff. "
            "Each entry is [start, end] or [start, end, type] where type is "
            '"added", "modified", or "removed". '
            'Example: [[10, 15, "added"], [45, 52]]. '
            "Available from diffchunk list_chunks file_details output."
        ),
    ] = None,
) -> dict:
    """Get file structure, size, and semantic outline for large files (code, logs, data).

    Use FIRST when working with any file over 1000 lines or when you need to
    understand file structure. Returns: line count, byte size, SHA-256
    content_hash of raw bytes (null for binary files), binary detection,
    long line stats, section headings, and suggested search patterns. For code
    files, uses Tree-sitter to extract functions, classes, and structure;
    Markdown files get ATX headings with full section end_line bounds. The
    response includes outline_status: "ok" (semantic outline produced),
    "unsupported_language" (no parser/extractor for the extension), or
    "parse_failed" (semantic parse failed; a plain-text fallback outline is
    returned). Does NOT return file content - use read_content or
    search_content for that.
    """
    return tools.get_overview(absolute_file_path, changed_lines=changed_lines)  # type: ignore[no-any-return]


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=True, destructiveHint=False),
    structured_output=False,
)
def search_content(
    absolute_file_path: Annotated[
        str, Field(description="Absolute path to target file")
    ],
    pattern: Annotated[
        str,
        Field(
            description="Text pattern to find (e.g., 'class User', 'ERROR', or regex like r'\\d{3}-\\d{4}')"
        ),
    ],
    max_results: Annotated[
        int, Field(description="Maximum results to return (1-500)", ge=1, le=500)
    ] = 20,
    context_lines: Annotated[
        int,
        Field(
            description="Lines of context before/after each match (0-50)", ge=0, le=50
        ),
    ] = 2,
    fuzzy: Annotated[
        bool | None,
        Field(
            description="Enable fuzzy matching to handle typos and whitespace differences. Omit (null) for auto: fuzzy on for text search, off for regex. Explicit true together with regex=true is ignored and a warning is returned."
        ),
    ] = None,
    regex: Annotated[
        bool,
        Field(
            description="Enable regex pattern matching (e.g., r'error.*timeout'). Disables fuzzy matching."
        ),
    ] = False,
    case_sensitive: Annotated[
        bool,
        Field(
            description="Match exact case when true (default: false for case-insensitive)"
        ),
    ] = False,
    invert: Annotated[
        bool,
        Field(description="Return lines that do NOT match the pattern (like grep -v)"),
    ] = False,
    count_only: Annotated[
        bool,
        Field(
            description="Return only the match count, not content. Efficient for large files."
        ),
    ] = False,
) -> dict:
    """Search large files for text patterns without loading entire content into memory.

    Use when finding functions, classes, errors, log entries, or counting
    occurrences. Supports: fuzzy matching (handles typos/whitespace), regex
    patterns, case-insensitive search, inverted matching (like grep -v), and
    count-only mode. Regex and fuzzy are mutually exclusive: regex=true
    disables fuzzy automatically (explicit fuzzy=true yields a warning in
    the response). Returns ranked matches with line numbers and context
    (lines truncated to 500 chars). When count_only=True, returns
    {count, pattern, fuzzy_enabled, regex_enabled, case_sensitive, inverted}
    instead of the full results structure.
    """
    return tools.search_content(  # type: ignore[no-any-return]
        absolute_file_path,
        pattern,
        max_results=max_results,
        context_lines=context_lines,
        fuzzy=fuzzy,
        regex=regex,
        case_sensitive=case_sensitive,
        invert=invert,
        count_only=count_only,
    )


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=True, destructiveHint=False),
    structured_output=False,
)
def read_content(
    absolute_file_path: Annotated[
        str, Field(description="Absolute path to target file")
    ],
    offset: Annotated[
        int,
        Field(
            description="Starting line number, 1-indexed (default: 1). Ignored in tail/head modes.",
            ge=1,
        ),
    ] = 1,
    limit: Annotated[
        int,
        Field(
            description="Lines to return (default 100). Reduce for files with long lines (check get_overview)."
        ),
    ] = 100,
    pattern: Annotated[
        str | None,
        Field(
            description="Pattern to position read (finds match, then reads around it). Overrides offset."
        ),
    ] = None,
    mode: Annotated[
        str,
        Field(
            description="Reading mode: 'lines' (by range), 'semantic' (tree-sitter chunks), 'tail' (last N), 'head' (first N)"
        ),
    ] = "lines",
) -> dict:
    """Read specific portions of large files efficiently.

    Use after search_content locates content, or directly with tail/head modes
    for logs. Modes: 'lines' (read by offset/limit), 'semantic' (complete
    functions/classes via Tree-sitter), 'tail' (last N lines - ideal for logs),
    'head' (first N lines). Includes content_hash (64-char SHA-256 of raw file
    bytes) so callers can verify cached line ranges match disk. Does NOT search
    - use search_content first to find line numbers, then read_content to
    examine. For files over 500MB, tail/head modes are most efficient.
    """
    return tools.read_content(  # type: ignore[no-any-return]
        absolute_file_path,
        offset=offset,
        limit=limit,
        pattern=pattern,
        mode=mode,
    )


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=True, destructiveHint=False),
    structured_output=False,
)
def read_enclosing(
    absolute_file_path: Annotated[
        str,
        Field(description="Absolute path to target file"),
    ],
    line: Annotated[
        int,
        Field(description="Line number to find the enclosing function/class for", ge=1),
    ],
    depth: Annotated[
        int,
        Field(
            description="Nesting depth: 1 = innermost definition, 2 = parent (e.g., class containing a method)",
            ge=1,
        ),
    ] = 1,
    context_lines: Annotated[
        int,
        Field(
            description="Lines of context for fallback window when no enclosing definition is found",
            ge=1,
        ),
    ] = 40,
) -> dict:
    """Find the enclosing function, class, or Markdown section for a specific line number.

    Given a file and line number, returns the complete enclosing definition
    (function, method, class, struct, etc.) or ATX Markdown heading section
    containing that line, along with content_hash (64-char SHA-256 of raw file
    bytes). Use depth=2 to get the parent definition or parent heading (e.g.,
    the class containing a method, or h2 containing h3). Falls back to a
    centered context window for unsupported languages, top-level code, or
    Markdown preamble before the first heading.
    """
    return tools.read_enclosing(  # type: ignore[no-any-return]
        absolute_file_path,
        line=line,
        depth=depth,
        context_lines=context_lines,
    )


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=False, destructiveHint=True),
    structured_output=False,
)
def edit_content(
    absolute_file_path: Annotated[
        str, Field(description="Absolute path to target file")
    ],
    changes: Annotated[
        list[ChangeInput],
        Field(
            description="Array of {search, replace, fuzzy?} objects. Applied in order."
        ),
    ],
    fuzzy: Annotated[
        bool,
        Field(description="Enable fuzzy matching for all changes (default: true)"),
    ] = True,
    preview: Annotated[
        bool | None,
        Field(
            description=(
                "Dry-run when true: shows the diff without writing. Default false:"
                " applies edits immediately, creates an automatic backup (returned"
                " as backup_created), and returns the unified diff in the preview"
                " field for post-hoc verification."
            ),
        ),
    ] = None,
) -> dict:
    """Edit large files using search/replace with fuzzy matching.

    Use instead of line-based editing to avoid LLM line number errors. Fuzzy
    matching handles whitespace and formatting differences automatically.
    Applies edits immediately by default and creates an automatic backup
    (backup_created in the response) - use revert_edit to undo. The preview
    field of the response holds the unified diff for post-hoc verification;
    pass preview=true to dry-run first. Does NOT support regex in replacement
    - patterns must be literal text (use fuzzy=true for flexibility).
    """
    return tools.edit_content(  # type: ignore[no-any-return]
        absolute_file_path,
        changes=[c.model_dump() for c in changes],
        fuzzy=fuzzy,
        preview=False if preview is None else preview,
    )


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=False, destructiveHint=True),
    structured_output=False,
)
def revert_edit(
    absolute_file_path: Annotated[
        str, Field(description="Absolute path to the file to revert")
    ],
    backup_id: Annotated[
        str | None,
        Field(description="Backup ID from response. Omit to use most recent."),
    ] = None,
) -> dict:
    """Restore a file to a previous state from automatic backups.

    Use when edit_content made unwanted changes. Backups are created
    automatically before each edit. Current state is saved as new backup
    before reverting (so revert is reversible). Without backup_id, reverts to
    most recent backup. Returns list of available backups with timestamps.
    """
    return tools.revert_edit(  # type: ignore[no-any-return]
        absolute_file_path,
        backup_id=backup_id,
    )


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=True, destructiveHint=False),
    structured_output=False,
)
def list_directory(
    absolute_dir_path: Annotated[
        str, Field(description="The absolute path to the directory to list.")
    ],
    max_depth: Annotated[
        int,
        Field(
            description="How many levels deep to recurse (default: 1 = direct children only).",
            ge=1,
        ),
    ] = 1,
    max_entries: Annotated[
        int | None,
        Field(
            description="Maximum total entries to return (1-1000). Defaults to server config (200).",
            ge=1,
            le=1000,
        ),
    ] = None,
    include_hidden: Annotated[
        bool,
        Field(description="Include entries starting with '.' (default: false)."),
    ] = False,
    respect_gitignore: Annotated[
        bool | None,
        Field(
            description="Honor nested .gitignore/.ignore files when filtering (default: server default, true). Set false to include ignored entries."
        ),
    ] = None,
) -> dict:
    """List the contents of a directory.

    Each entry has a type field: 'dir' for directories, 'file' for files.
    Use max_depth > 1 to recurse into subdirectories. Automatically ignores
    __pycache__, node_modules, and .git, plus nested .gitignore/.ignore
    rules. Returns entry type, size in bytes, and child count for directories.
    """
    return tools.list_directory(  # type: ignore[no-any-return]
        absolute_dir_path,
        max_depth=max_depth,
        max_entries=max_entries,
        include_hidden=include_hidden,
        respect_gitignore=respect_gitignore,
    )


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=True, destructiveHint=False),
    structured_output=False,
)
def search_directory(
    absolute_dir_path: Annotated[
        str, Field(description="The absolute path to the directory to search.")
    ],
    pattern: Annotated[str, Field(description="Text pattern to search for.")],
    include_pattern: Annotated[
        str,
        Field(
            description="fnmatch glob matched against file names (default: '*'). Examples: '*.py', '*.md', '*.ts'."
        ),
    ] = "*",
    max_results: Annotated[
        int | None,
        Field(
            description="Total match cap across all files (1-500). Defaults to server config (100).",
            ge=1,
            le=500,
        ),
    ] = None,
    context_lines: Annotated[
        int,
        Field(
            description="Lines of context before/after each match (0-50, default: 2).",
            ge=0,
            le=50,
        ),
    ] = 2,
    fuzzy: Annotated[
        bool | None,
        Field(
            description="Enable fuzzy matching (null = false; expensive for many files). Explicit true together with regex=true is ignored and a warning is returned."
        ),
    ] = None,
    regex: Annotated[
        bool,
        Field(description="Enable Python regex matching (default: false)."),
    ] = False,
    case_sensitive: Annotated[
        bool,
        Field(description="Case-sensitive search (default: false)."),
    ] = False,
    invert: Annotated[
        bool,
        Field(description="Return non-matching lines, like grep -v (default: false)."),
    ] = False,
    include_hidden: Annotated[
        bool,
        Field(description="Include dot-files and dot-dirs (default: false)."),
    ] = False,
    respect_gitignore: Annotated[
        bool | None,
        Field(
            description="Honor nested .gitignore/.ignore files when filtering files (default: server default, true). Set false to search ignored files too."
        ),
    ] = None,
) -> dict:
    """Search for a text pattern across all files in a directory.

    Returns results grouped by file with line numbers and context. Use
    include_pattern to filter by file extension (e.g. '*.py'). Automatically
    ignores __pycache__, node_modules, and .git, plus nested .gitignore/
    .ignore rules. Prefer fuzzy=False (default) for multi-file search
    performance.
    """
    return tools.search_directory(  # type: ignore[no-any-return]
        absolute_dir_path,
        pattern,
        include_pattern=include_pattern,
        max_results=max_results,
        context_lines=context_lines,
        fuzzy=fuzzy,
        regex=regex,
        case_sensitive=case_sensitive,
        invert=invert,
        include_hidden=include_hidden,
        respect_gitignore=respect_gitignore,
    )


@mcp.tool(
    annotations=ToolAnnotations(readOnlyHint=True, destructiveHint=False),
    structured_output=False,
)
def find_files(
    absolute_dir_path: Annotated[
        str, Field(description="The absolute path to the directory to search.")
    ],
    pattern: Annotated[
        str,
        Field(
            description="fnmatch glob matched against file names (e.g. '*.log', 'config*.py')."
        ),
    ],
    fuzzy: Annotated[
        bool | None,
        Field(
            description="Enable fuzzy name matching for typo'd file names (null = false; e.g. 'confg.py' finds 'config.py')."
        ),
    ] = None,
    max_depth: Annotated[
        int | None,
        Field(
            description="How many levels deep to recurse (default: unbounded, hard-capped by server config).",
            ge=1,
        ),
    ] = None,
    max_results: Annotated[
        int | None,
        Field(
            description="Maximum files returned (1-500). Defaults to server config (100).",
            ge=1,
            le=500,
        ),
    ] = None,
    include_hidden: Annotated[
        bool,
        Field(description="Include dot-files and dot-dirs (default: false)."),
    ] = False,
    respect_gitignore: Annotated[
        bool | None,
        Field(
            description="Honor nested .gitignore/.ignore files when filtering (default: server default, true). Set false to find ignored files too."
        ),
    ] = None,
) -> dict:
    """Find files by name across a directory tree.

    Walks the directory recursively and returns files whose names match the
    glob pattern, newest-first, with size and modification time. Honors
    nested .gitignore/.ignore rules (respect_gitignore=false to disable) and
    never reads file contents.
    """
    return tools.find_files(  # type: ignore[no-any-return]
        absolute_dir_path,
        pattern,
        fuzzy=fuzzy,
        max_depth=max_depth,
        max_results=max_results,
        include_hidden=include_hidden,
        respect_gitignore=respect_gitignore,
    )
