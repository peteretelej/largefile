mod common;

use std::{fs, path::Path};

use common::{
    McpSession, TestWorkspace, ToolReply, encode_utf7, encode_utf7_with_bom, encode_utf8_with_bom,
    encode_utf16be, encode_utf16le, encode_utf32be, encode_utf32le, sha256_file, sha256_hex,
};
use serde_json::{Value, json};

fn edit(path: &Path, search: &str, replace: &str) -> Value {
    json!({
        "absolute_file_path": path,
        "changes": [{"search": search, "replace": replace}],
    })
}

fn assert_refused(session: &mut McpSession, tool: &str, args: Value, reason: &str) {
    let frame = session.call_tool_raw(tool, args);
    let result = &frame.json["result"];
    assert_eq!(result["isError"], true, "{}", frame.json);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("committed=false\n"), "{text}");
    assert!(text.contains(reason), "expected {reason:?} in {text:?}");
}

fn assert_budget_refused(session: &mut McpSession, tool: &str, args: Value) {
    let frame = session.call_tool_raw(tool, args);
    assert!(frame.wire_len <= 160, "{} bytes", frame.wire_len);
    assert_eq!(frame.json["error"]["code"], -32602, "{}", frame.json);
    let message = frame.json["error"]["message"].as_str().unwrap();
    assert!(message.contains("raise output budget"), "{message}");
}

fn assert_committed(
    ws: &TestWorkspace,
    path: &Path,
    reply: &ToolReply,
    before: &[u8],
    after: &[u8],
) -> String {
    assert_eq!(reply.field("committed"), "true");
    assert_eq!(fs::read(path).unwrap(), after);
    assert_eq!(reply.field("content_hash"), sha256_hex(after));
    let id = reply.field("backup_id");
    assert!(id.starts_with("lf2."), "{id}");
    assert_eq!(fs::read(ws.backups().join(id)).unwrap(), before);
    id.to_owned()
}

fn assert_backups(ws: &TestWorkspace, ids: &[&str]) {
    let mut actual = fs::read_dir(ws.backups())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    let mut expected = ids
        .iter()
        .map(|id| ws.backups().join(id))
        .collect::<Vec<_>>();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
}

