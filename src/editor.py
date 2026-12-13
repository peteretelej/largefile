"""Search/replace engine with fuzzy matching and atomic operations."""

import difflib
import logging
import os

from .config import config
from .data_models import Change, ChangeResult, EditResult
from .exceptions import EditError
from .file_access import (
    bom_write_encoding,
    normalize_path,
    read_file_content_with_info,
    write_file_content,
)
from .search_engine import find_similar_patterns

logger = logging.getLogger(__name__)

_LOSSY_DECODE_REFUSAL = (
    "File contains bytes that could not be decoded with any supported "
    "encoding; edit refused to avoid silent corruption. Use a binary-safe "
    "tool or fix the encoding first."
)


def generate_diff_preview(original: str, modified: str, search_text: str) -> str:
    """Generate a diff preview showing before/after changes."""
    original_lines = original.splitlines(keepends=True)
    modified_lines = modified.splitlines(keepends=True)

    diff_lines = list(
        difflib.unified_diff(
            original_lines,
            modified_lines,
            fromfile="original",
            tofile="modified",
            lineterm="",
            n=3,
        )
    )

    if not diff_lines:
        return "No changes detected"

    # Format the diff for better readability
    preview_lines = []
    for line in diff_lines[2:]:  # Skip file headers
        if line.startswith("@@"):
            preview_lines.append(line)
        elif line.startswith("-"):
            preview_lines.append(f"  {line}")
        elif line.startswith("+"):
            preview_lines.append(f"  {line}")
        else:
            preview_lines.append(f"  {line}")

    return "\n".join(preview_lines)


def validate_search_replace_params(search_text: str, replace_text: str) -> None:
    """Validate search/replace parameters."""
    if not search_text:
        raise EditError("Search text cannot be empty")

    if search_text == replace_text:
        raise EditError("Search text and replace text are identical")

    if len(search_text) > 10000:
        raise EditError("Search text too long (max 10000 characters)")

    if len(replace_text) > 10000:
        raise EditError("Replace text too long (max 10000 characters)")


def _detect_line_ending(content: str) -> str:
    """Return the dominant line ending in content (CRLF or LF)."""
    crlf = content.count("\r\n")
    lf = content.count("\n") - crlf
    return "\r\n" if crlf > 0 and crlf >= lf else "\n"


def _adapt_eol(text: str, eol: str) -> str:
    if eol == "\r\n" and "\n" in text and "\r\n" not in text:
        return text.replace("\n", "\r\n")
    return text


def find_match_with_position(
    content: str, search_text: str, fuzzy: bool = True
) -> tuple[int, int, int, str, float] | None:
    """Find match and return (start_pos, end_pos, line_number, match_type, similarity).

    Returns None if no match found.
    """
    # Try exact match first
    start = content.find(search_text)
    if start != -1:
        end = start + len(search_text)
        line_number = content[:start].count("\n") + 1
        return start, end, line_number, "exact", 1.0

    if not fuzzy:
        return None

    try:
        from rapidfuzz import fuzz
    except ImportError:
        return None

    lines = content.splitlines(keepends=True)
    has_trailing_nl = search_text.endswith(("\n", "\r"))
    search_lines = search_text.splitlines()
    window = max(1, len(search_lines))
    if len(lines) < window:
        return None

    normalized_query = (
        search_text if has_trailing_nl else search_text.rstrip("\r\n")
    ).replace("\r\n", "\n")

    best_similarity = 0.0
    best_line_idx = -1
    best_span_len = 0

    for i in range(len(lines) - window + 1):
        if has_trailing_nl:
            block_span = "".join(lines[i : i + window])
        else:
            block_span = "".join(lines[i : i + window - 1]) + lines[
                i + window - 1
            ].rstrip("\r\n")
        similarity = (
            fuzz.ratio(normalized_query, block_span.replace("\r\n", "\n")) / 100.0
        )
        if similarity >= config.fuzzy_threshold and similarity > best_similarity:
            best_similarity = similarity
            best_line_idx = i
            best_span_len = len(block_span)

    if best_line_idx < 0:
        return None

    start = sum(len(lines[j]) for j in range(best_line_idx))
    end = start + best_span_len
    line_number = best_line_idx + 1

    return start, end, line_number, "fuzzy", best_similarity


