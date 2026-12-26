mod common;

use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Write},
    panic::catch_unwind,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use common::{DEFAULT_IO_TIMEOUT, DEFAULT_WIRE_LIMIT, McpSession, TestWorkspace};
use serde_json::{Value, json};
use tempfile::TempDir;

#[test]
fn test_resolve_test_binary_validation() {
    let dir = TempDir::new().expect("create test binary directory");
    let cargo_bin = dir.path().join("cargo-binary");
    let installed = dir.path().join("installed-binary");
    fs::write(&cargo_bin, b"cargo").expect("create Cargo test binary");
    fs::write(&installed, b"installed").expect("create override test binary");
    assert_eq!(common::resolve_test_binary(None, &cargo_bin), cargo_bin);
    assert_eq!(
        common::resolve_test_binary(Some(installed.as_os_str().to_owned()), &cargo_bin),
        std::path::absolute(&installed).expect("absolutize test binary path")
    );
    assert_eq!(
        common::resolve_test_binary(Some(OsString::from("Cargo.toml")), &cargo_bin),
        std::path::absolute("Cargo.toml").expect("absolutize relative override")
    );

    for (raw, expected) in [
        (
            OsString::new(),
            "LARGEFILE_TEST_BINARY is set to an empty value",
        ),
        (
            dir.path().join("missing").into_os_string(),
            "LARGEFILE_TEST_BINARY does not point to an existing regular file",
        ),
    ] {
        let failure = catch_unwind(|| common::resolve_test_binary(Some(raw), &cargo_bin))
            .expect_err("invalid override must not fall back to the Cargo binary");
        let message = failure
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| failure.downcast_ref::<&str>().copied())
            .expect("test binary validation must explain the failure");
        assert!(message.contains(expected), "unexpected panic: {message}");
    }
}

// McpSession consumes the first handshake, so capture it on a fresh connection.
fn initialize_response(ws: &TestWorkspace) -> Value {
    let request = McpSession::encode_message(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        }),
        Some(json!(0)),
    );
    let notice = McpSession::encode_message("notifications/initialized", json!({}), None);
    let mut command = Command::new(common::test_binary());
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("LARGEFILE_")
        {
            command.env_remove(key);
        }
    }
    let mut child = command
        .current_dir(ws.root())
        .env("LARGEFILE_BACKUP_DIR", ws.backups())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start server for initialize");
    let mut stdin = child.stdin.take().expect("piped server stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("piped server stdout"));
    let exchange = thread::spawn(move || -> io::Result<Vec<u8>> {
        stdin.write_all(&request)?;
        let mut line = Vec::new();
        stdout.read_until(b'\n', &mut line)?;
        stdin.write_all(&notice)?;
        drop(stdin);
        assert!(
            stdout.fill_buf()?.is_empty(),
            "unexpected stdout after initialize"
        );
        Ok(line)
    });
    let deadline = Instant::now() + DEFAULT_IO_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = exchange.join();
                panic!(
                    "initialize process did not exit cleanly within {DEFAULT_IO_TIMEOUT:?}: {other:?}"
                );
            }
        }
    };
    let line = exchange
        .join()
        .expect("initialize I/O thread")
        .expect("exchange initialize frames");
    assert!(
        status.success(),
        "server exited with {status} after initialize"
    );
    assert!(line.ends_with(b"\n"), "unterminated initialize response");
    serde_json::from_slice(&line).expect("parse initialize response")
}

#[test]
fn test_initialize_metadata_and_tool_discovery_contract() {
    let ws = TestWorkspace::new();
    let response = initialize_response(&ws);
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], 0);
    let result = &response["result"];
    assert_eq!(result["serverInfo"]["name"], "largefile");
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        result["instructions"],
        "Call tools/list for available operations and their arguments."
    );
    assert!(result["capabilities"]["tools"].is_object());

    let mut session = McpSession::spawn(&ws);
    let tools = session.list_tools();
    let mut names = Vec::new();
    for tool in &tools {
        let name = tool["name"].as_str().expect("tool name");
        names.push(name);
        assert!(
            tool["description"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            "{name}"
        );
        assert!(tool.get("outputSchema").is_none(), "{name}");
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "{name}");
        assert!(
            schema["properties"]
                .as_object()
                .is_some_and(|p| !p.is_empty()),
            "{name}"
        );
        assert_eq!(schema["additionalProperties"], false, "{name}");
        let writes = matches!(name, "edit_content" | "revert_edit");
        let annotations = &tool["annotations"];
        assert_eq!(annotations["openWorldHint"], false, "{name}");
        assert_eq!(annotations["readOnlyHint"], !writes, "{name}");
        assert_eq!(annotations["destructiveHint"], writes, "{name}");
    }
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "edit_content",
            "find_files",
            "get_overview",
            "list_directory",
            "read_content",
            "read_enclosing",
            "revert_edit",
            "search",
            "search_content",
        ]
    );

    let retired = session.call_tool_raw(
        "search_directory",
        json!({"absolute_dir_path": ws.root(), "pattern": "first", "regex": true}),
    );
    assert_eq!(retired.json["result"]["isError"], true);
    let guidance = retired.json["result"]["content"][0]["text"]
        .as_str()
        .expect("retired tool guidance");
    for word in ["search", "paths", "mode"] {
        assert!(guidance.contains(word), "missing {word} in {guidance:?}");
    }
    let unknown = session.call_tool_raw("unknown_tool", json!({}));
    assert_eq!(unknown.json["error"]["code"], -32601);
    assert!(
        unknown.json["error"]["message"]
            .as_str()
            .expect("unknown tool message")
            .contains("tools/list")
    );

    assert_pipelined_replies(&ws, &mut session);
    session.close_and_wait();
}

