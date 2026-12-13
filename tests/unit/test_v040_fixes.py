"""Tests for the v0.4.0 read/search reliability fixes.

Covers: output token budgets, context-line caps, UTF-8-first decoding with
fallback warnings, Go/Rust/Markdown outlines, outline_status, regex search
timeout, the raised max_results ceiling, and lazy heavy imports.
"""

import json
import signal
import subprocess
import sys
import threading
import time
import unittest
from pathlib import Path

import pytest

from src.config import config
from src.exceptions import SearchError
from src.file_access import _decode_bytes, read_file_content_with_info, read_tail
from src.search_engine import find_regex_matches
from src.tools import get_overview, read_content, search_content

# --------------------------------------------------------------------------- #
# Item 1: context caps and output token budget
# --------------------------------------------------------------------------- #


def _write_budget_file(tmp_path: Path) -> Path:
    lines = ["header one", "header two", "header three", "z" * 1_000_000]
    lines += [f"MARKER_{i} data" for i in range(200)]
    path = tmp_path / "budget.txt"
    path.write_text("\n".join(lines) + "\n")
    return path


class TestSearchContentBudget:
    def test_context_lines_capped_at_500(self, tmp_path: Path):
        path = _write_budget_file(tmp_path)
        result = search_content(str(path), "MARKER_1", fuzzy=False, max_results=5)
        giant_contexts = [
            line
            for r in result["results"]
            for line in r["context_before"] + r["context_after"]
            if line.startswith("z")
        ]
        assert giant_contexts, "expected the giant line to appear as context"
        for line in giant_contexts:
            assert len(line) <= 503  # 500 chars + "..." marker
            assert line.endswith("...")

    def test_response_under_budget_and_truncated(self, tmp_path: Path):
        path = _write_budget_file(tmp_path)
        result = search_content(str(path), "MARKER_", fuzzy=False, max_results=500)
        assert result["total_matches"] == 200  # true count preserved
        assert result.get("truncated") is True
        assert len(result["results"]) < 200
        size = len(json.dumps(result, default=str))
        # First result is always included, so allow its slack
        assert size < config.max_output_tokens * 4 + 1000

    def test_no_truncation_key_when_under_budget(self, tmp_path: Path):
        path = tmp_path / "small.txt"
        path.write_text("MARKER_a\nother\n")
        result = search_content(str(path), "MARKER_", fuzzy=False)
        assert result["total_matches"] == 1
        assert "truncated" not in result


class TestReadContentBudget:
    def test_head_giant_line_capped_with_next_offset(self, tmp_path: Path):
        path = _write_budget_file(tmp_path)
        result = read_content(str(path), mode="head", limit=10)
        assert result["mode"] == "head"
        assert result["truncated"] is True
        assert result["next_offset"] == 4  # the giant line is the first excluded
        assert len(result["content"]) < config.max_output_tokens * 4 + 600
        assert len(result["content"].splitlines()) == 3

    def test_lines_mode_budget_truncation(self, tmp_path: Path):
        path = _write_budget_file(tmp_path)
        result = read_content(str(path), offset=1, limit=50)
        assert result["truncated"] is True
        assert result["next_offset"] == 4  # the giant line itself
        assert "next_offset" in result

    def test_lines_mode_budget_cut_moves_end_line(self, tmp_path: Path):
        # ~1KB lines: the budget fits ~15, so the cut must pull end_line
        # down with the fitted count and resume must continue cleanly
        path = tmp_path / "wide.txt"
        path.write_text(
            "".join(f"line {i:03d} " + "x" * 1000 + "\n" for i in range(1, 101))
        )
        result = read_content(str(path), offset=1, limit=100)
        assert result["truncated"] is True
        assert result["lines_returned"] < 100
        assert result["end_line"] == result["start_line"] + result["lines_returned"] - 1
        assert result["next_offset"] == result["end_line"] + 1
        resumed = read_content(str(path), offset=result["next_offset"], limit=100)
        assert resumed["start_line"] == result["next_offset"]
        assert resumed["content"].startswith(f"line {result['next_offset']:03d} ")

    def test_lines_mode_giant_first_line(self, tmp_path: Path):
        path = tmp_path / "giant_first.txt"
        path.write_text("g" * 1_000_000 + "\nsecond\nthird\n")
        result = read_content(str(path), offset=1, limit=3)
        assert result["truncated"] is True
        assert result["next_offset"] == 2
        assert result["lines_returned"] == 1
        assert len(result["content"]) < config.max_output_tokens * 4 + 600

    def test_tail_giant_line_in_window(self, tmp_path: Path):
        lines = [f"tail line {i}" for i in range(1, 26)] + ["t" * 1_000_000]
        path = tmp_path / "tail.txt"
        path.write_text("\n".join(lines) + "\n")
        result = read_content(str(path), mode="tail", limit=26)
        assert result["truncated"] is True
        assert result["next_offset"] == 26
        assert len(result["content"]) < config.max_output_tokens * 4 + 600
        assert "t" * 1000 not in result["content"]

    def test_semantic_mode_budget(self, tmp_path: Path):
        # Python file so tree-sitter semantic mode applies
        body = "\n".join(f"    y = {i}" for i in range(200))
        lines = ["def big():", "# " + "c" * 1_000_000, body, "    return 1"]
        path = tmp_path / "sem.py"
        path.write_text("\n".join(lines) + "\n")
        result = read_content(str(path), mode="semantic", offset=2)
        assert result["mode"] == "semantic"
        assert len(result["content"]) < config.max_output_tokens * 4 + 600


