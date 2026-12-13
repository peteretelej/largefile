"""Markdown outline fidelity regression tests (T1892, T1896).

Each test pins a verified extraction defect:
- trailing hashes without a preceding space must stay in the title ("# C#")
- ATX headings indented 1-3 spaces are headings; 4+ spaces are indented code
- a fence line with an info string never closes an open fence
- a fence line indented 4+ spaces is content, not a fence
"""

from src.tree_parser import generate_markdown_outline


def _names(content: str) -> list[str]:
    return [item.name for item in generate_markdown_outline("x.md", content)]


class TestAtxHeadingExtraction:
    def test_closing_hash_without_space_stays_in_title(self):
        """`# C#` is a heading titled "C#", not "C" with a stray hash label."""
        assert _names("# C#\n") == ["C#"]

    def test_closing_hash_sequence_with_space_is_stripped(self):
        """`# Title #` keeps the CommonMark closing-sequence strip."""
        assert _names("# Title #\n") == ["Title"]

    def test_indentation_up_to_three_spaces_recognized(self):
        """ATX headings indented 1-3 spaces are headings."""
        assert _names("   ## Indented\n") == ["Indented"]

    def test_four_space_indent_is_indented_code_not_heading(self):
        """4+ leading spaces make the line indented code, not a heading."""
        assert _names("    ## Deep indent\n") == []


class TestFenceCloseFidelity:
    def test_closing_fence_with_info_string_does_not_close(self):
        """` ```python ` inside an open backtick fence is content, not a close."""
        content = "# Top\n\n```\n```python\n# Inside\n```\n\n# After\n"
        assert _names(content) == ["Top", "After"]

    def test_four_space_indented_fence_does_not_open(self):
        """A 4+-space-indented fence line is indented code, not an opener."""
        content = "# A\n\n    ```\n# B\n```\n# C\n"
        assert _names(content) == ["A", "B"]

    def test_four_space_indented_fence_does_not_close(self):
        """A 4+-space-indented fence line is indented code, not a close."""
        content = "# A\n\n```\n# B\n    ```\n# C\n"
        assert _names(content) == ["A"]


class TestMarkdownSectionBounds:
    """Markdown outline items span full sections through the next equal/higher heading."""

    def test_nested_and_sibling_section_bounds(self):
        content = (
            "# Root\n"  # 1
            "intro\n"  # 2
            "## Part A\n"  # 3
            "a body\n"  # 4
            "### Sub A1\n"  # 5
            "a1 body\n"  # 6
            "\n"  # 7
            "## Part B\n"  # 8
            "b body\n"  # 9
            "# Second Root\n"  # 10
            "end\n"  # 11
        )
        items = generate_markdown_outline("doc.md", content)
        assert [
            (i.name, i.type, i.line_number, i.end_line, i.line_count) for i in items
        ] == [
            ("Root", "h1", 1, 9, 9),
            ("Part A", "h2", 3, 7, 5),
            ("Sub A1", "h3", 5, 7, 3),
            ("Part B", "h2", 8, 9, 2),
            ("Second Root", "h1", 10, 11, 2),
        ]

    def test_skipped_heading_levels_and_adjacent_same_level(self):
        content = (
            "# Top\n"  # 1
            "### Deep\n"  # 2
            "deep line\n"  # 3
            "## Mid\n"  # 4
            "## Mid2\n"  # 5
            "tail\n"  # 6
        )
        items = generate_markdown_outline("doc.md", content)
        assert [(i.name, i.line_number, i.end_line, i.line_count) for i in items] == [
            ("Top", 1, 6, 6),
            ("Deep", 2, 3, 2),
            ("Mid", 4, 4, 1),
            ("Mid2", 5, 6, 2),
        ]

    def test_form_feed_does_not_shift_markdown_line_numbers(self):
        content = "# Title\nline\x0cwith ff\n## Next\nbody\n"
        items = generate_markdown_outline("doc.md", content)
        assert [(i.name, i.line_number, i.end_line, i.line_count) for i in items] == [
            ("Title", 1, 4, 4),
            ("Next", 3, 4, 2),
        ]

    def test_diff_aware_overview_marks_enclosing_markdown_sections(self, tmp_path):
        from src.tools import get_overview

        path = tmp_path / "rules.md"
        path.write_text(
            "# Rules\n"  # 1
            "## Alpha\n"  # 2
            "alpha text\n"  # 3
            "### Alpha Sub\n"  # 4
            "changed line\n"  # 5
            "## Beta\n"  # 6
            "beta text\n"  # 7
        )
        result = get_overview(str(path), changed_lines=[[5, 5, "modified"]])
        changes = {i["name"]: i["changes"] for i in result["outline"]}
        assert changes == {
            "Rules": "modified",
            "Alpha": "modified",
            "Alpha Sub": "modified",
            "Beta": None,
        }
        assert result["changed_symbols"] == 3


