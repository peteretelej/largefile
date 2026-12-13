"""Tree-sitter integration for semantic analysis and AST parsing."""

import re
from pathlib import Path
from typing import Any

from .config import config
from .data_models import OutlineItem
from .exceptions import TreeSitterError

# Node types that represent definitions (functions, classes, methods, etc.)
DEFINITION_NODE_TYPES: frozenset[str] = frozenset(
    {
        "function_definition",
        "class_definition",
        "method_definition",
        "class_declaration",
        "method_declaration",
        "constructor_declaration",
        "struct_item",
        "impl_item",
        "interface_declaration",
        "enum_declaration",
        "annotation_type_declaration",
        "function_declaration",
        "function_item",
        "arrow_function",
        "property_declaration",
        "record_declaration",
        "struct_declaration",
        "function_statement",
        "class_statement",
        "enum_statement",
        "class_method_definition",
        "class_property_definition",
        "struct_specifier",
        "enum_specifier",
        "class_specifier",
        "namespace_definition",
        "method",
        "singleton_method",
        "class",
        "module",
        "trait_declaration",
        "object_declaration",
        "type_definition",
    }
)

# C/C++ specifiers double as plain type references when they carry no
# body; only the body-bearing ones are definitions
_BODY_REQUIRED_SPECIFIERS = frozenset(
    {"struct_specifier", "enum_specifier", "class_specifier"}
)

# Language mappings for supported file extensions
SUPPORTED_LANGUAGES = {
    ".py": "python",
    ".js": "javascript",
    ".jsx": "javascript",
    ".ts": "typescript",
    ".tsx": "tsx",
    ".rs": "rust",
    ".go": "go",
    ".java": "java",
    ".cs": "c_sharp",
    ".ps1": "powershell",
    ".psm1": "powershell",
    ".sh": "bash",
    ".bash": "bash",
    ".c": "c",
    ".h": "c",
    ".cpp": "cpp",
    ".cc": "cpp",
    ".cxx": "cpp",
    ".hpp": "cpp",
    ".hh": "cpp",
    ".hxx": "cpp",
    ".rb": "ruby",
    ".php": "php",
    ".kt": "kotlin",
    ".kts": "kotlin",
}

# Shell script extensions: function_definition labels use bare ``name()``
_SHELL_EXTENSIONS = frozenset({".sh", ".bash"})

# C/C++ extensions: function_definition labels use bare ``name()`` too
_C_FAMILY_EXTENSIONS = frozenset(
    {".c", ".h", ".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx"}
)

_BARE_NAME_EXTENSIONS = _SHELL_EXTENSIONS | _C_FAMILY_EXTENSIONS

# Extensions handled by the Markdown heading extractor
MARKDOWN_EXTENSIONS = frozenset({".md", ".markdown"})


def is_tree_sitter_available() -> bool:
    """Check if tree-sitter is available and enabled."""
    if not config.enable_tree_sitter:
        return False

    try:
        import tree_sitter  # noqa: F401

        return True
    except ImportError:
        return False


def get_language_parser(file_extension: str) -> Any | None:
    """Get tree-sitter parser for a file extension."""
    if not is_tree_sitter_available():
        return None

    language_name = SUPPORTED_LANGUAGES.get(file_extension.lower())
    if not language_name:
        return None

    try:
        import tree_sitter

        # Import the specific language module and get language capsule
        language_capsule = None
        if language_name == "python":
            import tree_sitter_python

            language_capsule = tree_sitter_python.language()
        elif language_name == "javascript":
            import tree_sitter_javascript

            language_capsule = tree_sitter_javascript.language()
        elif language_name == "typescript":
            import tree_sitter_typescript

            language_capsule = tree_sitter_typescript.language_typescript()
        elif language_name == "tsx":
            import tree_sitter_typescript

            language_capsule = tree_sitter_typescript.language_tsx()
        elif language_name == "rust":
            import tree_sitter_rust

            language_capsule = tree_sitter_rust.language()
        elif language_name == "go":
            import tree_sitter_go

            language_capsule = tree_sitter_go.language()
        elif language_name == "java":
            import tree_sitter_java

            language_capsule = tree_sitter_java.language()
        elif language_name == "c_sharp":
            import tree_sitter_c_sharp

            language_capsule = tree_sitter_c_sharp.language()
        elif language_name == "powershell":
            import tree_sitter_powershell

            language_capsule = tree_sitter_powershell.language()
        elif language_name == "bash":
            import tree_sitter_bash

            language_capsule = tree_sitter_bash.language()
        elif language_name == "c":
            import tree_sitter_c

            language_capsule = tree_sitter_c.language()
        elif language_name == "cpp":
            import tree_sitter_cpp

            language_capsule = tree_sitter_cpp.language()
        elif language_name == "ruby":
            import tree_sitter_ruby

            language_capsule = tree_sitter_ruby.language()
        elif language_name == "php":
            import tree_sitter_php

            # Newer tree-sitter-php wheels expose language_php for full
            # PHP (language_php_only handles embedded PHP)
            language_capsule = tree_sitter_php.language_php()
        elif language_name == "kotlin":
            import tree_sitter_kotlin

            language_capsule = tree_sitter_kotlin.language()
        else:
            return None

        # Create Language object from capsule and parser
        language = tree_sitter.Language(language_capsule)
        parser = tree_sitter.Parser(language)
        return parser

    except ImportError as e:
        raise TreeSitterError(
            f"Language parser not available for {language_name}"
        ) from e
    except Exception as e:
        raise TreeSitterError(
            f"Failed to create parser for {language_name}: {e}"
        ) from e


def parse_file_content(file_path: str, content: str) -> Any | None:
    """Parse file content with tree-sitter and return AST."""
    file_extension = Path(file_path).suffix
    parser = get_language_parser(file_extension)

    if not parser:
        return None

    try:
        # Parse the content
        tree = parser.parse(bytes(content, "utf-8"))
        return tree
    except Exception as e:
        raise TreeSitterError(f"Failed to parse {file_path}: {e}") from e


