"""Regression tests for the v0.4.0 review-fix pass (RF-1..RF-12).

Covers: byte-exact backups with collision guard, encoding-faithful edit
write-back with loud refusal of lossy edits, truthful outline_status,
read_content encoding_warning coverage, \\n-only budget math with truthful
window metadata, markdown fence awareness, the search timeout clamp, and
read_enclosing / get_overview byte budgets.
"""

import json
import os
import subprocess
import sys
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

import pytest

from src.config import config
from src.data_models import Change
from src.editor import batch_edit_content
from src.exceptions import EditError
from src.file_access import (
    atomic_copy_file,
    create_backup,
    get_backup_filename,
)
from src.tools import get_overview, read_content, read_enclosing
from src.tree_parser import generate_markdown_outline, generate_outline


@contextmanager
def _backup_dir(tmp_path: Path) -> Iterator[Path]:
    """Point the backup store at a scratch directory for the block."""
    backup_root = tmp_path / "backups"
    with patch("src.file_access.config") as mock_config:
        mock_config.backup_dir = str(backup_root)
        mock_config.max_backups = 10
        mock_config.memory_threshold = 50 * 1024 * 1024
        yield backup_root


def _edit(path: Path, search: str, replace: str):
    changes = [Change(search=search, replace=replace)]
    return batch_edit_content(str(path), changes, fuzzy=True, preview=False)


# --------------------------------------------------------------------------- #
# RF-1a: byte-exact backups
# --------------------------------------------------------------------------- #


class TestByteExactBackups:
    def test_crlf_backup_is_byte_exact(self, tmp_path: Path) -> None:
        path = tmp_path / "win.txt"
        original = b"line1\r\nold = 1\r\nline3\r\n"
        path.write_bytes(original)
        with _backup_dir(tmp_path) as backup_root:
            info = create_backup(str(path))
            assert Path(info.path).read_bytes() == original
            assert info.size == len(original)
            assert Path(info.path).parent == backup_root

    def test_crlf_revert_restores_crlf_bytes(self, tmp_path: Path) -> None:
        path = tmp_path / "win.txt"
        path.write_bytes(b"line1\r\nold = 1\r\nline3\r\n")
        with _backup_dir(tmp_path):
            info = create_backup(str(path))
            path.write_bytes(b"line1\r\nnew = 2\r\nline3\r\n")
            atomic_copy_file(info.path, str(path))
            assert path.read_bytes() == b"line1\r\nold = 1\r\nline3\r\n"

    def test_non_utf8_backup_stores_original_bytes(self, tmp_path: Path) -> None:
        path = tmp_path / "legacy.log"
        original = "caf\xe9 \xa9 line\nsecond\n".encode("cp1252")
        path.write_bytes(original)
        with _backup_dir(tmp_path):
            info = create_backup(str(path))
            assert Path(info.path).read_bytes() == original
            assert info.size == len(original)


# --------------------------------------------------------------------------- #
# RF-1b: encoding-faithful edits, loud refusal of lossy edits
# --------------------------------------------------------------------------- #


class TestEncodingFaithfulEdits:
    def test_cp1252_file_round_trips_in_cp1252(self, tmp_path: Path) -> None:
        path = tmp_path / "legacy.log"
        path.write_bytes("Menu = caf\xe9\n".encode("cp1252"))
        result = _edit(path, "Menu", "TITLE")
        assert result.success
        raw = path.read_bytes()
        assert b"\xe9" in raw  # still single-byte cp1252, not UTF-8's \xc3\xa9
        assert "TITLE = caf\xe9\n".encode("cp1252") == raw

    def test_undecodable_bytes_refused_and_file_untouched(self, tmp_path: Path) -> None:
        path = tmp_path / "broken.bin"
        original = b"line one\x81\nline two\n"
        path.write_bytes(original)
        with pytest.raises(EditError, match="could not be decoded"):
            _edit(path, "line one", "line changed")
        assert path.read_bytes() == original

    def test_utf16_bom_preserved(self, tmp_path: Path) -> None:
        path = tmp_path / "utf16.txt"
        path.write_bytes("hello world\nsecond\n".encode("utf-16"))
        result = _edit(path, "hello", "goodbye")
        assert result.success
        raw = path.read_bytes()
        assert raw.startswith(b"\xff\xfe")  # BOM re-emitted
        assert raw.decode("utf-16") == "goodbye world\nsecond\n"

    def test_utf8_bom_preserved(self, tmp_path: Path) -> None:
        path = tmp_path / "bom.md"
        path.write_bytes(b"\xef\xbb\xbf# Title\nbody\n")
        result = _edit(path, "body", "content")
        assert result.success
        raw = path.read_bytes()
        assert raw.startswith(b"\xef\xbb\xbf")
        assert raw.decode("utf-8-sig") == "# Title\ncontent\n"

    def test_bom_file_decoded_via_fallback_round_trips_bytes(
        self, tmp_path: Path
    ) -> None:
        # UTF-8-BOM file with a cp1252-only byte: the read falls back to
        # cp1252 (BOM survives as literal text), so the write-back must use
        # the fallback encoding and not a fresh utf-8-sig BOM on top
        path = tmp_path / "bom_cp1252.log"
        path.write_bytes(b"\xef\xbb\xbfold = caf\xe9\nsecond\n")
        result = _edit(path, "old", "TITLE")
        assert result.success
        raw = path.read_bytes()
        assert raw == b"\xef\xbb\xbfTITLE = caf\xe9\nsecond\n"
        assert raw.count(b"\xef\xbb\xbf") == 1


