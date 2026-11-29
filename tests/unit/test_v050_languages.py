"""Semantic navigation tests for the v0.5.0 language wave.

Per language: extension registration, grammar smoke, outline definitions
with line numbers, read_enclosing labels, semantic-context agreement, and
the parse_failed honesty rule for syntax-errored files.
"""

from pathlib import Path
from unittest.mock import MagicMock

from src.tools import get_overview
from src.tree_parser import (
    SUPPORTED_LANGUAGES,
    extract_node_name,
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


class TestCSupport:
    """C (`.c`/`.h`) semantic navigation via tree-sitter-c."""

    FIXTURE = _TEST_DATA_DIR / "c" / "geometry.c"

    def test_extensions_registered(self):
        assert SUPPORTED_LANGUAGES[".c"] == "c"
        assert SUPPORTED_LANGUAGES[".h"] == "c"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".c")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        expected = [
            ("struct Point", 3),
            ("struct Shape", 8),
            ("enum Kind", 13),
            ("distance_squared()", 15),
            ("count_edges()", 21),
            ("main()", 25),
        ]
        for name, line in expected:
            assert (name, line) in found, (
                f"missing outline item {name!r} at line {line}"
            )

    def test_outline_excludes_bare_type_references(self):
        # `struct Point` appears as a parameter type on lines 15/26; only
        # body-bearing specifiers are definitions
        items, _status = generate_outline(
            str(self.FIXTURE), _read_fixture(self.FIXTURE)
        )
        struct_lines = [i.line_number for i in items if i.type == "struct"]
        assert struct_lines == [3, 8]

    def test_enclosing_function_returns_function(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 17
        )
        assert result is not None
        text, start, end, label = result
        assert "distance_squared()" in label
        assert start == 15
        assert end == 19
        assert "dy * dy" in text

    def test_enclosing_skips_type_reference_in_body(self):
        # Line 26 declares `struct Shape shape = ...` inside main(); the
        # bodyless struct reference must not shadow the enclosing function
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 26
        )
        assert result is not None
        _, start, end, label = result
        assert "main()" in label
        assert start == 25
        assert end == 30

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 17)
        assert "function distance_squared()" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.c"
        broken.write_text("int broken(:\n")
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"


class TestCppSupport:
    """C++ (`.cpp` and friends) semantic navigation via tree-sitter-cpp."""

    FIXTURE = _TEST_DATA_DIR / "cpp" / "greeter.cpp"

    def test_extensions_registered(self):
        for ext in (".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx"):
            assert SUPPORTED_LANGUAGES[ext] == "cpp"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".cpp")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        expected = [
            ("namespace demo", 4),
            ("class Greeter", 6),
            ("Greeter()", 8),
            ("greet()", 10),
            ("struct Metrics", 18),
            ("record()", 22),
        ]
        for name, line in expected:
            assert (name, line) in found, (
                f"missing outline item {name!r} at line {line}"
            )

    def test_enclosing_method_returns_method_then_class(self):
        # Line 11 is inside the greet() method body
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 11
        )
        assert result is not None
        _, start, end, label = result
        assert "greet()" in label
        assert start == 10
        assert end == 12

        parent = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 11, depth=2
        )
        assert parent is not None
        assert "class Greeter" in parent[3]

    def test_enclosing_depth3_returns_namespace(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 11, depth=3
        )
        assert result is not None
        _, start, end, label = result
        assert "namespace demo" in label
        assert start == 4

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 11)
        assert "function greet()" in context
        assert "class Greeter" in context
        assert "namespace demo" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.cpp"
        broken.write_text("class Broken {\n  int method(:\n};\n")
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"