#[test]
fn preview_uses_source_line_numbers() {
    let ws = TestWorkspace::new();
    let original = b"def bare():\r    x = 1\n    return 2\n";
    let path = ws.write_bytes("sample.py", original);
    let mut session = McpSession::spawn(&ws);
    let preview = session.call_tool(
        "edit_content",
        json!({"absolute_file_path": path, "preview": true,
            "changes": [{"search": "return 2", "replace": "return 3"}]}),
    );
    assert!(
        preview.body.starts_with("@@ line 2 @@\n"),
        "{}",
        preview.body
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    session.close_and_wait();
}

#[test]
fn test_edit_exact_batch_and_validation() {
    let ws = TestWorkspace::new();
    let original = b"value = 123456789\r\nababa\none\rtwo\r\nend";
    let expected = b"one\r\nababa\nnew\rline\r\nend";
    let path = ws.write_bytes("file", original);
    let first = json!({"search": "value = 123456789", "replace": "one"});
    let second = json!({"search": "one\ntwo\nend", "replace": "new\nline\nend"});
    let changes = json!([second, first]);
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BATCH_CHANGES", "2")]);
    let preview = session.call_tool(
        "edit_content",
        json!({"absolute_file_path": path, "changes": changes, "preview": true}),
    );
    assert_eq!(preview.field("committed"), "false");
    assert_eq!(preview.field("preview"), "true");
    assert_eq!(preview.field("content_hash"), sha256_hex(original));
    assert_eq!(preview.field("proposed_hash"), sha256_hex(expected));
    assert!(
        preview
            .body
            .contains("@@ line 1 @@\n-value = 123456789\n+one\n")
    );
    assert!(preview.body.contains("@@ line 3 @@"));
    assert!(preview.body.contains("+new\n+line\n"));
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!ws.backups().exists());

    for (mut args, reason) in [
        (json!({"changes": changes, "fuzzy": false}), "fuzzy"),
        (
            json!({"changes": [{"search": "value = 123456789", "replace": "one", "fuzzy": false}]}),
            "fuzzy",
        ),
        (
            json!({"changes": [{"search": "value = 123456789", "replace": "one", "unknown_field": true}]}),
            "unknown_field",
        ),
        (
            json!({"changes": [{"search": 123, "replace": "one"}]}),
            "expected a string",
        ),
        (
            json!({"changes": [{"search": "value = 123456789", "replace": 456}]}),
            "expected a string",
        ),
        (
            json!({"changes": [first], "preview": "yes"}),
            "expected a boolean",
        ),
        (
            json!({"changes": [{"search": "value = 123456789", "replace": null}]}),
            "null",
        ),
        (
            json!({"changes": [["ababa", "other"]]}),
            "search and replace objects",
        ),
        (json!({"changes": []}), "1 to 2"),
        (
            json!({"changes": [second, first, {"search": "ababa", "replace": "one"}]}),
            "1 to 2",
        ),
    ] {
        args["absolute_file_path"] = json!(path);
        let message = session.call_tool_invalid_params("edit_content", args);
        assert!(message.contains(reason), "{message}");
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!ws.backups().exists());
    }

    for (mut args, reason) in [
        (
            json!({"changes": [{"search": "", "replace": "one"}]}),
            "nonempty searches",
        ),
        (json!({"changes": [first, first]}), "Changes overlap"),
        (
            json!({"changes": [first, {"search": "789", "replace": "one"}]}),
            "Changes overlap",
        ),
        (
            json!({"changes": [first, {"search": "missing", "replace": "one"}]}),
            "Change 2 has no exact match",
        ),
        (
            json!({"changes": [{"search": "ababa", "replace": "next"}, {"search": "next", "replace": "last"}]}),
            "Change 2 has no exact match",
        ),
        (
            json!({"changes": [{"search": "aba", "replace": "one"}]}),
            "matches at UTF-8 offsets 18 and 20. Include more context",
        ),
        (
            json!({"changes": [{"search": "value = 123456788", "replace": "one"}]}),
            "no exact match. Read the original near UTF-8 offset 0: \"value = 123456789",
        ),
    ] {
        args["absolute_file_path"] = json!(path);
        assert_refused(&mut session, "edit_content", args, reason);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!ws.backups().exists());
    }

    assert_refused(
        &mut session,
        "edit_content",
        json!({"absolute_file_path": path, "changes": [first], "expected_hash": "0".repeat(64)}),
        &format!(
            "Stale expected_hash. Read again. content_hash={}",
            sha256_hex(original)
        ),
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!ws.backups().exists());

    let committed = session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": path,
            "changes": changes,
            "expected_hash": preview.field("content_hash"),
        }),
    );
    let id = assert_committed(&ws, &path, &committed, original, expected);
    assert_eq!(sha256_file(&path), preview.field("proposed_hash"));
    assert_eq!(committed.body, preview.body);
    assert_backups(&ws, &[&id]);
    for bad_change in [
        json!({"search": 123, "replace": "two"}),
        json!({"search": "one", "replace": "two", "unknown_field": 1}),
    ] {
        session.call_tool_invalid_params(
            "edit_content",
            json!({"absolute_file_path": path, "changes": [bad_change]}),
        );
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert_backups(&ws, &[&id]);
        assert_eq!(fs::read(ws.backups().join(&id)).unwrap(), original);
    }
    session.close_and_wait();
}

#[test]
fn test_edit_no_op_and_size_guards_preserve_backups() {
    let ws = TestWorkspace::new();
    let original = b"old\r\nend";
    let edited = b"new\r\nend";
    let path = ws.write_bytes("file", original);
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BACKUPS", "1")]);
    let reply = session.call_tool("edit_content", edit(&path, "old", "new"));
    let saved = assert_committed(&ws, &path, &reply, original, edited);

    let same = json!({"search": "new", "replace": "new"});
    for (changes, reason) in [
        (json!([same]), "identical"),
        (
            json!([{"search": "end", "replace": "more"}, same]),
            "identical",
        ),
        (
            json!([{"search": "new\r\n", "replace": "new\n"}]),
            "unchanged",
        ),
        (
            json!([{"search": "ne", "replace": "n"}, {"search": "w", "replace": "ew"}]),
            "unchanged",
        ),
    ] {
        for preview in [true, false] {
            assert_refused(
                &mut session,
                "edit_content",
                json!({"absolute_file_path": path, "changes": changes, "preview": preview}),
                reason,
            );
            assert_eq!(fs::read(&path).unwrap(), edited);
            assert_backups(&ws, &[&saved]);
            assert_eq!(fs::read(ws.backups().join(&saved)).unwrap(), original);
        }
    }

    let restored = session.call_tool(
        "revert_edit",
        json!({"absolute_file_path": path, "backup_id": saved}),
    );
    let undo = assert_committed(&ws, &path, &restored, edited, original);
    assert_backups(&ws, &[&undo]);
    session.close_and_wait();

    // The server reserves room for the commit status before replacing even a large file.
    let large = format!("old\r\nend{}", "x".repeat(1024 * 1024));
    fs::write(&path, &large).unwrap();
    let mut limited = McpSession::spawn_with_env(
        &ws,
        &[
            ("LARGEFILE_MAX_BACKUPS", "1"),
            ("LARGEFILE_MAX_OUTPUT_BYTES", "160"),
        ],
    );
    assert_budget_refused(&mut limited, "edit_content", edit(&path, "old", "next"));
    assert_eq!(sha256_file(&path), sha256_hex(large.as_bytes()));
    assert_backups(&ws, &[&undo]);
    assert_eq!(fs::read(ws.backups().join(&undo)).unwrap(), edited);
    limited.close_and_wait();
}

