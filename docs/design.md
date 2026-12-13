# Largefile Design

## Problem

LLMs cannot work with large files due to context window limitations. Research shows **line-based editing is fundamentally problematic** for LLMs, causing 3x more errors than search/replace patterns.

## Solution

MCP server using **search/replace blocks** (proven by Aider, Cline, RooCode) with **fuzzy matching** and **semantic awareness**.

## High-Level Architecture

```mermaid
graph TD
    A[AI Assistant] --> B[9 MCP Tools]

    B --> C[get_overview]
    B --> D[search_content]
    B --> E[read_content]
    B --> E2[read_enclosing]
    B --> F[edit_content]
    B --> G[revert_edit]
    B --> H2[list_directory]
    B --> I2[search_directory]
    B --> J2[find_files]

    C --> H[Tree-sitter<br/>File Metadata]
    D --> I[Search Engine<br/>Fuzzy Matching]
    E --> J[Tree-sitter<br/>Semantic Chunks<br/>+ Tail/Head Modes]
    E2 --> J
    F --> K[Search & Replace<br/>Batch Editing<br/>Smart Errors]
    G --> L[Backup Management<br/>Restore System]
    H2 --> M2[Directory Walker<br/>Depth + Entry Caps]
    I2 --> M2
    J2 --> M2

    H --> M[File Access Core]
    I --> M
    J --> M
    K --> M
    L --> M
    M2 --> M

    M --> N[Target File<br/>Memory Strategy:<br/>&lt;50MB: RAM<br/>50-500MB: mmap<br/>&gt;500MB: Stream]
```

## Tool Workflow Sequences

### Overview Workflow
```mermaid
sequenceDiagram
    participant AI as AI Assistant
    participant MCP as largefile MCP
    participant TS as Tree-sitter
    participant File as Target File
    
    AI->>MCP: get_overview(file_path)
    MCP->>File: Load file content + metadata
    MCP->>TS: Parse for structure outline
    TS-->>MCP: Flat definition outline
    MCP-->>AI: FileOverview + outline + search hints
```

### Search Workflow
```mermaid
sequenceDiagram
    participant AI as AI Assistant
    participant MCP as largefile MCP
    participant SE as Search Engine
    participant File as Target File
    
    AI->>MCP: search_content(pattern, fuzzy=true)
    MCP->>SE: Execute fuzzy search
    SE->>File: Scan file content
    SE-->>MCP: Search results + similarity scores
    MCP-->>AI: Ranked results with context
```

### Read Workflow
```mermaid
sequenceDiagram
    participant AI as AI Assistant
    participant MCP as largefile MCP
    participant TS as Tree-sitter
    participant File as Target File
    
    AI->>MCP: read_content(target, mode="semantic")
    MCP->>TS: Find semantic boundaries
    MCP->>File: Read complete code block
    MCP-->>AI: Full function/class content
```

### Edit Workflow
```mermaid
sequenceDiagram
    participant AI as AI Assistant
    participant MCP as largefile MCP
    participant SE as Search Engine
    participant File as Target File
    
    AI->>MCP: edit_content(changes=[{search, replace}])
    MCP->>SE: Locate each search text
    SE-->>MCP: Match locations + similarity
    MCP->>File: Create backup + apply changes atomically
    MCP-->>AI: Edit result + diff + backup location
```

## File Size Handling Strategy

```mermaid
flowchart TD
    A[Target File] --> B{Size Check}
    B -->|< 50MB| C[Load to RAM<br/>Fast access<br/>Full Tree-sitter parsing]
    B -->|50-500MB| D[Memory Map<br/>Efficient access<br/>Indexed operations]
    B -->|> 500MB| E[Stream Processing<br/>Memory safe<br/>Chunked operations]
    
    C --> F[MCP Tools]
    D --> F
    E --> F
```

## Architecture

### Interface

**MCP Server**: `largefile-mcp` (stdio transport only - CLI removed for simplicity)

### Core Components

```
File → Canonicalize → Tools
                │
        File Access (Tree-sitter, tiered read strategies)
                     │
    [Overview] [Search+Fuzzy] [Semantic Read] [Enclosing Definition] [Search/Replace Edit] [Directory Tools]
```

