import fnmatch
import functools
import json
import logging
import os
from collections.abc import Callable, Generator
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Any

from mcp.server.fastmcp.exceptions import ToolError

from .change_marker import mark_outline, parse_changed_lines
from .config import config
from .data_models import (
    BackupInfo,
    Change,
    ChangeResult,
    DirectoryEntry,
    DirectoryListing,
    DirectorySearchResult,
    EditResult,
    FileOverview,
    FindFilesResult,
    LongLineStats,
    OutlineItem,
    SearchResult,
)
from .editor import batch_edit_content
from .exceptions import EditError, FileAccessError, SearchError, TreeSitterError
from .file_access import (
    _split_lines,
    atomic_copy_file,
    cleanup_old_backups,
    create_backup,
    get_file_info,
    get_long_line_stats,
    is_binary_file,
    list_backups,
    normalize_path,
    read_file_lines,
    read_file_lines_with_hash,
    read_file_lines_with_info,
    read_head,
    read_tail,
)
from .ignore_rules import GitignoreFilter
from .search_engine import search_file
from .tree_parser import (
    extract_semantic_context,
    find_enclosing_definition,
    generate_outline,
    get_semantic_chunk,
    outline_supported,
    parse_file_content,
)
from .utils import estimate_tokens, truncate_line

logger = logging.getLogger(__name__)


def handle_tool_errors(func: Callable) -> Callable:
    """Decorator to convert domain exceptions to ToolError for MCP isError=True."""

    @functools.wraps(func)
    def wrapper(*args: Any, **kwargs: Any) -> dict:
        try:
            return func(*args, **kwargs)  # type: ignore
        except FileAccessError as e:
            logger.exception("File access error")
            raise ToolError(
                f"File access failed: {e}\n\nSuggestion: Check file path and permissions"
            ) from e
        except TreeSitterError as e:
            logger.exception("Tree-sitter error")
            raise ToolError(
                f"Code parsing failed: {e}\n\nSuggestion: File may have syntax errors or unsupported language"
            ) from e
        except SearchError as e:
            logger.exception("Search error")
            raise ToolError(
                f"Search failed: {e}\n\nSuggestion: Try different search terms or disable fuzzy matching"
            ) from e
        except EditError as e:
            logger.exception("Edit error")
            raise ToolError(
                f"Edit failed: {e}\n\nSuggestion: Check that the search text exists in the file"
            ) from e
        except ToolError:
            # Deliberate ToolErrors from tool bodies pass through unchanged
            raise
        except Exception as e:
            logger.exception("Unexpected tool failure")
            raise ToolError(
                f"Unexpected tool failure: {type(e).__name__}: {e}\n\n"
                "Suggestion: Retry; if it persists, the file may be unusual "
                "(encoding, size, permissions)"
            ) from e

    return wrapper


def _payload_size_tokens(payload: Any) -> int:
    """Estimated tokens of the JSON-serialized payload (the budgeted unit)."""
    return estimate_tokens(json.dumps(payload, default=str))


def _cap_line_to_budget(line: str, budget: int) -> str:
    """Cap a single over-budget line so the emitted text fits the budget.

    Measures estimated tokens of the exact emitted string (prefix + "..."),
    unlike truncate_line, whose character-count semantics the 500-char
    search-context caps depend on.
    """
    if estimate_tokens(line) <= budget:
        return line
    lo, hi = 0, len(line)
    while lo < hi:
        mid = (lo + hi + 1) // 2
        if estimate_tokens(line[:mid] + "...") <= budget:
            lo = mid
        else:
            hi = mid - 1
    return line[:lo] + "..."


def _fit_lines_to_budget(
    entries: list[tuple[int, str]], budget: int
) -> tuple[str, bool, int | None]:
    """Join lines until the token budget would be exceeded.

    Returns (content, truncated, next_offset). next_offset is the number of
    the first line not included, set only when truncation happened. A single
    line that alone exceeds the remaining budget is capped to the budget.
    """
    parts: list[str] = []
    used = 0
    for line_num, line in entries:
        size = estimate_tokens(line)
        if used + size > budget:
            if not parts:
                # Single line over the budget: cap it and resume after it
                capped = _cap_line_to_budget(line, budget)
                return capped, True, line_num + 1
            return "".join(parts), True, line_num
        parts.append(line)
        used += size
    return "".join(parts), False, None


def _apply_budget_to_window(result: dict) -> None:
    """Apply the output token budget to a tail/head read window in place.

    Lines are split on \\n only (true file line numbers) and when the budget
    cuts the window, lines_returned and end_line are recomputed from the
    fitted content so they cannot contradict it.
    """
    content = result.get("content", "")
    if not content:
        return
    start_line = result.get("start_line", 1)
    entries = [(start_line + i, line) for i, line in enumerate(_split_lines(content))]
    fitted, truncated, next_offset = _fit_lines_to_budget(
        entries, config.max_output_tokens
    )
    if truncated:
        result["content"] = fitted
        result["truncated"] = True
        fitted_count = len(_split_lines(fitted))
        result["lines_returned"] = fitted_count
        result["end_line"] = start_line + fitted_count - 1
        total_lines = result.get("total_lines")
        if next_offset is not None and (
            total_lines is None or next_offset <= total_lines
        ):
            result["next_offset"] = next_offset
    result["estimated_tokens"] = _payload_size_tokens(result)


