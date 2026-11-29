"""Tools unit tests.

Test MCP tool functions, error handling, and edge cases.
Uses table-driven tests for comprehensive coverage.
"""

import tempfile
from pathlib import Path
from unittest.mock import patch

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from src.data_models import ChangeResult, EditResult, SimilarMatch
from src.exceptions import TreeSitterError
from src.tools import (
    _format_batch_failure,
    edit_content,
    get_overview,
    handle_tool_errors,
    read_content,
    read_enclosing,
    search_content,
)


class TestGetOverviewBinaryFile:
    """Test get_overview with binary files."""

    def test_binary_file_detected(self):
        """Binary files are detected and return appropriate response."""
        binary_content = b"\x89PNG\r\n\x1a\n\x00\x00\x00"  # PNG-like with nulls

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".png") as f:
            f.write(binary_content)
            temp_path = f.name

        try:
            result = get_overview(temp_path)

            assert result["is_binary"] is True
            assert result["binary_hint"] == "image"
            assert "warning" in result
            assert "Binary file" in result["warning"]
            assert result["line_count"] == 0
            assert result["outline"] == []
            assert result["search_hints"] == []
        finally:
            Path(temp_path).unlink()

    def test_binary_file_no_encoding(self):
        """Binary files have no encoding."""
        # Use truly random binary data that chardet won't recognize as text
        binary_content = bytes(range(256)) + b"\x00" * 50 + bytes(range(255, -1, -1))

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".bin") as f:
            f.write(binary_content)
            temp_path = f.name

        try:
            result = get_overview(temp_path)

            assert result["is_binary"] is True
            assert result["encoding"] is None
        finally:
            Path(temp_path).unlink()


class TestGetOverviewSearchHints:
    """Test search hint generation for different file types."""

    @pytest.mark.parametrize(
        "extension,expected_hints",
        [
            (".py", ["def ", "class ", "import ", "from "]),
            (".js", ["function ", "class ", "const ", "import "]),
            (".ts", ["function ", "class ", "const ", "import "]),
            (".jsx", ["function ", "class ", "const ", "import "]),
            (".tsx", ["function ", "class ", "const ", "import "]),
            (".go", ["func ", "type ", "import ", "package "]),
            (".rs", ["fn ", "struct ", "impl ", "use "]),
            (".txt", ["TODO", "FIXME", "NOTE", "HACK"]),
            (".md", ["TODO", "FIXME", "NOTE", "HACK"]),
        ],
    )
    def test_search_hints_by_extension(self, extension, expected_hints):
        """Correct search hints generated for each file type."""
        content = "test content\nline 2\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=extension) as f:
            f.write(content)
            temp_path = f.name

        try:
            result = get_overview(temp_path)
            assert result["search_hints"] == expected_hints
        finally:
            Path(temp_path).unlink()