class TestRubySupport:
    """Ruby (`.rb`) semantic navigation via tree-sitter-ruby."""

    FIXTURE = _TEST_DATA_DIR / "ruby" / "task-runner.rb"

    def test_extension_registered(self):
        assert SUPPORTED_LANGUAGES[".rb"] == "ruby"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".rb")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        expected = [
            ("module Jobs", 3),
            ("class TaskRunner", 4),
            ("def initialize", 7),
            ("def add", 11),
            ("def self.merge", 15),
        ]
        for name, line in expected:
            assert (name, line) in found, (
                f"missing outline item {name!r} at line {line}"
            )

    def test_enclosing_method_returns_method_then_class(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 12
        )
        assert result is not None
        _, start, end, label = result
        assert "def add" in label
        assert start == 11
        assert end == 13

        parent = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 12, depth=2
        )
        assert parent is not None
        assert "class TaskRunner" in parent[3]

    def test_enclosing_singleton_method(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 17
        )
        assert result is not None
        _, start, end, label = result
        assert "def self.merge" in label
        assert start == 15
        assert end == 20

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 12)
        assert "def add" in context
        assert "class TaskRunner" in context
        assert "module Jobs" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.rb"
        broken.write_text("def broken(:\n  1\nend\n")
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"


class TestPhpSupport:
    """PHP (`.php`) semantic navigation via tree-sitter-php."""

    FIXTURE = _TEST_DATA_DIR / "php" / "order-repository.php"

    def test_extension_registered(self):
        assert SUPPORTED_LANGUAGES[".php"] == "php"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".php")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        expected = [
            ("interface OrderSource", 5),
            ("  all()", 7),
            ("trait Timestamped", 10),
            ("  stamp()", 12),
            ("class OrderRepository", 18),
            ("property $orders", 22),
            ("  add()", 24),
            ("  all()", 29),
            ("function make_repository()", 35),
        ]
        for name, line in expected:
            assert (name, line) in found, (
                f"missing outline item {name!r} at line {line}"
            )

    def test_enclosing_method_returns_method_then_class(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 26
        )
        assert result is not None
        _, start, end, label = result
        assert "add()" in label
        assert start == 24
        assert end == 27

        parent = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 26, depth=2
        )
        assert parent is not None
        assert "class OrderRepository" in parent[3]

    def test_enclosing_top_level_function(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 37
        )
        assert result is not None
        _, start, end, label = result
        assert "function make_repository()" in label
        assert start == 35
        assert end == 38

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 26)
        assert "method add()" in context
        assert "class OrderRepository" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.php"
        broken.write_text("<?php\nclass Broken {\n    function broken(:\n")
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"