#[test]
fn test_edit_rejects_merged_line_endings() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    for (original, changes) in [
        ("a\rX\nb", json!([{"search": "X", "replace": ""}])),
        ("a\rX\nb\r\n", json!([{"search": "X", "replace": "\nY"}])),
        (
            "a\rX\nb",
            json!([{"search": "a\nX\nb", "replace": "a\n\nb"}]),
        ),
        (
            "a\rXY\nb",
            json!([{"search": "Y\nb", "replace": "\nb"}, {"search": "a\nX", "replace": "a\n"}]),
        ),
    ] {
        let path = ws.write_text("file", original);
        for preview in [true, false] {
            assert_refused(
                &mut session,
                "edit_content",
                json!({"absolute_file_path": path, "changes": changes, "preview": preview}),
                "merge two line endings. Include more context",
            );
            assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
            assert!(!ws.backups().exists());
        }
    }
    session.close_and_wait();
}

#[test]
fn test_edit_explicit_line_endings_and_crlf_adaptation() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    for original in ["mark start\none\ntwo", "mark start\r\none\ntwo"] {
        let path = ws.write_text("file", original);
        for search in ["one\rtwo", "one\r\ntwo", "start\r"] {
            for preview in [true, false] {
                assert_refused(
                    &mut session,
                    "edit_content",
                    json!({
                        "absolute_file_path": path,
                        "preview": preview,
                        "changes": [
                            {"search": "mark", "replace": "begin"},
                            {"search": search, "replace": "new"},
                        ],
                    }),
                    "Change 2 has no exact match",
                );
                assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
                assert!(!ws.backups().exists());
            }
        }
    }

    let original = b"prefix\r\none\ntwo|one\rtwo|one\r\ntwo";
    let expected = b"start\r\none\ntwo|C\rD|A\r\nB";
    let path = ws.write_bytes("file", original);
    let changes = json!([
        {"search": "one\r\ntwo", "replace": "A\nB"},
        {"search": "prefix\n", "replace": "start\n"},
        {"search": "one\rtwo", "replace": "C\nD"},
    ]);
    let preview = session.call_tool(
        "edit_content",
        json!({"absolute_file_path": path, "changes": changes, "preview": true}),
    );
    assert_eq!(preview.field("committed"), "false");
    assert_eq!(preview.field("proposed_hash"), sha256_hex(expected));
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!ws.backups().exists());
    let reply = session.call_tool(
        "edit_content",
        json!({"absolute_file_path": path, "changes": changes}),
    );
    assert_committed(&ws, &path, &reply, original, expected);

    let original = b"first\r\nmiddle\r\nlast\r\n";
    let path = ws.write_bytes("crlf.txt", original);
    let reply = session.call_tool("edit_content", edit(&path, "middle", "second\nthird"));
    assert_committed(
        &ws,
        &path,
        &reply,
        original,
        b"first\r\nsecond\r\nthird\r\nlast\r\n",
    );
    session.close_and_wait();
}

