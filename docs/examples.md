# Examples

Real-world usage examples showing how AI assistants work with the Largefile MCP Server.

Tool results are JSON objects (dicts in Python): match lists live under `results`, and per-match fields like `line_number` and `match` are accessed by key. Every example below was executed against this API.

## Code Analysis Examples

### Analyzing Large Python Files

**AI Question:** *"Can you analyze this large Django models file and tell me about the class structure and any potential issues? It's a large file so use largefile."*

**AI Assistant workflow:**
1. Get file overview to understand structure
2. Search for classes and their methods  
3. Look for code issues like TODOs or long functions

```python
# AI gets file structure
overview = get_overview("/path/to/django-models.py")
# Returns: line_count, file_size, semantic outline via Tree-sitter

# AI searches for all class definitions
classes = search_content("/path/to/django-models.py", "class ", max_results=20)
# Returns: matches with line numbers and context under classes["results"]

# AI examines the first class implementation at its line
model_code = read_content(
    "/path/to/django-models.py", classes["results"][0]["line_number"], mode="semantic"
)
# Returns: the class definition with all methods

# AI looks for potential issues (alternations are regex, not fuzzy text)
todos = search_content("/path/to/django-models.py", "TODO|FIXME", regex=True)
long_methods = search_content("/path/to/django-models.py", "def ", max_results=50)
# Check each method length using read_content
```

### Exploring Large JavaScript/TypeScript Files

**AI Question:** *"What are all the exported functions in this large TypeScript file and show me their signatures?"*

**AI Assistant workflow:**
```python
# AI gets file overview
overview = get_overview("/path/to/vscode-extension.ts")

# AI searches for export patterns
exports = search_content(
    "/path/to/vscode-extension.ts", "export", fuzzy=True, max_results=30
)

# AI reads each exported function
for export in exports["results"]:
    if "function" in export["match"].lower():
        func_code = read_content(
            "/path/to/vscode-extension.ts", export["line_number"], mode="semantic"
        )
        # Shows complete function with types and documentation
```

### Analyzing Go Code Structure

**AI Question:** *"Find all the struct definitions and their methods in this large Go file."*

**AI Assistant workflow:**
```python
# AI searches for Go structs (pattern syntax needs regex mode)
structs = search_content(
    "/path/to/docker-daemon.go", "type.*struct", regex=True, max_results=20
)

# AI finds methods for each struct
for struct in structs["results"]:
    struct_name = struct["match"].split()[1]  # Extract struct name
    methods = search_content(
        "/path/to/docker-daemon.go", f"func.*{struct_name}", regex=True
    )

    # AI reads complete struct definition
    struct_def = read_content(
        "/path/to/docker-daemon.go", struct["line_number"], mode="semantic"
    )
```

## Documentation Examples

### Working with README Files

**AI Question:** *"Find all the installation methods mentioned in this README file and update the pip install to use uv instead."*

**AI Assistant workflow:**
```python
# AI finds installation instructions
install_sections = search_content(
    "/path/to/readme.md", "install", fuzzy=True, context_lines=3
)

# AI reads the installation section
install_content = read_content("/path/to/readme.md", 5, limit=20, mode="lines")

# AI replaces pip with uv (one change replaces the first match)
edit_result = edit_content(
    "/path/to/readme.md",
    changes=[{"search": "pip install anthropic", "replace": "uv add anthropic"}],
    preview=True,
)
```

### Exploring API Documentation

**AI Question:** *"What are all the available methods in this large API documentation file and can you show me examples of authentication?"*

**AI Assistant workflow:**
```python
# AI analyzes document structure
overview = get_overview("/path/to/api-docs.md")
# Returns: Section outline, headings, suggested search patterns

# AI finds API methods
methods = search_content("/path/to/api-docs.md", "###", max_results=30)
# Returns: All method headings with context

# AI searches for authentication examples
auth_examples = search_content(
    "/path/to/api-docs.md", "auth", fuzzy=True, context_lines=5
)

# AI reads the authentication section around its heading line
auth_section = read_content("/path/to/api-docs.md", 10, limit=30, mode="lines")
```

### Updating Documentation

**AI Question:** *"Update all occurrences of 'v1.0' to 'v2.0' in this large documentation file."*