fn assert_pipelined_replies(ws: &TestWorkspace, session: &mut McpSession) {
    let text = "# Protocol\nfirst line\nsecond line\n";
    let path = ws.write_text("guide.md", text);
    let calls = [
        (
            json!(10),
            "read_content",
            json!({"absolute_file_path": path}),
            text,
        ),
        (
            json!("10"),
            "get_overview",
            json!({"absolute_file_path": path}),
            "1-3 h1 - Protocol\n",
        ),
        (
            json!(11),
            "search",
            json!({
                "paths": [path], "mode": "literal", "pattern": "first",
                "context_lines": 0, "respect_gitignore": false,
            }),
            "[1] \"guide.md\"\n2:1 first line",
        ),
    ];
    let mut batch = Vec::new();
    let mut expected = HashMap::new();
    for (id, name, args, body) in calls {
        batch.extend(McpSession::encode_tool_call(id.clone(), name, args));
        expected.insert(id, (name, body));
    }
    batch.extend(McpSession::encode_message(
        "ping",
        json!({}),
        Some(json!("ping")),
    ));
    session.write_raw(&batch);
    let mut ping_seen = false;
    for _ in 0..=expected.len() {
        let frame = session.recv_frame();
        let id = &frame.json["id"];
        assert!(frame.json.get("error").is_none(), "{}", frame.json);
        if id == "ping" {
            assert!(
                !ping_seen && frame.json["result"].is_object(),
                "{}",
                frame.json
            );
            ping_seen = true;
            continue;
        }
        let (name, expected_body) = expected
            .remove(id)
            .unwrap_or_else(|| panic!("unexpected or duplicate reply ID: {id}"));
        assert!(frame.wire_len <= DEFAULT_WIRE_LIMIT, "{name}");
        let result = &frame.json["result"];
        assert!(
            matches!(result.get("isError"), None | Some(Value::Bool(false))),
            "{name}: {result}"
        );
        let (header, body) = result["content"][0]["text"]
            .as_str()
            .expect("tool text")
            .split_once('\n')
            .expect("status line and body");
        let status = common::parse_status_header(header, true);
        assert_eq!(status["scope"], "complete", "{name}");
        assert_eq!(status["delivery"], "complete", "{name}");
        assert_eq!(body, expected_body, "{name}");
    }
    assert!(
        ping_seen && expected.is_empty(),
        "missing replies: {expected:?}"
    );
}

fn cancel_and_list(session: &mut McpSession, id: i64) {
    let batch = [
        McpSession::encode_tool_call(json!(id), "unknown", json!({})),
        McpSession::encode_message("notifications/cancelled", json!({"requestId": id}), None),
        McpSession::encode_message("tools/list", json!({}), Some(json!(id + 1))),
    ]
    .concat();
    session.write_raw(&batch);
    let mut frame = session.recv_frame();
    // An error may already be on the wire when the cancellation arrives.
    if frame.json["id"] == id {
        assert!(frame.json["error"].is_object(), "{}", frame.json);
        frame = session.recv_frame();
    }
    assert_eq!(frame.json["id"], id + 1);
    assert!(frame.json["result"]["tools"].is_array(), "{}", frame.json);
}

