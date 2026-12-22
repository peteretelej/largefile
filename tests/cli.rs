mod common;

use common::{DEFAULT_IO_TIMEOUT, TestWorkspace, sha256_hex, test_binary};
use serde_json::Value;
use std::{
    ffi::OsStr,
    io::Read,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn invoke(ws: &TestWorkspace, args: &[&str], budget: Option<usize>) -> Output {
    let args: Vec<_> = args.iter().map(OsStr::new).collect();
    invoke_native(ws, &args, budget)
}

fn invoke_native(ws: &TestWorkspace, args: &[&OsStr], budget: Option<usize>) -> Output {
    let mut cmd = Command::new(test_binary());
    cmd.args(args)
        .current_dir(ws.root())
        .env("LARGEFILE_BACKUP_DIR", ws.backups())
        .env_remove("LARGEFILE_MAX_OUTPUT_TOKENS")
        .env_remove("LARGEFILE_MAX_OUTPUT_BYTES")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(budget) = budget {
        cmd.env("LARGEFILE_MAX_OUTPUT_BYTES", budget.to_string());
    }
    let mut child = cmd.spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let err = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let deadline = Instant::now() + DEFAULT_IO_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            out.join().unwrap();
            err.join().unwrap();
            panic!("CLI did not exit: {args:?}");
        }
        thread::sleep(Duration::from_millis(5));
    };
    Output {
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    }
}

fn json(output: &Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.ends_with(b"\n"));
    if code == 0 {
        assert!(output.stderr.is_empty());
    } else {
        assert!(!output.stderr.is_empty());
    }
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["response_version"], 1);
    value
}

#[test]
fn discovery_help_and_usage() {
    let ws = TestWorkspace::new();
    for args in [&["--help"][..], &["cli"], &["cli", "--help"]] {
        let out = invoke(&ws, args, None);
        assert!(out.status.success());
        let help = String::from_utf8(out.stdout).unwrap();
        assert!(help.contains("info") && help.contains("read PATH"));
    }
    let version = invoke(&ws, &["--version"], None);
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap(),
        format!("largefile-mcp {}\n", env!("CARGO_PKG_VERSION"))
    );
    let info = json(&invoke(&ws, &["cli", "info"], None), 0);
    assert_eq!(info["command"], "info");
    assert_eq!(info["result"]["package_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        info["result"]["readable_snapshot_formats"],
        serde_json::json!([])
    );
    let commands = info["result"]["commands"].as_array().unwrap();
    assert_eq!(commands, &[Value::from("info"), Value::from("read")]);
    for command in commands {
        let command = command.as_str().unwrap();
        let output = invoke(&ws, &["cli", command, "--help"], None);
        assert!(output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains(&format!("cli {command}"))
        );
    }
    for args in [
        &["unknown"][..],
        &["--version", "extra"],
        &["cli", "unknown"],
        &["cli", "info", "extra"],
        &["cli", "read"],
        &["cli", "read", "path", "--offset", "0"],
        &["cli", "read", "path", "--limit"],
        &["cli", "read", "path", "--mode", "other"],
        &["cli", "read", "path", "--fast"],
        &["cli", "read", "path", "--text", "--text"],
        &["cli", "read", "path", "another"],
    ] {
        let out = invoke(&ws, args, None);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty() && !out.stderr.is_empty());
    }
    let out = invoke(&ws, &["cli", "info", "--text"], None);
    assert!(
        out.status.success()
            && String::from_utf8(out.stdout)
                .unwrap()
                .contains("commands=info,read")
    );
}