# --------------------------------------------------------------------------- #
# RF-2: truthful outline_status
# --------------------------------------------------------------------------- #


class TestOutlineStatusTruthful:
    def test_truncated_python_reports_parse_failed(self, tmp_path: Path) -> None:
        path = tmp_path / "broken.py"
        path.write_text("def complete():\n    pass\n\ndef broken_function(:")
        result = get_overview(str(path))
        assert result["outline_status"] == "parse_failed"
        # The plain-text fallback outline is still returned
        assert any(i["name"].startswith("def complete()") for i in result["outline"])

    def test_clean_python_reports_ok(self, tmp_path: Path) -> None:
        path = tmp_path / "ok.py"
        path.write_text("def fn():\n    pass\n")
        assert get_overview(str(path))["outline_status"] == "ok"

    def test_clean_parse_without_symbols_is_ok(self, tmp_path: Path) -> None:
        path = tmp_path / "empty.py"
        path.write_text("# just a comment\n")
        result = get_overview(str(path))
        assert result["outline_status"] == "ok"
        assert result["outline"] == []

    def test_generate_outline_returns_status_tuple(self) -> None:
        items, status = generate_outline("x.py", "def a():\n    pass\n")
        assert status == "semantic"
        assert [i.name for i in items] == ["def a()"]

    def test_markdown_extractor_counts_as_semantic(self) -> None:
        _, status = generate_outline("x.md", "# hi\n")
        assert status == "semantic"


# --------------------------------------------------------------------------- #
# RF-3: read_content lines/semantic modes carry encoding_warning
# --------------------------------------------------------------------------- #


class TestReadContentEncodingWarning:
    def test_lines_mode_carries_encoding_warning(self, tmp_path: Path) -> None:
        path = tmp_path / "legacy.log"
        path.write_bytes(b"entry \xa9 one\nentry two\n")
        result = read_content(str(path), offset=1, limit=10)
        assert "encoding_warning" in result

    def test_lines_mode_with_pattern_carries_encoding_warning(
        self, tmp_path: Path
    ) -> None:
        path = tmp_path / "legacy.log"
        path.write_bytes(b"entry \xa9 one\nentry two\n")
        result = read_content(str(path), pattern="entry", limit=10)
        assert "encoding_warning" in result

    def test_semantic_mode_carries_encoding_warning(self, tmp_path: Path) -> None:
        path = tmp_path / "legacy.py"
        path.write_bytes("def foo():\n    return 'caf\xe9'\n".encode("cp1252"))
        result = read_content(str(path), mode="semantic", offset=1)
        assert result["mode"] == "semantic"
        assert "encoding_warning" in result


# --------------------------------------------------------------------------- #
# RF-5: budget math on \n only, truthful window metadata
# --------------------------------------------------------------------------- #


class TestBudgetLineSplits:
    def test_form_feed_does_not_shift_line_numbers(self, tmp_path: Path) -> None:
        # \x0c inside line 1 must not become a line boundary: the giant line
        # is true line 2, so resume must offer line 2 (splitlines() said 3)
        path = tmp_path / "ff.txt"
        path.write_text("a\x0cb\n" + "g" * 1_000_000 + "\ntail\n")
        result = read_content(str(path), mode="head", limit=10)
        assert result["truncated"] is True
        assert result["next_offset"] == 2
        assert result["lines_returned"] == 1
        assert result["end_line"] == 1
        assert result["total_lines"] == 3

    def test_tail_window_metadata_recomputed_after_cut(self, tmp_path: Path) -> None:
        lines = [f"tail line {i}" for i in range(1, 26)] + ["t" * 1_000_000]
        path = tmp_path / "tail.txt"
        path.write_text("\n".join(lines) + "\n")
        result = read_content(str(path), mode="tail", limit=26)
        assert result["truncated"] is True
        assert result["lines_returned"] == 25
        assert result["end_line"] == 25
        assert result["total_lines"] == 26

    def test_semantic_budget_recomputes_window_metadata(self, tmp_path: Path) -> None:
        body = "\n".join(f"    y = {i}" for i in range(200))
        lines = ["def big():", "# " + "c" * 40_000, body, "    return 1"]
        path = tmp_path / "sem.py"
        path.write_text("\n".join(lines) + "\n")
        result = read_content(str(path), mode="semantic", offset=2)
        assert result["mode"] == "semantic"
        assert result["truncated"] is True
        assert result["content"] == "def big():\n"
        assert result["lines_returned"] == 1
        assert result["end_line"] == 1
        assert result["next_offset"] == 2


# --------------------------------------------------------------------------- #
# RF-6: cross-process backup collision guard
# --------------------------------------------------------------------------- #