**AI Assistant workflow:**
```python
# AI counts the occurrences first
count = search_content("/path/to/docs.md", "v1.0", fuzzy=False, count_only=True)[
    "count"
]

# AI previews one change (a change replaces the first match only)
preview = edit_content(
    "/path/to/docs.md",
    changes=[{"search": "v1.0", "replace": "v2.0"}],
    preview=True,
)
print(f"Preview shows {preview['changes_applied']} change applied")

# AI applies one occurrence per call until all are replaced
# (identical changes in one call overlap-fail by design)
applied = 0
while applied < count:
    result = edit_content(
        "/path/to/docs.md",
        changes=[{"search": "v1.0", "replace": "v2.0"}],
        preview=False,
    )
    applied += result["changes_applied"]
```

## Debugging and Maintenance Examples

### Analyzing Large Log Files

**AI Question:** *"Check this production log file for any critical errors in the last few thousand lines and show me the context around them. Use largefile mcp."*

**AI Assistant workflow:**
```python
# AI gets log file overview
overview = get_overview("/path/to/production.log")
# Returns: line_count (150,000), file_size (2.1GB)

# AI reads last 2000 lines efficiently using tail mode
recent = read_content("/path/to/production.log", limit=2000, mode="tail")
# No need to know total line count - just get the end of the file

# AI searches for critical errors in recent entries
# (CRITICAL|ERROR alternation is regex mode)
errors = search_content(
    "/path/to/production.log", "CRITICAL|ERROR", regex=True, max_results=10
)

# AI examines context around each error
for error in errors["results"]:
    context = read_content(
        "/path/to/production.log", error["line_number"], mode="lines"
    )
    # Shows surrounding log entries for debugging
```

### Finding Configuration Issues

**AI Question:** *"Look through this large config file and find any settings that might be causing performance issues."*

**AI Assistant workflow:**
```python
# AI gets config file overview
overview = get_overview("/path/to/app.conf")

# AI searches for performance-related settings
perf_settings = search_content(
    "/path/to/app.conf", "timeout|cache|pool|thread", regex=True
)

# AI examines each setting's context
for setting in perf_settings["results"]:
    section = read_content("/path/to/app.conf", setting["line_number"], mode="semantic")
    # Shows complete configuration section
```

## Refactoring Examples

### Safe Function Renaming

**AI Question:** *"I need to rename the function `process_data` to `transform_data` throughout this large codebase file. Can you help me do this safely?"*

**AI Assistant workflow:**
```python
# AI finds all usages
usages = search_content(
    "/path/to/codebase.py", "process_data", fuzzy=False, max_results=50
)

# AI previews the change (one change = one occurrence, fuzzy-safe)
preview = edit_content(
    "/path/to/codebase.py",
    changes=[{"search": "process_data", "replace": "transform_data"}],
    preview=True,
)

# AI applies the change; repeat per remaining occurrence
result = edit_content(
    "/path/to/codebase.py",
    changes=[{"search": "process_data", "replace": "transform_data"}],
    preview=False,
)
# Creates automatic backup before changes (result["backup_created"])
```

### Code Modernization

**AI Question:** *"Update all the old-style string formatting to use f-strings in this large Python file."*

**AI Assistant workflow:**
```python
# AI finds old-style formatting
old_format = search_content(
    "/path/to/legacy.py", "%s|%d|\\.format", regex=True, max_results=50
)

# AI examines each case and updates appropriately
for match in old_format["results"]:
    context = read_content("/path/to/legacy.py", match["line_number"], mode="lines")

    # AI identifies specific pattern and updates
    if ".format(" in context["content"]:
        # Update .format() to f-string
        edit_result = edit_content(
            "/path/to/legacy.py",
            changes=[
                {"search": match["match"], "replace": "f'...'"}
            ],  # AI generates appropriate f-string
            preview=True,
        )
```

### Removing Deprecated Code

**AI Question:** *"Find and remove all deprecated function calls in this large codebase."*

**AI Assistant workflow:**
```python
# AI searches for deprecated patterns
deprecated = search_content("/path/to/code.py", "deprecated|@deprecated", regex=True)

# AI also searches for specific deprecated functions
old_funcs = search_content("/path/to/code.py", "old_api_call|legacy_method", regex=True)

# AI removes or updates each deprecated usage
for dep in deprecated["results"]:
    func_context = read_content("/path/to/code.py", dep["line_number"], mode="semantic")

    # AI determines replacement and applies
    edit_result = edit_content(
        "/path/to/code.py",
        changes=[
            {"search": dep["match"], "replace": "new_api_call"}
        ],  # AI determines correct replacement
        preview=True,
    )
```