class TestSearchDirectoryBudget:
    def test_stops_adding_files_at_budget(self, tmp_path: Path):
        # Long context lines push each file's result past ~1KB so the
        # budget stops the walk before all 60 files are returned
        context_line = "padding " * 40
        for i in range(60):
            (tmp_path / f"f{i:02d}.txt").write_text(
                f"needle {i}\n{context_line}\n{context_line}\nneedle again {i}\n"
            )
        from src.tools import search_directory

        result = search_directory(str(tmp_path), "needle", fuzzy=False)
        assert result["truncated"] is True
        assert result["truncated_at"]
        size = len(json.dumps(result, default=str))
        assert size < config.max_output_tokens * 4 + 2000
        # total_matches reflects only the matches actually returned
        returned = sum(len(g["matches"]) for g in result["results"])
        assert result["total_matches"] == returned
        assert returned > 0

    def test_budget_applies_within_first_file_group(self, tmp_path: Path):
        # One file with many long matches must not bypass the budget just
        # because it is the first (and only) group
        (tmp_path / "one.txt").write_text(
            "".join("needle " + "y" * 500 + "\n" for _ in range(100))
        )
        from src.tools import search_directory

        result = search_directory(str(tmp_path), "needle", fuzzy=False, context_lines=0)
        size = len(json.dumps(result, default=str))
        assert size < config.max_output_tokens * 4 + 500  # summary keys slack
        assert result["truncated"] is True
        assert result["truncated_at"] == "one.txt"
        assert result["results"], "expected a bounded prefix of matches"
        returned = sum(len(g["matches"]) for g in result["results"])
        assert result["total_matches"] == returned
        assert 0 < returned < 100


# --------------------------------------------------------------------------- #
# Item 2: UTF-8-first decoding with safe fallback
# --------------------------------------------------------------------------- #