#[test]
fn verified_read_paths_line_endings_and_literals() {
    let ws = TestWorkspace::new();
    let raw = b"one\r\ntwo\rthree\nfour\r\nfive\nsix\r\nneedle\r\nlast";
    let path = ws.write_bytes(" space .txt", raw);
    let absolute = path.to_str().unwrap();
    let result = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                " space .txt",
                "--offset",
                "2",
                "--limit",
                "2",
            ],
            None,
        ),
        0,
    );
    let body = &result["result"];
    assert_eq!(body["text"], "two\nthree\n");
    assert_eq!(body["content_hash"], sha256_hex(raw));
    assert_eq!(body["total_lines"], 8);
    assert_eq!(body["span"], serde_json::json!([2, 3]));
    assert_eq!(body["start_line"], 2);
    assert_eq!(body["end_line"], 3);
    assert!(body["continuation"].is_null());
    let result = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                absolute,
                "--pattern",
                "needle",
                "--offset",
                "1",
                "--limit",
                "6",
            ],
            None,
        ),
        0,
    );
    assert_eq!(result["result"]["match_line"], 7);
    assert_eq!(result["result"]["start_line"], 2);
    let result = json(
        &invoke(
            &ws,
            &["cli", "read", absolute, "--mode", "tail", "--limit", "1"],
            None,
        ),
        0,
    );
    assert_eq!(result["result"]["text"], "last");
    assert_eq!(result["result"]["start_line"], 8);
    ws.write_text("-leading", "dash");
    let result = json(&invoke(&ws, &["cli", "read", "--", "-leading"], None), 0);
    assert_eq!(result["result"]["text"], "dash");
    ws.write_text("~/local.txt", "literal tilde");
    let result = json(&invoke(&ws, &["cli", "read", "~/local.txt"], None), 0);
    assert_eq!(result["result"]["text"], "literal tilde");
    let output = invoke(&ws, &["cli", "read", absolute, "--pattern", "NEEDLE"], None);
    assert_eq!(json(&output, 1)["failure"]["scope"], "complete");
    let output = invoke(&ws, &["cli", "read", "absent"], None);
    assert_eq!(json(&output, 1)["failure"]["scope"], "incomplete");
}

#[test]
fn fast_and_semantic_reads() {
    let ws = TestWorkspace::new();
    ws.write_text(
        "code.rs",
        "// comment\nfn outer() {\n    let a = 1;\n    println!(\"{a}\");\n}\n\nfn second() {}\n",
    );
    let result = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "code.rs",
                "--mode",
                "semantic",
                "--pattern",
                "println!",
            ],
            None,
        ),
        0,
    );
    let body = &result["result"];
    assert_eq!(body["mode"], "semantic");
    assert_eq!(body["span"], serde_json::json!([2, 5]));
    assert!(body["enclosing_symbol"].as_str().unwrap().contains("outer"));
    assert_eq!(body["match_line"], 4);
    ws.write_text(
        "unknown.txt",
        &(1..=30).map(|n| format!("line {n}\n")).collect::<String>(),
    );
    let result = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "unknown.txt",
                "--mode",
                "semantic",
                "--offset",
                "15",
            ],
            None,
        ),
        0,
    );
    assert_eq!(result["result"]["mode"], "context_window");
    assert_eq!(result["result"]["span"], serde_json::json!([5, 25]));
    for (mode, content) in [("head", "line 1\n"), ("tail", "line 30\n")] {
        let result = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "read",
                    "unknown.txt",
                    "--mode",
                    mode,
                    "--fast",
                    "--limit",
                    "1",
                ],
                None,
            ),
            0,
        );
        let body = &result["result"];
        assert_eq!(body["text"], content);
        assert_eq!(body["scope"], "window");
        assert_eq!(body["validation"], "local-only");
        assert!(
            body["content_hash"].is_null()
                && body["total_lines"].is_null()
                && body["start_line"].is_null()
        );
    }
}