@handle_tool_errors
def get_overview(
    absolute_file_path: str,
    changed_lines: list[list[int | str]] | None = None,
) -> dict:
    """Get file structure with basic analysis using auto-detected encoding.

    Provides file metadata, line count, and basic structure analysis.
    Detects binary files and long lines, returns search hints for efficient
    exploration.

    Optionally accepts changed_lines to mark which symbols in the outline
    contain changes from a diff, enabling diff-aware code review.

    CRITICAL: You must use an absolute file path - relative paths will fail.
    DO NOT attempt to read large files directly as they exceed context limits.

    Parameters:
    - absolute_file_path: Absolute path to the file
    - changed_lines: Optional list of changed line ranges from a diff.
      Each entry is [start, end] or [start, end, type] where type is
      "added", "modified", or "removed" (defaults to "modified").
      Example: [[10, 15, "added"], [45, 52, "modified"]] or [[10, 15]].
      Available from diffchunk list_chunks file_details output.

    Returns:
    - FileOverview with line count, file size, detected encoding, SHA-256
      content_hash (null for binary), binary detection, long line statistics,
      and search hints
    - When changed_lines is provided, each outline item includes a "changes" field
      ("added", "modified", "removed", or null) and the response includes
      "changed_symbols" count
    """
    canonical_path = normalize_path(absolute_file_path)
    file_info = get_file_info(canonical_path)

    # Check for binary file first
    is_binary, binary_hint = is_binary_file(canonical_path)

    if is_binary:
        if changed_lines is not None:
            raise ToolError("changed_lines not supported for binary files")
        # Return early for binary files
        long_lines_stats = LongLineStats(
            has_long_lines=False,
            count=0,
            max_length=0,
            threshold=config.max_line_length,
        )
        overview = FileOverview(
            line_count=0,
            file_size=file_info["size"],
            encoding=None,
            long_lines=long_lines_stats,
            is_binary=True,
            binary_hint=binary_hint,
            outline=[],
            search_hints=[],
        )
        return {
            "line_count": overview.line_count,
            "file_size": overview.file_size,
            "encoding": overview.encoding,
            "content_hash": None,
            "is_binary": overview.is_binary,
            "binary_hint": overview.binary_hint,
            "long_lines": {
                "has_long_lines": overview.long_lines.has_long_lines,
                "count": overview.long_lines.count,
                "max_length": overview.long_lines.max_length,
                "threshold": overview.long_lines.threshold,
            },
            "outline": [],
            "outline_status": "unsupported_language",
            "search_hints": [],
            "warning": (
                "Binary file detected. Text operations may not work correctly; "
                "content_hash is not computed for binary files."
            ),
        }

    lines, detected_encoding, encoding_warning, content_hash = (
        read_file_lines_with_hash(canonical_path)
    )
    content = "".join(lines)

    # Get long line stats
    long_line_stats_dict = get_long_line_stats(lines, config.max_line_length)
    long_lines_stats = LongLineStats(
        has_long_lines=long_line_stats_dict["has_long_lines"],
        count=long_line_stats_dict["count"],
        max_length=long_line_stats_dict["max_length"],
        threshold=long_line_stats_dict["threshold"],
    )

    file_ext = Path(canonical_path).suffix.lower()

    # Use tree-sitter for outline generation if available
    try:
        outline, outline_generation = generate_outline(canonical_path, content)
    except Exception:
        # Fall back to simple outline
        outline, outline_generation = [], "text_fallback"
    if not outline_supported(canonical_path):
        outline_status = "unsupported_language"
    elif outline_generation == "semantic":
        # Semantic parse/extraction and the Markdown heading extractor both
        # produce the file's native outline
        outline_status = "ok"
    else:
        # Text fallback (possibly empty): the semantic parse failed
        outline_status = "parse_failed"

    # Mark changed symbols if changed_lines provided
    changed_count = 0
    if changed_lines is not None:
        try:
            parsed_ranges = parse_changed_lines(changed_lines)
        except ValueError as e:
            raise ToolError(f"Invalid changed_lines: {e}") from e
        outline, changed_count = mark_outline(outline, parsed_ranges)

    if file_ext == ".py":
        search_hints = ["def ", "class ", "import ", "from "]
    elif file_ext in [".js", ".ts", ".jsx", ".tsx"]:
        search_hints = ["function ", "class ", "const ", "import "]
    elif file_ext == ".go":
        search_hints = ["func ", "type ", "import ", "package "]
    elif file_ext == ".rs":
        search_hints = ["fn ", "struct ", "impl ", "use "]
    elif file_ext == ".java":
        search_hints = ["class ", "interface ", "enum ", "import ", "@interface "]
    elif file_ext == ".cs":
        search_hints = ["class ", "interface ", "record ", "namespace ", "using "]
    elif file_ext in [".ps1", ".psm1"]:
        search_hints = ["function ", "param(", "enum ", "class "]
    elif file_ext in [".sh", ".bash"]:
        search_hints = ["function ", "local ", "export ", "echo "]
    elif file_ext in [".c", ".h"]:
        search_hints = ["#include ", "struct ", "enum ", "static ", "void "]
    elif file_ext in [".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx"]:
        search_hints = ["#include ", "class ", "namespace ", "template ", "struct "]
    elif file_ext == ".rb":
        search_hints = ["def ", "class ", "module ", "require ", "attr_"]
    elif file_ext == ".php":
        search_hints = ["function ", "class ", "public ", "namespace ", "use "]
    elif file_ext in [".kt", ".kts"]:
        search_hints = ["fun ", "class ", "object ", "val ", "import "]
    else:
        search_hints = ["TODO", "FIXME", "NOTE", "HACK"]

    overview = FileOverview(
        line_count=len(lines),
        file_size=file_info["size"],
        encoding=detected_encoding,
        long_lines=long_lines_stats,
        is_binary=False,
        binary_hint=None,
        outline=outline,
        search_hints=search_hints,
        content_hash=content_hash,
    )

    changed_fields: dict = {}
    if changed_lines is not None:
        if outline_status == "unsupported_language":
            changed_fields["changed_lines_status"] = "unsupported"
        else:
            changed_fields["changed_symbols"] = changed_count

    # Cap the serialized outline at the response token budget so files with
    # thousands of symbols cannot flood the caller's context
    outline_entries: list[dict] = []
    outline_truncated = False
    outline_tokens = 0
    for item in overview.outline:
        entry = _serialize_outline_item(item, include_changes=changed_lines is not None)
        entry_tokens = _payload_size_tokens(entry)
        if outline_entries and outline_tokens + entry_tokens > config.max_output_tokens:
            outline_truncated = True
            break
        outline_entries.append(entry)
        outline_tokens += entry_tokens

    response: dict = {
        "line_count": overview.line_count,
        "file_size": overview.file_size,
        "encoding": overview.encoding,
        "content_hash": overview.content_hash,
        "is_binary": overview.is_binary,
        "binary_hint": overview.binary_hint,
        "long_lines": {
            "has_long_lines": overview.long_lines.has_long_lines,
            "count": overview.long_lines.count,
            "max_length": overview.long_lines.max_length,
            "threshold": overview.long_lines.threshold,
        },
        "outline": outline_entries,
        "outline_status": outline_status,
        "search_hints": overview.search_hints,
        **changed_fields,
    }
    if outline_truncated:
        response["truncated"] = True
        response["outline_truncated"] = True
    if encoding_warning:
        response["encoding_warning"] = encoding_warning
    response["estimated_tokens"] = _payload_size_tokens(response)
    return response


def _serialize_outline_item(item: OutlineItem, include_changes: bool) -> dict:
    """Serialize an OutlineItem to a flat dict, optionally including changes."""
    d: dict[str, Any] = {
        "name": item.name,
        "type": item.type,
        "line_number": item.line_number,
        "end_line": item.end_line,
        "line_count": item.line_count,
    }
    if include_changes:
        d["changes"] = item.changes
    return d


