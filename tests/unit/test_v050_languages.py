"""Semantic navigation tests for the v0.5.0 language wave.

Per language: extension registration, grammar smoke, outline definitions
with line numbers, read_enclosing labels, semantic-context agreement, and
the parse_failed honesty rule for syntax-errored files.
"""

from pathlib import Path

from src.tools import get_overview
from src.tree_parser import (
    SUPPORTED_LANGUAGES,
    extract_semantic_context,
    find_enclosing_definition,
    generate_outline,
    get_language_parser,
    outline_supported,
    parse_file_content,
)

_TEST_DATA_DIR = Path(__file__).resolve().parents[1] / "test_data"


def _read_fixture(path: Path) -> str:
    return path.read_text(encoding="utf-8")


class TestCSharpSupport:
    """C# (.cs) semantic navigation via tree-sitter-c-sharp."""

    FIXTURE = _TEST_DATA_DIR / "csharp" / "inventory-service.cs"

    def test_extension_registered(self):
        assert SUPPORTED_LANGUAGES[".cs"] == "c_sharp"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".cs")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        expected = [
            ("interface IStockSource", 7),
            ("  Value()", 9),
            ("record StockReceipt", 12),
            ("struct Dimension", 14),
            ("enum Availability", 20),
            ("class InventoryService", 22),
            ("property Location", 24),
            ("  InventoryService()", 28),
            ("  Value()", 33),
            ("  Receive()", 38),
        ]
        for name, line in expected:
            assert (name, line) in found, (
                f"missing outline item {name!r} at line {line}"
            )

    def test_enclosing_method_returns_method(self):
        # Line 35 is inside the Value() method body
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 35
        )
        assert result is not None
        text, start, end, label = result
        assert "Value()" in label
        assert start == 33
        assert end == 36
        assert "_counts.Values.Sum()" in text

    def test_enclosing_depth2_returns_class(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 35, depth=2
        )
        assert result is not None
        _, start, end, label = result
        assert "class InventoryService" in label
        assert start == 22

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 35)
        assert "method Value()" in context
        assert "class InventoryService" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.cs"
        broken.write_text("class Broken {\n    void Method(:\n}\n")
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"


class TestPowerShellSupport:
    """PowerShell (.ps1/.psm1) semantic navigation via tree-sitter-powershell."""

    FIXTURE = _TEST_DATA_DIR / "powershell" / "deploy-pipeline.ps1"

    def test_extensions_registered(self):
        assert SUPPORTED_LANGUAGES[".ps1"] == "powershell"
        assert SUPPORTED_LANGUAGES[".psm1"] == "powershell"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".ps1")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        by_name = {item.name: item for item in items}
        expected_lines = {
            "function Resolve-Target": 5,
            "function Publish-Artifact": 10,
            "enum ReleaseStage": 16,
            "class DeployPlan": 18,
            "property $Stage": 19,
            "  Render()": 21,
        }
        for name, line in expected_lines.items():
            assert name in by_name, f"missing outline item: {name}"
            assert by_name[name].line_number == line, name

    def test_enclosing_function_returns_function(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 7
        )
        assert result is not None
        text, start, end, label = result
        assert "function Resolve-Target" in label
        assert start == 5
        assert end == 8

    def test_enclosing_class_method_returns_method(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 22
        )
        assert result is not None
        _, start, end, label = result
        assert "Render()" in label
        assert start == 21
        assert end == 23

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 22)
        assert "method Render()" in context
        assert "class DeployPlan" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.ps1"
        broken.write_text("function Broken-Thing {\n    Write-Output (unterminated\n")
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"


class TestBashSupport:
    """Shell (`.sh`/`.bash`) semantic navigation via tree-sitter-bash."""

    FIXTURE = _TEST_DATA_DIR / "bash" / "backup-runner.sh"

    def test_extensions_registered(self):
        assert SUPPORTED_LANGUAGES[".sh"] == "bash"
        assert SUPPORTED_LANGUAGES[".bash"] == "bash"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".sh")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        # Both the `function name()` and POSIX `name()` styles are captured
        expected = [
            ("make_stamp()", 6),
            ("rotate_backups()", 10),
            ("copy_database()", 15),
        ]
        for name, line in expected:
            assert (name, line) in found, (
                f"missing outline item {name!r} at line {line}"
            )

    def test_enclosing_function_returns_function(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 12
        )
        assert result is not None
        text, start, end, label = result
        assert "rotate_backups()" in label
        assert start == 10
        assert end == 13
        assert "tail -n" in text

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 12)
        assert "function rotate_backups()" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.sh"
        broken.write_text('function broken() {\n  echo "unterminated\n')
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"
