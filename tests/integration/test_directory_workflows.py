"""Integration tests for list_directory tool workflows.

Uses the real test_data directory structure. No mocks.
"""

from pathlib import Path

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from src.tools import list_directory


class TestDirectoryWorkflows:
    """Real-world directory scanning scenarios using the project's own test data."""

    @property
    def test_data_dir(self) -> Path:
        return Path(__file__).parent.parent / "test_data"

    @property
    def src_dir(self) -> Path:
        return Path(__file__).parent.parent.parent / "src"

    # ------------------------------------------------------------------
    # Basic listing of real directories
    # ------------------------------------------------------------------

    @pytest.mark.parametrize(
        ("subdir", "expect"),
        [
            # Root: several language subdirectories present
            (None, {"dirs": ("python", "java", "go"), "min_dirs": 5}),
            # python/: at least one .py fixture with real sizes
            ("python", {"min_files": 1, "suffix": ".py"}),
            # java/: the spring-application.java fixture
            ("java", {"min_files": 1, "exact_name": "spring-application.java"}),
        ],
    )
    def test_list_directory_workflows(self, subdir, expect) -> None:
        """Real test_data listings expose the known fixtures (merged form).

        Merged from the test_data-root, python, and java listing tests.
        """
        target = self.test_data_dir if subdir is None else self.test_data_dir / subdir
        result = list_directory(str(target))

        if "dirs" in expect:
            assert result["total_dirs"] >= expect["min_dirs"]
            names = [e["name"] for e in result["entries"]]
            for lang in expect["dirs"]:
                assert lang in names, f"Expected '{lang}' subdir in test_data"
            return

        assert result["total_files"] >= expect["min_files"]
        if "exact_name" in expect:
            entry = next(
                e for e in result["entries"] if e["name"] == expect["exact_name"]
            )
            assert entry["type"] == "file"
            assert entry["size_bytes"] > 0
        else:
            py_files = [
                e for e in result["entries"] if e["name"].endswith(expect["suffix"])
            ]
            assert len(py_files) >= 1
            for e in py_files:
                assert e["size_bytes"] > 0

    # ------------------------------------------------------------------
    # Recursive scan
    # ------------------------------------------------------------------

    def test_recursive_scan_finds_nested_files(self) -> None:
        """Depth-2 scan of test_data/ picks up files inside language subdirs."""
        result = list_directory(str(self.test_data_dir), max_depth=2)

        # At depth 2 we expect to see actual source files (not just dirs)
        assert result["total_files"] > 0
        file_names = [e["name"] for e in result["entries"] if e["type"] == "file"]
        assert len(file_names) > 0

    # ------------------------------------------------------------------
    # src/ directory scan
    # ------------------------------------------------------------------

    def test_list_src_directory(self) -> None:
        """Scanning src/ returns all .py module files."""
        result = list_directory(str(self.src_dir))

        names = [e["name"] for e in result["entries"]]
        for module in ("tools.py", "config.py", "data_models.py"):
            assert module in names, f"Expected '{module}' in src/"
        assert result["total_files"] >= 10

    # ------------------------------------------------------------------
    # Error handling
    # ------------------------------------------------------------------

    def test_nonexistent_path_raises(self) -> None:
        """Passing a non-existent path raises ToolError."""
        with pytest.raises(ToolError):
            list_directory(str(self.test_data_dir / "does_not_exist"))