@handle_tool_errors
def search_content(
    absolute_file_path: str,
    pattern: str,
    max_results: int = 20,
    context_lines: int = 2,
    fuzzy: bool | None = None,
    regex: bool = False,
    case_sensitive: bool = False,
    invert: bool = False,
    count_only: bool = False,
) -> dict:
    """Find patterns with fuzzy matching and context using auto-detected encoding.

    Uses fuzzy matching via Levenshtein distance to handle real-world
    formatting variations. Returns context lines around matches for better
    understanding.

    Parameters:
    - absolute_file_path: Absolute path to the file
    - pattern: Search pattern (exact, fuzzy, or regex matching)
    - max_results: Maximum number of results to return
    - context_lines: Number of context lines before/after match
    - fuzzy: Enable fuzzy matching (None = auto: on for text search, off
      for regex; explicit True alongside regex is ignored with a warning)
    - regex: Enable Python regex matching (default False)
    - case_sensitive: Case sensitive search (default False)
    - invert: Return non-matching lines (default False)
    - count_only: Return just match count, not content (default False)

    Returns:
    - List of search results with line numbers, matches, and context
    - Or count object if count_only=True
    """
    if context_lines < 0 or context_lines > 50:
        raise ToolError(f"Invalid context_lines {context_lines}: must be 0-50")

    canonical_path = normalize_path(absolute_file_path)

    warnings: list[str] = []

    # Regex takes precedence: fuzzy is mutually exclusive with regex mode
    if fuzzy is None:
        fuzzy = not regex
    elif fuzzy and regex:
        fuzzy = False
        warnings.append(
            "fuzzy=true ignored: regex mode active (regex and fuzzy are mutually exclusive)"
        )

    # Build warnings for ignored params in count_only mode
    if count_only:
        if max_results != 20:
            warnings.append("max_results ignored in count_only mode")
        if context_lines != 2:
            warnings.append("context_lines ignored in count_only mode")

    # Perform search (no limit for count_only mode to get accurate count)
    matches = search_file(canonical_path, pattern, fuzzy, regex, case_sensitive, invert)

    # Count-only mode: return early with just the count
    if count_only:
        count_result: dict = {
            "count": len(matches),
            "pattern": pattern,
            "fuzzy_enabled": fuzzy,
            "regex_enabled": regex,
            "case_sensitive": case_sensitive,
            "inverted": invert,
        }
        if warnings:
            count_result["warnings"] = warnings
        return count_result

    lines, _, encoding_warning = read_file_lines_with_info(canonical_path)
    content = "".join(lines)

    # Try to parse with tree-sitter for semantic context
    tree = None
    try:
        tree = parse_file_content(canonical_path, content)
    except Exception:
        # Tree-sitter not available or failed, use simple context
        pass

    results: list[dict[str, Any]] = []
    total_tokens = 0
    budget_truncated = False
    for match in matches[:max_results]:
        line_num = match.line_number

        context_before = []
        for i in range(max(1, line_num - context_lines), line_num):
            if i <= len(lines):
                capped, _ = truncate_line(lines[i - 1].rstrip("\n\r"))
                context_before.append(capped)

        context_after = []
        for i in range(line_num + 1, min(len(lines) + 1, line_num + context_lines + 1)):
            if i <= len(lines):
                capped, _ = truncate_line(lines[i - 1].rstrip("\n\r"))
                context_after.append(capped)

        match_content, truncated = truncate_line(match.content)

        # Get semantic context using tree-sitter if available
        if tree:
            try:
                semantic_context = extract_semantic_context(tree, line_num)
            except Exception:
                semantic_context = f"Line {line_num}"
        else:
            semantic_context = f"Line {line_num}"

        result = SearchResult(
            line_number=line_num,
            match=match_content,
            context_before=context_before,
            context_after=context_after,
            semantic_context=semantic_context,
            similarity_score=match.similarity_score,
            truncated=truncated,
            submatches=[],
        )

        result_dict = {
            "line_number": result.line_number,
            "match": result.match,
            "context_before": result.context_before,
            "context_after": result.context_after,
            "semantic_context": result.semantic_context,
            "similarity_score": result.similarity_score,
            "truncated": result.truncated,
            "match_type": match.match_type,
        }
        result_tokens = _payload_size_tokens(result_dict)

        # Stop before exceeding the response token budget; always include
        # at least the first result (it stays bounded by the 500-char
        # context/match caps)
        if results and total_tokens + result_tokens > config.max_output_tokens:
            budget_truncated = True
            break

        results.append(result_dict)
        total_tokens += result_tokens

    response: dict = {
        "results": results,
        "total_matches": len(matches),
        "pattern": pattern,
        "fuzzy_enabled": fuzzy,
        "regex_enabled": regex,
        "case_sensitive": case_sensitive,
        "inverted": invert,
    }
    if budget_truncated:
        response["truncated"] = True
    if warnings:
        response["warnings"] = warnings
    if encoding_warning:
        response["encoding_warning"] = encoding_warning
    response["estimated_tokens"] = _payload_size_tokens(response)
    return response


