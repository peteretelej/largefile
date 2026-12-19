"""Unit tests for the find_files tool."""

import os
import time
from pathlib import Path
from unittest.mock import patch

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from src.config import _resolve_respect_gitignore, config
from src.tools import find_files


class TestFindFilesBasic:
    def test_glob_match_returns_metadata(self, tmp_path: Path) -> None:
        (tmp_path / "app.py").write_text("print(1)")
        result = find_files(str(tmp_path), "*.py")
        assert result["total_matches"] == 1
        entry = result["results"][0]
        assert entry["path"] == str(tmp_path / "app.py")
        assert entry["size_bytes"] == len("print(1)")
        assert "modified_time" in entry

    def test_non_matching_files_excluded(self, tmp_path: Path) -> None:
        (tmp_path / "app.py").write_text("x")
        (tmp_path / "notes.md").write_text("x")
        result = find_files(str(tmp_path), "*.py")
        assert [Path(e["path"]).name for e in result["results"]] == ["app.py"]

    def test_matches_across_subdirectories(self, tmp_path: Path) -> None:
        sub = tmp_path / "sub"
        sub.mkdir()
        (sub / "deep.py").write_text("x")
        result = find_files(str(tmp_path), "*.py")
        assert [Path(e["path"]).name for e in result["results"]] == ["deep.py"]

    def test_top_level_keys(self, tmp_path: Path) -> None:
        (tmp_path / "a.txt").write_text("x")
        result = find_files(str(tmp_path), "*.txt")
        assert set(result.keys()) == {
            "path",
            "pattern",
            "fuzzy_enabled",
            "total_matches",
            "truncated",
            "truncated_at",
            "results",
            "estimated_tokens",
        }

    def test_nonexistent_path_returns_error(self, tmp_path: Path) -> None:
        with pytest.raises(ToolError, match="Not a directory"):
            find_files(str(tmp_path / "missing"), "*.txt")

    def test_file_path_returns_error(self, tmp_path: Path) -> None:
        target = tmp_path / "file.txt"
        target.write_text("x")
        with pytest.raises(ToolError, match="Not a directory"):
            find_files(str(target), "*.txt")


class TestFindFilesFuzzy:
    def test_fuzzy_off_by_default(self, tmp_path: Path) -> None:
        (tmp_path / "config.py").write_text("x")
        result = find_files(str(tmp_path), "confg.py")
        assert result["total_matches"] == 0

    def test_fuzzy_opt_in_matches_typos(self, tmp_path: Path) -> None:
        (tmp_path / "config.py").write_text("x")
        result = find_files(str(tmp_path), "confg.py", fuzzy=True)
        assert result["total_matches"] == 1
        assert result["fuzzy_enabled"] is True

    def test_fuzzy_glob_still_matches(self, tmp_path: Path) -> None:
        (tmp_path / "config.py").write_text("x")
        result = find_files(str(tmp_path), "*.py", fuzzy=True)
        assert result["total_matches"] == 1


class TestFindFilesOrdering:
    def test_most_recently_modified_first(self, tmp_path: Path) -> None:
        old = tmp_path / "old.txt"
        new = tmp_path / "new.txt"
        old.write_text("x")
        new.write_text("x")
        past = time.time() - 100
        os.utime(old, (past, past))
        result = find_files(str(tmp_path), "*.txt")
        assert [Path(e["path"]).name for e in result["results"]] == [
            "new.txt",
            "old.txt",
        ]

    def test_name_tie_break_for_equal_mtime(self, tmp_path: Path) -> None:
        for name in ["c.txt", "a.txt", "b.txt"]:
            (tmp_path / name).write_text("x")
        now = time.time()
        for name in ["c.txt", "a.txt", "b.txt"]:
            os.utime(tmp_path / name, (now, now))
        result = find_files(str(tmp_path), "*.txt")
        paths = [Path(e["path"]).name for e in result["results"]]
        assert paths == ["a.txt", "b.txt", "c.txt"]


class TestFindFilesCaps:
    def test_max_depth_limits_recursion(self, tmp_path: Path) -> None:
        sub = tmp_path / "sub"
        sub.mkdir()
        (sub / "deep.txt").write_text("x")
        (tmp_path / "top.txt").write_text("x")
        result = find_files(str(tmp_path), "*.txt", max_depth=1)
        assert [Path(e["path"]).name for e in result["results"]] == ["top.txt"]

    def test_max_results_caps_and_reports_truncation(self, tmp_path: Path) -> None:
        for i in range(5):
            (tmp_path / f"f{i}.txt").write_text("x")
        result = find_files(str(tmp_path), "*.txt", max_results=2)
        assert len(result["results"]) == 2
        assert result["total_matches"] == 5
        assert result["truncated"] is True
        assert result["truncated_at"] is not None

    def test_no_truncation_under_limits(self, tmp_path: Path) -> None:
        (tmp_path / "only.txt").write_text("x")
        result = find_files(str(tmp_path), "*.txt", max_results=10)
        assert result["truncated"] is False
        assert result["truncated_at"] is None

    def test_files_visited_cap_sets_truncated(self, tmp_path: Path) -> None:
        for i in range(30):
            (tmp_path / f"note{i:02d}.md").write_text("x")
        (tmp_path / "target.txt").write_text("x")
        with patch.object(config, "max_dir_search_files", 10):
            result = find_files(str(tmp_path), "*.txt")
        assert result["truncated"] is True
        assert result["total_matches"] == 0