def extract_semantic_context(tree: Any, line_number: int) -> str:
    """Extract semantic context for a given line number."""
    if not tree:
        return f"Line {line_number}"

    try:
        # Convert to 0-based indexing for tree-sitter
        target_line = line_number - 1

        # Find the node that contains this line
        root_node = tree.root_node
        containing_node = find_node_at_line(root_node, target_line)

        if containing_node:
            context_parts = []

            # Walk up the tree to build context
            current_node = containing_node
            while current_node and current_node != root_node:
                node_context = get_node_context(current_node)
                if node_context:
                    context_parts.append(node_context)
                current_node = current_node.parent

            if context_parts:
                return " → ".join(reversed(context_parts))

        return f"Line {line_number}"

    except Exception:
        # Fall back to simple line context
        return f"Line {line_number}"


def find_node_at_line(node: Any, target_line: int) -> Any | None:
    """Find the most specific node that contains the target line."""
    if not node:
        return None

    # Tree-sitter end_point is exclusive: a node ending at column 0 of the
    # next line (e.g. C/C++/C# preprocessor directives including their trailing
    # newline) belongs to the previous line, not target_line.
    end_row = node.end_point[0]
    if end_row > node.start_point[0] and node.end_point[1] == 0:
        end_row -= 1

    # Check if this node contains the target line
    if node.start_point[0] <= target_line <= end_row:
        # Check children first (more specific). Anonymous tokens (keywords,
        # operators) are skipped so a `class` keyword token never shadows
        # the definition node that contains it.
        for child in node.children:
            if not child.is_named:
                continue
            child_result = find_node_at_line(child, target_line)
            if child_result:
                return child_result

        # If no child contains it, this node is the best match
        return node

    return None


def get_node_context(node: Any) -> str | None:
    """Get a human-readable context description for a node."""
    if not node:
        return None

    node_type = node.type

    # Handle different node types
    if node_type == "function_definition":
        # Python uses a direct identifier child; shell and PHP grammars
        # keep the name elsewhere (word / name) - see the shared helper
        name_node_text = _extract_function_definition_name(node)

        if name_node_text:
            return f"function {name_node_text}()"
        return "function"

    elif node_type == "class_definition":
        # Try to get class name
        name_node = None
        for child in node.children:
            if child.type == "identifier":
                name_node = child
                break

        if name_node:
            return f"class {name_node.text.decode('utf-8')}"
        return "class"

    elif node_type == "method_definition":
        # JS/TS class methods; the name node is a property_identifier
        name = extract_node_name(node, ("identifier", "property_identifier"))
        return f"method {name}()" if name else "method"

    elif node_type in ["if_statement", "if"]:
        return "if statement"

    elif node_type in ["for_statement", "for"]:
        return "for loop"

    elif node_type in ["while_statement", "while"]:
        return "while loop"

    elif node_type == "try_statement":
        return "try block"

    elif node_type == "except_clause":
        return "except block"

    elif node_type == "with_statement":
        return "with block"

    elif node_type in ["struct_item", "struct"]:
        return "struct"

    elif node_type in ["impl_item", "impl"]:
        return "impl block"

    elif node_type in _BODY_REQUIRED_SPECIFIERS:
        # C/C++: bare type references share these node types, so only
        # body-bearing specifiers are definitions
        if node.child_by_field_name("body") is None:
            return None
        name = extract_node_name(node, "type_identifier")
        kind = {
            "struct_specifier": "struct",
            "enum_specifier": "enum",
            "class_specifier": "class",
        }[node_type]
        return f"{kind} {name}" if name else kind

    elif node_type == "type_definition":
        # C/C++ typedefs; the declarator carries the new type name
        name = _extract_type_definition_name(node)
        return f"typedef {name}" if name else "typedef"

    elif node_type == "namespace_definition":
        # C++ namespaces
        name = extract_node_name(node, "namespace_identifier")
        return f"namespace {name}" if name else "namespace"

    elif node_type == "interface_declaration":
        name = extract_node_name(node, ("type_identifier", "identifier", "name"))
        return f"interface {name}" if name else "interface"

    elif node_type == "class_declaration":
        # Kotlin models interfaces as class_declaration nodes
        kotlin_interface = _kotlin_interface_name(node)
        if kotlin_interface:
            return f"interface {kotlin_interface}"
        name = extract_node_name(node, ("identifier", "name"))
        return f"class {name}" if name else "class"

    elif node_type == "method_declaration":
        # Java uses identifier for the name; Go field_identifier; PHP name
        name = extract_node_name(node, ("identifier", "field_identifier", "name"))
        return f"method {name}()" if name else "method"

    elif node_type == "method":
        # Ruby instance methods
        name = extract_node_name(node, "identifier")
        return f"def {name}" if name else "def"

    elif node_type == "singleton_method":
        # Ruby class methods (def self.name, def worker.run)
        return _ruby_singleton_label(node) or "def self."

    elif node_type == "class":
        # Ruby classes
        name = extract_node_name(node, "constant")
        return f"class {name}" if name else "class"

    elif node_type == "module":
        # Ruby modules
        name = extract_node_name(node, "constant")
        return f"module {name}" if name else "module"

    elif node_type == "trait_declaration":
        # PHP traits
        name = extract_node_name(node, "name")
        return f"trait {name}" if name else "trait"

    elif node_type == "object_declaration":
        # Kotlin objects
        name = extract_node_name(node, "identifier")
        return f"object {name}" if name else "object"

    elif node_type == "function_declaration":
        # Go top-level funcs and JS/TS function declarations
        name = extract_node_name(node, "identifier")
        return f"function {name}()" if name else "function"

    elif node_type == "function_item":
        # Rust fn definitions
        name = extract_node_name(node, "identifier")
        return f"fn {name}()" if name else "fn"

    elif node_type == "constructor_declaration":
        name = extract_node_name(node, "identifier")
        return f"constructor {name}()" if name else "constructor"

    elif node_type == "enum_declaration":
        name = extract_node_name(node, ("identifier", "name"))
        return f"enum {name}" if name else "enum"

    elif node_type == "annotation_type_declaration":
        name = extract_node_name(node, "identifier")
        return f"@interface {name}" if name else "@interface"

    elif node_type == "property_declaration":
        # C# class properties; PHP grammars share the node type
        name = _extract_property_name(node)
        return f"property {name}" if name else "property"

    elif node_type == "record_declaration":
        # C# records
        name = extract_node_name(node, ("identifier", "name"))
        return f"record {name}" if name else "record"

    elif node_type == "struct_declaration":
        # C# structs
        name = extract_node_name(node, ("identifier", "name"))
        return f"struct {name}" if name else "struct"

    elif node_type == "function_statement":
        # PowerShell functions
        name = extract_node_name(node, "function_name")
        return f"function {name}()" if name else "function"

    elif node_type in ["class_statement", "enum_statement"]:
        # PowerShell class and enum statements
        name = extract_node_name(node, "simple_name")
        kind = "class" if node_type == "class_statement" else "enum"
        return f"{kind} {name}" if name else kind

    elif node_type == "class_method_definition":
        # PowerShell class methods
        name = extract_node_name(node, "simple_name")
        return f"method {name}()" if name else "method"

    elif node_type == "class_property_definition":
        # PowerShell class properties (name is a $variable)
        name = extract_node_name(node, "variable")
        return f"property {name}" if name else "property"

    # Return None for nodes we don't have specific handling for
    return None