## Data Analysis Examples

### Processing Large CSV/Data Files

**AI Question:** *"Analyze this large CSV file and tell me about its structure and find any data quality issues."*

**AI Assistant workflow:**
```python
# AI gets file overview
overview = get_overview("/path/to/large_data.csv")

# AI examines the header row
header = read_content("/path/to/large_data.csv", 1, limit=1, mode="lines")

# AI searches for potential data issues
empty_fields = search_content(
    "/path/to/large_data.csv", ",,|, ,", regex=True, max_results=20
)
invalid_dates = search_content(
    "/path/to/large_data.csv", "[0-9]{2}/[0-9]{2}/[0-9]{2}", regex=True
)

# AI samples different sections of the file
middle_line = overview["line_count"] // 2
sample_data = read_content("/path/to/large_data.csv", middle_line, mode="lines")
```

### License and Legal Text Analysis

**AI Question:** *"Check this large LICENSES file and list all the different license types mentioned."*

**AI Assistant workflow:**
```python
# AI gets overview of licenses file
overview = get_overview("/path/to/LICENSES.md")

# AI searches for common license patterns
licenses = search_content(
    "/path/to/LICENSES.md", "MIT|Apache|GPL|BSD|ISC", regex=True, max_results=50
)

# AI reads each license section
license_types = set()
for license_match in licenses["results"]:
    license_section = read_content(
        "/path/to/LICENSES.md", license_match["line_number"], mode="semantic"
    )
    # AI extracts license type from context
```

## Multi-File Scenarios

### Finding Files by Name (Respecting .gitignore)

**AI Question:** *"Find all the log files in this project so I can check the most recent ones."*

**AI Assistant workflow:**
```python
# AI finds files by name glob; nested .gitignore/.ignore rules are honored
# by default, so generated files (build/, *.log ignored in git, node_modules)
# do not drown the results. Results are newest-first with metadata.
logs = find_files("/path/to/project", "*.log")
for entry in logs["results"]:
    print(f"{entry['path']} ({entry['size_bytes']} bytes, {entry['modified_time']})")

# AI needs a file with a typo'd name: fuzzy name matching to the rescue
config = find_files("/path/to/project", "confg.py", fuzzy=True)

# AI wants ignored files too: per-call override (or set
# LARGEFILE_RESPECT_GITIGNORE=false for a server-wide default)
all_logs = find_files("/path/to/project", "*.log", respect_gitignore=False)
```

Gitignore behavior: patterns anchor to the directory containing their ignore
file (a `/cache` rule in `sub/.gitignore` matches `sub/cache`, not a root-level
`cache`), `.ignore` files override `.gitignore` in the same directory, deeper
files override shallower ones, and ignored directories are pruned during the
walk. `list_directory` and `search_directory` honor the same rules through
their own `respect_gitignore` parameter.

### Cross-File Analysis

**AI Question:** *"Find all the imports of 'shared_utils' across these large project files and show me how it's being used."*

**AI Assistant workflow:**
```python
# AI analyzes multiple files
project_files = ["/path/to/main.py", "/path/to/service.py", "/path/to/handlers.py"]

all_imports = {}
for file_path in project_files:
    # AI finds imports in each file
    imports = search_content(file_path, "shared_utils", fuzzy=True, max_results=20)

    # AI examines usage context
    usages = []
    for imp in imports["results"]:
        usage_context = read_content(file_path, imp["line_number"], mode="semantic")
        usages.append(usage_context)

    all_imports[file_path] = usages
```

## Performance Examples

### Working with Very Large Files

**AI Question:** *"This log file is 2GB - can you find the most recent error entries without loading the whole file?"*

**AI Assistant workflow:**
```python
# AI efficiently handles large files
huge_file = "/path/to/very_large_file.log"  # 2GB log file

# Overview works efficiently regardless of size
overview = get_overview(huge_file)
print(
    f"Huge file: {overview['line_count']:,} lines ({overview['file_size'] / 1024 / 1024 / 1024:.2f} GB)"
)

# Search uses streaming for large files
recent_errors = search_content(huge_file, "ERROR", max_results=10)

# Reading specific sections is fast
if recent_errors["results"]:
    latest_error = recent_errors["results"][0]
    context = read_content(huge_file, latest_error["line_number"], mode="lines")
```