#[test]
fn test_edit_multi_codec_bom_fidelity_and_restart_undo() {
    let before = "🙂\r\nhello\rBye\n";
    let after = "🙂\r\n你好\rBye\n";
    // Encode the replacement independently to preserve UTF-7 shift boundaries.
    let mut edited_utf7 = encode_utf7_with_bom("🙂\r\n");
    edited_utf7.extend(encode_utf7("你好"));
    edited_utf7.extend_from_slice(b"\rBye\n");
    let settings = [("LARGEFILE_MAX_BACKUPS", "1")];
    for (original, edited) in [
        (encode_utf8_with_bom(before), encode_utf8_with_bom(after)),
        (encode_utf16le(before, true), encode_utf16le(after, true)),
        (encode_utf16be(before, true), encode_utf16be(after, true)),
        (encode_utf32le(before, true), encode_utf32le(after, true)),
        (encode_utf32be(before, true), encode_utf32be(after, true)),
        (encode_utf7_with_bom(before), edited_utf7),
    ] {
        let ws = TestWorkspace::new();
        let path = ws.write_bytes("  文.txt", &original);
        let mut session = McpSession::spawn_with_env(&ws, &settings);
        let result = session.call_tool("edit_content", edit(&path, "hello", "你好"));
        let mut saved = assert_committed(&ws, &path, &result, &original, &edited);
        assert_backups(&ws, &[&saved]);
        session.close_and_wait();

        let mut restarted = McpSession::spawn_with_env(&ws, &settings);
        for (displaced, restored) in [
            (&edited, &original),
            (&original, &edited),
            (&edited, &original),
        ] {
            let result = restarted.call_tool("revert_edit", json!({"absolute_file_path": path}));
            let undo = assert_committed(&ws, &path, &result, displaced, restored);
            assert_ne!(saved, undo);
            assert_backups(&ws, &[&undo]);
            saved = undo;
        }
        restarted.close_and_wait();
    }

    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    for (encoding, bytes, decoded, reason) in [
        (
            "windows-1252",
            b"hello \x93caf\xe9\x94 \x80".to_vec(),
            "hello “café” €",
            "Invalid or incomplete encoded text",
        ),
        (
            "UTF-16LE",
            encode_utf16le("hello without a signature", false),
            "hello without a signature",
            "Ambiguous encoding is read-only",
        ),
    ] {
        let path = ws.write_bytes("ambiguous.txt", &bytes);
        let read = session.call_tool("read_content", json!({"absolute_file_path": path}));
        assert_eq!(read.field("encoding"), encoding);
        assert_eq!(read.field("encoding_warning"), "inferred-read-only");
        assert_eq!(read.body, decoded);
        for preview in [true, false] {
            let mut args = edit(&path, "hello", "bye");
            args["preview"] = json!(preview);
            assert_refused(&mut session, "edit_content", args, reason);
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(!ws.backups().exists());
        }
    }
    session.close_and_wait();
}

#[test]
fn test_edit_utf7_shared_shift_sequence() {
    let ws = TestWorkspace::new();
    let original = b"+/v8-+AGEAYgBjAGQ-";
    let edited = b"+/v8-+AGEAYgBjAGU-";
    let path = ws.write_bytes("file", original);
    let mut session = McpSession::spawn(&ws);
    assert_refused(
        &mut session,
        "edit_content",
        edit(&path, "a", "xy"),
        "Cannot preserve UTF-7 shift boundaries",
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!ws.backups().exists());

    let reply = session.call_tool("edit_content", edit(&path, "d", "e"));
    let id = assert_committed(&ws, &path, &reply, original, edited);
    assert_eq!(session.read_content(&path, json!({})).1, "abce");
    let restored = session.call_tool(
        "revert_edit",
        json!({"absolute_file_path": path, "backup_id": id}),
    );
    assert_committed(&ws, &path, &restored, edited, original);
    assert_eq!(session.read_content(&path, json!({})).1, "abcd");
    session.close_and_wait();
}