#[test]
fn test_malformed_and_cancelled_calls_leave_connection_usable() {
    let ws = TestWorkspace::new();
    let mut tight = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "120")]);
    tight.write_raw(&McpSession::encode_tool_call(
        json!(4),
        "unknown",
        json!([]),
    ));
    let failed = tight.recv_frame();
    assert_eq!(failed.json["id"], 4);
    assert_eq!(failed.json["error"]["code"], -32602);
    assert!(failed.wire_len <= 120, "{} bytes", failed.wire_len);
    assert!(
        failed.json["error"]["message"]
            .as_str()
            .expect("invalid parameters message")
            .contains("parameters")
    );
    for id in (5..69).step_by(2) {
        cancel_and_list(&mut tight, id);
    }
    tight.ping();
    tight.close_and_wait();

    // A successful verified read needs more than 120 bytes for its status alone.
    let path = ws.write_text("healthy.txt", "still readable\n");
    let mut session = McpSession::spawn(&ws);
    for args in [
        json!({"absolute_file_path": path, "limit": "two"}),
        json!({"absolute_file_path": path, "extra": true}),
        json!({"absolute_file_path": path, "pattern": null}),
        json!({}),
    ] {
        let message = session.call_tool_invalid_params("read_content", args);
        assert!(!message.is_empty());
    }
    session.write_raw(&McpSession::encode_message(
        "unknown/method",
        json!({}),
        Some(json!("bad-method")),
    ));
    let failed = session.recv_frame();
    assert_eq!(failed.json["id"], "bad-method");
    assert_eq!(failed.json["error"]["code"], -32601);
    cancel_and_list(&mut session, 100);
    session.ping();
    let (status, body) = session.read_content(&path, json!({}));
    assert_eq!(status["slice"], "complete");
    assert_eq!(body, "still readable\n");
    session.close_and_wait();
}

#[test]
fn test_wire_budget_enforcement() {
    let ws = TestWorkspace::new();
    let row = format!("needle {}\n", "🙂\t\"\\".repeat(18));
    let text = format!(
        "# Budget\n{}{}",
        row.repeat(128),
        "# Another section in the outline\n".repeat(300)
    );
    let path = ws.write_text("budget.md", &text);
    let hash = common::sha256_hex(text.as_bytes());
    let preview = ws.write_text("preview.txt", "before");
    let directory = ws.path("entries");
    for n in 0..100 {
        ws.write_text(format!("entries/entry-{n:03}-{}.txt", "x".repeat(64)), "x");
    }

    for (tokens, bytes, budget) in [
        ("", "bad", 8000_usize),
        ("bad", "4936", 4936),
        ("1234", "999999", 4936),
    ] {
        let mut session = McpSession::spawn_with_env(
            &ws,
            &[
                ("LARGEFILE_MAX_OUTPUT_TOKENS", tokens),
                ("LARGEFILE_MAX_OUTPUT_BYTES", bytes),
            ],
        );

        // Each repetition occupies 16 bytes after JSON escaping.
        let id = json!("🙂\n\"\\\0".repeat((budget - 190) / 16));
        session.write_raw(&McpSession::encode_tool_call(
            id.clone(),
            "search_directory",
            json!({}),
        ));
        let frame = session.recv_frame();
        assert_eq!(frame.json["id"], id);
        assert_eq!(frame.wire_len, budget, "tokens={tokens:?}, bytes={bytes:?}");
        assert_eq!(frame.json["result"]["isError"], true);
        assert!(
            frame.json["result"]["content"][0]["text"]
                .as_str()
                .expect("retired tool error")
                .contains("delivery=clipped")
        );

        for (name, args) in [
            (
                "read_content",
                json!({"absolute_file_path": path, "limit": 500}),
            ),
            ("get_overview", json!({"absolute_file_path": path})),
            (
                "read_enclosing",
                json!({"absolute_file_path": path, "line": 2}),
            ),
        ] {
            let reply = session.call_tool_with_limit(name, args, budget);
            assert_eq!(reply.field("scope"), "complete", "{name}");
            assert_eq!(reply.field("slice"), "incomplete", "{name}");
            assert_eq!(reply.field("content_hash"), hash, "{name}");
            assert!(!reply.field("continuation").is_empty(), "{name}");
            let shown = reply
                .body
                .strip_prefix("delivery=clipped\n")
                .expect("clipped read marker");
            assert!(!shown.is_empty(), "{name}");
            assert_eq!(reply.usize_field("next_byte"), shown.len(), "{name}");
            if name == "get_overview" {
                assert!(shown.starts_with("1-129 h1 - Budget\n"));
            } else {
                assert!(text.starts_with(shown), "{name}");
            }
        }

        for (name, args, count) in [
            (
                "search",
                json!({
                    "paths": [path], "mode": "literal", "pattern": "needle",
                    "context_lines": 0, "max_results": 500, "respect_gitignore": false,
                }),
                128,
            ),
            (
                "list_directory",
                json!({"absolute_dir_path": directory, "respect_gitignore": false}),
                100,
            ),
            (
                "find_files",
                json!({"absolute_dir_path": directory, "pattern": "*.txt", "respect_gitignore": false}),
                100,
            ),
        ] {
            let reply = session.call_tool_with_limit(name, args, budget);
            assert_eq!(reply.field("scope"), "complete", "{name}");
            assert_eq!(reply.field("delivery"), "clipped", "{name}");
            let total = if name == "list_directory" {
                "visited"
            } else {
                "total_matches"
            };
            assert_eq!(reply.usize_field(total), count, "{name}");
            let shown = reply.usize_field("shown");
            assert!((1..count).contains(&shown), "{name}: {}", reply.header);
            let group_lines = usize::from(name == "search");
            assert_eq!(reply.body.lines().count(), shown + group_lines, "{name}");
        }

        let reply = session.call_tool_with_limit(
            "edit_content",
            json!({
                "absolute_file_path": preview, "preview": true,
                "changes": [{"search": "before", "replace": text}],
            }),
            budget,
        );
        assert_eq!(reply.field("committed"), "false");
        assert_eq!(reply.field("preview"), "true");
        assert_eq!(reply.field("proposed_hash"), hash);
        assert!(
            reply
                .body
                .starts_with("delivery=clipped\n@@ line 1 @@\n-before\n+# Budget\n")
        );
        session.close_and_wait();
        assert_eq!(fs::read(&preview).expect("read preview target"), b"before");
        assert!(!ws.backups().exists());
    }
}