class TestFindFilesBudget:
    def test_budget_fit_reports_truncation(self, tmp_path: Path, monkeypatch) -> None:
        for i in range(10):
            (tmp_path / f"file{i:02d}.txt").write_text("x")
        monkeypatch.setattr(config, "max_output_tokens", 1)
        result = find_files(str(tmp_path), "*.txt")
        assert len(result["results"]) == 1
        assert result["truncated"] is True
        assert result["estimated_tokens"] > 0


class TestFindFilesGitignore:
    def _make_tree(self, tmp_path: Path) -> None:
        (tmp_path / ".gitignore").write_text("build/\n*.log\n")
        (tmp_path / "app.py").write_text("x")
        (tmp_path / "debug.log").write_text("x")
        (tmp_path / "build").mkdir()
        (tmp_path / "build" / "out.txt").write_text("x")

    def test_gitignored_files_hidden_by_default(self, tmp_path: Path) -> None:
        self._make_tree(tmp_path)
        result = find_files(str(tmp_path), "*")
        names = [Path(e["path"]).name for e in result["results"]]
        assert names == ["app.py"]
        assert "debug.log" not in names
        assert all(
            "build" not in Path(e["path"]).relative_to(tmp_path).parts
            for e in result["results"]
        )

    def test_respect_gitignore_false_returns_ignored(self, tmp_path: Path) -> None:
        self._make_tree(tmp_path)
        result = find_files(str(tmp_path), "*", respect_gitignore=False)
        names = [Path(e["path"]).name for e in result["results"]]
        assert "debug.log" in names
        assert any(
            "build" in Path(e["path"]).relative_to(tmp_path).parts
            for e in result["results"]
        )

    def test_negation_reinclusion(self, tmp_path: Path) -> None:
        (tmp_path / ".gitignore").write_text("*.log\n!keep.log\n")
        (tmp_path / "keep.log").write_text("x")
        (tmp_path / "drop.log").write_text("x")
        result = find_files(str(tmp_path), "*.log")
        names = [Path(e["path"]).name for e in result["results"]]
        assert names == ["keep.log"]

    def test_param_true_beats_env_default_false(self, tmp_path: Path) -> None:
        """An explicit param overrides a server default that came from env."""
        self._make_tree(tmp_path)
        with patch.object(config, "respect_gitignore", False):
            result = find_files(str(tmp_path), "*", respect_gitignore=True)
        names = [Path(e["path"]).name for e in result["results"]]
        assert "debug.log" not in names

    def test_param_false_beats_default_true(self, tmp_path: Path) -> None:
        self._make_tree(tmp_path)
        with patch.object(config, "respect_gitignore", True):
            result = find_files(str(tmp_path), "*", respect_gitignore=False)
        names = [Path(e["path"]).name for e in result["results"]]
        assert "debug.log" in names


class TestFindFilesEnvParsing:
    def test_env_default_true_when_unset(self) -> None:
        assert _resolve_respect_gitignore({}) is True

    def test_env_false_disables(self) -> None:
        assert (
            _resolve_respect_gitignore({"LARGEFILE_RESPECT_GITIGNORE": "false"})
            is False
        )

    def test_env_true_case_insensitive(self) -> None:
        assert (
            _resolve_respect_gitignore({"LARGEFILE_RESPECT_GITIGNORE": "True"}) is True
        )


class TestFindFilesHidden:
    def test_hidden_files_excluded_by_default(self, tmp_path: Path) -> None:
        (tmp_path / ".hidden.txt").write_text("x")
        (tmp_path / "visible.txt").write_text("x")
        (tmp_path / ".hiddendir").mkdir()
        (tmp_path / ".hiddendir" / "inner.txt").write_text("x")
        result = find_files(str(tmp_path), "*.txt")
        names = [Path(e["path"]).name for e in result["results"]]
        assert names == ["visible.txt"]

    def test_hidden_files_included_when_requested(self, tmp_path: Path) -> None:
        (tmp_path / ".hidden.txt").write_text("x")
        result = find_files(str(tmp_path), "*.txt", include_hidden=True)
        assert [Path(e["path"]).name for e in result["results"]] == [".hidden.txt"]

    def test_static_ignored_dirs_still_pruned(self, tmp_path: Path) -> None:
        pycache = tmp_path / "__pycache__"
        pycache.mkdir()
        (pycache / "mod.cpython-310.pyc").write_text("x")
        (tmp_path / "app.py").write_text("x")
        result = find_files(str(tmp_path), "*")
        assert [Path(e["path"]).name for e in result["results"]] == ["app.py"]
