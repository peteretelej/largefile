"""Error-message contract tests for first-call agent failures.

Pins the recovery-oriented behavior: relative paths are rejected with an
actionable fix, missing-file errors carry a recovery hint, and invalid
regex errors name the offending pattern.
"""

import os

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from src.exceptions import FileAccessError
from src.file_access import normalize_path
from src.tools import get_overview, list_directory, search_content


class TestRelativePathRejection:
    """Relative paths must be rejected loudly, not resolved against CWD."""

    def test_get_overview_rejects_relative_path(self, tmp_path):
        target = tmp_path / "real.txt"
        target.write_text("content\n")

        with pytest.raises(ToolError, match="not absolute"):
            get_overview("relative/real.txt")

    def test_relative_path_error_names_the_fix(self):
        with pytest.raises(ToolError) as exc_info:
            get_overview("file.txt")
        message = str(exc_info.value)
        assert "not absolute" in message
        assert "list_directory" in message

    def test_list_directory_rejects_relative_path(self):
        with pytest.raises(ToolError, match="not absolute"):
            list_directory("some/dir")

    def test_tilde_paths_still_resolve(self):
        normalized = normalize_path("~/file.txt")
        assert "~" not in normalized
        assert os.path.isabs(normalized)


class TestMissingFileHint:
    """Missing-file errors keep the stable prefix and add a recovery hint."""

    def test_missing_file_error_has_hint(self, tmp_path):
        missing = tmp_path / "nope.txt"
        with pytest.raises(ToolError) as exc_info:
            get_overview(str(missing))
        message = str(exc_info.value)
        assert "Cannot access file" in message
        assert "verify the path" in message

    def test_normalize_path_raises_file_access_error(self):
        with pytest.raises(FileAccessError, match="not absolute"):
            normalize_path("relative/file.txt")


class TestInvalidRegexMessage:
    """Invalid regex failures name the pattern and carry the re.error text."""

    def test_invalid_regex_names_pattern(self, tmp_path):
        target = tmp_path / "sample.txt"
        target.write_text("hello world\n")

        with pytest.raises(ToolError) as exc_info:
            search_content(str(target), "[unclosed", regex=True)
        message = str(exc_info.value)
        assert "[unclosed" in message
        assert "Invalid regex pattern" in message