class TestDecodingFallback:
    def test_plain_utf8_diff_decodes_cleanly(self, tmp_path: Path):
        path = tmp_path / "changes.diff"
        path.write_text(
            "diff --git a/x.py b/x.py\n--- a/x.py\n+++ b/x.py\n+def added():\n"
        )
        content, encoding, warning = read_file_content_with_info(str(path))
        assert "def added():" in content
        assert encoding == "utf-8"
        assert warning is None

    def test_chardet_utf7_misclassification_never_selected(self, tmp_path: Path):
        # Plain ASCII that chardet historically labeled utf-7
        path = tmp_path / "package-lock.json"
        path.write_text('{"name": "x", "version": "1.0.0", "lock": true}\n')
        content, encoding, _ = read_file_content_with_info(str(path))
        assert '"lock": true' in content
        assert encoding == "utf-8"

    def test_cp1252_bytes_fall_back_with_warning(self, tmp_path: Path):
        path = tmp_path / "script.log"
        path.write_bytes(b"copyright \xa9 2024\xa0 all rights reserved\n")
        content, encoding, warning = read_file_content_with_info(str(path))
        assert "copyright" in content and "\xa9" in content
        assert encoding in ("cp1252", "iso8859-1", "iso-8859-1", "windows-1252")
        assert warning is not None

    def test_late_invalid_byte_falls_back_after_clean_sample(self, tmp_path: Path):
        # The ASCII sample passes the strict utf-8 fast path, but a cp1252
        # byte late in the file must fall through to the fallback chain
        # instead of making the file unreadable
        path = tmp_path / "big.log"
        path.write_bytes(b"ok line\n" * 9000 + b"caf\xe9 late\n")
        content, encoding, warning = read_file_content_with_info(str(path))
        assert "caf\xe9 late" in content
        assert encoding == "cp1252"
        assert warning is not None
        tail = read_tail(str(path), 2)
        assert "caf\xe9 late" in tail["content"]

    def test_real_utf7_bom_decodes_as_utf7(self, tmp_path: Path):
        path = tmp_path / "legacy.txt"
        path.write_bytes(b"+/v8-" + "\u4f60\u597d".encode("utf-7") + b"\n")
        content, encoding, _ = read_file_content_with_info(str(path))
        assert encoding == "utf-7"
        assert "\u4f60\u597d" in content

    def test_decode_bytes_last_resort_replaces(self):
        text, encoding, warning = _decode_bytes(
            b"\x81\x9d broken\n",
            [("utf-8-sig", "strict"), ("cp1252", "strict"), ("utf-8", "replace")],
        )
        assert encoding == "utf-8"
        assert "\ufffd" in text
        assert warning is not None and "replacement characters" in warning

    def test_tools_carry_encoding_warning(self, tmp_path: Path):
        path = tmp_path / "data.log"
        path.write_bytes(b"entry \xa9 one\nentry two\n")
        overview = get_overview(str(path))
        assert "encoding_warning" in overview
        read_result = read_content(str(path), mode="head", limit=5)
        assert "encoding_warning" in read_result
        search_result = search_content(str(path), "entry", fuzzy=False)
        assert "encoding_warning" in search_result


# --------------------------------------------------------------------------- #
# Item 3: Go outline, Rust functions, Markdown headings, outline_status
# --------------------------------------------------------------------------- #

GO_SOURCE = """package main

import "fmt"

func main() {
	fmt.Println("hello")
}

func helper(name string) string {
	return "hi " + name
}

func (s *Server) Start() error {
	return nil
}

type Server struct {
	Name string
}
"""

RUST_SOURCE = """struct Point {
    x: i32,
}

impl Point {
    fn new(x: i32) -> Self {
        Point { x }
    }

    fn get_x(&self) -> i32 {
        self.x
    }
}
"""


class TestGoOutline:
    def test_go_outline_non_empty_with_names(self, tmp_path: Path):
        path = tmp_path / "main.go"
        path.write_text(GO_SOURCE)
        result = get_overview(str(path))
        assert result["outline_status"] == "ok"
        names = [item["name"] for item in result["outline"]]
        assert "func main()" in names
        assert "func helper()" in names
        assert any("Start()" in name for name in names)

    def test_go_read_enclosing_finds_function(self, tmp_path: Path):
        from src.tools import read_enclosing

        path = tmp_path / "main.go"
        path.write_text(GO_SOURCE)
        # Line 9 is inside helper's body
        result = read_enclosing(str(path), line=9)
        assert result["mode"] == "enclosing"
        assert result["enclosing_symbol"] == "func helper()"
        assert 'return "hi " + name' in result["content"]

    def test_go_semantic_context_names_functions(self, tmp_path: Path):
        path = tmp_path / "main.go"
        path.write_text(GO_SOURCE)
        result = search_content(str(path), "Println", fuzzy=False)
        assert result["results"][0]["semantic_context"].startswith("function main")