#[test]
fn test_edit_diff_clipping_and_tight_budget_revert_refusal() {
    let ws = TestWorkspace::new();
    let path = ws.path("file");
    let replacement = "🙂".repeat(1000);
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "500")]);
    for (bytes, reason) in [
        (b"before\0data".as_slice(), "ambiguous NUL data"),
        (
            b"before\xff".as_slice(),
            "Invalid or incomplete encoded text",
        ),
        (
            b"\xff\xfebefore!".as_slice(),
            "Invalid or incomplete encoded text",
        ),
    ] {
        fs::write(&path, bytes).unwrap();
        assert_refused(
            &mut session,
            "edit_content",
            edit(&path, "before", &replacement),
            reason,
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!ws.backups().exists());
    }

    fs::write(&path, b"before").unwrap();
    fs::write(ws.backups(), b"blocked").unwrap();
    assert_refused(
        &mut session,
        "edit_content",
        edit(&path, "before", &replacement),
        "Backup directory unavailable",
    );
    assert_eq!(fs::read(&path).unwrap(), b"before");
    assert_eq!(fs::read(ws.backups()).unwrap(), b"blocked");
    fs::remove_file(ws.backups()).unwrap();

    let mut args = edit(&path, "before", &replacement);
    args["preview"] = json!(true);
    let preview = session.call_tool_with_limit("edit_content", args, 500);
    assert_eq!(preview.field("committed"), "false");
    assert_eq!(preview.field("content_hash"), sha256_hex(b"before"));
    assert_eq!(
        preview.field("proposed_hash"),
        sha256_hex(replacement.as_bytes())
    );
    assert_eq!(fs::read(&path).unwrap(), b"before");
    assert!(!ws.backups().exists());

    let result =
        session.call_tool_with_limit("edit_content", edit(&path, "before", &replacement), 500);
    let saved = assert_committed(&ws, &path, &result, b"before", replacement.as_bytes());
    for reply in [&preview, &result] {
        let shown = reply
            .body
            .strip_prefix("delivery=clipped\n@@ line 1 @@\n-before\n+")
            .unwrap();
        assert!(!shown.is_empty() && shown.len() < replacement.len());
        assert!(replacement.starts_with(shown));
    }
    assert_backups(&ws, &[&saved]);
    session.close_and_wait();

    let mut limited = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "160")]);
    assert_budget_refused(
        &mut limited,
        "revert_edit",
        json!({"absolute_file_path": path}),
    );
    assert_eq!(fs::read(&path).unwrap(), replacement.as_bytes());
    assert_backups(&ws, &[&saved]);
    assert_eq!(fs::read(ws.backups().join(&saved)).unwrap(), b"before");
    limited.close_and_wait();
}

#[test]
fn test_max_backups_three_retention_and_missing_target_errors() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BACKUPS", "3")]);
    let missing = ws.path("missing.txt");
    for (tool, args) in [
        ("edit_content", edit(&missing, "old", "new")),
        ("revert_edit", json!({"absolute_file_path": missing})),
    ] {
        assert_refused(&mut session, tool, args, "File not found. Check the path");
        assert!(!missing.exists());
        assert!(!ws.backups().exists());
    }

    let versions = ["zero", "one", "two", "three", "four", "five"];
    let path = ws.write_text("file", versions[0]);
    let mut ids = Vec::new();
    for pair in versions.windows(2) {
        let reply = session.call_tool("edit_content", edit(&path, pair[0], pair[1]));
        let id = assert_committed(&ws, &path, &reply, pair[0].as_bytes(), pair[1].as_bytes());
        assert!(!ids.contains(&id));
        ids.push(id);
    }
    let retained = ids[2..].iter().map(String::as_str).collect::<Vec<_>>();
    assert_backups(&ws, &retained);
    for id in &ids[..2] {
        assert_refused(
            &mut session,
            "revert_edit",
            json!({"absolute_file_path": path, "backup_id": id}),
            "No matching backup",
        );
        assert_eq!(fs::read(&path).unwrap(), b"five");
        assert_backups(&ws, &retained);
    }
    let restored = session.call_tool(
        "revert_edit",
        json!({"absolute_file_path": path, "backup_id": ids[2]}),
    );
    let undo = assert_committed(&ws, &path, &restored, b"five", b"two");
    assert_backups(&ws, &[&ids[3], &ids[4], &undo]);
    session.close_and_wait();

    let home = ws.path("fake_home");
    let notes = ws.write_text("fake_home/notes.txt", "first note\n");
    let home = home.to_str().expect("UTF-8 home path");
    let mut session = McpSession::spawn_with_env(&ws, &[("HOME", home), ("USERPROFILE", home)]);
    let alias = Path::new("~/notes.txt");
    let (status, text) = session.read_content(alias, json!({}));
    assert_eq!(text, "first note\n");
    assert_eq!(status["content_hash"], sha256_file(&notes));
    let reply = session.call_tool("edit_content", edit(alias, "first", "second"));
    let id = assert_committed(&ws, &notes, &reply, b"first note\n", b"second note\n");
    let restored = session.call_tool(
        "revert_edit",
        json!({"absolute_file_path": alias, "backup_id": id}),
    );
    assert_committed(&ws, &notes, &restored, b"second note\n", b"first note\n");
    session.close_and_wait();
}