class TestToolErrorHandlers:
    """Test error handler decorator for various exception types."""

    def test_file_access_error_handler(self):
        """FileAccessError raises ToolError."""
        with pytest.raises(ToolError, match="File access failed"):
            get_overview("/nonexistent/path/to/file.txt")

    def test_search_error_handler(self):
        """SearchError raises ToolError (triggered by an invalid regex pattern)."""
        content = "test content\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            with pytest.raises(ToolError, match="Search failed"):
                search_content(temp_path, "[invalid(regex", regex=True)
        finally:
            Path(temp_path).unlink()

    def test_edit_error_handler(self):
        """EditError raises ToolError for empty changes."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("content\n")
            temp_path = f.name

        try:
            with pytest.raises(ToolError, match="Empty changes array"):
                edit_content(temp_path, changes=[])
        finally:
            Path(temp_path).unlink()

    def test_tree_sitter_error_handler(self):
        """TreeSitterError is handled gracefully."""
        # TreeSitterError in tools is handled gracefully (falls back)
        # We can test by mocking generate_outline to raise TreeSitterError
        content = "def foo():\n    pass\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".py") as f:
            f.write(content)
            temp_path = f.name

        try:
            # Even if tree-sitter fails, get_overview should work
            with patch(
                "src.tools.generate_outline",
                side_effect=TreeSitterError("Test error"),
            ):
                result = get_overview(temp_path)

                # Should still return valid result with empty outline (fallback)
                assert "line_count" in result
                assert result["outline"] == []
        finally:
            Path(temp_path).unlink()

    def test_general_exception_converted_to_tool_error(self):
        """Unexpected exceptions convert to ToolError instead of killing the server."""
        with patch(
            "src.tools.normalize_path",
            side_effect=RuntimeError("Unexpected error"),
        ):
            with pytest.raises(
                ToolError, match="Unexpected tool failure: RuntimeError"
            ):
                get_overview("/some/path.txt")


class TestReadContentModes:
    """Test read_content with various modes and parameters."""

    @pytest.fixture
    def sample_file(self, tmp_path):
        """Create a sample file for testing."""
        content = "\n".join([f"Line {i}: content here" for i in range(1, 101)])
        file = tmp_path / "sample.txt"
        file.write_text(content)
        return str(file)

    @pytest.mark.parametrize(
        "kwargs,check",
        [
            # Basic offset/limit
            (
                {"offset": 10, "limit": 5},
                lambda r: r["start_line"] == 10 and r["lines_returned"] == 5,
            ),
            # Head mode
            (
                {"limit": 10, "mode": "head"},
                lambda r: r["start_line"] == 1 and r["mode"] == "head",
            ),
            # Tail mode
            ({"limit": 10, "mode": "tail"}, lambda r: r["mode"] == "tail"),
            # Default offset
            ({"limit": 50}, lambda r: r["start_line"] == 1),
        ],
    )
    def test_read_modes(self, sample_file, kwargs, check):
        """Table-driven tests for read_content modes."""
        result = read_content(sample_file, **kwargs)
        assert check(result), f"Check failed for kwargs={kwargs}, result={result}"

    @pytest.mark.parametrize(
        "kwargs,error_msg",
        [
            ({"offset": 0}, "offset must be >= 1"),
            ({"limit": 0}, "limit must be >= 1"),
            ({"mode": "invalid"}, "Invalid mode"),
        ],
    )
    def test_read_content_validation(self, sample_file, kwargs, error_msg):
        """Parameter validation raises ToolError."""
        with pytest.raises(ToolError, match=error_msg):
            read_content(sample_file, **kwargs)

    def test_read_content_offset_ignored_in_tail(self, sample_file):
        """Offset ignored warning in tail mode."""
        result = read_content(sample_file, offset=50, limit=10, mode="tail")
        assert "warnings" in result
        assert any("offset ignored" in w for w in result["warnings"])

    def test_read_content_offset_ignored_with_pattern(self, sample_file):
        """Offset ignored warning when pattern is set."""
        result = read_content(sample_file, offset=50, pattern="Line 25")
        assert "warnings" in result
        assert any("offset ignored" in w for w in result["warnings"])

    def test_read_content_pattern_not_found(self, sample_file):
        """Pattern not found raises ToolError."""
        with pytest.raises(ToolError, match="not found"):
            read_content(sample_file, pattern="NONEXISTENT_PATTERN_XYZ")

    def test_read_content_semantic_mode_fallback(self, sample_file):
        """Semantic mode falls back to line mode on error."""
        # Mock get_semantic_chunk to raise exception
        with patch("src.tools.get_semantic_chunk", side_effect=Exception("Test")):
            result = read_content(sample_file, mode="semantic", limit=10)
            # Should fall back and still return content
            assert "content" in result
            assert result["mode"] == "lines" or "error" not in result


class TestEditContentValidation:
    """Test edit_content parameter validation."""

    @pytest.fixture
    def editable_file(self, tmp_path):
        """Create editable file."""
        content = "old_value = 1\nold_name = 'test'\n"
        file = tmp_path / "edit_test.py"
        file.write_text(content)
        return str(file)

    @pytest.mark.parametrize(
        "changes,error_fragment",
        [
            ([], "Empty changes array"),
            ([{"replace": "new"}], "missing required 'search' field"),
            ([{"search": "old"}], "missing required 'replace' field"),
        ],
    )
    def test_edit_content_validation_errors(
        self, editable_file, changes, error_fragment
    ):
        """Table-driven validation error tests raise ToolError."""
        with pytest.raises(ToolError, match=error_fragment):
            edit_content(editable_file, changes=changes)

    def test_edit_content_too_many_changes(self, editable_file):
        """Too many changes raises ToolError."""
        changes = [{"search": f"pattern{i}", "replace": f"new{i}"} for i in range(200)]
        with pytest.raises(ToolError, match="Too many changes"):
            edit_content(editable_file, changes=changes)

    def test_edit_content_preview_mode(self, editable_file):
        """Preview mode shows diff without modifying file."""
        original = Path(editable_file).read_text()

        result = edit_content(
            editable_file,
            changes=[{"search": "old_value", "replace": "new_value"}],
            preview=True,
        )

        assert result["success"] is True
        assert result["preview"] is not None  # Contains diff text
        assert result["backup_created"] is None  # No backup in preview
        # File unchanged
        assert Path(editable_file).read_text() == original

    def test_edit_content_actual_edit(self, editable_file):
        """Non-preview mode modifies file."""
        result = edit_content(
            editable_file,
            changes=[{"search": "old_value", "replace": "new_value"}],
            preview=False,
        )

        assert result["success"] is True
        assert result["backup_created"] is not None  # Backup path
        assert "new_value" in Path(editable_file).read_text()

    def test_multiple_changes(self):
        """Multiple changes applied in single call."""
        content = "def foo():\n    pass\n\ndef bar():\n    pass\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".py") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = edit_content(
                temp_path,
                changes=[
                    {"search": "def foo():", "replace": "def foo(x):"},
                    {"search": "def bar():", "replace": "def bar(y):"},
                ],
                preview=True,
            )

            assert result["success"] is True
            assert result["changes_applied"] == 2
            assert result["changes_failed"] == 0
            assert len(result["results"]) == 2
        finally:
            Path(temp_path).unlink()

    def test_single_change_match_type(self):
        """Single change returns match_type in result."""
        content = "hello world\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = edit_content(
                temp_path,
                changes=[{"search": "hello", "replace": "hi"}],
                preview=True,
            )

            assert result["success"] is True
            assert result["changes_applied"] == 1
            assert result["results"][0]["match_type"] == "exact"
        finally:
            Path(temp_path).unlink()

    def test_partial_success_response(self):
        """Partial success includes per-change results."""
        content = "def foo():\n    pass\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".py") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = edit_content(
                temp_path,
                changes=[
                    {"search": "def foo():", "replace": "def foo(x):"},
                    {"search": "NONEXISTENT", "replace": "..."},
                ],
                preview=True,
            )

            assert result["success"] is True  # At least one succeeded
            assert result["changes_applied"] == 1
            assert result["changes_failed"] == 1
            assert len(result["results"]) == 2
            assert result["results"][0]["success"] is True
            assert result["results"][1]["success"] is False
            assert "error" in result["results"][1]
        finally:
            Path(temp_path).unlink()

    def test_per_change_fuzzy_override(self):
        """Per-change fuzzy setting overrides default."""
        content = "def foo():\n    pass\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".py") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = edit_content(
                temp_path,
                changes=[
                    {"search": "def fooo():", "replace": "def bar():", "fuzzy": False},
                    {"search": "def foo():", "replace": "def baz():"},
                ],
                fuzzy=True,
                preview=True,
            )

            assert result["success"] is True
            assert result["results"][0]["success"] is False  # Exact match failed
            assert result["results"][1]["success"] is True
        finally:
            Path(temp_path).unlink()


class TestSearchContentEdgeCases:
    """Test search_content edge cases."""

    @pytest.fixture
    def sample_file(self, tmp_path):
        """Create sample file."""
        content = "class MyClass:\n    def method(self):\n        pass\n"
        file = tmp_path / "sample.py"
        file.write_text(content)
        return str(file)

    def test_search_no_matches(self, sample_file):
        """Search with no matches returns zero results."""
        result = search_content(sample_file, "NONEXISTENT_PATTERN", fuzzy=False)
        assert result["total_matches"] == 0
        assert result["results"] == []

    def test_search_truncated_line(self, tmp_path):
        """Long matching lines are truncated."""
        long_content = "x" * 2000 + "PATTERN" + "y" * 2000
        file = tmp_path / "long.txt"
        file.write_text(long_content)

        result = search_content(str(file), "PATTERN", fuzzy=False)

        if result["total_matches"] > 0:
            # Match should be truncated
            assert result["results"][0]["truncated"] is True

    def test_search_semantic_context_fallback(self, sample_file):
        """Semantic context extraction falls back on error."""
        with patch(
            "src.tools.extract_semantic_context",
            side_effect=Exception("Test"),
        ):
            result = search_content(sample_file, "class", fuzzy=False)
            # Should still return results
            assert result["total_matches"] > 0
            # Context should fall back to line number
            assert "Line" in result["results"][0]["semantic_context"]


class TestReadEnclosing:
    """Test read_enclosing tool function."""

    @pytest.fixture
    def python_file(self, tmp_path):
        """Create a Python file with nested class and method."""
        content = (
            "import os\n"
            "\n"
            "TOP_LEVEL = 42\n"
            "\n"
            "class MyClass:\n"
            "    def method_one(self):\n"
            "        x = 1\n"
            "        y = 2\n"
            "        return x + y\n"
            "\n"
            "    def method_two(self):\n"
            "        return 'hello'\n"
            "\n"
            "def standalone():\n"
            "    pass\n"
        )
        file = tmp_path / "sample.py"
        file.write_text(content)
        return str(file)

    @pytest.fixture
    def yaml_file(self, tmp_path):
        """Create a YAML file (not supported by tree-sitter)."""
        content = "key: value\nlist:\n  - item1\n  - item2\n  - item3\n"
        file = tmp_path / "config.yaml"
        file.write_text(content)
        return str(file)

    def test_enclosing_read_python_function(self, python_file):
        """Successful enclosing read on Python file returns enclosing mode."""
        # Line 7 is inside method_one
        result = read_enclosing(python_file, line=7)

        assert result["mode"] == "enclosing"
        assert result["enclosing_symbol"] is not None
        assert isinstance(result["enclosing_symbol"], str)
        assert len(result["enclosing_symbol"]) > 0
        assert isinstance(result["start_line"], int)
        assert isinstance(result["end_line"], int)
        assert result["start_line"] <= 7 <= result["end_line"]
        assert len(result["content"]) > 0
        assert result["lines_returned"] == result["end_line"] - result["start_line"] + 1

    def test_fallback_non_treesitter_file(self, yaml_file):
        """Fallback to context window for non-tree-sitter file."""
        result = read_enclosing(yaml_file, line=2)

        assert result["mode"] == "context_window"
        assert result["enclosing_symbol"] is None
        assert len(result["content"]) > 0

    def test_fallback_toplevel_code(self, python_file):
        """Fallback to context window for top-level code."""
        # Line 3 is TOP_LEVEL = 42, not inside any function or class
        result = read_enclosing(python_file, line=3)

        assert result["mode"] == "context_window"
        assert result["enclosing_symbol"] is None

    @pytest.mark.parametrize(
        "line,error_msg",
        [
            (0, "line must be >= 1"),
            (-1, "line must be >= 1"),
        ],
    )
    def test_invalid_line_numbers(self, python_file, line, error_msg):
        """Invalid line numbers raise ToolError."""
        with pytest.raises(ToolError, match=error_msg):
            read_enclosing(python_file, line=line)

    def test_line_beyond_file(self, python_file):
        """Line beyond file length raises ToolError."""
        with pytest.raises(ToolError, match="beyond end of file"):
            read_enclosing(python_file, line=9999)

    def test_depth_2_returns_class(self, python_file):
        """depth=2 on method inside class returns the class."""
        # Line 7 is inside method_one which is inside MyClass
        result = read_enclosing(python_file, line=7, depth=2)

        assert result["mode"] == "enclosing"
        assert result["enclosing_symbol"] is not None
        # The enclosing symbol at depth=2 should be the class
        assert (
            "class" in result["enclosing_symbol"].lower()
            or "MyClass" in result["enclosing_symbol"]
        )
        # The range should encompass the entire class
        assert result["start_line"] <= 5  # class starts at line 5
        assert result["end_line"] >= 12  # class ends at line 12

    def test_context_lines_parameter(self, yaml_file):
        """context_lines parameter adjusts fallback window size."""
        result_small = read_enclosing(yaml_file, line=3, context_lines=2)
        result_large = read_enclosing(yaml_file, line=3, context_lines=10)

        assert result_small["mode"] == "context_window"
        assert result_large["mode"] == "context_window"
        assert result_small["lines_returned"] <= 2
        assert result_large["lines_returned"] >= result_small["lines_returned"]

    def test_context_window_backfills_near_eof(self, yaml_file):
        """Near EOF, context window shifts start backward to fill requested size."""
        # yaml_file has 5 lines; requesting line=5 with context_lines=4
        # Without backfill: start=4, end=5, window=2
        # With backfill: start=2, end=5, window=4
        result = read_enclosing(yaml_file, line=5, context_lines=4)

        assert result["mode"] == "context_window"
        assert result["lines_returned"] == 4
        assert result["end_line"] == 5
        assert result["start_line"] == 2


class TestEditFailureSignaling:
    """Failed edits surface as loud ToolErrors; previews stay non-raising (F-08)."""

    @pytest.fixture
    def editable_file(self, tmp_path):
        """Create editable file."""
        content = "old_value = 1\nold_name = 'test'\n"
        file = tmp_path / "edit_test.py"
        file.write_text(content)
        return str(file)

    def test_empty_search_rejected_per_change_without_touching_file(
        self, editable_file
    ):
        """Empty search becomes a per-change failure; file is untouched."""
        original = Path(editable_file).read_text()

        with pytest.raises(ToolError, match="Search text cannot be empty"):
            edit_content(
                editable_file,
                changes=[{"search": "", "replace": "x"}],
                preview=False,
            )

        assert Path(editable_file).read_text() == original

    def test_identical_search_replace_rejected_per_change(self, editable_file):
        """search == replace becomes a per-change failure."""
        with pytest.raises(ToolError, match="identical"):
            edit_content(
                editable_file,
                changes=[{"search": "same", "replace": "same"}],
                preview=False,
            )

    def test_oversized_search_rejected_per_change(self, editable_file):
        """Over-limit search becomes a per-change failure."""
        with pytest.raises(ToolError, match="too long"):
            edit_content(
                editable_file,
                changes=[{"search": "x" * 10001, "replace": "y"}],
                preview=False,
            )

    def test_failed_batch_error_includes_counts_and_details(self, editable_file):
        """Error message carries applied/failed counts and per-change errors."""
        with pytest.raises(ToolError) as exc_info:
            edit_content(
                editable_file,
                changes=[
                    {"search": "old_value", "replace": "new_value"},
                    {"search": "MISSING_TEXT", "replace": "x"},
                ],
                preview=False,
            )

        message = str(exc_info.value)
        assert "1 of 2 changes failed" in message
        assert "no changes were written" in message
        assert "change 1: Pattern not found" in message
        assert Path(editable_file).read_text() == "old_value = 1\nold_name = 'test'\n"

    def test_preview_failure_stays_non_raising(self, editable_file):
        """preview=True reports failures in the response without raising."""
        result = edit_content(
            editable_file,
            changes=[{"search": "", "replace": "x"}],
            preview=True,
        )

        assert result["success"] is False
        assert result["changes_failed"] == 1
        assert result["results"][0]["error"] == "Search text cannot be empty"

    def test_format_batch_failure_includes_similar_matches(self):
        """Summary lists per-change errors with similar-match suggestions."""
        result = EditResult(
            success=False,
            preview="",
            changes_made=0,
            line_number=0,
            similarity_used=0.0,
            match_type="batch",
            changes_applied=1,
            changes_failed=1,
            results=[
                ChangeResult(index=0, success=True, line_number=1, match_type="exact"),
                ChangeResult(
                    index=1,
                    success=False,
                    error="Pattern not found",
                    similar_matches=[
                        SimilarMatch(
                            line=2, content="old_name = 'test'", similarity=0.74
                        )
                    ],
                ),
            ],
        )

        message = _format_batch_failure(result)

        assert "1 of 2 changes failed" in message
        assert "change 1: Pattern not found" in message
        assert "line 2 (74% match)" in message
        assert "old_name = 'test'" in message


class TestEditContentPreviewDefault:
    """edit_content applies by default; preview=True dry-runs (F-09)."""

    @pytest.fixture
    def editable_file(self, tmp_path):
        """Create editable file."""
        content = "old_value = 1\nold_name = 'test'\n"
        file = tmp_path / "edit_test.py"
        file.write_text(content)
        return str(file)

    def test_default_applies_edit_in_one_call(self, editable_file):
        """Default (no preview arg) writes the file and creates a backup."""
        result = edit_content(
            editable_file,
            changes=[{"search": "old_value", "replace": "new_value"}],
        )

        assert result["success"] is True
        assert result["backup_created"] is not None
        assert "new_value" in Path(editable_file).read_text()

    def test_preview_true_still_dry_runs(self, editable_file):
        """preview=True shows the diff without writing."""
        original = Path(editable_file).read_text()

        result = edit_content(
            editable_file,
            changes=[{"search": "old_value", "replace": "new_value"}],
            preview=True,
        )

        assert result["success"] is True
        assert result["backup_created"] is None
        assert Path(editable_file).read_text() == original


class TestHandleToolErrorsCatchAll:
    """Unexpected exceptions must not kill the server (F-10)."""

    def test_unexpected_exception_becomes_tool_error(self):
        """TypeError and friends convert to ToolError instead of escaping."""

        @handle_tool_errors
        def boom() -> dict:
            raise TypeError("'NoneType' object is not subscriptable")

        with pytest.raises(ToolError, match="Unexpected tool failure: TypeError"):
            boom()

    def test_deliberate_tool_error_passes_through(self):
        """ToolErrors raised by tool bodies keep their original message."""

        @handle_tool_errors
        def deliberate() -> dict:
            raise ToolError("Empty changes array. Provide at least one change.")

        with pytest.raises(ToolError, match="^Empty changes array"):
            deliberate()
