"""Regression tests for Batch 2 v1.1.0 audit fixes (F10-F12, F16-F29, F35)."""

from unittest.mock import patch

import pytest
from mcp.server.fastmcp.exceptions import ToolError
from pydantic import ValidationError

from src.file_access import _read_bytes_mmap, is_binary_file, read_head, read_tail
from src.ignore_rules import GitignoreFilter
from src.search_engine import search_file
from src.server import ChangeInput
from src.tools import (
    edit_content,
    find_files,
    get_overview,
    list_directory,
    read_content,
    read_enclosing,
    search_content,
    search_directory,
)
from src.tree_parser import (
    find_enclosing_definition,
    generate_outline,
    get_semantic_chunk,
)


class TestFileIOAndEncodingFixes:
    """Regressions for F10, F11, and F12."""

    @pytest.mark.parametrize(
        "text",
        [
            "BM25 scoring notes\n",
            "MZ_HEADER = 1\n",
            "ID3,name,value\n",
            "RIFF_NOTES = 'guitar'\n",
            "BZh_header = True\n",
        ],
    )
    def test_short_ascii_prefixes_not_misclassified_as_binary(self, tmp_path, text):
        path = tmp_path / "sample.txt"
        path.write_text(text, encoding="utf-8")
        assert is_binary_file(str(path)) == (False, None)

    @pytest.mark.parametrize(
        ("raw", "expected_hint"),
        [
            (b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00", "image"),
            (b"RIFF\x24\x00\x00\x00WEBP" + b"\x00" * 16, "image"),
            (b"RIFF\x24\x00\x00\x00WAVE" + b"\x00" * 16, "media"),
            (b"MZ\x90\x00\x03\x00\x00\x00", "executable"),
            (b"BZh91AY&SY" + b"\x00" * 8, "compressed"),
            (b"ID3\x04\x00\x00\x00\x00\x00\x10" + b"\x00" * 16, "media"),
        ],
    )
    def test_real_binary_headers_still_detected(self, tmp_path, raw, expected_hint):
        path = tmp_path / "blob.bin"
        path.write_bytes(raw)
        assert is_binary_file(str(path)) == (True, expected_hint)

    @pytest.mark.parametrize("codec", ["utf-16", "utf-32"])
    def test_head_and_tail_utf16_utf32_bom_no_false_warning(self, tmp_path, codec):
        path = tmp_path / f"{codec}.txt"
        path.write_bytes("line 1\nline 2\nline 3\n".encode(codec))

        head = read_head(str(path), 2)
        tail = read_tail(str(path), 2)

        assert "encoding_warning" not in head
        assert "encoding_warning" not in tail
        assert head["content"].splitlines() == ["line 1", "line 2"]
        assert tail["content"].splitlines() == ["line 2", "line 3"]

    def test_empty_file_mmap_falls_back_cleanly(self, tmp_path):
        path = tmp_path / "empty.txt"
        path.write_bytes(b"")
        assert _read_bytes_mmap(str(path)) == b""


class TestSearchReadAndValidationFixes:
    """Regressions for F17, F18, F19, F20, and F35."""

    def test_inverted_fuzzy_search_excludes_literal_matches(self, tmp_path):
        path = tmp_path / "app.log"
        path.write_text(
            "2026-01-01 INFO boot\n"
            "2026-01-01 DEBUG verbose payload here\n"
            "2026-01-01 WARN low disk\n",
            encoding="utf-8",
        )

        matches = search_file(
            str(path), "DEBUG", fuzzy=True, case_sensitive=False, invert=True
        )
        assert [m.line_number for m in matches] == [1, 3]
        assert all("DEBUG" not in m.content for m in matches)

    def test_read_content_past_eof_never_returns_negative_lines(self, tmp_path):
        path = tmp_path / "short.py"
        path.write_text("a = 1\nb = 2\n", encoding="utf-8")

        lines_res = read_content(str(path), offset=50, limit=10, mode="lines")
        assert lines_res["lines_returned"] == 0
        assert lines_res["content"] == ""

        sem_res = read_content(str(path), offset=50, limit=10, mode="semantic")
        assert sem_res["lines_returned"] == 0
        assert sem_res["content"] == ""

    def test_read_content_budget_capped_final_line_omits_out_of_range_next_offset(
        self, tmp_path
    ):
        path = tmp_path / "oneline.txt"
        path.write_text("x" * 20000 + "\n", encoding="utf-8")

        with patch("src.tools.config.max_output_tokens", 100):
            res = read_content(str(path), offset=1, limit=10, mode="lines")

        assert res["truncated"] is True
        assert "next_offset" not in res

    def test_read_enclosing_preserves_encoding_warning(self, tmp_path):
        # Invalid UTF-8 bytes fall back to cp1252 and produce encoding_warning
        path = tmp_path / "latin.py"
        path.write_bytes(b"def greet():\n    return 'caf\xe9'\n")

        enclosing = read_enclosing(str(path), line=2)
        assert enclosing["mode"] == "enclosing"
        assert "encoding_warning" in enclosing

        txt = tmp_path / "latin.txt"
        txt.write_bytes(b"caf\xe9 line\n")
        fallback = read_enclosing(str(txt), line=1)
        assert fallback["mode"] == "context_window"
        assert "encoding_warning" in fallback

    def test_edit_content_rejects_non_string_and_non_bool_fields(self, tmp_path):
        path = tmp_path / "edit.py"
        path.write_text("x = 1\n", encoding="utf-8")

        with pytest.raises(ToolError, match="must be strings"):
            edit_content(str(path), changes=[{"search": 123, "replace": "y"}])

        with pytest.raises(ToolError, match="must be a boolean"):
            edit_content(
                str(path),
                changes=[{"search": "x = 1", "replace": "x = 2", "fuzzy": "false"}],
            )

        with pytest.raises(ValidationError):
            ChangeInput(search=123, replace="y")  # type: ignore[arg-type]

    def test_context_lines_and_list_directory_bounds(self, tmp_path):
        path = tmp_path / "sample.py"
        path.write_text("hello\n", encoding="utf-8")

        with pytest.raises(ToolError, match="context_lines"):
            search_content(str(path), "hello", context_lines=-1)
        with pytest.raises(ToolError, match="context_lines"):
            search_content(str(path), "hello", context_lines=51)
        with pytest.raises(ToolError, match="context_lines"):
            search_directory(str(tmp_path), "hello", context_lines=51)
        with pytest.raises(ToolError, match="max_entries"):
            list_directory(str(tmp_path), max_entries=1001)


class TestDirectoryAndIgnoreFixes:
    """Regressions for F16, F21, F22, F23, and F35 list_directory budget."""

    def test_bom_gitignore_honors_first_rule(self, tmp_path):
        (tmp_path / ".gitignore").write_bytes(b"\xef\xbb\xbfsecret.txt\nother.txt\n")
        filt = GitignoreFilter()
        assert filt.is_ignored(str(tmp_path), "secret.txt", False) is True
        assert filt.is_ignored(str(tmp_path), "other.txt", False) is True

    def test_list_directory_filters_before_truncation_and_child_count(self, tmp_path):
        (tmp_path / ".gitignore").write_text("*.ignored\n", encoding="utf-8")
        (tmp_path / "a.txt").write_text("1", encoding="utf-8")
        (tmp_path / "b.txt").write_text("2", encoding="utf-8")
        (tmp_path / "z.ignored").write_text("3", encoding="utf-8")
        sub = tmp_path / "sub"
        sub.mkdir()
        (sub / "visible.txt").write_text("v", encoding="utf-8")
        (sub / "skip.ignored").write_text("i", encoding="utf-8")

        res = list_directory(str(tmp_path), max_depth=1, max_entries=3)
        assert res["truncated"] is False
        assert res["truncated_at"] is None
        assert "estimated_tokens" in res
        sub_entry = next(e for e in res["entries"] if e["name"] == "sub")
        assert sub_entry["child_count"] == 1

    def test_list_directory_enforces_token_budget(self, tmp_path):
        for i in range(20):
            (tmp_path / f"long_filename_entry_{i:02d}.txt").write_text(
                "x", encoding="utf-8"
            )

        with patch("src.tools.config.max_output_tokens", 80):
            res = list_directory(str(tmp_path), max_entries=100)

        assert res["truncated"] is True
        assert 1 <= len(res["entries"]) < 20
        assert res["total_files"] == len(res["entries"])
        assert "estimated_tokens" in res

    def test_unreadable_root_raises_in_search_directory_and_find_files(self, tmp_path):
        with patch("src.tools.os.scandir", side_effect=PermissionError("denied")):
            with pytest.raises(ToolError, match="Permission denied"):
                search_directory(str(tmp_path), "foo")
            with pytest.raises(ToolError, match="Permission denied"):
                find_files(str(tmp_path), "*.py")

    def test_search_directory_skips_binary_files(self, tmp_path):
        (tmp_path / "text.txt").write_text("ERROR happened\n", encoding="utf-8")
        (tmp_path / "image.png").write_bytes(
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRERROR\x00" * 5
        )

        res = search_directory(str(tmp_path), "ERROR", fuzzy=False)
        assert res["files_searched"] == 1
        assert [r["file"] for r in res["results"]] == ["text.txt"]


class TestTreeParserAndMarkdownFixes:
    """Regressions for F24-F29."""

    def test_tsx_with_jsx_parses_semantically(self, tmp_path):
        tsx = tmp_path / "Greeting.tsx"
        tsx.write_text(
            "export function Greeting({ name }: { name: string }) {\n"
            "  return <div className='hi'>{name}</div>;\n"
            "}\n",
            encoding="utf-8",
        )

        overview = get_overview(str(tsx))
        assert overview["outline_status"] == "ok"
        assert any("Greeting" in item["name"] for item in overview["outline"])

        enc = read_enclosing(str(tsx), line=2)
        assert enc["mode"] == "enclosing"
        assert enc["enclosing_symbol"] == "function Greeting()"

    def test_declaration_immediately_after_preprocessor_has_enclosing(self):
        c_code = "#include <stdio.h>\nint add(int a, int b) {\n    return a + b;\n}\n"
        res = find_enclosing_definition("sample.c", c_code, target_line=2)
        assert res is not None
        assert res[3] == "add()"

        cs_code = "#region Helpers\nclass Util {\n    int X() => 1;\n}\n#endregion\n"
        cs_res = find_enclosing_definition("Util.cs", cs_code, target_line=2)
        assert cs_res is not None
        assert cs_res[3] == "class Util"

    def test_inline_triple_backtick_does_not_hide_markdown_headings(self):
        md = "# First\n```inline``` code span on a line\n## Second\nbody\n"
        outline, status = generate_outline("doc.md", md)
        assert status == "semantic"
        assert [item.name for item in outline] == ["First", "Second"]

    def test_cpp_reference_and_parenthesized_declarators_extracted(self):
        cpp = (
            "int& /* ref */ get_ref(int& x) {\n"
            "    return x;\n"
            "}\n"
            "int& proto_ref(int& x);\n"
            "typedef int& IntRef;\n"
            "int (paren_func)(int x) {\n"
            "    return x;\n"
            "}\n"
        )
        outline, status = generate_outline("sample.cpp", cpp)
        assert status == "semantic"
        names = {item.name for item in outline}
        assert {"get_ref()", "proto_ref()", "typedef IntRef", "paren_func()"} <= names

    def test_kotlin_property_names_ignore_rhs_initializer(self):
        kt = (
            "class Config {\n"
            "    val host = defaultHost\n"
            "    var cache: String? = null\n"
            "}\n"
        )
        outline, status = generate_outline("Config.kt", kt)
        assert status == "semantic"
        prop_names = {c.name for item in outline for c in item.children}
        assert "property host" in prop_names
        assert "property cache" in prop_names
        assert "property defaultHost" not in prop_names
        assert "property null" not in prop_names

    def test_form_feed_does_not_shift_enclosing_or_semantic_slices(self):
        py_code = 's = "a\x0cb"\ndef target():\n    return 42\n'
        enc = find_enclosing_definition("ff.py", py_code, target_line=3)
        assert enc is not None
        assert enc[0] == "def target():\n    return 42"
        assert (enc[1], enc[2]) == (2, 3)

        chunk, start, end = get_semantic_chunk("ff.py", py_code, target_line=3)
        assert "return 42" in chunk
        assert end == 3
