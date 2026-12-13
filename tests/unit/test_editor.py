"""Editor unit tests.

Test core content editing and backup functionality.
"""

import tempfile
from pathlib import Path
from unittest.mock import patch

from src.data_models import Change
from src.editor import (
    apply_batch_edits,
    batch_edit_content,
    find_match_with_position,
)


class TestBatchEditing:
    """Test batch editing functionality."""

    def test_batch_edit_all_succeed(self):
        """All changes apply successfully."""
        content = "def foo():\n    pass\n\ndef bar():\n    pass\n"
        changes = [
            Change(search="def foo():", replace="def foo(x):"),
            Change(search="def bar():", replace="def bar(y):"),
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        assert "def foo(x):" in modified
        assert "def bar(y):" in modified
        assert len(results) == 2
        assert all(r.success for r in results)
        assert results[0].line_number == 1
        assert results[1].line_number == 4

    def test_batch_edit_partial_success(self):
        """Some changes fail, others succeed."""
        content = "def foo():\n    pass\n"
        changes = [
            Change(search="def foo():", replace="def foo(x):"),
            Change(search="NONEXISTENT", replace="..."),
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        assert "def foo(x):" in modified
        assert len(results) == 2
        assert results[0].success is True
        assert results[0].index == 0
        assert results[1].success is False
        assert results[1].index == 1
        assert "Pattern not found" in (results[1].error or "")

    def test_batch_edit_overlap_detection(self):
        """Overlapping changes: first wins, second marked failed."""
        content = "def foo():\n    pass\n"
        changes = [
            Change(search="def foo():", replace="def foo(x):"),
            Change(search="def foo(", replace="def bar("),  # Overlaps with first
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        # First change should succeed
        assert results[0].success is True
        # Second change should fail due to overlap
        assert results[1].success is False
        assert "Overlaps" in (results[1].error or "")

    def test_batch_edit_preserves_order(self):
        """Results array matches input order regardless of application order."""
        content = "line1\nline2\nline3\n"
        changes = [
            Change(search="line3", replace="LINE3"),
            Change(search="line1", replace="LINE1"),
            Change(search="line2", replace="LINE2"),
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        # Results should be in input order
        assert results[0].index == 0
        assert results[1].index == 1
        assert results[2].index == 2
        assert "LINE1" in modified
        assert "LINE2" in modified
        assert "LINE3" in modified

    def test_batch_edit_single_change(self):
        """Single-item changes array works."""
        content = "hello world\n"
        changes = [Change(search="hello", replace="hi")]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        assert "hi world" in modified
        assert len(results) == 1
        assert results[0].success is True

    def test_batch_edit_file_with_backup(self):
        """Test batch edit creates backup when not in preview mode."""
        content = "line1\nline2\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = batch_edit_content(
                temp_path,
                changes=[Change(search="line1", replace="LINE1")],
                preview=False,
            )

            assert result.success is True
            assert result.backup_created is not None
            # File should be modified
            assert "LINE1" in Path(temp_path).read_text()
            # Backup should exist
            assert Path(result.backup_created).exists()

            # Clean up backup
            Path(result.backup_created).unlink()

        finally:
            Path(temp_path).unlink()

    def test_batch_edit_all_fail(self):
        """All changes fail, success should be False."""
        content = "hello world\n"
        changes = [
            Change(search="NONEXISTENT1", replace="..."),
            Change(search="NONEXISTENT2", replace="..."),
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        # Content unchanged
        assert modified == content
        assert all(not r.success for r in results)

    def test_batch_edit_failed_includes_similar_matches(self):
        """Failed changes include similar match suggestions."""
        content = "def process_data():\n    pass\n"
        changes = [
            Change(search="def proccess_data():", replace="def handle_data():"),
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=False)

        # Should fail (exact match, typo)
        assert results[0].success is False
        # The typo'd search is near-identical to the real line, so the
        # suggestion engine must attach matches for the error message
        assert results[0].similar_matches
        assert len(results[0].similar_matches) > 0


class TestBatchEditAtomicity:
    """Test all-or-nothing batch edit semantics."""

    def test_partial_failure_leaves_file_unchanged(self):
        """If any change fails, the file on disk is not modified."""
        content = "line one\nline two\nline three\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                changes = [
                    Change(search="line one", replace="LINE ONE"),
                    Change(search="NONEXISTENT", replace="whatever"),
                ]

                result = batch_edit_content(
                    temp_path, changes, fuzzy=False, preview=False
                )

                assert result.success is False
                assert result.changes_made == 0
                assert result.changes_failed == 1
                # File on disk should be unchanged
                assert Path(temp_path).read_text() == content

        Path(temp_path).unlink(missing_ok=True)

    def test_all_changes_succeed_writes_file(self):
        """When all changes succeed, the file is written correctly."""
        content = "line one\nline two\nline three\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                changes = [
                    Change(search="line one", replace="LINE ONE"),
                    Change(search="line two", replace="LINE TWO"),
                ]

                result = batch_edit_content(
                    temp_path, changes, fuzzy=False, preview=False
                )

                assert result.success is True
                assert result.changes_applied == 2
                assert result.changes_failed == 0
                # File on disk should be updated
                new_content = Path(temp_path).read_text()
                assert "LINE ONE" in new_content
                assert "LINE TWO" in new_content

        Path(temp_path).unlink(missing_ok=True)


class TestFuzzyMatchSpan:
    """Fuzzy match spans must exclude the line terminator (B1 regression)."""

    def test_fuzzy_near_miss_preserves_line_terminator(self):
        """The live B1 repro: fuzzy replacement keeps three separate lines."""
        content = "total = 0\nfor i in items:\n    total += i\n"
        changes = [Change(search="for i in item:", replace="for item in items:")]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        assert results[0].success is True
        assert results[0].match_type == "fuzzy"
        assert modified == "total = 0\nfor item in items:\n    total += i\n"
        assert len(modified.splitlines()) == 3

    def test_fuzzy_match_span_excludes_terminator(self):
        """Span covers the matched line text but not its terminator."""
        content = "alpha\nbeta gamma\ndelta\n"
        match = find_match_with_position(content, "beta gamna", fuzzy=True)

        assert match is not None
        start, end, line_number, match_type, _similarity = match
        assert match_type == "fuzzy"
        assert line_number == 2
        assert content[start:end] == "beta gamma"
        assert content[end] == "\n"

    def test_fuzzy_edit_keeps_separate_lines_file_level(self):
        """batch_edit_content fuzzy edit leaves the following line intact."""
        content = "total = 0\nfor i in items:\n    total += i\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".py") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = batch_edit_content(
                temp_path,
                changes=[Change(search="for i in item:", replace="for item in items:")],
                fuzzy=True,
                preview=True,
            )

            assert result.success is True
            assert result.changes_applied == 1
            assert result.changes_failed == 0
        finally:
            Path(temp_path).unlink(missing_ok=True)

    def test_fuzzy_no_match_fails_with_similar_matches(self):
        """A fuzzy miss fails cleanly per-change, with similar_matches attached."""
        content = "def process_data():\n    return 42\n"
        changes = [Change(search="def procdata", replace="def renamed():")]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        assert modified == content
        assert results[0].success is False
        assert "Pattern not found" in (results[0].error or "")
        assert results[0].similar_matches
        assert any(
            "def process_data():" in m.content for m in results[0].similar_matches
        )


class TestLineEndingPreservation:
    """Edits must change only the intended text, never line endings (R1)."""

    def test_exact_edit_preserves_crlf_endings(self):
        """A one-line exact edit leaves every other CRLF byte intact."""
        with tempfile.NamedTemporaryFile(delete=False, suffix=".py") as f:
            f.write(b"line1\r\nold = 1\r\nline3\r\n")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                result = batch_edit_content(
                    temp_path,
                    changes=[Change(search="old = 1", replace="new = 2")],
                    fuzzy=False,
                    preview=False,
                )

                assert result.success is True
                with open(temp_path, "rb") as fh:
                    assert fh.read() == b"line1\r\nnew = 2\r\nline3\r\n"

        Path(temp_path).unlink(missing_ok=True)

    def test_exact_edit_preserves_u2028_literal(self):
        """A U+2028 inside a string literal survives an edit on another line."""
        content = 'value = "a\u2028b"\r\nold = 1\r\n'

        with tempfile.NamedTemporaryFile(
            mode="w", encoding="utf-8", newline="", delete=False, suffix=".py"
        ) as f:
            f.write(content)
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                result = batch_edit_content(
                    temp_path,
                    changes=[Change(search="old = 1", replace="new = 2")],
                    fuzzy=False,
                    preview=False,
                )

                assert result.success is True
                with open(temp_path, encoding="utf-8", newline="") as fh:
                    assert fh.read() == 'value = "a\u2028b"\r\nnew = 2\r\n'

        Path(temp_path).unlink(missing_ok=True)


class TestEncodingByteOrderPreservation:
    """Edits must preserve a BOM'd file's byte order, not the platform's (T1851)."""

    @staticmethod
    def _edit_and_read_bytes(tmp_path, raw: bytes) -> bytes:
        path = tmp_path / "encoded.txt"
        path.write_bytes(raw)

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                result = batch_edit_content(
                    str(path),
                    changes=[Change(search="hello", replace="goodbye")],
                    fuzzy=False,
                    preview=False,
                )

                assert result.success is True, result.preview

        return path.read_bytes()

    def _assert_round_trip(self, tmp_path, bom: bytes, codec: str) -> None:
        text = "hello world\nsecond\n"
        raw = bom + text.encode(codec)
        out = self._edit_and_read_bytes(tmp_path, raw)

        assert out.startswith(bom), f"BOM {bom!r} not preserved (got {out[:4]!r})"
        assert out[2 if len(bom) == 2 else 4 :].decode(codec) == (
            "goodbye world\nsecond\n"
        )

    def test_utf16_be_bom_and_byte_order_preserved(self, tmp_path):
        """A UTF-16BE BOM'd file stays BE after an edit (was rewritten LE)."""
        self._assert_round_trip(tmp_path, b"\xfe\xff", "utf-16-be")

    def test_utf16_le_bom_and_byte_order_preserved(self, tmp_path):
        """A UTF-16LE BOM'd file stays LE after an edit."""
        self._assert_round_trip(tmp_path, b"\xff\xfe", "utf-16-le")

    def test_utf32_be_bom_and_byte_order_preserved(self, tmp_path):
        """A UTF-32BE BOM'd file stays BE after an edit."""
        self._assert_round_trip(tmp_path, b"\x00\x00\xfe\xff", "utf-32-be")

    def test_utf32_le_bom_and_byte_order_preserved(self, tmp_path):
        """A UTF-32LE BOM'd file stays LE after an edit."""
        self._assert_round_trip(tmp_path, b"\xff\xfe\x00\x00", "utf-32-le")


class TestBatch1SafetyFixes:
    """Regressions for CRLF multi-line edits, similar_match_limit, and preview parity."""

    def test_crlf_multiline_lf_search_matches_exact_and_preserves_crlf(self):
        """LF-separated multi-line search/replace matches CRLF files cleanly."""
        content = "def greet():\r\n    return 'hi'\r\n\r\nend = 1\r\n"
        changes = [
            Change(
                search="def greet():\n    return 'hi'",
                replace="def greet(name):\n    return f'hi {name}'",
            )
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=False)

        assert results[0].success is True
        assert results[0].match_type == "exact"
        assert (
            modified == "def greet(name):\r\n    return f'hi {name}'\r\n\r\nend = 1\r\n"
        )

    def test_crlf_multiline_fuzzy_does_not_duplicate_second_line(self):
        """Multi-line fuzzy match replaces the full N-line window without duplicating lines."""
        content = "very_long_identifier_name_here = 1\r\nb = 2\r\nc = 3\r\n"
        changes = [
            Change(
                search="very_long_identifier_name_here = 1\nb = 9",
                replace="very_long_identifier_name_here = 10\nb = 20",
            )
        ]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=True)

        assert results[0].success is True
        assert results[0].match_type == "fuzzy"
        assert modified == "very_long_identifier_name_here = 10\r\nb = 20\r\nc = 3\r\n"

    def test_single_line_replace_with_newlines_preserves_crlf(self):
        """Inserting new lines via LF replace on a CRLF file emits CRLF."""
        content = "alpha\r\nbeta\r\n"
        changes = [Change(search="alpha", replace="alpha_1\nalpha_2")]

        modified, results = apply_batch_edits(content, changes, default_fuzzy=False)

        assert results[0].success is True
        assert modified == "alpha_1\r\nalpha_2\r\nbeta\r\n"

    def test_similar_match_limit_config_is_honored(self):
        """Failed edits use config.similar_match_limit instead of a hardcoded 3."""
        content = "\n".join(f"def process_item_{i}():" for i in range(6)) + "\n"
        changes = [Change(search="def process_item_x():", replace="def ok():")]

        with patch("src.search_engine.config.similar_match_limit", 5):
            _, results = apply_batch_edits(content, changes, default_fuzzy=False)

        assert results[0].success is False
        assert results[0].similar_matches is not None
        assert len(results[0].similar_matches) == 5

    def test_preview_partial_failure_reports_success_false(self, tmp_path):
        """preview=True mirrors preview=False all-or-nothing success semantics."""
        path = tmp_path / "sample.py"
        path.write_text("a = 1\nb = 2\n", encoding="utf-8")

        result = batch_edit_content(
            str(path),
            changes=[
                Change(search="a = 1", replace="a = 10"),
                Change(search="MISSING", replace="x"),
            ],
            fuzzy=False,
            preview=True,
        )

        assert result.success is False
        assert result.changes_applied == 1
        assert result.changes_failed == 1
        assert len(result.results) == 2
        assert result.results[0].success is True
        assert result.results[1].success is False