def apply_batch_edits(
    content: str, changes: list[Change], default_fuzzy: bool
) -> tuple[str, list[ChangeResult]]:
    """Apply multiple edits atomically with partial success semantics.

    Returns modified content and per-change results.
    Some edits can fail without blocking others.
    """
    results: list[ChangeResult] = []
    pending_edits: list[
        tuple[int, int, int, str, int, str, float]
    ] = []  # (index, start, end, replacement, line_num, match_type, similarity)

    eol = _detect_line_ending(content)

    # Phase 1: Validate and locate all matches
    for i, change in enumerate(changes):
        try:
            validate_search_replace_params(change.search, change.replace)
        except EditError as e:
            results.append(ChangeResult(index=i, success=False, error=str(e)))
            continue

        search_text = change.search
        if eol == "\r\n" and search_text not in content:
            search_text = _adapt_eol(search_text, eol)
        replace_text = _adapt_eol(change.replace, eol)

        use_fuzzy = change.fuzzy if change.fuzzy is not None else default_fuzzy
        match = find_match_with_position(content, search_text, use_fuzzy)

        if match is None:
            # Find similar patterns for error message
            similar = find_similar_patterns(content, change.search)
            results.append(
                ChangeResult(
                    index=i,
                    success=False,
                    error="Pattern not found",
                    similar_matches=similar if similar else None,
                )
            )
            continue

        start, end, line_num, match_type, similarity = match
        pending_edits.append(
            (i, start, end, replace_text, line_num, match_type, similarity)
        )
        results.append(
            ChangeResult(
                index=i,
                success=True,  # Tentative - may fail overlap check
                line_number=line_num,
                match_type=match_type,
                similarity=similarity,
            )
        )

    # Phase 2: Detect overlaps (sort by start position)
    pending_edits.sort(key=lambda x: x[1])
    valid_edits: list[tuple[int, int, int, str, int, str, float]] = []

    for edit in pending_edits:
        idx, start, end, replacement, line_num, match_type, similarity = edit

        # Check overlap with previous valid edit
        if valid_edits and start < valid_edits[-1][2]:
            # Overlap detected - mark as failed
            for r in results:
                if r.index == idx:
                    r.success = False
                    r.error = f"Overlaps with change {valid_edits[-1][0]}"
                    break
            continue

        valid_edits.append(edit)

    # Phase 3: Apply edits (bottom-to-top to preserve positions)
    valid_edits.sort(key=lambda x: x[1], reverse=True)

    for (
        _idx,
        start,
        end,
        replacement,
        _line_num,
        _match_type,
        _similarity,
    ) in valid_edits:
        content = content[:start] + replacement + content[end:]

    return content, results


def batch_edit_content(
    file_path: str,
    changes: list[Change],
    fuzzy: bool = True,
    preview: bool = True,
) -> EditResult:
    """Apply multiple edits to a file atomically."""
    canonical_path = normalize_path(file_path)

    # Check file exists and is readable
    if not os.path.exists(canonical_path):
        raise EditError(f"File does not exist: {file_path}")

    if not os.access(canonical_path, os.R_OK):
        raise EditError(f"File is not readable: {file_path}")

    if not preview and not os.access(canonical_path, os.W_OK):
        raise EditError(f"File is not writable: {file_path}")

    # Read original content
    try:
        # raw=True keeps the file's original line endings so the edit
        # round-trip never rewrites a file's CRLF/LF style; encoding_used
        # threads through to the write so the file re-encodes in its own
        # encoding instead of being transcoded to UTF-8
        original_content, encoding_used, encoding_warning = read_file_content_with_info(
            canonical_path, raw=True
        )
    except Exception as e:
        raise EditError(f"Cannot read {file_path}: {e}") from e

    # A replacement-character read means the bytes did not survive decoding;
    # writing the edit back would silently corrupt the file, so refuse
    if encoding_warning and "replacement characters" in encoding_warning:
        raise EditError(_LOSSY_DECODE_REFUSAL)

    # Apply batch edits
    modified_content, change_results = apply_batch_edits(
        original_content, changes, fuzzy
    )

    # Count successes and failures
    changes_applied = sum(1 for r in change_results if r.success)
    changes_failed = sum(1 for r in change_results if not r.success)

    # Generate unified diff preview
    preview_text = generate_diff_preview(original_content, modified_content, "batch")

    # All-or-nothing: if any change failed, do not write to disk
    if changes_failed > 0 and not preview:
        return EditResult(
            success=False,
            preview=preview_text,
            changes_made=0,
            line_number=0,
            similarity_used=0.0,
            match_type="batch",
            changes_applied=changes_applied,
            changes_failed=changes_failed,
            results=change_results,
        )

    result = EditResult(
        success=changes_applied > 0 and changes_failed == 0,
        preview=preview_text,
        changes_made=changes_applied,
        line_number=0,  # Not applicable for batch
        similarity_used=0.0,  # Not applicable for batch
        match_type="batch",
        changes_applied=changes_applied,
        changes_failed=changes_failed,
        results=change_results,
    )

    if preview:
        return result

    # Make actual changes atomically
    try:
        from .file_access import create_backup

        backup_info = create_backup(canonical_path)
        # A BOM'd file reads back under a BOM-less codec name; the BOM must
        # be re-emitted on write. Only the utf-8 family needs the BOM codec
        # (utf-8-sig emits it itself): a fallback-decoded file (cp1252 etc.)
        # carries the BOM as literal text, so re-encoding with encoding_used
        # round-trips the original bytes without a double BOM. BOM'd
        # UTF-16/32 files decode under their explicit-endian codec with the
        # BOM snipped from the text, so the same codec plus one restored BOM
        # character writes the file back in its original byte order.
        bom_codec = bom_write_encoding(canonical_path)
        if bom_codec == "utf-8-sig" and encoding_used in ("utf-8", "utf-8-sig"):
            write_encoding = bom_codec
        elif bom_codec is not None and bom_codec == encoding_used:
            write_encoding = bom_codec
            modified_content = "\ufeff" + modified_content
        else:
            write_encoding = encoding_used
        write_file_content(canonical_path, modified_content, encoding=write_encoding)
        result.backup_created = backup_info.path
        return result

    except Exception as e:
        raise EditError(f"Failed to write changes to {file_path}: {e}") from e