#[test]
fn test_impossible_envelope_refusal() {
    let ws = TestWorkspace::new();
    for (key, value, id, tool, code) in [
        (
            "LARGEFILE_MAX_OUTPUT_TOKENS",
            "1",
            json!(1),
            "unknown",
            -32601,
        ),
        (
            "LARGEFILE_MAX_OUTPUT_BYTES",
            "80",
            json!("x".repeat(4096)),
            "search_directory",
            -32602,
        ),
    ] {
        let mut session = McpSession::spawn_with_env(&ws, &[(key, value)]);
        session.write_raw(&McpSession::encode_tool_call(id.clone(), tool, json!({})));
        let frame = session.recv_frame();
        // An impossible budget still requires the complete ID and minimal refusal.
        let expected = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": "Raise budget"},
        });
        assert_eq!(frame.json, expected);
        assert_eq!(
            frame.wire_len,
            serde_json::to_vec(&expected)
                .expect("serialize minimum refusal")
                .len()
                + 1
        );
        if key == "LARGEFILE_MAX_OUTPUT_BYTES" {
            let short = session.call_tool_raw(tool, json!({}));
            assert!(short.wire_len <= 80, "{} bytes", short.wire_len);
            assert_eq!(short.json["error"]["code"], -32602);
            assert_eq!(short.json["error"]["message"], "Raise budget");
        }
        session.ping();
        session.close_and_wait();
    }
}

#[test]
fn test_mcp_encoding_is_strict_and_read_only() {
    let ws = TestWorkspace::new();
    let path = ws.write_text("sample.py", "def greet():\n    return 'hi'\n");
    let mut session = McpSession::spawn(&ws);

    for tool in session.list_tools() {
        let name = tool["name"].as_str().expect("tool name");
        let props = tool["inputSchema"]["properties"]
            .as_object()
            .expect("tool properties");
        assert_eq!(
            props.contains_key("encoding"),
            matches!(
                name,
                "read_content" | "get_overview" | "read_enclosing" | "search" | "search_content"
            )
        );
    }

    for (tool, args) in [
        (
            "read_content",
            json!({"absolute_file_path": path, "encoding": "utf-8"}),
        ),
        (
            "get_overview",
            json!({"absolute_file_path": path, "encoding": "utf-8"}),
        ),
        (
            "read_enclosing",
            json!({"absolute_file_path": path, "line": 2, "encoding": "utf-8"}),
        ),
        (
            "search",
            json!({"paths": [path], "mode": "literal", "pattern": "greet", "encoding": "utf-8"}),
        ),
        (
            "search_content",
            json!({"absolute_file_path": path, "pattern": "greet", "encoding": "utf-8"}),
        ),
    ] {
        let reply = session.call_tool(tool, args.clone());
        assert_eq!(reply.field("encoding_source"), "declared");
        assert_eq!(reply.field("encoding"), "UTF-8");
        for value in [
            json!(""),
            json!("utf8 "),
            json!("unknown"),
            json!(null),
            json!(1),
        ] {
            let mut invalid = args.clone();
            invalid["encoding"] = value;
            session.call_tool_invalid_params(tool, invalid);
        }
    }

    session.call_tool_invalid_params("edit_content", json!({"absolute_file_path":path, "changes":[{"search":"hi","replace":"bye"}],"encoding":"utf8","preview":true}));
    session.call_tool_invalid_params(
        "revert_edit",
        json!({"absolute_file_path":path,"encoding":"utf8"}),
    );

    session.close_and_wait();
}