## Tools (9 Total)

### Research-Backed Progressive Workflow

**1. Overview Tool** - Structure, metadata, and diff-aware marking:

```python
@mcp.tool()
def get_overview(
    absolute_file_path: str,
    changed_lines: list[list[int | str]] | None = None,  # Diff-aware change marking
) -> dict
```

Auto-generates flat outline via Tree-sitter with an `outline_status` field (`ok`, `parse_failed`, or `unsupported_language`). Detects binary files and long lines. Returns semantic structure and search hints for efficient exploration.

**2. Search Tool** - Fuzzy auto-resolution:

```python
@mcp.tool()
def search_content(
    absolute_file_path: str,
    pattern: str,
    max_results: int = 20,        # 1-500
    context_lines: int = 2,
    fuzzy: bool | None = None,    # None = auto: on for text, off for regex
    regex: bool = False,
    case_sensitive: bool = False,
    invert: bool = False,
    count_only: bool = False,
) -> dict
```

**Key improvement**: Fuzzy matching via Levenshtein distance handles real-world formatting variations. Regex and fuzzy are mutually exclusive: `regex=true` disables fuzzy automatically (explicit `fuzzy=true` with regex is ignored with a warning). Returns semantic context and smart line truncation.

**3. Read Tool** - Semantic chunks and tail/head modes:

```python
@mcp.tool()
def read_content(
    absolute_file_path: str,
    offset: int = 1,               # 1-indexed start line
    limit: int = 100,              # Lines to return
    pattern: str | None = None,    # Position read around a match
    mode: str = "lines",           # lines|semantic|tail|head
) -> dict
```

Uses Tree-sitter to return complete functions/classes/blocks. **Tail mode** reads last N lines efficiently using `deque` for log file analysis; **head mode** reads the first N lines.

**4. Enclosing-Definition Tool** - Read the containing symbol:

```python
@mcp.tool()
def read_enclosing(
    absolute_file_path: str,
    line: int,                     # 1-indexed target line
    depth: int = 1,                # 1 = innermost definition, 2 = parent
    context_lines: int = 40,       # Fallback window size
) -> dict
```

Walks the Tree-sitter AST upward from a line to return the complete enclosing function/class (with `enclosing_symbol` label), or walks ATX heading sections for Markdown files (`.md`/`.markdown`). Falls back to a centered context window for unsupported languages, top-level code, or Markdown preamble before the first heading.

**5. Edit Tool** - Search/replace with batch support:

```python
@mcp.tool()
def edit_content(
    absolute_file_path: str,
    changes: list[dict],           # [{search, replace, fuzzy?}] applied in order
    fuzzy: bool = True,            # Default, overridable per change
    preview: bool = False,         # False = apply now (default); true = dry run
) -> dict
```

**Primary editing method** using search/replace blocks. Applies changes immediately by default with an automatic backup, returning a unified diff plus `backup_created` for verification. Batches are all-or-nothing: any failed change raises a tool error and nothing is written. **Enhanced error messages** include similar-match suggestions when patterns aren't found.

**6. Revert Tool** - Backup restoration:

```python
@mcp.tool()
def revert_edit(
    absolute_file_path: str,
    backup_id: str | None = None  # Defaults to most recent
) -> dict
```

**Recovery tool** that reverts files to previous backup states. Current state is preserved as new backup before reverting, ensuring no work is lost.

**7. Directory Listing Tool** - Recursive browsing:

```python
@mcp.tool()
def list_directory(
    absolute_dir_path: str,
    max_depth: int = 1,                  # Recursion depth
    max_entries: int | None = None,      # Defaults to config (200), max 1000
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict
```

Lists entries with type, size, and child counts; directories first. Ignores `__pycache__`, `node_modules`, and `.git` by default (configurable).

**8. Directory Search Tool** - Multi-file search:

```python
@mcp.tool()
def search_directory(
    absolute_dir_path: str,
    pattern: str,
    include_pattern: str = "*",    # fnmatch glob on file names
    max_results: int | None = None,  # Defaults to config (100), max 500
    context_lines: int = 2,
    fuzzy: bool | None = None,     # None = off (expensive on trees)
    regex: bool = False,
    case_sensitive: bool = False,
    invert: bool = False,
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict
```