@handle_tool_errors
def read_content(
    absolute_file_path: str,
    offset: int = 1,
    limit: int = 100,
    pattern: str | None = None,
    mode: str = "lines",
) -> dict:
    """Read content from file with explicit offset/limit control.

    Read content starting from a line number or around a search pattern.
    Returns a reasonable chunk of content for LLM consumption.

    Parameters:
    - absolute_file_path: Absolute path to the file
    - offset: Starting line number, 1-indexed (default: 1)
    - limit: Maximum lines to return (default: 100)
    - pattern: Optional search pattern to locate content
    - mode: "lines", "semantic", "tail", or "head"

    Returns:
    - Content with metadata about the read operation
    """
    canonical_path = normalize_path(absolute_file_path)
    warnings: list[str] = []

    # Validate parameters
    if offset < 1:
        raise ToolError("offset must be >= 1. Use 1 for first line.")
    if limit < 1:
        raise ToolError("limit must be >= 1. Use a positive limit.")
    if mode not in ("lines", "semantic", "tail", "head"):
        raise ToolError(
            f"Invalid mode: {mode}. Use 'lines', 'semantic', 'tail', or 'head'."
        )

    # Check for ignored params
    if mode in ("tail", "head") and offset != 1:
        warnings.append(f"offset ignored in {mode} mode")
    if pattern is not None and offset != 1:
        warnings.append("offset ignored when pattern is set")

    # Handle tail mode - read last N lines efficiently
    if mode == "tail":
        result = read_tail(canonical_path, limit)
        result["mode"] = "tail"
        result["lines_returned"] = result.pop(
            "lines_read", result["end_line"] - result["start_line"] + 1
        )
        _apply_budget_to_window(result)
        if warnings:
            result["warnings"] = warnings
        return result

    # Handle head mode - read first N lines efficiently
    if mode == "head":
        result = read_head(canonical_path, limit)
        result["mode"] = "head"
        result["lines_returned"] = result.pop("lines_read", result["end_line"])
        _apply_budget_to_window(result)
        if warnings:
            result["warnings"] = warnings
        return result

    lines, _encoding, encoding_warning, content_hash = read_file_lines_with_hash(
        canonical_path
    )
    file_content = "".join(lines)
    total_lines = len(lines)

    # Determine starting position
    start_line = offset
    match_info: dict = {}

    if pattern is not None:
        # Search for pattern
        matches = search_file(canonical_path, pattern, fuzzy=True)
        if not matches:
            raise ToolError(
                f"Pattern '{pattern}' not found in file. "
                f"Try a different search term or use search_content for fuzzy matching."
            )
        first_match = matches[0]
        start_line = max(1, first_match.line_number - 5)  # Context before match
        match_info = {
            "pattern": pattern,
            "match_line": first_match.line_number,
            "similarity_score": first_match.similarity_score,
        }

    # Handle semantic mode
    if mode == "semantic":
        try:
            chunk_content, sem_start, sem_end = get_semantic_chunk(
                canonical_path, file_content, start_line
            )
            entries = [
                (sem_start + i, line)
                for i, line in enumerate(_split_lines(chunk_content))
            ]
            fitted, budget_truncated, next_offset = _fit_lines_to_budget(
                entries, config.max_output_tokens
            )
            result = {
                "content": fitted,
                "start_line": sem_start,
                "end_line": sem_end,
                "lines_returned": max(0, sem_end - sem_start + 1),
                "total_lines": total_lines,
                "mode": "semantic",
                "content_hash": content_hash,
                **match_info,
            }
            if budget_truncated:
                result["truncated"] = True
                fitted_count = len(_split_lines(fitted))
                result["lines_returned"] = fitted_count
                result["end_line"] = sem_start + fitted_count - 1
                if next_offset is not None and next_offset <= total_lines:
                    result["next_offset"] = next_offset
            if encoding_warning:
                result["encoding_warning"] = encoding_warning
            if warnings:
                result["warnings"] = warnings
            result["estimated_tokens"] = _payload_size_tokens(result)
            return result
        except Exception:
            # Fall back to line-based reading
            pass

    # Line-based reading
    end_line = min(total_lines, start_line + limit - 1)
    entries = [
        (start_line + i, line)
        for i, line in enumerate(lines[start_line - 1 : end_line])
    ]
    content, budget_truncated, next_offset = _fit_lines_to_budget(
        entries, config.max_output_tokens
    )

    if budget_truncated and next_offset is not None:
        lines_returned = next_offset - start_line
        # Mirror the semantic mode: end_line follows the fitted count so
        # resuming from end_line + 1 does not skip the omitted lines
        end_line = start_line + lines_returned - 1
    else:
        lines_returned = max(0, end_line - start_line + 1)

    result = {
        "content": content,
        "start_line": start_line,
        "end_line": end_line,
        "lines_returned": lines_returned,
        "total_lines": total_lines,
        "mode": mode,
        "content_hash": content_hash,
        "truncated": budget_truncated or end_line < total_lines,
        **match_info,
    }
    if budget_truncated and next_offset is not None and next_offset <= total_lines:
        result["next_offset"] = next_offset
    if encoding_warning:
        result["encoding_warning"] = encoding_warning
    if warnings:
        result["warnings"] = warnings
    result["estimated_tokens"] = _payload_size_tokens(result)
    return result


