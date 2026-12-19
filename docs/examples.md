# Example MCP calls

Each JSON block contains the `params` for an MCP `tools/call` request. Use absolute paths on the machine running the server. Replace `/work` with your project root. On Windows a file path in JSON looks like `"C:\\work\\src\\app.py"`.

## Find a call and read its function

Suppose `/work/src/app.py` contains this code.

```python
from pathlib import Path


def load_names(name):
    return open_file(name).splitlines()


def open_file(path):
    return Path(path).read_text(encoding="utf-8")
```

A test in `/work/tests/test_app.py` also calls `open_file(path)`. Search both directories without sending source text to the client. The opening parenthesis is an ordinary character in literal mode.

```json
{
  "name": "search",
  "arguments": {
    "paths": ["/work/src", "/work/tests"],
    "pattern": "open_file(",
    "mode": "literal",
    "case_sensitive": true,
    "locations_only": true,
    "max_results": 2
  }
}
```

The scan finds three matching lines and shows two. The first page includes these locations.

```text
[1] "app.py"
5:12
8:5
```

The first number in brackets selects the root. The two hits are in `/work/src/app.py`, at line 5 column 12 and line 8 column 5. A definition matches the same literal as a call.

Look for `scope=complete`, `total_matches=3`, `shown=2` and `delivery=clipped`. Copy the value after `continuation=` into a string argument named `continuation` and repeat the search with everything else unchanged. The next page includes `[2] "test_app.py"`. Its count starts at the cursor, so don't add it to the original total.

To see how the first caller uses the result, read the function containing line 5.

```json
{
  "name": "read_enclosing",
  "arguments": {"absolute_file_path": "/work/src/app.py", "line": 5}
}
```

The reply identifies `load_names`, with `span=4-5`, and includes the two lines of the function. For a method inside a class, add `"depth": 2` to request its parent.

## Preview an edit

Rename the parameter and its use in a single call. Each search must identify exactly one occurrence in the original file. **Omitting `preview` applies the edit immediately.**

```json
{
  "name": "edit_content",
  "arguments": {
    "absolute_file_path": "/work/src/app.py",
    "preview": true,
    "changes": [
      {"search": "def load_names(name):", "replace": "def load_names(path):"},
      {"search": "return open_file(name)", "replace": "return open_file(path)"}
    ]
  }
}
```

1. Review the diff and check `committed=false preview=true`. The original bytes have `content_hash`. The proposed bytes have `proposed_hash`.
2. To apply, repeat the same changes, set `preview` to `false` and add `expected_hash` with the original `content_hash`. If the file changed, read it again and prepare a new preview.
3. Check for `committed=true`. Save the returned `backup_id` and compare the new `content_hash` with the preview's `proposed_hash`. If the reply is lost or reports an error after commit, check the actual file before doing anything else.

## Restore saved bytes

Pass the full `backup_id` from the write to `revert_edit` for the same file. Native IDs are filenames beginning with `lf2.`. Omit the ID only when you want the most recent available backup. For example, immediately after the edit above, with no intervening changes, this restores the original parameter.

```json
{
  "name": "revert_edit",
  "arguments": {"absolute_file_path": "/work/src/app.py"}
}
```

Check the restored `content_hash` against the original. The restore saves the displaced bytes and returns a new undo ID. With retention set to one, this can remove the backup you just restored. Keep a separate copy of important versions.

For a 1.1.0 backup such as `app.py.1234abcd.1730000000`, pass the final decimal component as a string, `"backup_id": "1730000000"`. After rolling back to Python or uninstalling the package, start the saved native executable in a separate client connection. Use the same user, target path and `LARGEFILE_BACKUP_DIR`. Confirm the native tools before restoring by ID.

## Check a growing log

Read the last 20 lines when you only need recent events.

```json
{
  "name": "read_content",
  "arguments": {"absolute_file_path": "/work/logs/app.log", "mode": "tail", "limit": 20, "fast": true}
}
```

`scope=window` means the server checks local bytes. It can miss distant changes. Omit `fast` for absolute line numbers, total lines and a whole-file hash. If the reply clips, repeat with the returned `continuation` and join only the text bodies without inserting line breaks. Start a fresh tail request to see new appends.

To count lines with either error across a directory and an explicit file, use a regular expression. The pipe means alternation. A line containing both terms counts once.

```json
{
  "name": "search",
  "arguments": {
    "paths": ["/work/logs", "/work/archive/app.log"],
    "mode": "regex",
    "pattern": "timeout|connection refused",
    "count_only": true
  }
}
```

Check [search coverage](API.md#search) before reporting totals. `scope=incomplete` means some work remains unchecked, even when the server returned rows.

## Explore an unfamiliar project

List two levels, then narrow the search to test filenames.

```json
{"name": "list_directory", "arguments": {"absolute_dir_path": "/work", "max_depth": 2, "max_entries": 50}}
```

```json
{"name": "find_files", "arguments": {"absolute_dir_path": "/work/tests", "pattern": "test_*.py", "max_results": 10}}
```

If a diff marks lines 4 and 5 as modified, pass that range to the outline to see which definition changed.

```json
{"name": "get_overview", "arguments": {"absolute_file_path": "/work/src/app.py", "changed_lines": [[4, 5, "modified"]]}}
```

If you already know the literal to look for, read the enclosing definition directly. `pattern` is case-sensitive and selects the first matching line. The same semantic mode can read a Markdown section by its heading.

```json
{"name": "read_content", "arguments": {"absolute_file_path": "/work/src/app.py", "pattern": "def open_file(", "mode": "semantic"}}
```