### Memory-Efficient Processing

**AI Question:** *"Process this large dataset file in a memory-constrained environment."*

**AI Assistant workflow:**
```python
# AI configures for minimal memory usage
# Config is a module singleton built at import time, so these variables must
# be set before the tools are imported (or before the MCP server starts).
# For the server, put them in the MCP client's server environment instead.
import os

os.environ["LARGEFILE_MEMORY_THRESHOLD_MB"] = "10"  # Conservative memory
os.environ["LARGEFILE_MAX_OUTPUT_TOKENS"] = "2000"  # Smaller responses

# Import only after the environment variables above are set
from src.tools import get_overview, read_content, search_content

# AI processes file in chunks
large_file = "/path/to/large_dataset.csv"
overview = get_overview(large_file)

# AI searches for specific data patterns
data_sections = search_content(
    large_file, "^[0-9]{4}-", regex=True, max_results=10
)  # Date patterns
for section in data_sections["results"]:
    section_data = read_content(large_file, section["line_number"], mode="lines")
    # Process each section individually
```

## v0.2.0 Feature Examples

### Batch Editing - Multiple Changes at Once

**AI Question:** *"Update all the deprecated API methods in this file - there are about 5 different ones."*

**AI Assistant workflow:**
```python
# AI applies all changes in a single atomic operation
result = edit_content(
    "/path/to/api_client.py",
    changes=[
        {"search": "client.get_user(id)", "replace": "client.fetch_user(id)"},
        {"search": "client.post_data(payload)", "replace": "client.send_data(payload)"},
        {"search": "response.status", "replace": "response.status_code"},
        {"search": "from old_api import", "replace": "from new_api import"},
        {"search": "API_V1_URL", "replace": "API_V2_URL"},
    ],
    preview=True,
)

# Check results - partial success is supported
print(f"Applied: {result['changes_applied']}, Failed: {result['changes_failed']}")

# Review individual results
for r in result["results"]:
    if r["success"]:
        print(f"Change {r['index']}: OK at line {r['line_number']}")
    else:
        print(f"Change {r['index']}: FAILED - {r['error']}")
        if r.get("similar_matches"):
            print(f"  Did you mean: {r['similar_matches'][0]['content']}?")
```

### Error Recovery with Similar Match Suggestions

**AI Question:** *"Replace the function name 'proces_data' with 'transform_data'."* (typo in search)

**AI Assistant workflow:**
```python
# AI attempts an exact-only edit with the typo (fuzzy disabled for this change,
# otherwise the fuzzy matcher would fix the typo silently)
result = edit_content(
    "/path/to/code.py",
    changes=[
        {"search": "def proces_data(", "replace": "def transform_data(", "fuzzy": False}
    ],
    preview=True,
)

# The failed change carries helpful suggestions
r = result["results"][0]
if not r["success"]:
    print(f"Change {r['index']} failed: {r['error']}")

    # Similar matches help identify the correct pattern
    for match in r["similar_matches"]:
        print(
            f"  Line {match['line']}: {match['content']} (similarity: {match['similarity']:.0%})"
        )

    # Output:
    # Change 0 failed: Pattern not found
    #   Line 1: def process_data(x): (similarity: 89%)
    #   Line 5: def process_data_batch(xs): (similarity: 74%)

# AI corrects the search text and retries
result = edit_content(
    "/path/to/code.py",
    changes=[{"search": "def process_data(", "replace": "def transform_data("}],
    preview=True,
)
```

### Reverting Bad Edits

**AI Question:** *"That last change broke something. Can you undo it?"*

**AI Assistant workflow:**
```python
# AI reverts to the most recent backup
result = revert_edit("/path/to/broken_code.py")

if result["success"]:
    print(f"Reverted to: {result['reverted_to']['timestamp']}")
    print(f"Your broken version saved as: {result['current_saved_as']['id']}")

    # Can always go back if the revert was wrong
    print("Available backups:")
    for backup in result["available_backups"]:
        print(f"  {backup['id']} - {backup['timestamp']} ({backup['size']} bytes)")

# Or revert to a specific earlier version
result = revert_edit("/path/to/code.py", backup_id="20240115_100000")
```