def _flatten_outline_items(items: list[OutlineItem]) -> list[OutlineItem]:
    """Flatten a hierarchical outline tree into a sorted flat list."""
    flat: list[OutlineItem] = []
    for item in items:
        flat.append(item)
        if item.children:
            flat.extend(_flatten_outline_items(item.children))
    return flat


def outline_supported(file_path: str) -> bool:
    """Check whether any parser or extractor handles this file extension."""
    extension = Path(file_path).suffix.lower()
    return extension in SUPPORTED_LANGUAGES or extension in MARKDOWN_EXTENSIONS


# ATX headings: up to three leading spaces; a closing hash sequence must be
# preceded by whitespace, so "# C#" keeps its title "C#" while "# Title #"
# strips the label
_ATX_HEADING_RE = re.compile(r"^ {0,3}(#{1,6})(?:\s+(.*?)(?:(?<=\s)#+)?)?\s*$")


# Fence lines: up to three leading spaces (a 4+-space-indented fence line is
# indented code, not a fence). An info string makes a line an opening fence
# only; CommonMark forbids info strings on closing fences.
_FENCE_RE = re.compile(r"^ {0,3}(?P<marker>`{3,}|~{3,})(?P<info>.*)$")


def _closes_fence(line: str, fence_char: str, open_len: int) -> bool:
    """True when the line closes the open fence: same character, at least
    as long as the opener, and no info string."""
    match = _FENCE_RE.match(line)
    if not match:
        return False
    marker = match.group("marker")
    return (
        marker[0] == fence_char
        and len(marker) >= open_len
        and not match.group("info").strip()
    )


def _split_markdown_lines(content: str) -> list[str]:
    """Split Markdown lines strictly on ``\\n`` (matching ``file_access._split_lines``)."""
    if not content:
        return []
    normalized = content.replace("\r\n", "\n").replace("\r", "\n")
    lines = normalized.split("\n")
    if normalized.endswith("\n"):
        lines.pop()
    return lines


def _extract_markdown_sections(
    lines: list[str],
) -> list[tuple[int, str, int, int]]:
    """Extract ATX heading sections as ``(level, title, start_line, end_line)``.

    Lines inside fenced code blocks (``` or ~~~) are skipped so commented-out
    or example ``#`` text is not mistaken for headings. Only a same-character,
    info-string-free fence line at least as long as the opener closes a block.
    Each heading's section runs through the line before the next heading of
    equal or higher level, or EOF if none follows.
    """
    headings: list[tuple[int, str, int]] = []
    open_fence: str | None = None
    open_len = 0
    for line_number, line in enumerate(lines, 1):
        if open_fence:
            if _closes_fence(line, open_fence, open_len):
                open_fence = None
            continue
        open_match = _FENCE_RE.match(line)
        if open_match:
            marker = open_match.group("marker")
            # CommonMark 4.5: backtick fence info strings cannot contain backticks
            if not (marker[0] == "`" and "`" in open_match.group("info")):
                open_fence = marker[0]
                open_len = len(marker)
                continue
        match = _ATX_HEADING_RE.match(line)
        if not match:
            continue
        level = len(match.group(1))
        title = (match.group(2) or "").strip()
        headings.append((level, title, line_number))

    total_lines = len(lines)
    end_lines = [total_lines] * len(headings)
    stack: list[int] = []
    for idx, (level, _title, line_number) in enumerate(headings):
        while stack and headings[stack[-1]][0] >= level:
            end_lines[stack.pop()] = line_number - 1
        stack.append(idx)

    return [
        (level, title, start_line, end_line)
        for (level, title, start_line), end_line in zip(
            headings, end_lines, strict=True
        )
    ]


def generate_markdown_outline(file_path: str, content: str) -> list[OutlineItem]:
    """Build an outline from ATX headings (``#`` to ``######``) with section bounds."""
    lines = _split_markdown_lines(content)
    return [
        OutlineItem(
            name=title or f"h{level}",
            type=f"h{level}",
            line_number=start_line,
            end_line=end_line,
            children=[],
            line_count=end_line - start_line + 1,
        )
        for level, title, start_line, end_line in _extract_markdown_sections(lines)
    ]


def _find_enclosing_markdown_section(
    content: str,
    target_line: int,
    depth: int,
) -> tuple[str, int, int, str] | None:
    """Find the enclosing ATX heading section for a 1-indexed line in Markdown."""
    lines = _split_markdown_lines(content)
    enclosing = [
        section
        for section in _extract_markdown_sections(lines)
        if section[2] <= target_line <= section[3]
    ]
    if not enclosing:
        return None
    level, title, start_line, end_line = enclosing[-min(depth, len(enclosing))]
    section_lines = lines[start_line - 1 : end_line]
    content_text = "\n".join(section_lines)
    if section_lines and section_lines[-1] == "":
        content_text += "\n"
    label = f"{'#' * level} {title}" if title else "#" * level
    return (content_text, start_line, end_line, label)