#[test]
fn byte_budget_and_cursor_binding() {
    let ws = TestWorkspace::new();
    let raw = "🙂\"\\\t\n".repeat(180);
    ws.write_text("data.txt", &raw);
    let args = ["cli", "read", "data.txt", "--limit", "500"];
    let full = invoke(&ws, &args, None);
    let full_body = json(&full, 0);
    assert_eq!(full_body["result"]["text"], raw);
    let exact = invoke(&ws, &args, Some(full.stdout.len()));
    assert_eq!(exact.stdout, full.stdout);
    let short = invoke(&ws, &args, Some(full.stdout.len() - 1));
    assert!(short.stdout.len() < full.stdout.len());
    assert_eq!(json(&short, 0)["result"]["delivery"], "clipped");
    let mut token = None::<String>;
    let mut joined = String::new();
    for _ in 0..100 {
        let mut page_args = args.to_vec();
        if let Some(token) = &token {
            page_args.extend(["--continuation", token]);
        }
        let output = invoke(&ws, &page_args, Some(950));
        assert!(output.stdout.len() <= 950);
        let result = json(&output, 0);
        let body = &result["result"];
        let text = body["text"].as_str().unwrap();
        assert!(!text.is_empty());
        joined.push_str(text);
        assert_eq!(body["content_hash"], sha256_hex(raw.as_bytes()));
        token = body["continuation"].as_str().map(str::to_owned);
        if token.is_none() {
            break;
        }
        assert_eq!(body["next_byte"], joined.len());
    }
    assert_eq!(joined, raw);
    assert!(token.is_none());
    let first = json(&invoke(&ws, &args, Some(950)), 0);
    let token = first["result"]["continuation"].as_str().unwrap();
    let mut resumed = args.to_vec();
    resumed.extend(["--continuation", token]);
    let mut text = resumed.clone();
    text.push("--text");
    let cross_format = invoke(&ws, &text, None);
    assert_eq!(cross_format.status.code(), Some(1));
    let text = invoke(
        &ws,
        &["cli", "read", "data.txt", "--limit", "500", "--text"],
        None,
    );
    assert!(text.status.success());
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .ends_with(&format!("{raw}\n"))
    );
    let mut text_token = None::<String>;
    let mut text_joined = String::new();
    for _ in 0..100 {
        let mut text_args = args.to_vec();
        text_args.push("--text");
        if let Some(token) = &text_token {
            text_args.extend(["--continuation", token]);
        }
        let output = invoke(&ws, &text_args, Some(950));
        assert!(output.status.success() && output.stderr.is_empty());
        assert!(output.stdout.len() <= 950);
        let output = String::from_utf8(output.stdout).unwrap();
        let (header, body) = output.split_once('\n').unwrap();
        let body = body.strip_suffix('\n').unwrap();
        assert!(!body.is_empty());
        text_joined.push_str(body);
        text_token = header
            .split_whitespace()
            .find_map(|field| field.strip_prefix("continuation="))
            .map(|value| serde_json::from_str(value).unwrap());
        if let Some(token) = &text_token {
            let mut wrong_format = args.to_vec();
            wrong_format.extend(["--continuation", token]);
            assert_eq!(invoke(&ws, &wrong_format, None).status.code(), Some(1));
        } else {
            break;
        }
    }
    assert_eq!(text_joined, raw);
    assert!(text_token.is_none());
    let wrong_mode = invoke(
        &ws,
        &[
            "cli",
            "read",
            "data.txt",
            "--mode",
            "semantic",
            "--continuation",
            token,
        ],
        None,
    );
    assert_eq!(wrong_mode.status.code(), Some(1));
    ws.write_text("data.txt", &raw.replace('🙂', "🫠"));
    assert_eq!(invoke(&ws, &resumed, None).status.code(), Some(1));
    let invalid = invoke(
        &ws,
        &["cli", "read", "data.txt", "--continuation", "garbage"],
        None,
    );
    assert_eq!(invalid.status.code(), Some(1));
    for args in [&args[..], &["cli", "info"]] {
        let tiny = invoke(&ws, args, Some(1));
        assert_eq!(tiny.status.code(), Some(1));
        assert!(tiny.stdout.is_empty() && !tiny.stderr.is_empty());
    }
}

#[cfg(windows)]
#[test]
fn ambiguous_windows_path_is_usage_error() {
    let ws = TestWorkspace::new();
    for path in [r"C:relative", r"\current-drive-rooted"] {
        let output = invoke(&ws, &["cli", "read", path], None);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn unrepresentable_path_is_usage_error() {
    use std::os::unix::ffi::OsStrExt;
    let ws = TestWorkspace::new();
    let output = invoke_native(
        &ws,
        &[
            OsStr::new("cli"),
            OsStr::new("read"),
            OsStr::from_bytes(b"non-utf8-\xff"),
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}