class TestRustOutline:
    def test_rust_read_enclosing_finds_fn(self, tmp_path: Path):
        from src.tools import read_enclosing

        path = tmp_path / "point.rs"
        path.write_text(RUST_SOURCE)
        # Line 6 is inside fn new's body
        result = read_enclosing(str(path), line=6)
        assert result["mode"] == "enclosing"
        assert result["enclosing_symbol"] == "fn new()"

    def test_rust_outline_lists_functions(self, tmp_path: Path):
        path = tmp_path / "point.rs"
        path.write_text(RUST_SOURCE)
        result = get_overview(str(path))
        names = [item["name"] for item in result["outline"]]
        assert "fn new()" in names
        assert "fn get_x()" in names


class TestMarkdownOutline:
    def test_markdown_headings_with_line_numbers(self, tmp_path: Path):
        path = tmp_path / "guide.md"
        path.write_text(
            "# Title\n\nIntro text\n\n## Setup\n\nsteps\n\n### Deep\n\nmore\n"
        )
        result = get_overview(str(path))
        assert result["outline_status"] == "ok"
        outline = result["outline"]
        assert [(i["name"], i["line_number"]) for i in outline] == [
            ("Title", 1),
            ("Setup", 5),
            ("Deep", 9),
        ]
        assert [i["type"] for i in outline] == ["h1", "h2", "h3"]

    def test_markdown_read_enclosing_returns_section_and_preamble_falls_back(
        self, tmp_path: Path
    ):
        from src.tools import read_enclosing

        path = tmp_path / "guide.md"
        path.write_text("preamble line\n\n# Title\n\nbody line\n")
        preamble = read_enclosing(str(path), line=1)
        assert preamble["mode"] == "context_window"
        assert preamble["enclosing_symbol"] is None

        section = read_enclosing(str(path), line=5)
        assert section["mode"] == "enclosing"
        assert section["enclosing_symbol"] == "# Title"
        assert section["start_line"] == 3
        assert section["end_line"] == 5


class TestOutlineStatus:
    def test_python_file_is_ok(self, tmp_path: Path):
        path = tmp_path / "mod.py"
        path.write_text("def fn():\n    pass\n")
        result = get_overview(str(path))
        assert result["outline_status"] == "ok"
        assert len(result["outline"]) > 0

    def test_unknown_extension_is_unsupported(self, tmp_path: Path):
        path = tmp_path / "data.xyz"
        path.write_text("some content\n")
        result = get_overview(str(path))
        assert result["outline_status"] == "unsupported_language"

    def test_unsupported_changed_lines_not_counted(self, tmp_path: Path):
        path = tmp_path / "data.xyz"
        path.write_text("some content\n")
        result = get_overview(str(path), changed_lines=[[1, 1, "modified"]])
        assert result["outline_status"] == "unsupported_language"
        assert result["changed_lines_status"] == "unsupported"
        assert "changed_symbols" not in result

    def test_binary_file_is_unsupported(self, tmp_path: Path):
        path = tmp_path / "blob.bin"
        path.write_bytes(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)
        result = get_overview(str(path))
        assert result["outline_status"] == "unsupported_language"


# --------------------------------------------------------------------------- #
# Item 4: regex search timeout
# --------------------------------------------------------------------------- #