def generate_outline(file_path: str, content: str) -> tuple[list[OutlineItem], str]:
    """Generate a flat outline of definitions from AST.

    Returns (items, status) where status is "semantic" (a clean tree-sitter
    parse plus extraction, or the Markdown heading extractor, produced the
    outline), "text_fallback" (the semantic parse failed - errored, or
    finished with syntax errors - and generate_simple_outline produced the
    outline), or "empty" (the semantic path failed and the text fallback
    found nothing).
    """
    if Path(file_path).suffix.lower() in MARKDOWN_EXTENSIONS:
        return generate_markdown_outline(file_path, content), "semantic"

    def _fallback() -> tuple[list[OutlineItem], str]:
        items = generate_simple_outline(file_path, content)
        return (items, "text_fallback" if items else "empty")

    try:
        tree = parse_file_content(file_path, content)
    except Exception:
        return _fallback()

    if not tree:
        # Fall back to simple text-based outline
        return _fallback()

    # A parse that finished with ERROR/MISSING nodes did not cleanly
    # succeed: any outline items come from error recovery, so treat it as
    # a parse failure and return the plain-text fallback
    if tree.root_node.has_error:
        return _fallback()

    try:
        outline_items: list[OutlineItem] = []
        root_node = tree.root_node

        # Extract definitions (builds tree with children)
        extract_outline_items(root_node, outline_items, 0, file_path)

        # Return flat list sorted by line number
        return _flatten_outline_items(outline_items), "semantic"

    except Exception:
        # Fall back to simple outline on any error
        return _fallback()


def extract_outline_items(
    node: Any, items: list[OutlineItem], depth: int, file_path: str
) -> None:
    """Recursively extract outline items from AST nodes."""
    if not node:
        return

    # Check if this node represents a definition we care about
    outline_item = create_outline_item_from_node(node, depth, file_path)
    if outline_item:
        # Look for child definitions within this node's children
        child_items: list[OutlineItem] = []
        for child in node.children:
            extract_outline_items(child, child_items, depth + 1, file_path)
        outline_item.children = child_items
        items.append(outline_item)
        return

    # If this node isn't a definition, check its children
    for child in node.children:
        extract_outline_items(child, items, depth, file_path)


