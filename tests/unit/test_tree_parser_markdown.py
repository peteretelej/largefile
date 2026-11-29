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