class TestKotlinSupport:
    """Kotlin (`.kt`/`.kts`) semantic navigation via tree-sitter-kotlin."""

    FIXTURE = _TEST_DATA_DIR / "kotlin" / "shape-utils.kt"

    def test_extensions_registered(self):
        assert SUPPORTED_LANGUAGES[".kt"] == "kotlin"
        assert SUPPORTED_LANGUAGES[".kts"] == "kotlin"

    def test_outline_supported(self):
        assert outline_supported(str(self.FIXTURE))

    def test_parser_loads_and_parses_cleanly(self):
        parser = get_language_parser(".kt")
        assert parser is not None
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert tree is not None
        assert not tree.root_node.has_error

    def test_outline_definitions_and_line_numbers(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number, item.type) for item in items}
        expected = [
            # The grammar has no interface_declaration: interfaces are
            # class_declaration nodes with an interface keyword child
            ("interface Surface", 3, "interface"),
            ("fun area()", 4, "function"),
            ("class Rect", 7, "class"),
            ("fun area()", 8, "function"),
            ("object Registry", 11, "object"),
            ("class Kind", 15, "class"),
            ("fun describe()", 17, "function"),
        ]
        for name, line, item_type in expected:
            entry = (name, line, item_type)
            assert entry in found, f"missing outline item {name!r} at line {line}"

    def test_enclosing_interface_function_returns_interface_at_depth2(self):
        # Line 4 is the fun area() signature inside the interface body
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 4
        )
        assert result is not None
        _, start, end, label = result
        assert "fun area()" in label
        assert start == 4

        parent = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 4, depth=2
        )
        assert parent is not None
        assert "interface Surface" in parent[3]

    def test_enclosing_function_returns_function(self):
        result = find_enclosing_definition(
            str(self.FIXTURE), _read_fixture(self.FIXTURE), 18
        )
        assert result is not None
        text, start, end, label = result
        assert "fun describe()" in label
        assert start == 17
        assert end == 19
        assert "surface.area()" in text

    def test_semantic_context_agrees_with_outline(self):
        tree = parse_file_content(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        context = extract_semantic_context(tree, 8)
        assert "function area()" in context
        assert "class Rect" in context

    def test_broken_syntax_reports_parse_failed(self, tmp_path: Path):
        broken = tmp_path / "broken.kt"
        broken.write_text("fun broken(:\n")
        result = get_overview(str(broken))
        assert result["outline_status"] == "parse_failed"


class TestJsMethodDefinitionConsistency:
    """JS class methods must be outlined and named on every label path.

    Regression: the outline and semantic-context branches only accepted an
    ``identifier`` name child, but the JS grammar puts method names in a
    ``property_identifier`` - so outlines missed class methods entirely
    while read_enclosing reported them.
    """

    FIXTURE = _TEST_DATA_DIR / "javascript" / "nested_arrow.js"

    def test_outline_contains_class_methods(self):
        items, status = generate_outline(str(self.FIXTURE), _read_fixture(self.FIXTURE))
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        assert ("  def on()", 10) in found
        assert ("  def constructor()", 6) in found
        assert ("class EventEmitter", 5) in found

    def test_labels_agree_across_paths(self):
        content = _read_fixture(self.FIXTURE)
        tree = parse_file_content(str(self.FIXTURE), content)
        # Line 12 is inside the on() method body
        context = extract_semantic_context(tree, 12)
        assert "method on()" in context
        enclosing = find_enclosing_definition(str(self.FIXTURE), content, 12)
        assert enclosing is not None
        assert "on()" in enclosing[3]


class TestNameFieldExtraction:
    """Definition names come from the grammar's ``name`` field first.

    Regression: child-order scans picked up leading type identifiers
    (C# ``public User Load()`` outlined as ``User()``) and missed names
    the grammars model as non-identifier nodes (Ruby setters, operators,
    scope-qualified classes, singleton receivers).
    """

    def test_csharp_method_uses_declared_name(self):
        content = (
            "public class Repo {\n"
            "    public User Load(int id) {\n"
            "        return null;\n"
            "    }\n"
            "}\n"
        )
        items, status = generate_outline("repo.cs", content)
        assert status == "semantic"
        names = [item.name for item in items]
        assert "  Load()" in names
        assert "  User()" not in names

    def test_csharp_property_uses_declared_name(self):
        content = "public class Repo {\n    public User Current { get; }\n}\n"
        items, _ = generate_outline("repo.cs", content)
        names = [item.name for item in items]
        assert "property Current" in names
        assert "property User" not in names

    def test_java_method_uses_declared_name(self):
        content = (
            "public class Repo {\n"
            "    public User load() {\n"
            "        return null;\n"
            "    }\n"
            "}\n"
        )
        items, _ = generate_outline("repo.java", content)
        names = [item.name for item in items]
        assert "  load()" in names
        assert "  User()" not in names

    def test_ruby_setter_and_operator_methods_in_outline(self):
        content = (
            "class C\n"
            "  def value=(x)\n"
            "    @v = x\n"
            "  end\n"
            "\n"
            "  def [](i)\n"
            "    @v[i]\n"
            "  end\n"
            "end\n"
        )
        items, status = generate_outline("c.rb", content)
        assert status == "semantic"
        names = [item.name for item in items]
        assert "def value=" in names
        assert "def []" in names

    def test_ruby_singleton_receiver_preserved_in_outline(self):
        content = (
            "class C\n"
            "  def worker.run\n"
            "    1\n"
            "  end\n"
            "\n"
            "  def self.other\n"
            "    2\n"
            "  end\n"
            "end\n"
        )
        items, _ = generate_outline("c.rb", content)
        names = [item.name for item in items]
        assert "def worker.run" in names
        assert "def self.other" in names
        assert "def self.worker" not in names

    def test_ruby_singleton_labels_agree_across_paths(self):
        content = "class C\n  def worker.run\n    1\n  end\nend\n"
        enclosing = find_enclosing_definition("c.rb", content, 2)
        assert enclosing is not None
        assert enclosing[3] == "def worker.run"

    def test_ruby_qualified_names_in_outline(self):
        content = "class A::B\n  def m\n  end\nend\n\nmodule M::N\n  X = 1\nend\n"
        items, status = generate_outline("q.rb", content)
        assert status == "semantic"
        names = [item.name for item in items]
        assert "class A::B" in names
        assert "module M::N" in names

    def test_ruby_qualified_enclosing_label(self):
        content = "class A::B\n  def m\n  end\nend\n"
        enclosing = find_enclosing_definition("q.rb", content, 2)
        assert enclosing is not None
        assert enclosing[3] == "def m"
        outer = find_enclosing_definition("q.rb", content, 2, depth=2)
        assert outer is not None
        assert outer[3] == "class A::B"

    def test_ruby_class_decl_line_enclosing_returns_full_class(self):
        content = "class Outer\n  def m\n    1\n  end\nend\n"
        enclosing = find_enclosing_definition("outer.rb", content, 1)
        assert enclosing is not None
        assert enclosing[3] == "class Outer"
        assert (enclosing[1], enclosing[2]) == (1, 5)

    def test_ruby_module_decl_line_enclosing_returns_full_module(self):
        content = "module Outer\n  def m\n  end\nend\n"
        enclosing = find_enclosing_definition("outer.rb", content, 1)
        assert enclosing is not None
        assert enclosing[3] == "module Outer"
        assert (enclosing[1], enclosing[2]) == (1, 4)

    def test_csharp_class_decl_line_enclosing_returns_full_class(self):
        content = "class Outer {\n    public void M() {\n    }\n}\n"
        enclosing = find_enclosing_definition("outer.cs", content, 1)
        assert enclosing is not None
        assert enclosing[3] == "class Outer"
        assert (enclosing[1], enclosing[2]) == (1, 4)

    def test_field_name_decode_error_returns_none(self):
        node = MagicMock()
        field = MagicMock()
        field.text.decode.side_effect = UnicodeDecodeError("utf-8", b"", 0, 1, "err")
        node.child_by_field_name.return_value = field
        assert extract_node_name(node, "identifier") is None

    def test_rust_outline_has_no_phantom_impl_from_keyword(self):
        content = (
            "struct Point {\n"
            "    x: i32,\n"
            "}\n"
            "\n"
            "impl Point {\n"
            "    fn new() -> Point {\n"
            "        Point { x: 0 }\n"
            "    }\n"
            "}\n"
        )
        items, status = generate_outline("point.rs", content)
        assert status == "semantic"
        names = [item.name for item in items]
        assert names.count("impl block") == 1


class TestDefinitionEligibility:
    """Which nodes count as definitions: Kotlin member properties, local
    vals, C/C++ typedefs, and header prototypes."""

    KOTLIN_MEMBERS = (
        "class Shape {\n"
        "    val created: Int = 0\n"
        "    fun area(): Int {\n"
        "        val local = 5\n"
        "        return local\n"
        "    }\n"
        "}\n"
    )

    def test_kotlin_member_property_in_outline(self):
        items, status = generate_outline("shape.kt", self.KOTLIN_MEMBERS)
        assert status == "semantic"
        names = [item.name for item in items]
        assert "property created" in names
        assert "property local" not in names

    def test_kotlin_interface_member_property_in_outline(self):
        content = "interface S {\n    val count: Int\n    fun area(): Int\n}\n"
        items, _ = generate_outline("s.kt", content)
        assert "property count" in [item.name for item in items]

    def test_kotlin_member_property_enclosing_label(self):
        content = "class Shape {\n    val created: Int = 0\n}\n"
        enclosing = find_enclosing_definition("shape.kt", content, 2)
        assert enclosing is not None
        assert enclosing[3] == "property created"
        assert (enclosing[1], enclosing[2]) == (2, 2)

    def test_kotlin_local_property_enclosing_returns_function(self):
        enclosing = find_enclosing_definition("shape.kt", self.KOTLIN_MEMBERS, 4)
        assert enclosing is not None
        assert enclosing[3] == "fun area()"
        assert (enclosing[1], enclosing[2]) == (3, 6)

    def test_kotlin_lambda_local_property_excluded_from_outline(self):
        content = (
            "class S {\n"
            "    fun area(): Int {\n"
            "        val f = {\n"
            "            val inner = 5\n"
            "            inner\n"
            "        }\n"
            "        return f()\n"
            "    }\n"
            "}\n"
        )
        items, status = generate_outline("lambda.kt", content)
        assert status == "semantic"
        assert "property inner" not in [item.name for item in items]

    def test_kotlin_lambda_local_property_enclosing_returns_function(self):
        content = (
            "class S {\n"
            "    fun area(): Int {\n"
            "        val f = {\n"
            "            val inner = 5\n"
            "            inner\n"
            "        }\n"
            "        return f()\n"
            "    }\n"
            "}\n"
        )
        enclosing = find_enclosing_definition("lambda.kt", content, 4)
        assert enclosing is not None
        assert enclosing[3] == "fun area()"

    def test_typedef_anonymous_struct_outlined(self):
        content = "typedef struct {\n    int x;\n} Point;\n"
        items, status = generate_outline("geom.c", content)
        assert status == "semantic"
        assert ("typedef Point", 1) in {(i.name, i.line_number) for i in items}

    def test_typedef_names_outlined(self):
        content = "typedef int StatusCode;\ntypedef char *Buffer;\n"
        items, _ = generate_outline("types.h", content)
        names = [item.name for item in items]
        assert "typedef StatusCode" in names
        assert "typedef Buffer" in names

    def test_typedef_enclosing_label(self):
        content = "typedef struct {\n    int x;\n} Point;\n"
        enclosing = find_enclosing_definition("geom.c", content, 2, depth=2)
        assert enclosing is not None
        assert enclosing[3] == "typedef Point"

    def test_c_prototypes_in_outline(self):
        content = "int count(const char *text);\nvoid reset(void);\n"
        items, status = generate_outline("api.h", content)
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        assert ("count()", 1) in found
        assert ("reset()", 2) in found

    def test_c_pointer_returning_prototypes_in_outline(self):
        content = "const char *get_name(void);\nchar *buf_dup(const char *s);\n"
        items, status = generate_outline("api.h", content)
        assert status == "semantic"
        found = {(item.name, item.line_number) for item in items}
        assert ("get_name()", 1) in found
        assert ("buf_dup()", 2) in found

    def test_c_pointer_returning_function_pointer_excluded(self):
        content = "void *(*factory)(int x);\n"
        items, _ = generate_outline("api.h", content)
        assert [item.name for item in items] == []

    def test_c_function_pointer_variable_excluded_from_outline(self):
        content = "void (*cb)(int x);\n"
        items, _ = generate_outline("api.h", content)
        assert [item.name for item in items] == []

    def test_c_function_pointer_typedef_excluded_from_outline(self):
        content = "typedef void (*handler)(int x);\n"
        items, _ = generate_outline("api.h", content)
        assert [item.name for item in items] == []

    def test_cpp_prototype_in_outline(self):
        content = "namespace util {\n    int count(const char *text);\n}\n"
        items, status = generate_outline("util.hpp", content)
        assert status == "semantic"
        names = [item.name for item in items]
        assert "namespace util" in names
        assert "count()" in names