def create_outline_item_from_node(
    node: Any, depth: int, file_path: str
) -> OutlineItem | None:
    """Create an OutlineItem from an AST node if it represents a definition."""
    if not node:
        return None
    # Keyword tokens share node types with real definitions (the Rust
    # `impl` token has node type `impl`); only named nodes qualify.
    if not node.is_named:
        return None

    node_type = node.type

    # Map node types to outline items
    if node_type == "function_definition":
        # Python uses a direct identifier child; shell and C/C++ are
        # labeled bare ``name()``, PHP ``function name()``
        name = _extract_function_definition_name(node)
        if name:
            ext = Path(file_path).suffix.lower()
            if ext in _BARE_NAME_EXTENSIONS:
                label = f"{name}()"
            elif ext == ".php":
                label = f"function {name}()"
            else:
                label = f"def {name}()"
            return OutlineItem(
                name=label,
                type="function",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "class_definition":
        name = extract_node_name(node, "identifier")
        if name:
            return OutlineItem(
                name=f"class {name}",
                type="class",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "method_definition":
        # JS/TS class methods; the name node is a property_identifier
        name = extract_node_name(node, ("identifier", "property_identifier"))
        if name:
            return OutlineItem(
                name=f"  def {name}()",
                type="method",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "function_declaration":
        # Go top-level funcs and JS/TS/Kotlin function declarations; the
        # name node is a plain identifier in all three grammars
        name = extract_node_name(node, "identifier")
        if name:
            ext = Path(file_path).suffix.lower()
            if ext == ".go":
                label = f"func {name}()"
            elif ext in (".kt", ".kts"):
                label = f"fun {name}()"
            else:
                label = f"function {name}()"
            return OutlineItem(
                name=label,
                type="function",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "function_item":
        # Rust fn definitions
        name = extract_node_name(node, "identifier")
        if name:
            return OutlineItem(
                name=f"fn {name}()",
                type="function",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "import_statement" or node_type == "import_from_statement":
        # Get import text (first few characters)
        import_text = node.text.decode("utf-8")[:50]
        return OutlineItem(
            name=import_text,
            type="import",
            line_number=node.start_point[0] + 1,
            end_line=node.end_point[0] + 1,
            children=[],
            line_count=node.end_point[0] - node.start_point[0] + 1,
        )

    # Language-specific nodes
    elif node_type in ["struct_item", "struct"]:
        name = extract_node_name(node, ("type_identifier", "identifier"))
        if name:
            return OutlineItem(
                name=f"struct {name}",
                type="struct",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type in ["impl_item", "impl"]:
        return OutlineItem(
            name="impl block",
            type="impl",
            line_number=node.start_point[0] + 1,
            end_line=node.end_point[0] + 1,
            children=[],
            line_count=node.end_point[0] - node.start_point[0] + 1,
        )

    elif node_type in _BODY_REQUIRED_SPECIFIERS:
        # C/C++: bare type references share these node types, so only
        # body-bearing specifiers are definitions
        if node.child_by_field_name("body") is None:
            return None
        name = extract_node_name(node, "type_identifier")
        if name:
            kind = {
                "struct_specifier": "struct",
                "enum_specifier": "enum",
                "class_specifier": "class",
            }[node_type]
            return OutlineItem(
                name=f"{kind} {name}",
                type=kind,
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "namespace_definition":
        # C++ namespaces
        name = extract_node_name(node, "namespace_identifier")
        if name:
            return OutlineItem(
                name=f"namespace {name}",
                type="namespace",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "interface_declaration":
        name = extract_node_name(node, ("type_identifier", "identifier", "name"))
        if name:
            return OutlineItem(
                name=f"interface {name}",
                type="interface",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    # Java, TypeScript, PHP, and Kotlin declaration nodes
    elif node_type == "class_declaration":
        # Kotlin models interfaces as class_declaration nodes
        kotlin_interface = _kotlin_interface_name(node)
        if kotlin_interface:
            return OutlineItem(
                name=f"interface {kotlin_interface}",
                type="interface",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )
        name = extract_node_name(node, ("identifier", "name"))
        if name:
            return OutlineItem(
                name=f"class {name}",
                type="class",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "method_declaration":
        # Java uses identifier for the name; Go field_identifier; PHP name
        name = extract_node_name(node, ("identifier", "field_identifier", "name"))
        if name:
            return OutlineItem(
                name=f"  {name}()",
                type="method",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "method":
        # Ruby instance methods
        name = extract_node_name(node, "identifier")
        if name:
            return OutlineItem(
                name=f"def {name}",
                type="method",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "singleton_method":
        # Ruby class methods (def self.name, def worker.run)
        singleton_label = _ruby_singleton_label(node)
        if singleton_label:
            return OutlineItem(
                name=singleton_label,
                type="method",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "class":
        # Ruby classes
        name = extract_node_name(node, "constant")
        if name:
            return OutlineItem(
                name=f"class {name}",
                type="class",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "module":
        # Ruby modules
        name = extract_node_name(node, "constant")
        if name:
            return OutlineItem(
                name=f"module {name}",
                type="module",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "trait_declaration":
        # PHP traits
        name = extract_node_name(node, "name")
        if name:
            return OutlineItem(
                name=f"trait {name}",
                type="trait",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "object_declaration":
        # Kotlin objects
        name = extract_node_name(node, "identifier")
        if name:
            return OutlineItem(
                name=f"object {name}",
                type="object",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "constructor_declaration":
        name = extract_node_name(node, "identifier")
        if name:
            return OutlineItem(
                name=f"  {name}()",
                type="constructor",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "enum_declaration":
        name = extract_node_name(node, ("identifier", "name"))
        if name:
            return OutlineItem(
                name=f"enum {name}",
                type="enum",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "annotation_type_declaration":
        name = extract_node_name(node, "identifier")
        if name:
            return OutlineItem(
                name=f"@interface {name}",
                type="annotation_type",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "property_declaration":
        # C# class properties; PHP and Kotlin grammars share the node type.
        # Function-local Kotlin val/var declarations are not API surface.
        if _is_kotlin_local_property(node):
            return None
        name = _extract_property_name(node)
        if name:
            return OutlineItem(
                name=f"property {name}",
                type="property",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "type_definition":
        # C/C++ typedefs; anonymous typedef'd structs resolve through the
        # typedef's declarator
        name = _extract_type_definition_name(node)
        if name:
            return OutlineItem(
                name=f"typedef {name}",
                type="typedef",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "declaration":
        # C/C++ prototypes: function declarations without bodies give
        # headers a full API outline. Function-pointer variables resolve
        # through a parenthesized declarator and yield no name here.
        if Path(file_path).suffix.lower() not in _C_FAMILY_EXTENSIONS:
            return None
        name = _extract_c_declaration_name(node)
        if name:
            return OutlineItem(
                name=f"{name}()",
                type="function",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "record_declaration":
        # C# records
        name = extract_node_name(node, ("identifier", "name"))
        if name:
            return OutlineItem(
                name=f"record {name}",
                type="record",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "struct_declaration":
        # C# structs
        name = extract_node_name(node, ("identifier", "name"))
        if name:
            return OutlineItem(
                name=f"struct {name}",
                type="struct",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "function_statement":
        # PowerShell functions
        name = extract_node_name(node, "function_name")
        if name:
            return OutlineItem(
                name=f"function {name}",
                type="function",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type in ["class_statement", "enum_statement"]:
        # PowerShell class and enum statements
        name = extract_node_name(node, "simple_name")
        if name:
            kind = "class" if node_type == "class_statement" else "enum"
            return OutlineItem(
                name=f"{kind} {name}",
                type=kind,
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "class_method_definition":
        # PowerShell class methods
        name = extract_node_name(node, "simple_name")
        if name:
            return OutlineItem(
                name=f"  {name}()",
                type="method",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    elif node_type == "class_property_definition":
        # PowerShell class properties (name is a $variable)
        name = extract_node_name(node, "variable")
        if name:
            return OutlineItem(
                name=f"property {name}",
                type="property",
                line_number=node.start_point[0] + 1,
                end_line=node.end_point[0] + 1,
                children=[],
                line_count=node.end_point[0] - node.start_point[0] + 1,
            )

    return None


def extract_node_name(
    node: Any, allowed_types: str | tuple[str, ...] = "identifier"
) -> str | None:
    """Extract the name from a node, preferring the grammar's ``name`` field.

    Child-order scans pick up leading identifiers (a C# return type, a Ruby
    singleton receiver) or miss names the grammar models as other node types
    (``setter``, ``operator``, ``scope_resolution``); the ``name`` field is
    authoritative when present. The child-type scan over ``allowed_types``
    remains the fallback for grammars without a ``name`` field.

    Args:
        node: Tree-sitter AST node to search.
        allowed_types: One type string or a tuple of type strings to match.

    Returns:
        Decoded name text, or None if not found.
    """
    if not node:
        return None
    field_node = node.child_by_field_name("name")
    if field_node is not None and field_node.text is not None:
        try:
            return field_node.text.decode("utf-8")  # type: ignore
        except (UnicodeDecodeError, AttributeError):
            return None
    if isinstance(allowed_types, str):
        allowed_types = (allowed_types,)
    for child in node.children:
        if child.type in allowed_types:
            try:
                return child.text.decode("utf-8")  # type: ignore
            except (UnicodeDecodeError, AttributeError):
                return None
    return None


def _unwrap_c_declarator(declarator: Any, wrapper_types: tuple[str, ...]) -> Any:
    """Unwrap pointer/reference/parenthesized declarators in C/C++ ASTs."""
    while declarator is not None and declarator.type in wrapper_types:
        next_decl = declarator.child_by_field_name("declarator")
        if next_decl is None:
            next_decl = next(
                (c for c in declarator.children if c.is_named and c.type != "comment"),
                None,
            )
        declarator = next_decl
    return declarator


def _extract_c_function_name(node: Any) -> str | None:
    """Resolve a C/C++ ``function_definition`` name from its declarator chain.

    The name is not a direct child: it sits inside the ``declarator``
    field (``function_declarator`` → its own ``declarator``), behind
    pointer wrappers, and appears as ``field_identifier`` or
    ``qualified_identifier`` for class members.
    """
    declarator = _unwrap_c_declarator(
        node.child_by_field_name("declarator"),
        ("pointer_declarator", "reference_declarator", "parenthesized_declarator"),
    )
    if declarator is None or declarator.type != "function_declarator":
        return None
    name_node = _unwrap_c_declarator(
        declarator.child_by_field_name("declarator"),
        ("parenthesized_declarator",),
    )
    if name_node is not None and name_node.type in (
        "identifier",
        "field_identifier",
        "qualified_identifier",
        "destructor_name",
        "operator_name",
    ):
        try:
            return name_node.text.decode("utf-8")  # type: ignore
        except (UnicodeDecodeError, AttributeError):
            return None
    return None


def _extract_function_definition_name(node: Any) -> str | None:
    """Find the definition name inside a function_definition node.

    The function_definition node type is shared across grammars that keep
    the name in different places: Python uses a direct ``identifier``
    child, PHP ``name``, shell ``word``, and C/C++ bury the name in a
    declarator chain.
    """
    name = extract_node_name(node, ("identifier", "name", "word"))
    if name:
        return name
    return _extract_c_function_name(node)


def _extract_property_name(node: Any) -> str | None:
    """Extract the declared name from a property_declaration node.

    C# uses a direct ``identifier`` child; PowerShell a ``variable``;
    PHP wraps the ``variable_name`` inside a ``property_element``; Kotlin
    wraps the ``identifier`` inside a ``variable_declaration``.
    """
    for child in node.children:
        if child.type == "variable_declaration":
            return extract_node_name(child, "identifier")
        if child.type == "property_element":
            return extract_node_name(child, "variable_name")
    return extract_node_name(node, ("identifier", "name", "variable"))


def _kotlin_interface_name(node: Any) -> str | None:
    """Return the interface name for a Kotlin class_declaration that is an interface.

    The Kotlin grammar has no interface_declaration node: interfaces are
    class_declaration nodes carrying an ``interface`` keyword child.
    """
    if any(child.type == "interface" for child in node.children):
        return extract_node_name(node, "identifier")
    return None


def _ruby_singleton_label(node: Any) -> str | None:
    """Label a Ruby singleton_method from its object and name fields.

    The first identifier child is the receiver, not the name, so ``def
    self.run`` and ``def worker.run`` both need the ``object`` field.
    """
    name_node = node.child_by_field_name("name")
    if name_node is None or name_node.text is None:
        return None
    try:
        name = name_node.text.decode("utf-8")
        object_node = node.child_by_field_name("object")
        receiver = (
            object_node.text.decode("utf-8")
            if object_node is not None and object_node.text is not None
            else None
        )
    except (UnicodeDecodeError, AttributeError):
        return None
    if receiver == "self":
        return f"def self.{name}"
    if receiver:
        return f"def {receiver}.{name}"
    return f"def {name}"


def _extract_type_definition_name(node: Any) -> str | None:
    """Extract the declared name from a C/C++ type_definition node.

    The name lives in the ``declarator`` field, possibly wrapped in
    pointer/reference declarators. Function-pointer typedefs resolve
    through a parenthesized declarator and yield no simple name.
    """
    declarator = _unwrap_c_declarator(
        node.child_by_field_name("declarator"),
        ("pointer_declarator", "reference_declarator"),
    )
    if declarator is not None and declarator.type in (
        "type_identifier",
        "identifier",
    ):
        try:
            return declarator.text.decode("utf-8")  # type: ignore
        except (UnicodeDecodeError, AttributeError):
            return None
    return None


def _extract_c_declaration_name(node: Any) -> str | None:
    """Extract the function name from a C/C++ prototype declaration.

    Return-pointer wrappers (``const char *get_name(void);``) are unwound
    before the ``function_declarator`` check. Returns None for everything
    that is not a plain function declaration, including function-pointer
    variables, whose declarator resolves through a parenthesized wrapper
    instead of a name-like node.
    """
    declarator = _unwrap_c_declarator(
        node.child_by_field_name("declarator"),
        ("pointer_declarator", "reference_declarator"),
    )
    if declarator is None or declarator.type != "function_declarator":
        return None
    inner = declarator.child_by_field_name("declarator")
    if inner is None or inner.type not in (
        "identifier",
        "field_identifier",
        "qualified_identifier",
        "operator_name",
        "destructor_name",
    ):
        return None
    try:
        return inner.text.decode("utf-8")  # type: ignore
    except (UnicodeDecodeError, AttributeError):
        return None


def _is_kotlin_local_property(node: Any) -> bool:
    """Whether a property_declaration is a function- or lambda-local val/var.

    Member properties live in ``class_body`` (classes and interfaces) or
    at file scope; Kotlin reuses ``property_declaration`` inside function
    bodies and lambda literals, where it is not API surface.
    """
    return node.parent is not None and node.parent.type in ("block", "lambda_literal")


def _is_definition_node(node: Any) -> bool:
    """Check whether a node is a real definition, not a bare type reference.

    Anonymous keyword tokens share node types with real definitions (the
    Ruby ``class`` keyword token has node type ``class``), so unnamed
    nodes are never definitions. C/C++ ``struct_specifier``/
    ``enum_specifier``/``class_specifier`` nodes appear both as definitions
    (with a body) and as plain type references (without one); only the
    body-bearing kind counts.
    """
    if not node.is_named:
        return False
    if node.type not in DEFINITION_NODE_TYPES:
        return False
    if node.type in _BODY_REQUIRED_SPECIFIERS:
        return node.child_by_field_name("body") is not None
    if node.type == "property_declaration" and _is_kotlin_local_property(node):
        return False
    return True


def generate_simple_outline(file_path: str, content: str) -> list[OutlineItem]:
    """Generate a simple text-based outline when tree-sitter is not available."""
    file_extension = Path(file_path).suffix.lower()
    lines = _split_markdown_lines(content)
    outline_items = []

    # Basic patterns for different languages
    if file_extension == ".py":
        patterns = [
            ("def ", "function"),
            ("class ", "class"),
            ("import ", "import"),
            ("from ", "import"),
        ]
    elif file_extension in [".js", ".ts", ".jsx", ".tsx"]:
        patterns = [
            ("function ", "function"),
            ("class ", "class"),
            ("const ", "const"),
            ("import ", "import"),
            ("export ", "export"),
        ]
    elif file_extension == ".go":
        patterns = [
            ("func ", "function"),
            ("type ", "type"),
            ("import ", "import"),
            ("package ", "package"),
        ]
    elif file_extension == ".rs":
        patterns = [
            ("fn ", "function"),
            ("struct ", "struct"),
            ("impl ", "impl"),
            ("use ", "import"),
        ]
    elif file_extension == ".java":
        patterns = [
            # Access-modifier variants first (most specific match wins)
            ("public class ", "class"),
            ("protected class ", "class"),
            ("private class ", "class"),
            ("abstract class ", "class"),
            ("public abstract class ", "class"),
            ("final class ", "class"),
            ("class ", "class"),
            ("public interface ", "interface"),
            ("protected interface ", "interface"),
            ("interface ", "interface"),
            ("public enum ", "enum"),
            ("enum ", "enum"),
            ("import ", "import"),
            ("@interface ", "annotation_type"),
            ("@", "annotation"),
        ]
    elif file_extension == ".cs":
        patterns = [
            # Access-modifier variants first (most specific match wins)
            ("public class ", "class"),
            ("internal class ", "class"),
            ("abstract class ", "class"),
            ("class ", "class"),
            ("public interface ", "interface"),
            ("interface ", "interface"),
            ("public enum ", "enum"),
            ("enum ", "enum"),
            ("public record ", "record"),
            ("record ", "record"),
            ("public struct ", "struct"),
            ("struct ", "struct"),
            ("using ", "import"),
            ("namespace ", "namespace"),
        ]
    elif file_extension in [".ps1", ".psm1"]:
        patterns = [
            ("function ", "function"),
            ("param(", "param"),
            ("enum ", "enum"),
            ("class ", "class"),
        ]
    elif file_extension in [".sh", ".bash"]:
        patterns = [
            ("function ", "function"),
            ("set -", "directive"),
            ("export ", "export"),
        ]
    elif file_extension in [".c", ".h"]:
        patterns = [
            ("#include ", "import"),
            ("struct ", "struct"),
            ("enum ", "enum"),
            ("static ", "function"),
            ("void ", "function"),
            ("int ", "function"),
        ]
    elif file_extension in [".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx"]:
        patterns = [
            ("#include ", "import"),
            ("class ", "class"),
            ("struct ", "struct"),
            ("namespace ", "namespace"),
            ("template ", "template"),
            ("void ", "function"),
            ("int ", "function"),
        ]
    elif file_extension == ".rb":
        patterns = [
            ("def ", "function"),
            ("class ", "class"),
            ("module ", "module"),
            ("require ", "import"),
        ]
    elif file_extension == ".php":
        patterns = [
            ("function ", "function"),
            ("public function ", "function"),
            ("private function ", "function"),
            ("protected function ", "function"),
            ("class ", "class"),
            ("interface ", "interface"),
            ("trait ", "trait"),
            ("namespace ", "namespace"),
            ("use ", "import"),
        ]
    elif file_extension in [".kt", ".kts"]:
        patterns = [
            ("fun ", "function"),
            ("class ", "class"),
            ("object ", "object"),
            ("interface ", "interface"),
            ("enum class ", "enum"),
            ("data class ", "class"),
            ("import ", "import"),
            ("package ", "package"),
        ]
    else:
        patterns = [
            ("TODO", "todo"),
            ("FIXME", "fixme"),
            ("NOTE", "note"),
            ("HACK", "hack"),
        ]

    # Java files often have long license headers before class/interface declarations
    max_lines = 200 if file_extension == ".java" else 50

    for i, line in enumerate(lines[:max_lines], 1):
        line_stripped = line.strip()
        for pattern, item_type in patterns:
            if line_stripped.startswith(pattern):
                outline_items.append(
                    OutlineItem(
                        name=line_stripped[:50] + "..."
                        if len(line_stripped) > 50
                        else line_stripped,
                        type=item_type,
                        line_number=i,
                        end_line=i,
                        children=[],
                        line_count=1,
                    )
                )
                break

    return outline_items


def _fallback_line_chunk(content: str, target_line: int) -> tuple[str, int, int]:
    lines = _split_markdown_lines(content)
    if not lines or target_line > len(lines):
        return "", min(target_line, len(lines) + 1), len(lines)
    start_line = max(1, target_line - 10)
    end_line = min(len(lines), target_line + 10)
    chunk_lines = lines[start_line - 1 : end_line]
    return "\n".join(chunk_lines), start_line, end_line


def get_semantic_chunk(
    file_path: str, content: str, target_line: int
) -> tuple[str, int, int]:
    """Get a semantic chunk of content around a target line."""
    tree = parse_file_content(file_path, content)

    if not tree:
        return _fallback_line_chunk(content, target_line)

    try:
        # Find the node containing the target line
        root_node = tree.root_node
        containing_node = find_node_at_line(
            root_node, target_line - 1
        )  # Convert to 0-based

        if containing_node:
            # Get the full node content
            start_line = containing_node.start_point[0] + 1
            end_line = containing_node.end_point[0] + 1

            # Add some context around the node
            lines = _split_markdown_lines(content)
            context_start = max(1, start_line - 2)
            context_end = min(len(lines), end_line + 2)

            chunk_lines = lines[context_start - 1 : context_end]
            return "\n".join(chunk_lines), context_start, context_end

        return _fallback_line_chunk(content, target_line)

    except Exception:
        return _fallback_line_chunk(content, target_line)


def _build_definition_label(node: Any, file_path: str) -> str:
    """Build a human-readable label for a definition node.

    Args:
        node: Tree-sitter AST node whose type is in DEFINITION_NODE_TYPES.
        file_path: Path used to disambiguate language-specific labels.

    Returns:
        A label string such as ``"def process_data()"``.
    """
    node_type = node.type
    name: str | None = None

    if node_type == "method_definition":
        name = extract_node_name(node, ("identifier", "property_identifier"))
        return f"def {name}()" if name else "def ()"

    if node_type == "function_definition":
        # Python uses a direct identifier child; shell and C/C++ are
        # labeled bare ``name()``, PHP ``function name()``
        name = _extract_function_definition_name(node)
        ext = Path(file_path).suffix.lower()
        if ext in _BARE_NAME_EXTENSIONS:
            return f"{name}()" if name else "()"
        if ext == ".php":
            return f"function {name}()" if name else "function()"
        return f"def {name}()" if name else "def ()"

    if node_type in ("class_definition", "class_declaration"):
        # Kotlin models interfaces as class_declaration nodes
        kotlin_interface = _kotlin_interface_name(node)
        if kotlin_interface:
            return f"interface {kotlin_interface}"
        name = extract_node_name(node, ("identifier", "name"))
        return f"class {name}" if name else "class"

    if node_type == "method_declaration":
        # Java uses identifier for the name; Go field_identifier; PHP name
        name = extract_node_name(node, ("identifier", "field_identifier", "name"))
        return f"{name}()" if name else "method()"

    if node_type == "method":
        # Ruby instance methods
        name = extract_node_name(node, "identifier")
        return f"def {name}" if name else "def"

    if node_type == "singleton_method":
        # Ruby class methods (def self.name, def worker.run)
        return _ruby_singleton_label(node) or "def self."

    if node_type == "class":
        # Ruby classes
        name = extract_node_name(node, "constant")
        return f"class {name}" if name else "class"

    if node_type == "module":
        # Ruby modules
        name = extract_node_name(node, "constant")
        return f"module {name}" if name else "module"

    if node_type == "trait_declaration":
        # PHP traits
        name = extract_node_name(node, "name")
        return f"trait {name}" if name else "trait"

    if node_type == "object_declaration":
        # Kotlin objects
        name = extract_node_name(node, "identifier")
        return f"object {name}" if name else "object"

    if node_type == "function_item":
        name = extract_node_name(node, "identifier")
        return f"fn {name}()" if name else "fn ()"

    if node_type == "constructor_declaration":
        name = extract_node_name(node, "identifier")
        return f"constructor {name}()" if name else "constructor()"

    if node_type == "struct_item":
        name = extract_node_name(node, ("type_identifier", "identifier"))
        return f"struct {name}" if name else "struct"

    if node_type == "impl_item":
        return "impl block"

    if node_type in _BODY_REQUIRED_SPECIFIERS:
        # C/C++: bare type references share these node types, so only
        # body-bearing specifiers are definitions
        if node.child_by_field_name("body") is None:
            return str(node_type)
        name = extract_node_name(node, "type_identifier")
        kind = {
            "struct_specifier": "struct",
            "enum_specifier": "enum",
            "class_specifier": "class",
        }[node_type]
        return f"{kind} {name}" if name else kind

    if node_type == "type_definition":
        # C/C++ typedefs; the declarator carries the new type name
        name = _extract_type_definition_name(node)
        return f"typedef {name}" if name else "typedef"

    if node_type == "namespace_definition":
        # C++ namespaces
        name = extract_node_name(node, "namespace_identifier")
        return f"namespace {name}" if name else "namespace"

    if node_type == "interface_declaration":
        name = extract_node_name(node, ("type_identifier", "identifier", "name"))
        return f"interface {name}" if name else "interface"

    if node_type == "enum_declaration":
        name = extract_node_name(node, ("identifier", "name"))
        return f"enum {name}" if name else "enum"

    if node_type == "annotation_type_declaration":
        name = extract_node_name(node, "identifier")
        return f"@interface {name}" if name else "@interface"

    if node_type == "property_declaration":
        # C# class properties; PHP grammars share the node type
        name = _extract_property_name(node)
        return f"property {name}" if name else "property"

    if node_type == "record_declaration":
        # C# records
        name = extract_node_name(node, ("identifier", "name"))
        return f"record {name}" if name else "record"

    if node_type == "struct_declaration":
        # C# structs
        name = extract_node_name(node, ("identifier", "name"))
        return f"struct {name}" if name else "struct"

    if node_type == "function_statement":
        # PowerShell functions
        name = extract_node_name(node, "function_name")
        return f"function {name}" if name else "function"

    if node_type in ("class_statement", "enum_statement"):
        # PowerShell class and enum statements
        name = extract_node_name(node, "simple_name")
        kind = "class" if node_type == "class_statement" else "enum"
        return f"{kind} {name}" if name else kind

    if node_type == "class_method_definition":
        # PowerShell class methods
        name = extract_node_name(node, "simple_name")
        return f"{name}()" if name else "method()"

    if node_type == "class_property_definition":
        # PowerShell class properties (name is a $variable)
        name = extract_node_name(node, "variable")
        return f"property {name}" if name else "property"

    if node_type == "function_declaration":
        name = extract_node_name(node, "identifier")
        ext = Path(file_path).suffix.lower()
        if ext == ".go":
            return f"func {name}()" if name else "func()"
        if ext in (".kt", ".kts"):
            return f"fun {name}()" if name else "fun ()"
        return f"function {name}()" if name else "function()"

    if node_type == "arrow_function":
        # Name comes from a parent variable_declarator node
        parent = node.parent
        if parent and parent.type == "variable_declarator":
            name = extract_node_name(parent, "identifier")
        return f"const {name}()" if name else "const ()"

    return str(node_type)


def find_enclosing_definition(
    file_path: str,
    content: str,
    target_line: int,
    depth: int = 1,
) -> tuple[str, int, int, str] | None:
    """Walk up the AST from a target line to find the nearest enclosing definition.

    Args:
        file_path: Path to the file (used for language detection).
        content: Full text content of the file.
        target_line: 1-indexed line number to start from.
        depth: How many definition levels to walk up. ``depth=1`` returns the
            innermost enclosing definition; ``depth=2`` returns the next one
            up (e.g. the class containing a method). If depth exceeds available
            nesting, the outermost definition found is returned.

    Returns:
        ``(content_text, start_line, end_line, symbol_label)`` where lines are
        1-indexed, or ``None`` if no enclosing definition is found.
    """
    try:
        if Path(file_path).suffix.lower() in MARKDOWN_EXTENSIONS:
            return _find_enclosing_markdown_section(content, target_line, depth)

        tree = parse_file_content(file_path, content)
        if tree is None:
            return None

        root_node = tree.root_node
        # find_node_at_line uses 0-indexed lines
        current_node = find_node_at_line(root_node, target_line - 1)
        if current_node is None:
            return None

        # Walk up to find definition nodes
        found_node: Any = None
        definitions_found = 0
        node = current_node

        while node is not None and node != root_node:
            if _is_definition_node(node):
                definitions_found += 1
                found_node = node
                if definitions_found >= depth:
                    break
            node = node.parent

        if found_node is None:
            return None

        # Extract content text
        start_line_0 = found_node.start_point[0]
        end_line_0 = found_node.end_point[0]
        lines = _split_markdown_lines(content)
        content_text = "\n".join(lines[start_line_0 : end_line_0 + 1])

        # Build label
        symbol_label = _build_definition_label(found_node, file_path)

        # Convert to 1-indexed
        return (content_text, start_line_0 + 1, end_line_0 + 1, symbol_label)

    except Exception:
        return None
