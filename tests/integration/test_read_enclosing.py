"""Integration tests for read_enclosing tool.

End-to-end tests exercising the full tool path for enclosing definition
lookup and fallback context window.
"""

from pathlib import Path

from src.tools import read_enclosing


class TestReadEnclosingIntegration:
    """Integration tests for the read_enclosing tool."""

    @property
    def test_data_dir(self) -> Path:
        return Path(__file__).parent.parent / "test_data"

    def test_enclosing_read_on_python_file(self):
        """Enclosing read returns correct dict shape for a Python function."""
        python_file = self.test_data_dir / "python" / "django-models.py"
        # Line 62 is inside __repr__ of the Deferred class
        result = read_enclosing(str(python_file), line=62)

        assert isinstance(result["content"], str)
        assert len(result["content"]) > 0
        assert isinstance(result["start_line"], int)
        assert isinstance(result["end_line"], int)
        assert result["start_line"] <= result["end_line"]
        assert result["mode"] == "enclosing"
        assert isinstance(result["enclosing_symbol"], str)
        assert len(result["enclosing_symbol"]) > 0
        assert result["lines_returned"] == result["end_line"] - result["start_line"] + 1
        assert result["total_lines"] > 0

    def test_fallback_on_non_code_file(self):
        """Fallback returns context_window mode for non-code files."""
        md_file = self.test_data_dir / "markdown" / "fastapi-docs.md"
        result = read_enclosing(str(md_file), line=5, context_lines=20)

        assert result["mode"] == "context_window"
        assert result["enclosing_symbol"] is None
        assert isinstance(result["content"], str)
        assert len(result["content"]) > 0
        assert result["lines_returned"] <= 20


class TestReadEnclosingLanguages:
    """Tool-path enclosing reads across the v0.5.0 language wave."""

    @property
    def test_data_dir(self) -> Path:
        return Path(__file__).parent.parent / "test_data"

    def test_enclosing_read_on_csharp_method(self):
        csharp_file = self.test_data_dir / "csharp" / "inventory-service.cs"
        # Line 35 is inside the Value() method body
        result = read_enclosing(str(csharp_file), line=35)
        assert result["mode"] == "enclosing"
        assert "Value()" in result["enclosing_symbol"]
        assert result["start_line"] <= 35 <= result["end_line"]

    def test_enclosing_read_on_powershell_function(self):
        ps_file = self.test_data_dir / "powershell" / "deploy-pipeline.ps1"
        # Line 7 is inside the Resolve-Target function body
        result = read_enclosing(str(ps_file), line=7)
        assert result["mode"] == "enclosing"
        assert "Resolve-Target" in result["enclosing_symbol"]
        assert result["start_line"] <= 7 <= result["end_line"]

    def test_enclosing_read_on_bash_function(self):
        bash_file = self.test_data_dir / "bash" / "backup-runner.sh"
        # Line 16 is inside the copy_database function body
        result = read_enclosing(str(bash_file), line=16)
        assert result["mode"] == "enclosing"
        assert "copy_database()" in result["enclosing_symbol"]
        assert result["start_line"] <= 16 <= result["end_line"]

    def test_enclosing_read_on_c_function(self):
        c_file = self.test_data_dir / "c" / "geometry.c"
        # Line 17 is inside the distance_squared function body
        result = read_enclosing(str(c_file), line=17)
        assert result["mode"] == "enclosing"
        assert "distance_squared()" in result["enclosing_symbol"]
        assert result["start_line"] <= 17 <= result["end_line"]

    def test_enclosing_read_on_cpp_method(self):
        cpp_file = self.test_data_dir / "cpp" / "greeter.cpp"
        # Line 11 is inside the greet() method body
        result = read_enclosing(str(cpp_file), line=11)
        assert result["mode"] == "enclosing"
        assert "greet()" in result["enclosing_symbol"]
        assert result["start_line"] <= 11 <= result["end_line"]

    def test_enclosing_read_on_ruby_method(self):
        ruby_file = self.test_data_dir / "ruby" / "task-runner.rb"
        # Line 12 is inside the add method body
        result = read_enclosing(str(ruby_file), line=12)
        assert result["mode"] == "enclosing"
        assert "def add" in result["enclosing_symbol"]
        assert result["start_line"] <= 12 <= result["end_line"]

    def test_enclosing_read_on_php_method(self):
        php_file = self.test_data_dir / "php" / "order-repository.php"
        # Line 26 is inside the add() method body
        result = read_enclosing(str(php_file), line=26)
        assert result["mode"] == "enclosing"
        assert "add()" in result["enclosing_symbol"]
        assert result["start_line"] <= 26 <= result["end_line"]

    def test_enclosing_read_on_kotlin_function(self):
        kotlin_file = self.test_data_dir / "kotlin" / "shape-utils.kt"
        # Line 18 is inside the describe() function body
        result = read_enclosing(str(kotlin_file), line=18)
        assert result["mode"] == "enclosing"
        assert "fun describe()" in result["enclosing_symbol"]
        assert result["start_line"] <= 18 <= result["end_line"]