Walks a directory tree, filters files by glob, and groups matches per file with totals and truncation metadata.

**9. File Discovery Tool** - Name-based file lookup:

```python
@mcp.tool()
def find_files(
    absolute_dir_path: str,
    pattern: str,                  # fnmatch glob on file names
    fuzzy: bool | None = None,     # Fuzzy name matching (typo tolerance)
    max_depth: int | None = None,  # None = unbounded (config-capped)
    max_results: int | None = None,  # Defaults to config (100)
    include_hidden: bool = False,
    respect_gitignore: bool | None = None,
) -> dict
```

Returns matching files newest-first with size and modification metadata, never reading file contents. Nested `.gitignore`/`.ignore` rules are honored by default alongside the static ignore list; ignored directories are pruned during descent.

### Enhanced Data Models

```python
@dataclass
class FileOverview:
    line_count: int
    file_size: int
    encoding: str | None  # Auto-detected; None for binary files
    long_lines: LongLineStats  # has_long_lines, count, max_length, threshold
    is_binary: bool
    binary_hint: str | None  # "image", "executable", "compressed", ...
    outline: list[OutlineItem]  # Flat, sorted by line number
    search_hints: list[str]  # Common patterns for exploration
    changed_symbols: int = 0  # Count of symbols overlapping changed lines
    content_hash: str | None = None  # Full SHA-256 hex of raw bytes; None for binary


@dataclass
class OutlineItem:
    name: str
    type: str  # "function", "class", "method", "import"
    line_number: int
    end_line: int
    children: list[OutlineItem]  # Nested structure
    line_count: int
    changes: str | None = None  # "added", "modified", "removed", or None


@dataclass
class SearchResult:
    line_number: int
    match: str  # Truncated if >500 chars
    context_before: list[str]
    context_after: list[str]
    semantic_context: str  # "inside function foo()", "class Bar"
    similarity_score: float  # For fuzzy matches (0.0-1.0)
    truncated: bool
    submatches: list[dict[str, int]]  # [{"start": 10, "end": 15}]


@dataclass
class EditResult:
    success: bool
    preview: str  # Unified diff, returned even when applied
    changes_applied: int | None  # Batch: count of applied changes
    changes_failed: int | None  # Batch: count of failed changes
    results: list[ChangeResult] | None  # Batch: per-change results
    backup_created: str | None  # Backup path when changes were applied
```

## File Handling

### Access Strategy

- **<50MB**: Memory loading
- **50-500MB**: Memory-mapped access
- **>500MB**: Streaming processing for very large files
- **Long lines**: Report lines >1000 chars in overview `long_lines` stats; truncate search match/context lines at 500 chars
- **Atomic operations**: File writes use temp file + rename for integrity
- **Automatic backups**: Created before edits in `~/.largefile/backups/` with collision-proof names (`{filename}.{path_hash}.{id}`, path hash = first 8 chars of MD5 of the absolute path)

### Statelessness

- No server-side session state: each tool call re-reads the file it needs
- Tree-sitter parses are created per call; parsing failures fall back to text-based analysis
- Change detection for diff-aware overviews is driven by the caller-supplied `changed_lines`, not stored state

### Path Requirements

- **Absolute paths only** with canonicalization
- Home directory expansion (`~/file` → `/home/user/file`)
- Cross-platform compatibility

## MCP Configuration

```json
{
  "mcpServers": {
    "largefile": {
      "command": "uvx",
      "args": ["--from", "largefile", "largefile-mcp"]
    }
  }
}
```

## Project Structure

