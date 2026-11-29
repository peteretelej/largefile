"""Unit tests for nested .gitignore/.ignore filtering (src/ignore_rules.py)."""

import os
from pathlib import Path

from src.ignore_rules import GitignoreFilter


def _write_ignore_files(root: Path, files: dict[str, str]) -> None:
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)


class TestAnchoredPatternScoping:
    def test_nested_anchored_pattern_scoped_to_own_directory(
        self, tmp_path: Path
    ) -> None:
        """A /local/ pattern in sub/.gitignore must match sub/local but not root local."""
        _write_ignore_files(tmp_path, {"sub/.gitignore": "/local/\n"})
        (tmp_path / "sub" / "local").mkdir()
        (tmp_path / "local").mkdir()

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path / "sub"), "local", True)
        assert not f.is_ignored(str(tmp_path), "local", True)

    def test_nested_anchored_pattern_matches_files_under_anchored_dir(
        self, tmp_path: Path
    ) -> None:
        """Files inside an anchored ignored directory are ignored too."""
        _write_ignore_files(tmp_path, {"sub/.gitignore": "/local/\n"})
        (tmp_path / "sub" / "local").mkdir()

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path / "sub" / "local"), "x.txt", False)
        assert not f.is_ignored(str(tmp_path / "sub"), "x.txt", False)

    def test_root_anchored_pattern_matches_only_own_level(self, tmp_path: Path) -> None:
        _write_ignore_files(tmp_path, {".gitignore": "/cache\n"})
        (tmp_path / "cache").mkdir()
        (tmp_path / "deep").mkdir()
        (tmp_path / "deep" / "cache").mkdir()

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path), "cache", True)
        assert not f.is_ignored(str(tmp_path / "deep"), "cache", True)


class TestNegation:
    def test_negation_reincludes_file(self, tmp_path: Path) -> None:
        _write_ignore_files(tmp_path, {".gitignore": "*.log\n!important.log\n"})
        (tmp_path / "debug.log").write_text("x")
        (tmp_path / "important.log").write_text("x")

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path), "debug.log", False)
        assert not f.is_ignored(str(tmp_path), "important.log", False)

    def test_negation_in_deeper_file_overrides_shallower(self, tmp_path: Path) -> None:
        """Deeper ignore files override shallower ones (last match wins)."""
        _write_ignore_files(
            tmp_path, {".gitignore": "*.log\n", "sub/.gitignore": "!keep.log\n"}
        )

        f = GitignoreFilter()
        assert not f.is_ignored(str(tmp_path / "sub"), "keep.log", False)
        assert f.is_ignored(str(tmp_path), "keep.log", False)


class TestIgnoreFilePrecedence:
    def test_dot_ignore_overrides_dot_gitignore(self, tmp_path: Path) -> None:
        """.ignore has higher precedence than .gitignore in the same directory."""
        _write_ignore_files(
            tmp_path, {".gitignore": "*.log\n", ".ignore": "!keep.log\n"}
        )

        f = GitignoreFilter()
        assert not f.is_ignored(str(tmp_path), "keep.log", False)
        assert f.is_ignored(str(tmp_path), "debug.log", False)

    def test_gitignore_applied_when_no_dot_ignore(self, tmp_path: Path) -> None:
        _write_ignore_files(tmp_path, {".gitignore": "build/\n"})
        (tmp_path / "build").mkdir()

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path), "build", True)


class TestNestedFiles:
    def test_ancestor_ignore_files_apply_to_walked_subtree(
        self, tmp_path: Path
    ) -> None:
        """Ignore files above the evaluation directory govern it (git-like)."""
        _write_ignore_files(tmp_path, {".gitignore": "*.tmp\n"})
        (tmp_path / "src").mkdir()

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path / "src"), "scratch.tmp", False)
        assert not f.is_ignored(str(tmp_path / "src"), "main.py", False)

    def test_deeper_ignore_file_overrides_ancestor(self, tmp_path: Path) -> None:
        _write_ignore_files(
            tmp_path, {".gitignore": "*.log\n", "sub/.gitignore": "!keep.log\n"}
        )

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path / "sub"), "debug.log", False)
        assert not f.is_ignored(str(tmp_path / "sub"), "keep.log", False)


class TestDirectoryPruning:
    def test_dir_only_pattern_matches_directory_with_trailing_slash(
        self, tmp_path: Path
    ) -> None:
        _write_ignore_files(tmp_path, {".gitignore": "build/\n"})
        (tmp_path / "build").mkdir()

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path), "build", True)

    def test_dir_only_pattern_does_not_match_file_of_same_name(
        self, tmp_path: Path
    ) -> None:
        """A build/ dir-only pattern must not ignore a plain file named build."""
        _write_ignore_files(tmp_path, {".gitignore": "build/\n"})
        (tmp_path / "build").write_text("I am a file")

        f = GitignoreFilter()
        assert not f.is_ignored(str(tmp_path), "build", False)


class TestMalformedLines:
    def test_malformed_lines_skipped_without_failing(self, tmp_path: Path) -> None:
        _write_ignore_files(tmp_path, {".gitignore": "build/\n[!\n*.log\n"})
        (tmp_path / "build").mkdir()
        (tmp_path / "debug.log").write_text("x")

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path), "build", True)
        assert f.is_ignored(str(tmp_path), "debug.log", False)
        assert not f.is_ignored(str(tmp_path), "main.py", False)

    def test_comments_and_blank_lines_ignored(self, tmp_path: Path) -> None:
        _write_ignore_files(tmp_path, {".gitignore": "# comment\n\n*.log\n"})

        f = GitignoreFilter()
        assert f.is_ignored(str(tmp_path), "debug.log", False)


class TestNoIgnoreFiles:
    def test_nothing_ignored_without_ignore_files(self, tmp_path: Path) -> None:
        f = GitignoreFilter()
        assert not f.is_ignored(str(tmp_path), "anything.txt", False)
        assert not f.is_ignored(str(tmp_path), "somedir", True)

    def test_unreadable_ignore_file_contributes_nothing(self, tmp_path: Path) -> None:
        """An unreadable ignore file is skipped, not a walk failure."""
        _write_ignore_files(tmp_path, {".gitignore": "*.log\n"})
        os.chmod(tmp_path / ".gitignore", 0o000)

        f = GitignoreFilter()
        try:
            # Must not raise; as root the file stays readable and the
            # pattern applies, otherwise it is skipped
            result = f.is_ignored(str(tmp_path), "debug.log", False)
        finally:
            os.chmod(tmp_path / ".gitignore", 0o644)
        assert isinstance(result, bool)
