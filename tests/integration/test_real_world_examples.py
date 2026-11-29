"""Real-world use case example tests.

End-to-end scenarios that demonstrate practical MCP server usage.
"""

from pathlib import Path

from src.tools import get_overview, read_content, search_content


class TestRealWorldExamples:
    """End-to-end scenarios users would actually perform."""

    @property
    def test_data_dir(self):
        return Path(__file__).parent.parent / "test_data"

    def test_documentation_assistant(self):
        """Cross-reference documentation sources for relevant sections.

        Merged scenario: AI-doc information finding plus documentation
        authoring indexing over the markdown fixtures.
        """
        openai_doc = self.test_data_dir / "markdown" / "openai-readme.md"
        nodejs_doc = self.test_data_dir / "markdown" / "nodejs-readme.md"
        fastapi_doc = self.test_data_dir / "markdown" / "fastapi-docs.md"

        # Find chat-related sections in the OpenAI doc
        chat_results = search_content(str(openai_doc), "chat", fuzzy=True)
        assert chat_results["total_matches"] > 0

        # Index authoring references (install/usage/example) across two docs
        documentation_index = {}
        for doc in (nodejs_doc, fastapi_doc):
            overview = get_overview(str(doc))
            install_info = search_content(
                str(doc), "install", fuzzy=True, max_results=3
            )
            usage_info = search_content(str(doc), "usage", fuzzy=True, max_results=3)
            example_info = search_content(
                str(doc), "example", fuzzy=True, max_results=3
            )
            documentation_index[doc.name] = {
                "size": overview["file_size"],
                "lines": overview["line_count"],
                "install_refs": install_info["total_matches"],
                "usage_refs": usage_info["total_matches"],
                "example_refs": example_info["total_matches"],
            }

        # Both docs indexed with real overview data
        assert len(documentation_index) == 2
        for info in documentation_index.values():
            assert info["size"] > 0
            assert info["lines"] > 0

    def test_code_migration_helper(self):
        """Help migrate between frameworks and compare language patterns.

        Merged scenario: Django-to-Laravel pattern comparison plus the
        polyglot function/error sweep across Go, Python, JS, and TS.
        """
        django_file = self.test_data_dir / "python" / "django-models.py"
        laravel_file = self.test_data_dir / "php" / "laravel-model.php"
        polyglot_files = [
            self.test_data_dir / "go" / "docker-daemon.go",
            django_file,
            self.test_data_dir / "javascript" / "lodash-utility.js",
            self.test_data_dir / "typescript" / "vscode-extension.ts",
        ]

        # Framework migration guide: overview plus class/method counts
        migration_guide = {}
        for label, path in (("django", django_file), ("laravel", laravel_file)):
            overview = get_overview(str(path))
            class_results = search_content(str(path), "class", max_results=5)
            method_pattern = "def " if label == "django" else "function"
            method_results = search_content(str(path), method_pattern, max_results=10)
            migration_guide[label] = {
                "overview": overview,
                "classes": class_results["total_matches"],
                "methods": method_results["total_matches"],
            }

        # Both frameworks report class structure for comparison
        assert len(migration_guide) == 2
        assert migration_guide["django"]["classes"] > 0
        assert migration_guide["laravel"]["classes"] > 0

        # Polyglot sweep: function patterns found per language
        languages_seen = set()
        for file_path in polyglot_files:
            function_patterns = search_content(
                str(file_path), "function", fuzzy=True, max_results=3
            )
            error_patterns = search_content(
                str(file_path), "error", fuzzy=True, max_results=3
            )
            overview = get_overview(str(file_path))
            assert overview["file_size"] > 0
            assert function_patterns["total_matches"] >= 0
            assert error_patterns["total_matches"] >= 0
            languages_seen.add(file_path.suffix)

        # All four language families walked
        assert len(languages_seen) == 4

    def test_large_file_exploration(self):
        """Explore large specification and codebase files efficiently.

        Merged scenario: RFC specification navigation plus lodash
        utility-library structure exploration.
        """
        rfc_file = self.test_data_dir / "text" / "rfc-specification.txt"
        lodash_file = self.test_data_dir / "javascript" / "lodash-utility.js"

        # RFC: overview, targeted searches, section read
        overview = get_overview(str(rfc_file))
        assert overview["file_size"] > 400_000  # Large specification

        connection_results = search_content(
            str(rfc_file), "connection", fuzzy=True, max_results=10
        )
        http_results = search_content(str(rfc_file), "HTTP", fuzzy=False, max_results=5)
        total_matches = (
            connection_results["total_matches"] + http_results["total_matches"]
        )
        assert total_matches > 0

        first_match = connection_results["results"][0]
        detailed_section = read_content(
            str(rfc_file), offset=first_match["line_number"]
        )
        assert "content" in detailed_section

        # Lodash: large-file overview plus key function lookup
        lodash_overview = get_overview(str(lodash_file))
        assert lodash_overview["file_size"] > 500_000
        assert lodash_overview["line_count"] > 1000

        function_search = search_content(
            str(lodash_file), "function", fuzzy=True, max_results=3
        )
        assert function_search["total_matches"] > 0
        first_function = function_search["results"][0]["line_number"]
        implementation = read_content(str(lodash_file), offset=first_function)
        assert "content" in implementation
