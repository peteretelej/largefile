# Example MCP calls

The examples show `tools/call` parameters. Substitute absolute paths accessible to the server. On Windows use a drive or share path, for example `"C:\\work\\src\\app.py"`. Start a connection and check `tools/list` before using saved calls.

## Read a small file or log

Read the first two lines directly.

```json
{"name":"read_content","arguments":{"absolute_file_path":"/work/src/config.py","limit":2}}
```

To locate code, position by a case-sensitive literal. Parentheses here are ordinary characters.

```json
{"name":"read_content","arguments":{"absolute_file_path":"/work/src/app.py","pattern":"open_file(","mode":"semantic"}}
```

For a growing log, use a local window when absolute lines and the whole-file hash are unnecessary.

```json
{"name":"read_content","arguments":{"absolute_file_path":"/work/logs/app.log","mode":"tail","limit":20,"fast":true}}
```

If the response has `delivery=clipped`, copy the token from `continuation` into the same arguments and repeat until the slice is complete. Keep the same mode, limit and fast setting. Join the text without adding line breaks. Fast validation can miss distant changes. Omit `fast` and restart for a verified hash.

## Search several roots

Find references across two directories and one explicit file. The pipe means alternation in regex mode.

```json
{
  "name": "search",
  "arguments": {
    "paths": ["/work/src", "/work/tests", "/work/README.md"],
    "pattern": "open_file|close_file",
    "mode": "regex",
    "case_sensitive": true,
    "locations_only": true,
    "max_results": 4
  }
}
```

A group like `[2] "unit/test_io.py"` points into the second input, `/work/tests`. If seven lines match but four are shown, follow the continuation for remaining locations. If only four matches have been observed and the second root is unchecked, inspect the reason before drawing conclusions about tests.

To count lines containing a literal with punctuation, use a separate request.

```json
{"name":"search","arguments":{"paths":["/work/src"],"mode":"literal","pattern":"open_file(","count_only":true}}
```

## Navigate to a definition

Choose calls as needed. List a directory, find filenames, mark a changed range in an outline or read the definition enclosing a hit.

```json
{"name":"list_directory","arguments":{"absolute_dir_path":"/work","max_depth":2,"max_entries":50}}
```

```json
{"name":"find_files","arguments":{"absolute_dir_path":"/work/tests","pattern":"test_*.py","max_results":10}}
```

```json
{"name":"get_overview","arguments":{"absolute_file_path":"/work/src/app.py","changed_lines":[[10,14,"modified"]]}}
```

```json
{"name":"read_enclosing","arguments":{"absolute_file_path":"/work/src/app.py","line":12}}
```

## Preview an edit

Use enough surrounding text to identify one occurrence. Each search must match independently in the original file.

```json
{
  "name": "edit_content",
  "arguments": {
    "absolute_file_path": "/work/src/app.py",
    "preview": true,
    "changes": [
      {"search":"def open_file(path):","replace":"def open_local_file(path):"},
      {"search":"return open_file(name)","replace":"return open_local_file(name)"}
    ]
  }
}
```

Inspect the preview. For the write, set `preview` to false and add `expected_hash` from the preview's `content_hash`. Save the returned `backup_id` when `committed=true`. If the reply is lost, read the file and verify its hash before taking further action.

## Restore saved bytes

For an older Python backup named `app.py.1234abcd.1730000000`, pass only the decimal timestamp.

```json
{"name":"revert_edit","arguments":{"absolute_file_path":"/work/src/app.py","backup_id":"1730000000"}}
```

For a native backup, use the full `lf2.` filename as the ID. If you rolled back to Python or uninstalled the package, start the retained native executable in a separate client connection. Use the same user, target and `LARGEFILE_BACKUP_DIR`. Confirm native discovery and issue the restore there. Verify the resulting raw hash. Restore saves the displaced bytes, so a retention setting of one may remove the just-restored backup. Keep a separate copy before intervening.