```
src/
├── server.py          # FastMCP server and tool schemas
├── main.py            # CLI entry point (largefile-mcp)
├── tools.py           # 9 MCP tools (get_overview, search_content, read_content,
│                      #   read_enclosing, edit_content, revert_edit,
│                      #   list_directory, search_directory, find_files)
├── search_engine.py   # Fuzzy/regex/exact search engine (rapidfuzz) + suggestions
├── tree_parser.py     # Tree-sitter integration + outline + enclosing definitions
├── change_marker.py   # Diff-aware change marking for outlines
├── editor.py          # Search/replace engine with batch support
├── file_access.py     # File management + backup system + tail/head modes
├── ignore_rules.py    # Nested .gitignore/.ignore evaluation for directory walks
├── data_models.py     # Dataclass definitions (BackupInfo, Change, ChangeResult, etc.)
├── exceptions.py      # Domain exceptions mapped to MCP tool errors
├── utils.py           # Line truncation and formatting helpers
└── config.py          # Environment-based configuration
```

## Implementation Phases

**Phase 1**: Core search/replace engine
**Phase 2**: Fuzzy matching (rapidfuzz integration)
**Phase 3**: Tree-sitter semantic features
**Phase 4**: Performance optimization + line truncation
**Phase 5** (v0.2.0): Enhanced errors, tail mode, backup management, revert_edit, batch editing

## Scope

**In**: Text files (auto-detected encoding), **search/replace editing**, fuzzy pattern matching, semantic structure, hierarchical navigation, **batch operations**, **backup/revert**, **directory listing and multi-file search**
**Out**: Binary files (detected and guarded), collaboration, version control, **line-based editing**

## LLM Usage Patterns

**Design Philosophy**: 9 focused, composable tools that LLMs can chain creatively.

### Common Workflows

**Code Analysis**
```
1. get_overview() → See file structure and search hints
2. search_content("def ") → Find all functions  
3. read_content(line_42) → Examine specific function
4. search_content("TODO") → Find improvement areas
```

**Bug Fixing**
```
1. search_content("error_pattern") → Locate problem area
2. read_enclosing(line) → Get the full enclosing function
3. search_content("similar_function") → Find reference implementation
4. edit_content(changes=[{search, replace}]) → Apply fix
```

**Refactoring**
```
1. search_content("old_function_name") → Find all usages
2. read_enclosing(each_line) → Understand each context  
3. edit_content(changes=[{search, replace}]) → Rename iteratively
4. search_content("new_function_name") → Verify changes
```

**Code Review**
```
1. get_overview() → Understand file structure
2. search_content("class ") → Review all classes
3. read_content(class_line) → Examine implementation
4. search_content("FIXME|TODO") → Check for issues
```

### Multi-Call Strategies

**Batch Search Pattern**
```python
# LLM can make parallel calls for efficiency
patterns = ["def ", "class ", "import ", "TODO"]
for pattern in patterns:
    results = search_content(file_path, pattern)
    # Process each result set
```

**Iterative Editing Pattern** 
```python
# Find all instances, edit one by one with verification
result = search_content(file_path, "old_pattern")
for match in result["results"]:
    context = read_content(file_path, match["line_number"])
    if should_edit(context):
        edit_content(file_path, changes=[{"search": old_code, "replace": new_code}])
```

**Progressive Refinement**
```python
# Start broad, narrow down with more specific searches
overview = get_overview(file_path)
functions = search_content(file_path, "def ")
specific_func = search_content(file_path, "def process_data")
implementation = read_content(
    file_path, offset=specific_func["results"][0]["line_number"]
)
```

**Safe Refactoring (v0.2.0)**
```
1. search_content("old_name") → Find all usages
2. edit_content(changes=[...]) → Batch rename with preview
3. If something breaks: revert_edit() → Instant recovery
```

**Log Analysis (v0.2.0)**
```
1. read_content(file, limit=1000, mode="tail") → Last 1000 lines
2. search_content("ERROR") → Find issues in recent entries
3. read_content(error.line_number) → Get context
```

## Research Validation

- **Search/replace blocks**: 3x more reliable than line numbers (Aider, Cline, RooCode)
- **Fuzzy matching**: Essential for real-world formatting variations
- **Semantic chunks**: Tree-sitter beats arbitrary line ranges
- **Progressive disclosure**: Proven workflow pattern maintained
- **Simple composability**: LLMs excel at chaining focused tools
- **Error recovery** (v0.2.0): Similar match suggestions reduce retry cycles
- **Batch operations** (v0.2.0): Atomic multi-edit prevents drift and token waste