class TestMarkdownReadEnclosing:
    """read_enclosing walks ATX heading sections and heading levels."""

    def test_enclosing_section_and_depth_walking(self, tmp_path):
        from src.tools import read_enclosing

        path = tmp_path / "rules.md"
        path.write_text(
            "preamble\n"  # 1
            "# Root\n"  # 2
            "root body\n"  # 3
            "## Section A\n"  # 4
            "a body\n"  # 5
            "### Sub A1\n"  # 6
            "target line\n"  # 7
            "## Section B\n"  # 8
            "b body\n"  # 9
        )

        # depth=1 -> innermost (h3)
        d1 = read_enclosing(str(path), line=7, depth=1)
        assert d1["mode"] == "enclosing"
        assert d1["enclosing_symbol"] == "### Sub A1"
        assert (d1["start_line"], d1["end_line"]) == (6, 7)
        assert d1["content"] == "### Sub A1\ntarget line"

        # depth=2 -> parent (h2)
        d2 = read_enclosing(str(path), line=7, depth=2)
        assert d2["mode"] == "enclosing"
        assert d2["enclosing_symbol"] == "## Section A"
        assert (d2["start_line"], d2["end_line"]) == (4, 7)

        # depth=3 -> root (h1)
        d3 = read_enclosing(str(path), line=7, depth=3)
        assert d3["enclosing_symbol"] == "# Root"
        assert (d3["start_line"], d3["end_line"]) == (2, 9)

        # depth exceeding nesting clamps to outermost
        clamped = read_enclosing(str(path), line=7, depth=10)
        assert clamped["enclosing_symbol"] == "# Root"
        assert (clamped["start_line"], clamped["end_line"]) == (2, 9)

        # Querying the heading line itself returns that section
        on_heading = read_enclosing(str(path), line=4, depth=1)
        assert on_heading["enclosing_symbol"] == "## Section A"
        assert (on_heading["start_line"], on_heading["end_line"]) == (4, 7)

    def test_skipped_levels_and_markdown_extension(self, tmp_path):
        from src.tools import read_enclosing

        path = tmp_path / "notes.markdown"
        path.write_text("# Root\n### Deep\ninside\n## Sibling\nother\n")
        d1 = read_enclosing(str(path), line=3, depth=1)
        assert d1["enclosing_symbol"] == "### Deep"
        assert (d1["start_line"], d1["end_line"]) == (2, 3)

        d2 = read_enclosing(str(path), line=3, depth=2)
        assert d2["enclosing_symbol"] == "# Root"
        assert (d2["start_line"], d2["end_line"]) == (1, 5)

    def test_headingless_markdown_falls_back_to_context_window(self, tmp_path):
        from src.tools import read_enclosing

        path = tmp_path / "plain.md"
        path.write_text("just text\nmore text\n")
        result = read_enclosing(str(path), line=2)
        assert result["mode"] == "context_window"
        assert result["enclosing_symbol"] is None

    def test_empty_heading_title_label(self, tmp_path):
        from src.tools import read_enclosing

        path = tmp_path / "empty_heading.md"
        path.write_text("##   \nbody\n")
        result = read_enclosing(str(path), line=2)
        assert result["mode"] == "enclosing"
        assert result["enclosing_symbol"] == "##"

    def test_bare_atx_heading_at_eol_ends_previous_section(self, tmp_path):
        from src.tools import read_enclosing

        path = tmp_path / "bare.md"
        path.write_text("# A\nbody\n#\nother\n#hashtag\n")
        items = generate_markdown_outline(str(path), path.read_text())
        assert [(i.name, i.type, i.line_number, i.end_line) for i in items] == [
            ("A", "h1", 1, 2),
            ("h1", "h1", 3, 5),
        ]

        result = read_enclosing(str(path), line=4)
        assert result["mode"] == "enclosing"
        assert result["enclosing_symbol"] == "#"
        assert (result["start_line"], result["end_line"]) == (3, 5)

    def test_trailing_blank_lines_preserved_in_reconstructed_section(self, tmp_path):
        from src.file_access import _split_lines
        from src.tools import read_enclosing

        path = tmp_path / "spaced.md"
        path.write_text("# A\nbody\n\n# B\n")
        result = read_enclosing(str(path), line=3)
        assert result["mode"] == "enclosing"
        assert (result["start_line"], result["end_line"]) == (1, 3)
        assert result["lines_returned"] == 3
        assert result["content"] == "# A\nbody\n\n"
        assert len(_split_lines(result["content"])) == 3

        two_blanks = tmp_path / "two_blanks.md"
        two_blanks.write_text("# A\nbody\n\n\n# B\n")
        r2 = read_enclosing(str(two_blanks), line=4)
        assert (r2["start_line"], r2["end_line"], r2["lines_returned"]) == (1, 4, 4)
        assert r2["content"] == "# A\nbody\n\n\n"
        assert len(_split_lines(r2["content"])) == 4

    def test_empty_markdown_outline_is_empty(self):
        assert generate_markdown_outline("empty.md", "") == []
