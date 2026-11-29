"""Documentation analysis workflow tests.

Real-world AI/ML documentation exploration scenarios using actual test data.
"""

from pathlib import Path

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from src.tools import get_overview, read_content, search_content


class TestDocumentationWorkflows:
    """Real-world documentation analysis scenarios."""

    @property
    def test_data_dir(self):
        return Path(__file__).parent.parent / "test_data"

    def test_sdk_documentation_comparison(self):
        """Compare SDK docs for chat/auth content and overview structure.

        Merged scenario: AI SDK documentation comparison plus API-doc
        authentication lookup over the same documentation fixtures.
        """
        openai_doc = self.test_data_dir / "markdown" / "openai-readme.md"
        anthropic_doc = self.test_data_dir / "markdown" / "anthropic-readme.md"
        api_doc = self.test_data_dir / "markdown" / "fastapi-docs.md"

        # Search for chat completion and auth related content
        openai_results = search_content(str(openai_doc), "chat", fuzzy=True)
        anthropic_results = search_content(str(anthropic_doc), "api", fuzzy=True)
        auth_results = search_content(str(api_doc), "auth", fuzzy=True)

        # All three docs discuss these topics
        assert openai_results["total_matches"] > 0
        assert anthropic_results["total_matches"] > 0
        assert auth_results["total_matches"] > 0

        # Get overview of the documents
        openai_overview = get_overview(str(openai_doc))
        assert openai_overview["file_size"] > 0
        assert "search_hints" in openai_overview

        # Read the first chat-related section for detailed comparison
        first_match = openai_results["results"][0]
        section = read_content(
            str(openai_doc), offset=first_match["line_number"], limit=20
        )
        assert "content" in section
        assert section["mode"] == "lines"

    def test_framework_documentation_navigation(self):
        """Navigate framework and runtime documentation for async/module usage.

        Merged scenario: PyTorch/FastAPI async-pattern analysis plus
        Node.js module-system lookup over the documentation fixtures.
        """
        pytorch_doc = self.test_data_dir / "markdown" / "pytorch-readme.md"
        fastapi_doc = self.test_data_dir / "markdown" / "fastapi-docs.md"
        nodejs_doc = self.test_data_dir / "markdown" / "nodejs-readme.md"

        # Search for async patterns across frameworks
        pytorch_async = search_content(
            str(pytorch_doc), "async", fuzzy=True, context_lines=2
        )
        fastapi_async = search_content(
            str(fastapi_doc), "async", fuzzy=True, context_lines=2
        )

        # Both frameworks document async usage
        assert pytorch_async["total_matches"] > 0
        assert fastapi_async["total_matches"] > 0

        # Verify context is provided
        for result in pytorch_async["results"] + fastapi_async["results"]:
            assert "line_number" in result
            assert "similarity_score" in result

        # Node.js runtime: overview, then read around an import mention
        overview = get_overview(str(nodejs_doc))
        assert overview["line_count"] > 0
        import_results = search_content(str(nodejs_doc), "import", fuzzy=True)
        assert import_results["total_matches"] > 0
        first = import_results["results"][0]
        content = read_content(str(nodejs_doc), offset=first["line_number"], limit=20)
        assert "content" in content
        assert content["mode"] == "lines"


class TestTailMode:
    """Test read_content tail mode for log-like files."""

    @property
    def test_data_dir(self):
        return Path(__file__).parent.parent / "test_data"

    def test_read_content_tail_head_on_real_file(self):
        """Line/head/tail modes agree on a real markdown file (merged form).

        Merged from the tail, head, and mode-comparison tests; the tail
        offset-ignored warning is pinned at unit level.
        """
        doc = self.test_data_dir / "markdown" / "fastapi-docs.md"

        # Line mode with offset
        line_result = read_content(str(doc), offset=10, limit=20)
        assert "content" in line_result
        assert line_result["mode"] == "lines"
        assert line_result["start_line"] == 10

        # Head mode: first 10 lines
        head_result = read_content(str(doc), limit=10, mode="head")
        assert head_result["mode"] == "head"
        assert head_result["start_line"] == 1
        assert head_result["lines_returned"] == min(10, head_result["total_lines"])

        # Tail mode: last 10 lines
        tail_result = read_content(str(doc), limit=10, mode="tail")
        assert "start_line" in tail_result
        assert "end_line" in tail_result
        assert "total_lines" in tail_result
        assert tail_result["mode"] == "tail"
        assert tail_result["end_line"] == tail_result["total_lines"]
        expected_start = max(1, tail_result["total_lines"] - 10 + 1)
        assert tail_result["start_line"] == expected_start

    def test_read_content_tail_mode_requires_positive_limit(self):
        """Raises ToolError for zero or negative limit."""
        doc = self.test_data_dir / "markdown" / "fastapi-docs.md"

        with pytest.raises(ToolError, match="limit must be >= 1"):
            read_content(str(doc), limit=0, mode="tail")
