mod common;

use std::{
    collections::{HashMap, HashSet},
    io::Write,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use common::{McpSession, TestWorkspace};
use serde_json::{Value, json};

#[test]
fn test_paused_reader_limits_intake_until_replies_drain() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);

    let suffix = "x".repeat(4096);
    let mut ids = HashSet::with_capacity(512);
    let mut payload = Vec::with_capacity(512 * 4200);
    for i in 0..512 {
        let id = format!("{i}:{suffix}");
        payload.extend_from_slice(&McpSession::encode_tool_call(
            json!(id.as_str()),
            "unknown",
            json!({}),
        ));
        ids.insert(id);
    }

    let mut stdin = session.take_stdin();
    let (done_tx, done_rx) = mpsc::channel();
    let writer = thread::spawn(move || {
        let res = stdin.write_all(&payload).and_then(|()| stdin.flush());
        let _ = done_tx.send((stdin, res));
    });

    // Exceed both OS pipe buffers and the server's bounded read-ahead without reading stdout.
    let early = done_rx.recv_timeout(Duration::from_secs(2));
    let still_blocked = matches!(early, Err(RecvTimeoutError::Timeout));

    while !ids.is_empty() {
        let frame = session.recv_frame();
        let id = frame.json["id"]
            .as_str()
            .unwrap_or_else(|| panic!("expected string request id, got: {}", frame.json));
        assert!(ids.remove(id), "unexpected or duplicate reply id: {id}");
        let code = frame.json["error"]["code"].as_i64();
        let worker_busy = frame.json["result"]["isError"] == json!(true)
            && frame.json["result"]["content"][0]["text"] == json!("Server busy. No work started.");
        assert!(
            matches!(code, Some(-32601 | -32000)) || worker_busy,
            "expected -32601 (unknown tool), -32000 (transport busy), or worker busy isError, got: {}",
            frame.json
        );
    }

    let (stdin, write_res) = match early {
        Ok(pair) => pair,
        Err(RecvTimeoutError::Timeout) => done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("stdin writer did not finish within 10s after replies drained"),
        Err(RecvTimeoutError::Disconnected) => panic!("stdin writer thread panicked"),
    };
    writer.join().expect("join stdin writer thread");
    write_res.expect("write 2 MiB burst to child stdin");
    session.restore_stdin(stdin);

    assert!(
        still_blocked,
        "server kept reading requests while stdout was blocked"
    );

    let pong = session.ping();
    assert!(pong.get("result").is_some());
    session.close_and_wait();
}

#[test]
fn test_bounded_stdio_queue_and_mutation_slot_saturation() {
    let ws = TestWorkspace::new();
    let chunk = format!("{}\n", "a".repeat(50_000));
    let mut file_bytes = Vec::with_capacity(40 * (chunk.len() + 12));
    let mut changes = Vec::with_capacity(40);
    for i in 0..40 {
        file_bytes.extend_from_slice(format!("marker_{i:02}\n").as_bytes());
        file_bytes.extend_from_slice(chunk.as_bytes());
        changes.push(json!({
            "search": format!("marker_{i:02}"),
            "replace": format!("updated_{i:02}"),
        }));
    }
    let target = ws.write_bytes("bulk.txt", &file_bytes);
    let target_str = target.to_str().expect("UTF-8 target path");

    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BATCH_CHANGES", "50")]);

    let mut burst = Vec::new();
    for req_id in 1..=16_i64 {
        burst.extend_from_slice(&McpSession::encode_tool_call(
            json!(req_id),
            "edit_content",
            json!({
                "absolute_file_path": target_str,
                "changes": changes,
                "preview": true,
            }),
        ));
    }
    burst.extend_from_slice(&McpSession::encode_message(
        "ping",
        json!({}),
        Some(json!(17)),
    ));
    session.write_raw(&burst);

    let first = session.recv_frame();
    let first_id = first.json["id"].as_i64().expect("integer id");
    let mut seen: HashMap<i64, Value> = HashMap::new();
    seen.insert(first_id, first.json);

    if let Some(busy) = seen.get(&17) {
        assert_eq!(busy["error"]["code"], json!(-32000));
        let msg = busy["error"]["message"].as_str().unwrap_or_default();
        assert!(msg.contains("Server busy"), "unexpected #17 error: {busy}");
    }

    let mut cancels = Vec::new();
    for req_id in 1..=16_i64 {
        cancels.extend_from_slice(&McpSession::encode_message(
            "notifications/cancelled",
            json!({ "requestId": req_id }),
            None,
        ));
    }
    session.write_raw(&cancels);

    let mut recovered = false;
    for attempt in 0..50_i64 {
        let ping_id = 100 + attempt;
        session.write_raw(&McpSession::encode_message(
            "ping",
            json!({}),
            Some(json!(ping_id)),
        ));
        while !seen.contains_key(&ping_id) {
            let reply = session.recv_frame();
            let id = reply.json["id"].as_i64().expect("integer id");
            seen.insert(id, reply.json);
        }
        if seen[&ping_id].get("result").is_some() {
            recovered = true;
            break;
        }
        assert_eq!(
            seen[&ping_id]["error"]["code"],
            json!(-32000),
            "expected -32000 while draining cancelled slots, got: {}",
            seen[&ping_id]
        );
        thread::sleep(Duration::from_millis(20));
    }

    assert!(
        recovered,
        "cancelled requests did not free transport capacity"
    );
    if let Some(reply_17) = seen.get(&17)
        && reply_17.get("error").is_some()
    {
        assert_eq!(reply_17["error"]["code"], json!(-32000));
    }

    session.close_and_wait();
}