class TestBackupCollisionGuard:
    def test_existing_backup_name_not_overwritten(self, tmp_path: Path) -> None:
        path = tmp_path / "doc.txt"
        path.write_text("current")
        with _backup_dir(tmp_path):
            existing = tmp_path / "backups" / "doc.txt.123456789"
            existing.parent.mkdir()
            existing.write_bytes(b"other process backup")

            calls = {"n": 0}

            def fake_get_backup_filename(file_path: str) -> str:
                calls["n"] += 1
                if calls["n"] == 1:
                    return "doc.txt.123456789"
                return get_backup_filename(file_path)

            with patch(
                "src.file_access.get_backup_filename",
                side_effect=fake_get_backup_filename,
            ):
                info = create_backup(str(path))

            # The occupied name was skipped, not silently replaced
            assert existing.read_bytes() == b"other process backup"
            assert info.id != "123456789"
            assert Path(info.path).read_text() == "current"


# --------------------------------------------------------------------------- #
# RF-7: markdown fence awareness
# --------------------------------------------------------------------------- #


class TestMarkdownFences:
    def test_headings_inside_fences_skipped(self, tmp_path: Path) -> None:
        path = tmp_path / "guide.md"
        path.write_text(
            "# Real Title\n"
            "\n"
            "```python\n"
            "# not a heading\n"
            "def x():\n"
            "    pass\n"
            "```\n"
            "\n"
            "## After\n"
            "\n"
            "~~~\n"
            "# also not a heading\n"
            "~~~\n"
            "\n"
            "### Deep\n"
        )
        result = get_overview(str(path))
        assert [(i["name"], i["line_number"]) for i in result["outline"]] == [
            ("Real Title", 1),
            ("After", 9),
            ("Deep", 15),
        ]

    def test_unclosed_fence_skips_rest_of_file(self) -> None:
        items = generate_markdown_outline("x.md", "# A\n\n```\n# B\n# C\n")
        assert [i.name for i in items] == ["A"]

    def test_mismatched_fence_char_does_not_close(self) -> None:
        items = generate_markdown_outline("x.md", "~~~\n```\n# B\n~~~\n# A\n")
        assert [i.name for i in items] == ["A"]


# --------------------------------------------------------------------------- #
# RF-8: search timeout clamp
# --------------------------------------------------------------------------- #


class TestSearchTimeoutClamp:
    @staticmethod
    def _timeout_for(env_value: str) -> int:
        code = "import src.config; print(src.config.config.search_timeout)"
        env = dict(os.environ, LARGEFILE_SEARCH_TIMEOUT=env_value)
        proc = subprocess.run(
            [sys.executable, "-c", code],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert proc.returncode == 0, proc.stderr
        return int(proc.stdout.strip())

    def test_zero_clamped_to_one(self) -> None:
        assert self._timeout_for("0") == 1

    def test_negative_clamped_to_one(self) -> None:
        assert self._timeout_for("-3") == 1

    def test_positive_value_respected(self) -> None:
        assert self._timeout_for("9") == 9


# --------------------------------------------------------------------------- #
# RF-9: read_enclosing and get_overview token budgets
# --------------------------------------------------------------------------- #


class TestReadEnclosingBudget:
    def test_giant_function_truncated_symbol_kept(self, tmp_path: Path) -> None:
        body = "\n".join(f"    y = {i}" for i in range(50))
        giant = "    z = '" + "q" * 60_000 + "'"
        path = tmp_path / "big.py"
        path.write_text(f"def outer():\n{body}\n{giant}\n    return 1\n")
        result = read_enclosing(str(path), line=2)
        assert result["mode"] == "enclosing"
        assert result["enclosing_symbol"] == "def outer()"
        assert result["truncated"] is True
        assert len(result["content"]) <= config.max_output_tokens * 4 + 600

    def test_fallback_window_budgeted(self, tmp_path: Path) -> None:
        path = tmp_path / "huge.txt"
        path.write_text("\n".join(["w" * 2000] * 40) + "\n")
        result = read_enclosing(str(path), line=5)
        assert result["mode"] == "context_window"
        assert result["truncated"] is True
        assert len(result["content"]) <= config.max_output_tokens * 4 + 600


class TestOverviewOutlineBudget:
    def test_huge_outline_capped(self, tmp_path: Path) -> None:
        path = tmp_path / "generated.py"
        path.write_text("".join(f"def fn_{i}():\n    pass\n\n" for i in range(2000)))
        result = get_overview(str(path))
        assert result["outline_status"] == "ok"
        assert result["truncated"] is True
        assert result["outline_truncated"] is True
        assert 0 < len(result["outline"]) < 2000
        size = len(json.dumps(result, default=str))
        # Metadata adds slack, but the outline itself must fit the budget
        assert size < config.max_output_tokens * 8

    def test_small_outline_not_truncated(self, tmp_path: Path) -> None:
        path = tmp_path / "small.py"
        path.write_text("def fn():\n    pass\n")
        result = get_overview(str(path))
        assert "truncated" not in result
        assert "outline_truncated" not in result