@handle_tool_errors
def read_enclosing(
    absolute_file_path: str,
    line: int,
    depth: int = 1,
    context_lines: int = 40,
) -> dict:
    """Find the enclosing function, class, or Markdown section for a specific line number.

    Given a file and line number, returns the complete enclosing definition
    (function, method, class, struct, etc.) or ATX Markdown heading section
    containing that line. Use depth=2 to get the parent definition or parent
    heading (e.g., the class containing a method, or h2 containing h3).
    Falls back to a centered context window for unsupported languages,
    top-level code, or Markdown preamble before the first heading.

    Parameters:
    - absolute_file_path: Absolute path to the file
    - line: Line number to find the enclosing definition for (1-indexed)
    - depth: Nesting depth: 1 = innermost, 2 = parent definition
    - context_lines: Lines of context for fallback window

    Returns:
    - Content of the enclosing definition with metadata
    """
    canonical_path = normalize_path(absolute_file_path)

    # Validate parameters
    if line < 1:
        raise ToolError("line must be >= 1.")
    if depth < 1:
        raise ToolError("depth must be >= 1.")
    if context_lines < 1:
        raise ToolError("context_lines must be >= 1.")

    lines, _encoding, encoding_warning, content_hash = read_file_lines_with_hash(
        canonical_path
    )
    content = "".join(lines)
    total_lines = len(lines)

    if line > total_lines:
        raise ToolError(f"line {line} is beyond end of file ({total_lines} lines).")

    result = find_enclosing_definition(canonical_path, content, line, depth)

    if result is not None:
        content_text, start_line, end_line, symbol_label = result
        response = {
            "content": content_text,
            "start_line": start_line,
            "end_line": end_line,
            "lines_returned": end_line - start_line + 1,
            "total_lines": total_lines,
            "mode": "enclosing",
            "enclosing_symbol": symbol_label,
            "content_hash": content_hash,
        }
        if encoding_warning:
            response["encoding_warning"] = encoding_warning
        _apply_budget_to_window(response)
        return response

    # Fallback: centered context window
    start = max(1, line - context_lines // 2)
    end = min(total_lines, start + context_lines - 1)
    # Backfill: shift start backward when clipped at EOF
    if end - start + 1 < context_lines:
        start = max(1, end - context_lines + 1)
    content_text = "".join(lines[start - 1 : end])
    response = {
        "content": content_text,
        "start_line": start,
        "end_line": end,
        "lines_returned": end - start + 1,
        "total_lines": total_lines,
        "mode": "context_window",
        "enclosing_symbol": None,
        "content_hash": content_hash,
    }
    if encoding_warning:
        response["encoding_warning"] = encoding_warning
    _apply_budget_to_window(response)
    return response


def _change_result_to_dict(r: ChangeResult) -> dict:
    """Convert ChangeResult to dictionary."""
    d: dict[str, Any] = {
        "index": r.index,
        "success": r.success,
    }
    if r.line_number is not None:
        d["line_number"] = r.line_number
    if r.match_type is not None:
        d["match_type"] = r.match_type
    if r.similarity is not None:
        d["similarity"] = r.similarity
    if r.error is not None:
        d["error"] = r.error
    if r.similar_matches:
        d["similar_matches"] = [
            {"line": m.line, "content": m.content, "similarity": m.similarity}
            for m in r.similar_matches
        ]
    return d


def _format_batch_failure(result: EditResult) -> str:
    """Build a failure summary with per-change errors so agents can self-correct."""
    applied = result.changes_applied or 0
    failed = result.changes_failed or 0
    lines = [
        f"Batch edit failed: {failed} of {applied + failed} changes failed; "
        "no changes were written."
    ]
    for r in result.results or []:
        if r.success:
            continue
        lines.append(f"- change {r.index}: {r.error or 'failed'}")
        for m in r.similar_matches or []:
            lines.append(
                f"  similar at line {m.line} ({m.similarity:.0%} match): {m.content}"
            )
    return "\n".join(lines)


@handle_tool_errors
def edit_content(
    absolute_file_path: str,
    changes: list[dict[str, Any]],
    fuzzy: bool = True,
    preview: bool = False,
) -> dict:
    """PRIMARY EDITING METHOD using search/replace blocks with auto-detected encoding.

    Fuzzy matching handles whitespace variations. Eliminates line number
    confusion that causes LLM errors. Applies edits immediately by default
    and creates an automatic backup before changes (surface backup_created
    from the response for revert_edit).

    Parameters:
    - absolute_file_path: Absolute path to the file
    - changes: Array of {search, replace, fuzzy?} objects (required)
    - fuzzy: Enable fuzzy matching (default True, can be overridden per-change)
    - preview: Dry-run without writing (default False: changes are applied)

    Returns:
    - EditResult with success status, preview diff, and change details
    """
    # Validate changes array
    if not changes:
        raise ToolError("Empty changes array. Provide at least one change.")

    if len(changes) > config.max_batch_changes:
        raise ToolError(
            f"Too many changes: {len(changes)} exceeds limit of {config.max_batch_changes}. Split into multiple calls."
        )

    # Convert dict changes to Change objects
    change_objects: list[Change] = []
    for i, c in enumerate(changes):
        if not isinstance(c, dict):
            raise ToolError(
                f"Change at index {i} must be an object with 'search' and 'replace' string fields."
            )
        if "search" not in c:
            raise ToolError(
                f"Change at index {i} missing required 'search' field. Each change needs 'search' and 'replace'."
            )
        if "replace" not in c:
            raise ToolError(
                f"Change at index {i} missing required 'replace' field. Each change needs 'search' and 'replace'."
            )
        if not isinstance(c["search"], str) or not isinstance(c["replace"], str):
            raise ToolError(
                f"Change at index {i} 'search' and 'replace' fields must be strings."
            )
        change_fuzzy = c.get("fuzzy")
        if change_fuzzy is not None and not isinstance(change_fuzzy, bool):
            raise ToolError(
                f"Change at index {i} 'fuzzy' field must be a boolean or null."
            )
        change_objects.append(
            Change(
                search=c["search"],
                replace=c["replace"],
                fuzzy=change_fuzzy,
            )
        )

    result = batch_edit_content(absolute_file_path, change_objects, fuzzy, preview)

    # A failed edit must be loud (isError=true) so agents can self-correct;
    # previews stay non-raising since a preview is not a failure
    if not preview and result.changes_failed:
        raise EditError(_format_batch_failure(result))

    response: dict[str, Any] = {
        "success": result.success,
        "changes_applied": result.changes_applied,
        "changes_failed": result.changes_failed,
        "results": [_change_result_to_dict(r) for r in result.results]
        if result.results
        else [],
        "preview": result.preview,
        "backup_created": result.backup_created,
    }
    return response


def _backup_to_dict(backup: BackupInfo) -> dict:
    """Convert BackupInfo to dictionary."""
    return {
        "id": backup.id,
        "timestamp": backup.timestamp,
        "size": backup.size,
        "path": backup.path,
    }


@handle_tool_errors
def revert_edit(
    absolute_file_path: str,
    backup_id: str | None = None,
) -> dict:
    """Revert file to a previous backup state.

    Creates a backup of the current state before reverting to ensure
    no work is lost. Use this to recover from bad edits.

    Parameters:
    - absolute_file_path: Absolute path to the file to revert
    - backup_id: Backup timestamp ID to revert to. If omitted, uses most recent.

    Returns:
    - RevertResult with success status, backup info, and available backups
    """
    file_path = normalize_path(absolute_file_path)

    if not os.path.exists(file_path):
        raise ToolError(f"File does not exist: {file_path}")

    backups = list_backups(file_path)

    if not backups:
        raise ToolError("No backups found for this file")

    # Select backup
    target_backup: BackupInfo | None = None
    if backup_id is None:
        target_backup = backups[0]  # Most recent
    else:
        for b in backups:
            if b.id == backup_id:
                target_backup = b
                break
        if target_backup is None:
            available_ids = ", ".join(b.id for b in backups)
            raise ToolError(
                f"Backup {backup_id} not found. Available backups: {available_ids}"
            )

    # At this point target_backup is guaranteed to be set
    assert target_backup is not None

    try:
        # Save current state before revert, deferring pruning until after
        # restore so reverting to the oldest backup cannot evict it first.
        current_backup = create_backup(file_path, cleanup=False)

        # Perform revert atomically (byte-exact temp+rename, no re-encoding)
        atomic_copy_file(target_backup.path, file_path)
    except (PermissionError, OSError) as e:
        raise ToolError(f"Failed to revert file: {e}") from e

    cleanup_old_backups(file_path)

    # Get updated backup list
    updated_backups = list_backups(file_path)

    return {
        "success": True,
        "reverted_to": _backup_to_dict(target_backup),
        "current_saved_as": _backup_to_dict(current_backup),
        "available_backups": [_backup_to_dict(b) for b in updated_backups],
    }


# ---------------------------------------------------------------------------
# Directory listing helpers
# ---------------------------------------------------------------------------


@dataclass
class _Counter:
    """Mutable counter shared across recursive _collect_entries calls."""

    files: int = 0
    dirs: int = 0
    total: int = 0
    truncated: bool = False
    truncated_at: str | None = None


def _collect_entries(
    dir_path: str,
    max_depth: int,
    max_entries: int,
    include_hidden: bool,
    ignored_patterns: list[str],
    counter: _Counter,
    current_depth: int = 0,
    prefix: str = "",
    gitignore: GitignoreFilter | None = None,
) -> list[DirectoryEntry]:
    """Recursively collect directory entries up to max_depth.

    Args:
        dir_path: Absolute path to scan.
        max_depth: Maximum recursion depth (1 = direct children only).
        max_entries: Hard cap on total entries across all depths.
        include_hidden: Whether to include dot-entries.
        ignored_patterns: Directory names to skip entirely.
        counter: Shared mutable counter for totals / truncation state.
        current_depth: Current recursion level (starts at 0).
        prefix: Relative path prefix accumulated from the listing root.
        gitignore: Optional nested .gitignore/.ignore filter; when set,
            ignored directories are pruned and ignored files skipped.

    Returns:
        Flat list of DirectoryEntry items for this level.
    """
    entries: list[DirectoryEntry] = []

    try:
        raw = sorted(
            os.scandir(dir_path),
            key=lambda e: (not e.is_dir(follow_symlinks=False), e.name.lower()),
        )
    except PermissionError as exc:
        if current_depth == 0:
            raise FileAccessError(f"Permission denied: {dir_path}") from exc
        return entries

    for entry in raw:
        if counter.truncated:
            break
        if not include_hidden and entry.name.startswith("."):
            continue
        is_dir = entry.is_dir(follow_symlinks=False)
        if is_dir and entry.name in ignored_patterns:
            continue
        if gitignore is not None and gitignore.is_ignored(dir_path, entry.name, is_dir):
            continue
        if counter.total >= max_entries:
            counter.truncated = True
            counter.truncated_at = entry.path
            break

        counter.total += 1

        if is_dir:
            counter.dirs += 1
            try:
                child_count = sum(
                    1
                    for c in os.scandir(entry.path)
                    if (include_hidden or not c.name.startswith("."))
                    and not (
                        c.is_dir(follow_symlinks=False) and c.name in ignored_patterns
                    )
                    and (
                        gitignore is None
                        or not gitignore.is_ignored(
                            entry.path, c.name, c.is_dir(follow_symlinks=False)
                        )
                    )
                )
            except OSError:
                child_count = 0
            entries.append(
                DirectoryEntry(
                    name=f"{prefix}{entry.name}",
                    type="dir",
                    size_bytes=0,
                    child_count=child_count,
                )
            )
            if current_depth + 1 < max_depth:
                child_entries = _collect_entries(
                    entry.path,
                    max_depth,
                    max_entries,
                    include_hidden,
                    ignored_patterns,
                    counter,
                    current_depth + 1,
                    # Forward slash for display consistency (not a filesystem path)
                    f"{prefix}{entry.name}/",
                    gitignore=gitignore,
                )
                entries.extend(child_entries)
        else:
            counter.files += 1
            try:
                size = entry.stat().st_size
            except OSError:
                size = 0
            entries.append(
                DirectoryEntry(
                    name=f"{prefix}{entry.name}",
                    type="file",
                    size_bytes=size,
                    child_count=None,
                )
            )

    return entries


@handle_tool_errors
def list_directory(
    absolute_dir_path: str,
    max_depth: int = 1,
    max_entries: int | None = None,
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict:
    """List directory contents with optional recursive depth.

    Returns name, type, size, and child count for each entry.
    Directories are listed before files. Ignores __pycache__, node_modules,
    and .git by default (configurable via LARGEFILE_IGNORED_DIR_PATTERNS).
    Nested .gitignore/.ignore files are honored by default.

    CRITICAL: You must use an absolute directory path.

    Args:
        absolute_dir_path: Absolute path to the directory to list.
        max_depth: How many levels deep to recurse (default: 1 = direct children).
        max_entries: Maximum total entries to return (default: server config, 200).
        include_hidden: If True, include entries starting with '.' (default: False).
        respect_gitignore: Honor nested .gitignore/.ignore files (None = server
            default from LARGEFILE_RESPECT_GITIGNORE, true).

    Returns:
        Dict with entries list, total_files, total_dirs, truncated, truncated_at.
    """
    if max_depth < 1:
        raise FileAccessError(f"Invalid max_depth {max_depth}: must be >= 1")
    if max_entries is not None and (max_entries < 1 or max_entries > 1000):
        raise FileAccessError(f"Invalid max_entries {max_entries}: must be 1-1000")

    dir_path = normalize_path(absolute_dir_path)

    if not os.path.isdir(dir_path):
        raise FileAccessError(f"Not a directory or does not exist: {dir_path}")

    effective_max = max_entries if max_entries is not None else config.max_dir_entries
    counter = _Counter()
    gitignore = (
        GitignoreFilter()
        if (
            config.respect_gitignore if respect_gitignore is None else respect_gitignore
        )
        else None
    )

    entries = _collect_entries(
        dir_path,
        max_depth,
        effective_max,
        include_hidden,
        config.ignored_dir_patterns,
        counter,
        gitignore=gitignore,
    )

    entry_dicts: list[dict] = []
    kept_files = 0
    kept_dirs = 0
    truncated = counter.truncated
    truncated_at = counter.truncated_at
    total_tokens = 0
    for e in entries:
        item = {
            "name": e.name,
            "type": e.type,
            "size_bytes": e.size_bytes,
            "child_count": e.child_count,
        }
        item_tokens = _payload_size_tokens(item) + 2
        if entry_dicts and total_tokens + item_tokens > config.max_output_tokens:
            truncated = True
            truncated_at = e.name
            break
        entry_dicts.append(item)
        total_tokens += item_tokens
        if e.type == "dir":
            kept_dirs += 1
        else:
            kept_files += 1

    listing = DirectoryListing(
        path=dir_path,
        entries=entries[: len(entry_dicts)],
        total_files=kept_files,
        total_dirs=kept_dirs,
        truncated=truncated,
        truncated_at=truncated_at,
    )

    response = {
        "path": listing.path,
        "entries": entry_dicts,
        "total_files": listing.total_files,
        "total_dirs": listing.total_dirs,
        "truncated": listing.truncated,
        "truncated_at": listing.truncated_at,
    }
    response["estimated_tokens"] = _payload_size_tokens(response)
    return response


def _check_dir_readable(dir_path: str) -> None:
    """Verify the root directory itself can be listed before os.walk."""
    try:
        with os.scandir(dir_path):
            pass
    except PermissionError as exc:
        raise FileAccessError(f"Permission denied: {dir_path}") from exc
    except OSError as exc:
        raise FileAccessError(f"Cannot read directory {dir_path}: {exc}") from exc


# ---------------------------------------------------------------------------
# Directory search helpers
# ---------------------------------------------------------------------------


def _iter_searchable_files(
    dir_path: str,
    include_pattern: str,
    include_hidden: bool,
    ignored_patterns: list[str],
    gitignore: GitignoreFilter | None = None,
) -> Generator[str, None, None]:
    """Yield absolute paths of files matching include_pattern under dir_path.

    Args:
        dir_path: Root directory to walk.
        include_pattern: fnmatch pattern matched against file names.
        include_hidden: Whether to yield files/dirs starting with '.'.
        ignored_patterns: Directory names to skip entirely.
        gitignore: Optional nested .gitignore/.ignore filter; when set,
            ignored directories are pruned and ignored files skipped.

    Yields:
        Absolute file paths in sorted, deterministic order.
    """
    for root, dirs, files in os.walk(dir_path):
        dirs[:] = sorted(
            d
            for d in dirs
            if (include_hidden or not d.startswith("."))
            and d not in ignored_patterns
            and (gitignore is None or not gitignore.is_ignored(root, d, True))
        )
        for fname in sorted(files):
            if not include_hidden and fname.startswith("."):
                continue
            if gitignore is not None and gitignore.is_ignored(root, fname, False):
                continue
            if not fnmatch.fnmatch(fname, include_pattern):
                continue
            yield os.path.join(root, fname)


@handle_tool_errors
def search_directory(
    absolute_dir_path: str,
    pattern: str,
    include_pattern: str = "*",
    max_results: int | None = None,
    context_lines: int = 2,
    fuzzy: bool | None = None,
    regex: bool = False,
    case_sensitive: bool = False,
    invert: bool = False,
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict:
    """Search for a pattern across all files in a directory.

    Walks the directory recursively, applies include_pattern filtering on
    filenames, and runs search_file() on each candidate. Results are grouped
    by file with relative paths from the search root. Binary and unreadable
    files are skipped silently. Nested .gitignore/.ignore files are honored
    by default.

    CRITICAL: You must use an absolute directory path.

    Args:
        absolute_dir_path: Absolute path to the directory to search.
        pattern: Search pattern (exact text, fuzzy, or regex).
        include_pattern: fnmatch glob matched against file names (default "*").
            Examples: "*.py", "*.md", "*.ts".
        max_results: Total match cap across all files. Defaults to server
            config (LARGEFILE_MAX_DIR_SEARCH_RESULTS = 100).
        context_lines: Lines of context before/after each match (default 2).
        fuzzy: Enable fuzzy matching (None = off; expensive for many files).
            Explicit True alongside regex is ignored with a warning.
        regex: Enable Python regex matching (default False).
        case_sensitive: Case-sensitive search (default False).
        invert: Return non-matching lines (default False).
        include_hidden: Include dot-files and dot-dirs (default False).
        respect_gitignore: Honor nested .gitignore/.ignore files (None = server
            default from LARGEFILE_RESPECT_GITIGNORE, true).

    Returns:
        Dict with results list grouped by file, match totals, and truncation status.
    """
    if context_lines < 0 or context_lines > 50:
        raise ToolError(f"Invalid context_lines {context_lines}: must be 0-50")

    dir_path = normalize_path(absolute_dir_path)

    if not os.path.isdir(dir_path):
        raise FileAccessError(f"Not a directory or does not exist: {dir_path}")
    _check_dir_readable(dir_path)

    warnings: list[str] = []

    # Regex takes precedence: fuzzy is mutually exclusive with regex mode
    if fuzzy is None:
        fuzzy = False
    elif fuzzy and regex:
        fuzzy = False
        warnings.append(
            "fuzzy=true ignored: regex mode active (regex and fuzzy are mutually exclusive)"
        )

    effective_max = (
        max_results if max_results is not None else config.max_dir_search_results
    )
    if effective_max < 1:
        raise FileAccessError(f"Invalid max_results {effective_max}: must be >= 1")

    total_matches = 0
    files_searched = 0
    files_with_matches = 0
    truncated = False
    truncated_at: str | None = None
    results: list[dict] = []
    total_tokens = 0

    files_visited = 0
    gitignore = (
        GitignoreFilter()
        if (
            config.respect_gitignore if respect_gitignore is None else respect_gitignore
        )
        else None
    )
    for abs_path in _iter_searchable_files(
        dir_path,
        include_pattern,
        include_hidden,
        config.ignored_dir_patterns,
        gitignore,
    ):
        files_visited += 1
        if files_visited > config.max_dir_search_files:
            truncated = True
            truncated_at = os.path.relpath(abs_path, dir_path).replace("\\", "/")
            break

        # Short-circuit: stop walking if match cap already reached from previous file
        remaining = effective_max - total_matches
        if remaining <= 0:
            truncated = True
            truncated_at = os.path.relpath(abs_path, dir_path).replace("\\", "/")
            break

        is_bin, _ = is_binary_file(abs_path)
        if is_bin:
            continue

        try:
            matches = search_file(
                abs_path, pattern, fuzzy, regex, case_sensitive, invert
            )
        except FileAccessError:
            continue  # skip unreadable / binary files silently

        files_searched += 1

        if not matches:
            continue

        clipped = matches[:remaining]

        try:
            lines = read_file_lines(abs_path)
        except FileAccessError:
            lines = []

        rel_path = os.path.relpath(abs_path, dir_path).replace("\\", "/")

        # Build the file's match list incrementally so the token budget cuts
        # within the group, including the first one; the very first match is
        # always kept so the response still shows the file's matches
        first_group = not results
        match_dicts: list[dict] = []
        group_tokens = _payload_size_tokens({"file": rel_path, "matches": []})
        for m in clipped:
            line_num = m.line_number

            context_before = [
                truncate_line(lines[i - 1].rstrip("\n\r"))[0]
                for i in range(max(1, line_num - context_lines), line_num)
                if i <= len(lines)
            ]
            context_after = [
                truncate_line(lines[i - 1].rstrip("\n\r"))[0]
                for i in range(
                    line_num + 1,
                    min(len(lines) + 1, line_num + context_lines + 1),
                )
                if i <= len(lines)
            ]
            match_content, is_truncated = truncate_line(m.content)
            match_dict = {
                "line_number": line_num,
                "match": match_content,
                "context_before": context_before,
                "context_after": context_after,
                "similarity_score": m.similarity_score,
                "match_type": m.match_type,
                "truncated": is_truncated,
            }
            # +2 covers the JSON list separator so the estimate never
            # undershoots the serialized group size
            match_tokens = _payload_size_tokens(match_dict) + 2
            if (
                match_dicts or not first_group
            ) and total_tokens + group_tokens + match_tokens > config.max_output_tokens:
                break
            match_dicts.append(match_dict)
            group_tokens += match_tokens

        file_result = {"file": rel_path, "matches": match_dicts}

        if not match_dicts:
            # Even the first match didn't fit: stop the walk here
            truncated = True
            truncated_at = rel_path
            break

        results.append(file_result)
        total_matches += len(match_dicts)
        files_with_matches += 1
        total_tokens += _payload_size_tokens(file_result)

        if len(match_dicts) < len(matches):
            truncated = True
            truncated_at = rel_path
            break

    summary = DirectorySearchResult(
        path=dir_path,
        pattern=pattern,
        include_pattern=include_pattern,
        total_matches=total_matches,
        files_searched=files_searched,
        files_with_matches=files_with_matches,
        truncated=truncated,
        truncated_at=truncated_at,
    )

    result = {
        "path": summary.path,
        "pattern": summary.pattern,
        "include_pattern": summary.include_pattern,
        "total_matches": summary.total_matches,
        "files_searched": summary.files_searched,
        "files_with_matches": summary.files_with_matches,
        "truncated": summary.truncated,
        "truncated_at": summary.truncated_at,
        "results": results,
    }
    result["estimated_tokens"] = _payload_size_tokens(result)
    if warnings:
        result["warnings"] = warnings
    return result


@handle_tool_errors
def find_files(
    absolute_dir_path: str,
    pattern: str,
    fuzzy: bool | None = None,
    max_depth: int | None = None,
    max_results: int | None = None,
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict:
    """Find files by name across a directory tree.

    Walks the directory recursively and returns files whose names match the
    glob pattern, newest-first, with size and modification metadata. Honors
    nested .gitignore/.ignore files by default and never reads file contents.

    CRITICAL: You must use an absolute directory path.

    Args:
        absolute_dir_path: Absolute path to the directory to search.
        pattern: fnmatch glob matched against file names (e.g. "*.log",
            "config*.py"). With fuzzy=true, names close to a literal pattern
            also match.
        fuzzy: Enable fuzzy name matching (None = off); useful for typo'd
            file names ("confg.py" finds "config.py").
        max_depth: How many levels deep to recurse (default: unbounded,
            hard-capped by server config).
        max_results: Maximum files returned (default: server config, 100).
        include_hidden: Include dot-files and dot-dirs (default False).
        respect_gitignore: Honor nested .gitignore/.ignore files (None = server
            default from LARGEFILE_RESPECT_GITIGNORE, true).

    Returns:
        Dict with results list of {path, size_bytes, modified_time}, match
        totals, and truncation status.
    """
    dir_path = normalize_path(absolute_dir_path)

    if not os.path.isdir(dir_path):
        raise FileAccessError(f"Not a directory or does not exist: {dir_path}")
    _check_dir_readable(dir_path)

    if fuzzy is None:
        fuzzy = False
    if max_depth is not None and max_depth < 1:
        raise FileAccessError(f"Invalid max_depth {max_depth}: must be >= 1")
    effective_max = (
        max_results if max_results is not None else config.max_dir_search_results
    )
    if effective_max < 1:
        raise FileAccessError(f"Invalid max_results {effective_max}: must be >= 1")

    resolved_gitignore = (
        config.respect_gitignore if respect_gitignore is None else respect_gitignore
    )
    gitignore = GitignoreFilter() if resolved_gitignore else None

    if fuzzy:
        try:
            from rapidfuzz import fuzz
        except ImportError as exc:
            raise SearchError(
                "rapidfuzz not installed - fuzzy matching unavailable"
            ) from exc

    def _relp(path: str) -> str:
        return os.path.relpath(path, dir_path).replace(os.sep, "/")

    matches: list[tuple[str, float, int]] = []  # (abs_path, mtime, size)
    truncated = False
    truncated_at: str | None = None
    files_visited = 0
    stop = False

    for root, dirs, files in os.walk(dir_path):
        if stop:
            break
        rel_root = os.path.relpath(root, dir_path)
        depth = 0 if rel_root == "." else rel_root.count(os.sep) + 1

        # Prune before descent: hidden check first, then static names, then
        # gitignore; a kept dir must keep its own children within max_depth
        dirs[:] = [
            d
            for d in sorted(dirs)
            if (include_hidden or not d.startswith("."))
            and d not in config.ignored_dir_patterns
            and (gitignore is None or not gitignore.is_ignored(root, d, True))
            and (max_depth is None or depth + 2 <= max_depth)
        ]

        if max_depth is not None and depth + 1 > max_depth:
            continue

        for fname in sorted(files):
            if not include_hidden and fname.startswith("."):
                continue
            if gitignore is not None and gitignore.is_ignored(root, fname, False):
                continue

            abs_path = os.path.join(root, fname)
            files_visited += 1
            if files_visited > config.max_dir_search_files:
                truncated = True
                truncated_at = _relp(abs_path)
                stop = True
                break

            if not fnmatch.fnmatch(fname, pattern):
                if not fuzzy:
                    continue
                if fuzz.ratio(pattern, fname) / 100.0 < config.fuzzy_threshold:
                    continue

            try:
                st = os.stat(abs_path)
            except OSError:
                continue  # vanished or unreadable entry
            matches.append((abs_path, st.st_mtime, st.st_size))

    matches.sort(key=lambda m: (-m[1], m[0]))
    total_matches = len(matches)

    if total_matches > effective_max:
        truncated = True
        truncated_at = _relp(matches[effective_max][0])
        matches = matches[:effective_max]

    results: list[dict] = []
    total_tokens = 0
    for abs_path, mtime, size in matches:
        entry = {
            "path": abs_path,
            "size_bytes": size,
            "modified_time": datetime.fromtimestamp(mtime).isoformat(),
        }
        entry_tokens = _payload_size_tokens(entry) + 2
        if results and total_tokens + entry_tokens > config.max_output_tokens:
            truncated = True
            truncated_at = _relp(abs_path)
            break
        results.append(entry)
        total_tokens += entry_tokens

    summary = FindFilesResult(
        path=dir_path,
        pattern=pattern,
        fuzzy_enabled=fuzzy,
        total_matches=total_matches,
        truncated=truncated,
        truncated_at=truncated_at,
    )

    result = {
        "path": summary.path,
        "pattern": summary.pattern,
        "fuzzy_enabled": summary.fuzzy_enabled,
        "total_matches": summary.total_matches,
        "truncated": summary.truncated,
        "truncated_at": summary.truncated_at,
        "results": results,
    }
    result["estimated_tokens"] = _payload_size_tokens(result)
    return result