class TestRegexTimeout:
    # SIGALRM cannot interrupt C-level re without interval timers (absent on
    # Windows); the between-lines test below covers the fallback path there
    @unittest.skipUnless(hasattr(signal, "setitimer"), "SIGALRM unavailable")
    def test_catastrophic_pattern_raises_on_main_thread(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "search_timeout", 1)
        path = tmp_path / "big.txt"
        path.write_text("x" * 50000 + "\n")
        start = time.monotonic()
        with pytest.raises(SearchError, match="timed out after 1s"):
            find_regex_matches(
                path.read_text().splitlines(), "(x+x+)+y", case_sensitive=True
            )
        elapsed = time.monotonic() - start
        assert elapsed < 8  # budget is 1s; CI slack

    def test_worker_thread_deadline_between_lines(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "search_timeout", 1)
        # Per-line cost ~0.5s: each line completes, so the between-lines
        # deadline check fires (SIGALRM does not run on worker threads)
        lines = ["x" * 23 for _ in range(10)]
        errors: list[BaseException] = []

        def run() -> None:
            try:
                find_regex_matches(lines, "(x+x+)+y", case_sensitive=True)
            except BaseException as e:  # noqa: BLE001 - captured for assertion
                errors.append(e)

        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        thread.join(timeout=30)
        assert not thread.is_alive(), "worker thread search hung past deadline"
        assert errors
        assert isinstance(errors[0], SearchError)
        assert "timed out" in str(errors[0])

    def test_normal_regex_search_unaffected(self, tmp_path):
        lines = ["error 1", "ok line", "error 2"]
        matches = find_regex_matches(lines, r"error \d", case_sensitive=True)
        assert [m.line_number for m in matches] == [1, 3]


# --------------------------------------------------------------------------- #
# Item 6: raised max_results ceiling
# --------------------------------------------------------------------------- #


class TestMaxResultsCeiling:
    @staticmethod
    def _tool_parameters(tool_name: str) -> dict:
        from src.server import mcp

        tools = {t.name: t for t in mcp._tool_manager.list_tools()}
        return tools[tool_name].parameters

    def test_search_content_accepts_200(self, tmp_path: Path):
        path = tmp_path / "m.txt"
        path.write_text("hit\n" * 30)
        result = search_content(str(path), "hit", fuzzy=False, max_results=200)
        assert result["total_matches"] == 30

    @staticmethod
    def _max_results_constraint(tool_name: str) -> dict:
        prop = TestMaxResultsCeiling._tool_parameters(tool_name)["properties"][
            "max_results"
        ]
        if "maximum" in prop:
            return prop
        # Optional (int | None) params render as anyOf with the integer
        # schema nested
        return next(s for s in prop["anyOf"] if s.get("type") == "integer")

    def test_schema_allows_up_to_500(self):
        for tool_name in ("search_content", "search_directory"):
            prop = self._max_results_constraint(tool_name)
            assert prop["maximum"] == 500
            assert prop["minimum"] == 1

    def test_schema_rejects_501(self):
        import jsonschema

        for tool_name in ("search_content", "search_directory"):
            schema = self._max_results_constraint(tool_name)
            with pytest.raises(jsonschema.ValidationError):
                jsonschema.validate(501, schema)

    def test_search_directory_accepts_200(self, tmp_path: Path):
        from src.tools import search_directory

        (tmp_path / "a.txt").write_text("hit\n" * 5)
        result = search_directory(str(tmp_path), "hit", fuzzy=False, max_results=200)
        assert result["total_matches"] == 5


# --------------------------------------------------------------------------- #
# Item 5: lazy heavy imports
# --------------------------------------------------------------------------- #


class TestLazyImports:
    def test_import_server_does_not_pull_heavy_deps(self):
        code = (
            "import sys; import src.server; "
            "heavy = ['chardet', 'tree_sitter', 'rapidfuzz', "
            "'tree_sitter_go', 'tree_sitter_python']; "
            "loaded = [m for m in heavy if m in sys.modules]; "
            "assert not loaded, f'heavy modules loaded at import: {loaded}'; "
            "print('ok')"
        )
        result = subprocess.run(
            [sys.executable, "-c", code], capture_output=True, text=True, timeout=60
        )
        assert result.returncode == 0, result.stderr
        assert "ok" in result.stdout

    def test_tools_still_work_after_lazy_import(self, tmp_path: Path):
        # Heavy deps load on first use inside the same process
        path = tmp_path / "lazy.go"
        path.write_text(GO_SOURCE)
        result = get_overview(str(path))
        assert result["outline_status"] == "ok"
        assert "func main()" in [item["name"] for item in result["outline"]]
        search_result = search_content(str(path), "Println", fuzzy=False)
        assert search_result["total_matches"] == 1