### Tail Mode for Log Analysis

**AI Question:** *"Check the last 500 lines of this huge log file for errors."*

**AI Assistant workflow:**
```python
# No need to get_overview first or calculate line numbers
# Just read directly from the end

# Get last 500 lines efficiently
recent = read_content("/path/to/huge.log", limit=500, mode="tail")
print(
    f"Read {recent['lines_returned']} lines from file with {recent['total_lines']} total lines"
)

# Now search within those recent lines
# Or process the content directly
if "ERROR" in recent["content"]:
    print("Found errors in recent log entries")

# Tail mode works with any file size - uses memory-efficient deque
giant_log = "/path/to/10gb_production.log"
last_chunk = read_content(giant_log, limit=1000, mode="tail")
# Responses are capped by the token budget: when truncated is true, continue
# from next_offset instead of re-reading
if last_chunk.get("truncated"):
    more = read_content(giant_log, offset=last_chunk["next_offset"], limit=1000)
```

### Combined Workflow - Refactor with Safety Net

**AI Question:** *"Rename 'UserManager' to 'UserService' throughout the codebase file, but make sure I can undo if something breaks."*

**AI Assistant workflow:**
```python
# Step 1: Find all occurrences
usages = search_content("/path/to/app.py", "UserManager", fuzzy=False, max_results=50)
print(f"Found {len(usages['results'])} lines with occurrences")

# Step 2: Preview batch changes (one non-overlapping change per line)
changes = [
    {"search": "class UserManager", "replace": "class UserService"},
    {
        "search": "def create(u: UserManager) -> UserManager:",
        "replace": "def create(u: UserService) -> UserService:",
    },
    {"search": "mgr = UserManager()", "replace": "mgr = UserService()"},
]
result = edit_content(
    "/path/to/app.py",
    changes=changes,
    preview=True,
)

# Step 3: Review preview
print(result["preview"])

# Step 4: Apply if it looks good
if input("Apply changes? (y/n): ") == "y":
    result = edit_content(
        "/path/to/app.py",
        changes=changes,
        preview=False,
    )
    print(f"Backup created: {result['backup_created']}")

# Step 5: If something breaks, revert
# revert_edit("/path/to/app.py")  # Instant recovery
```

## Diff-Aware Code Review

### Reviewing Changes with Targeted Symbol Navigation

**AI Question:** *"I have a diff patch file. Can you review just the functions that changed in src/auth.py?"*

**AI Assistant workflow:**
1. Use `diffchunk list_chunks` to get file details with changed line ranges
2. Pass those ranges as `changed_lines` to `get_overview`
3. Focus review on symbols with non-null `changes`

```python
# Step 1: Get diff overview to identify changed files and line ranges
# (list_chunks is a diffchunk MCP tool)
chunks = list_chunks("/path/to/diff.patch")
# file_details shows: src/auth.py has changes at lines 9-19, 45-52

# Step 2: Get diff-aware overview
overview = get_overview(
    "/path/to/src/auth.py", changed_lines=[[9, 19, "added"], [45, 52, "modified"]]
)
# Response includes:
# {
#   "changed_symbols": 2,
#   "outline": [
#     {"name": "def validate_token(token: str) -> bool:", "type": "function",
#      "line_number": 9, "end_line": 19, "line_count": 11, "changes": "added"},
#     {"name": "def create_session(user_id: int) -> dict:", "type": "function",
#      "line_number": 45, "end_line": 52, "line_count": 8, "changes": "modified"},
#     {"name": "def logout(session_id: str) -> None:", "type": "function",
#      "line_number": 60, "end_line": 61, "line_count": 2, "changes": null}
#   ]
# }
# "added" requires the range to fully cover the symbol; partial overlap
# classifies as "modified"

# Step 3: Focus review on changed functions
changed = [s for s in overview["outline"] if s["changes"]]
for symbol in changed:
    code = read_content(
        "/path/to/src/auth.py", offset=symbol["line_number"], limit=symbol["line_count"]
    )
```

---

These examples demonstrate how AI assistants use the Largefile MCP Server to handle real-world scenarios with large files, from code analysis to refactoring to data processing, with robust error recovery and batch operations.
