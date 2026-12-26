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
    invoke_with_env(ws, args, budget, &[])
}

fn invoke_with_env(
    ws: &TestWorkspace,
    args: &[&OsStr],
    budget: Option<usize>,
    overrides: &[(&str, &str)],
) -> Output {
    invoke_with_stdout(ws, args, budget, overrides, Stdio::piped())
}

fn invoke_with_stdout(
    ws: &TestWorkspace,
    args: &[&OsStr],
    budget: Option<usize>,
    overrides: &[(&str, &str)],
    stdout: Stdio,
) -> Output {
    let mut cmd = Command::new(test_binary());
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("LARGEFILE_")
        {
            cmd.env_remove(key);
        }
    }
    cmd.args(args)
        .current_dir(ws.root())
        .env("LARGEFILE_BACKUP_DIR", ws.backups())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped());
    if let Some(budget) = budget {
        cmd.env("LARGEFILE_MAX_OUTPUT_BYTES", budget.to_string());
    }
    cmd.envs(overrides.iter().copied());
    let mut child = cmd.spawn().unwrap();
    let stdout = child.stdout.take();
    let mut stderr = child.stderr.take().unwrap();
    let out = thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stdout) = stdout {
            stdout.read_to_end(&mut bytes).unwrap();
        }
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
    assert_eq!(value["response_version"], 2);
    value
}

fn assert_budget_failure(output: &Output) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Raise output budget"));
}

fn index_args(dest: &str) -> [&str; 8] {
    [
        "cli",
        "index",
        "--root",
        ".",
        "--manifest",
        "files.json",
        "--out",
        dest,
    ]
}

#[test]
fn cli_insufficient_budget_is_distinct_from_operation_failure() {
    let ws = TestWorkspace::new();
    ws.write_text("src/main.rs", "fn main() {}\n");
    for args in [
        &["cli", "info"][..],
        &["cli", "read", "src/main.rs"],
        &["cli", "overview", "src/main.rs"],
        &["cli", "enclosing", "src/main.rs", "--line", "1"],
        &["cli", "search", "--literal", "main", "src/main.rs"],
        &["cli", "list", "src"],
        &["cli", "find", "src", "--pattern", "*.rs"],
    ] {
        assert_budget_failure(&invoke(&ws, args, Some(300)));
        let mut text = args.to_vec();
        text.push("--text");
        assert_budget_failure(&invoke(&ws, &text, Some(180)));
    }
    let output = invoke(&ws, &["cli", "read", "missing"], Some(300));
    assert!(output.stdout.len() <= 300);
    assert_eq!(json(&output, 1)["failure"]["scope"], "incomplete");
}

#[cfg(windows)]
fn assert_missing_stdout_refused(ws: &TestWorkspace, args: &[&str]) {
    use std::os::windows::io::BorrowedHandle;
    // SAFETY: A detached console's null handle has no resource to close or outlive.
    let detached = unsafe { BorrowedHandle::borrow_raw(std::ptr::null_mut()) };
    let stdout = Stdio::from(detached.try_clone_to_owned().unwrap());
    let args: Vec<_> = args.iter().map(OsStr::new).collect();
    let output = invoke_with_stdout(ws, &args, None, &[], stdout);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("stdout"));
}

#[test]
fn cli_broken_pipe_reports_published_snapshot() {
    let ws = TestWorkspace::new();
    write_manifest(&ws, &[]);
    let args = index_args("snapshot");
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = invoke_with_stdout(&ws, &args.map(OsStr::new), None, &[], writer.into());
    assert_eq!(output.status.code(), Some(1));
    let info = json(
        &invoke(&ws, &["cli", "info", "--file", "snapshot"], None),
        0,
    );
    let id = info["result"]["snapshot_id"].as_str().unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("snapshot_id={id}")));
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
        serde_json::json!([2])
    );
    assert_eq!(
        info["result"]["writable_snapshot_formats"],
        serde_json::json!([2])
    );
    assert_eq!(info["result"]["extractor_compatibility"], "outline-4");
    assert_eq!(
        info["result"]["compatible_extractors"],
        serde_json::json!(["outline-4"])
    );
    let expected_explicit = serde_json::json!({
        "legacy_decoder": "encoding_rs",
        "flag": "--encoding",
        "commands": ["read", "overview", "enclosing", "search"],
        "search_scope": "single_file",
        "manifest_field": "encodings",
        "manifest_commands": ["lookup", "index"],
    });
    assert_eq!(info["result"]["explicit_encoding"], expected_explicit);
    let commands = info["result"]["commands"].as_array().unwrap();
    assert_eq!(
        commands,
        &[
            "info",
            "read",
            "list",
            "find",
            "search",
            "overview",
            "enclosing",
            "edit",
            "revert",
            "lookup",
            "index"
        ]
        .map(Value::from)
    );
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
        &["cli", "enclosing", "path"],
        &["cli", "enclosing", "path", "--line", "0"],
        &["cli", "enclosing", "path", "--line", "1", "--depth", "0"],
        &["cli", "overview", "path", "--changed-lines", "[[4,2]]"],
        &["cli", "overview", "path", "--changed-lines", "null"],
    ] {
        let out = invoke(&ws, args, None);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty() && !out.stderr.is_empty());
    }
    let out = invoke(&ws, &["cli", "info", "--text"], None);
    let text_info = String::from_utf8(out.stdout).unwrap();
    let explicit_json = text_info
        .split_once("explicit_encoding=")
        .map(|(_, rest)| rest.trim_end())
        .unwrap_or_else(|| panic!("missing explicit_encoding in text info: {text_info}"));
    assert_eq!(
        serde_json::from_str::<Value>(explicit_json).unwrap(),
        expected_explicit
    );
    assert!(
        out.status.success()
            && text_info
                .contains("commands=info,read,list,find,search,overview,enclosing,edit,revert")
            && text_info.contains("readable_snapshot_formats=[2]")
            && text_info.contains("writable_snapshot_formats=[2]")
            && text_info.contains("compatible_extractors=[\"outline-4\"]")
            && text_info.contains("extractor_compatibility=outline-4"),
        "{text_info}"
    );
}

#[test]
fn cli_guarded_edit_and_restore() {
    let ws = TestWorkspace::new();
    let original = b"before\r\nsecond\r\n";
    let proposed = b"after\r\nsecond\r\n";
    let target = ws.write_bytes("data.txt", original);
    ws.write_text("changes.json", r#"[{"search":"before","replace":"after"}]"#);
    let before = sha256_hex(original);
    let after = sha256_hex(proposed);
    let preview_args = ["cli", "edit", "data.txt", "--changes", "changes.json"];
    assert_budget_failure(&invoke(&ws, &preview_args, Some(200)));
    let preview = json(&invoke(&ws, &preview_args, None), 0);
    assert_eq!(preview["result"]["committed"], false);
    assert_eq!(preview["result"]["content_hash"], before);
    assert_eq!(preview["result"]["proposed_hash"], after);
    let read = json(&invoke(&ws, &["cli", "read", "data.txt"], None), 0);
    assert_eq!(read["result"]["content_hash"], before);
    assert!(
        preview["result"]["diff"]
            .as_str()
            .unwrap()
            .contains("after")
    );
    let mut edit_args = preview_args.to_vec();
    edit_args.extend(["--expected-hash", &before]);
    let guarded_preview = json(&invoke(&ws, &edit_args, None), 0);
    assert_eq!(guarded_preview["result"]["committed"], false);
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert!(!ws.backups().exists());
    edit_args.push("--apply");

    std::fs::write(&target, b"before\r\neditor\r\n").unwrap();
    let stale = json(&invoke(&ws, &edit_args, None), 1);
    assert!(
        stale["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Stale expected_hash")
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"before\r\neditor\r\n");
    assert!(!ws.backups().exists());
    std::fs::write(&target, original).unwrap();

    #[cfg(windows)]
    assert_missing_stdout_refused(&ws, &edit_args);
    let refused = invoke(&ws, &edit_args, Some(250));
    assert_budget_failure(&refused);
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert!(!ws.backups().exists());

    let edited = json(&invoke(&ws, &edit_args, None), 0);
    assert_eq!(edited["result"]["committed"], true);
    assert_eq!(edited["result"]["content_hash"], after);
    let backup_id = edited["result"]["backup_id"].as_str().unwrap();
    assert!(backup_id.starts_with("lf2.") && backup_id.ends_with(&before));
    assert_eq!(
        std::fs::read(ws.backups().join(backup_id)).unwrap(),
        original
    );
    assert_eq!(std::fs::read(&target).unwrap(), proposed);
    let restore_args = [
        "cli",
        "revert",
        "data.txt",
        "--backup-id",
        backup_id,
        "--apply",
        "--expected-hash",
        &after,
    ];
    std::fs::write(&target, b"editor saved\r\n").unwrap();
    let stale = json(&invoke(&ws, &restore_args, None), 1);
    assert!(
        stale["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Stale expected_hash")
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"editor saved\r\n");
    assert_eq!(ws.backups().read_dir().unwrap().count(), 1);
    std::fs::write(&target, proposed).unwrap();

    // Only the success receipt fits this budget.
    let mut success_receipt = edited.clone();
    success_receipt["command"] = "revert".into();
    success_receipt["result"]["diff"] = "".into();
    let success_budget = serde_json::to_vec(&success_receipt).unwrap().len() + 1;
    #[cfg(windows)]
    assert_missing_stdout_refused(&ws, &restore_args);
    let refused = invoke(&ws, &restore_args, Some(success_budget));
    assert_budget_failure(&refused);
    assert_eq!(std::fs::read(&target).unwrap(), proposed);
    assert_eq!(ws.backups().read_dir().unwrap().count(), 1);

    let restored = json(&invoke(&ws, &restore_args, None), 0);
    assert_eq!(restored["result"]["committed"], true);
    assert_eq!(restored["result"]["content_hash"], before);
    let undo = restored["result"]["backup_id"].as_str().unwrap();
    assert!(undo.ends_with(&after));
    assert_eq!(std::fs::read(ws.backups().join(undo)).unwrap(), proposed);
    assert_eq!(std::fs::read(&target).unwrap(), original);
}

#[test]
fn cli_mutation_rejects_bad_intent() {
    let ws = TestWorkspace::new();
    let target = ws.write_text("data.txt", "before");
    let valid = r#"[{"search":"before","replace":"after"}]"#;
    for changes in [
        "null",
        "[]",
        "[1]",
        "[{}]",
        "[[\"before\",\"after\"]]",
        r#"[{"search":"before","replace":false}]"#,
        r#"[{"search":"before","replace":"after","extra":1}]"#,
        r#"[{"search":"before","search":"other","replace":"after"}]"#,
    ] {
        ws.write_text("changes.json", changes);
        let out = invoke(
            &ws,
            &["cli", "edit", "data.txt", "--changes", "changes.json"],
            None,
        );
        assert_eq!(out.status.code(), Some(2), "{changes}");
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
    ws.write_text("changes.json", valid);
    let hash = sha256_hex(b"before");
    let uppercase = hash.to_uppercase();
    for args in [
        &["cli", "edit", "data.txt"][..],
        &[
            "cli",
            "edit",
            "data.txt",
            "--changes",
            "changes.json",
            "--apply",
        ],
        &[
            "cli",
            "edit",
            "data.txt",
            "--changes",
            "changes.json",
            "--expected-hash",
            "bad",
        ],
        &[
            "cli",
            "edit",
            "data.txt",
            "--changes",
            "changes.json",
            "--expected-hash",
            &uppercase,
        ],
        &[
            "cli",
            "revert",
            "data.txt",
            "--backup-id",
            "123",
            "--expected-hash",
            &hash,
        ],
        &["cli", "revert", "data.txt", "--backup-id", "123", "--apply"],
        &[
            "cli",
            "revert",
            "data.txt",
            "--apply",
            "--expected-hash",
            &hash,
        ],
        &[
            "cli",
            "revert",
            "data.txt",
            "--backup-id",
            "",
            "--apply",
            "--expected-hash",
            &hash,
        ],
    ] {
        let out = invoke(&ws, args, None);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
    }
    assert_eq!(std::fs::read(&target).unwrap(), b"before");
    assert!(!ws.backups().exists());
    ws.write_text(
        "changes.json",
        r#"[{"search":"before","replace":"after"},{"search":"other","replace":"done"}]"#,
    );
    let args = ["cli", "edit", "data.txt", "--changes", "changes.json"].map(OsStr::new);
    assert_eq!(
        invoke_with_env(&ws, &args, None, &[("LARGEFILE_MAX_BATCH_CHANGES", "1")])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn cli_restores_explicit_legacy_id_and_retains_displaced_bytes() {
    let ws = TestWorkspace::new();
    let path = ws.write_text("data.txt", "current");
    let hash = sha256_hex(b"current");
    let (id, previous) = common::write_legacy_1_1_backup(
        ws.backups(),
        path.to_str().unwrap(),
        b"original",
        "1234567890",
    );
    let args = [
        "cli",
        "revert",
        "data.txt",
        "--backup-id",
        &id,
        "--apply",
        "--expected-hash",
        &hash,
    ]
    .map(OsStr::new);
    let restored = json(
        &invoke_with_env(&ws, &args, None, &[("LARGEFILE_MAX_BACKUPS", "1")]),
        0,
    );
    assert_eq!(restored["result"]["content_hash"], sha256_hex(b"original"));
    assert_eq!(restored["result"]["retention"], "complete");
    let undo = restored["result"]["backup_id"].as_str().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"original");
    assert_eq!(std::fs::read(ws.backups().join(undo)).unwrap(), b"current");
    assert!(!previous.exists());
    assert_eq!(ws.backups().read_dir().unwrap().count(), 1);
}

#[test]
fn cli_mutation_clipped_diff_still_reports_commit() {
    let ws = TestWorkspace::new();
    let target = ws.write_text("data.txt", "before");
    let proposed = "é".repeat(1000);
    let changes = serde_json::json!([{"search":"before","replace":proposed}]);
    ws.write_text("changes.json", &changes.to_string());
    let before = sha256_hex(b"before");
    let args = [
        "cli",
        "edit",
        "data.txt",
        "--changes",
        "changes.json",
        "--apply",
        "--expected-hash",
        &before,
    ];
    let output = invoke(&ws, &args, Some(650));
    assert!(output.stdout.len() <= 650);
    let result = json(&output, 0);
    assert_eq!(result["result"]["delivery"], "clipped");
    assert_eq!(result["result"]["committed"], true);
    assert_eq!(
        result["result"]["content_hash"],
        sha256_hex(proposed.as_bytes())
    );
    assert_eq!(std::fs::read(target).unwrap(), proposed.as_bytes());
}

#[cfg(windows)]
#[test]
fn cli_retention_failure_preserves_committed_receipt() {
    use std::os::windows::fs::OpenOptionsExt;
    let ws = TestWorkspace::new();
    let target = ws.write_text("data.txt", "before");
    ws.write_text("changes.json", r#"[{"search":"before","replace":"after"}]"#);
    let before = sha256_hex(b"before");
    let after = sha256_hex(b"after");
    let value = json(
        &invoke(
            &ws,
            &[
                "cli",
                "edit",
                "data.txt",
                "--changes",
                "changes.json",
                "--apply",
                "--expected-hash",
                &before,
            ],
            None,
        ),
        0,
    );
    let id = value["result"]["backup_id"].as_str().unwrap();
    let old = ws.backups().join(id);
    let _held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&old)
        .unwrap();
    let args = [
        "cli",
        "revert",
        "data.txt",
        "--backup-id",
        id,
        "--apply",
        "--expected-hash",
        &after,
    ]
    .map(OsStr::new);
    let result = json(
        &invoke_with_env(&ws, &args, None, &[("LARGEFILE_MAX_BACKUPS", "1")]),
        1,
    );
    assert_eq!(result["result"]["committed"], true);
    assert_eq!(result["result"]["retention"], "incomplete");
    assert_eq!(result["result"]["content_hash"], before);
    let undo = result["result"]["backup_id"].as_str().unwrap();
    assert_eq!(std::fs::read(ws.backups().join(undo)).unwrap(), b"after");
    assert_eq!(std::fs::read(&target).unwrap(), b"before");
    assert_eq!(std::fs::read(&old).unwrap(), b"before");
}

#[test]
fn cli_overview_exact_names_parents_and_recovery() {
    let ws = TestWorkspace::new();
    let prefix = "é".repeat(165);
    let (first, second) = (format!("{prefix}a"), format!("{prefix}b"));
    let source = format!(
        "import foo from 'foo';\r\nconst outer = () => {{\r\n  [1].map(() => {{\r\n    function {first}() {{}}\r\n    function {second}() {{}}\r\n  }});\r\n}};\r\nconst {{ a }} = () => a;"
    );
    ws.write_text("names.ts", &source);
    let args = [
        "cli",
        "overview",
        "names.ts",
        "--changed-lines",
        "[[4,4,\"added\"]]",
    ];
    let full = json(&invoke(&ws, &args, Some(6000)), 0);
    let full = &full["result"];
    assert_eq!(full["content_hash"], sha256_hex(source.as_bytes()));
    assert_eq!(full["total_lines"], 8);
    assert_eq!(full["outline_status"], "ok");
    let rows = full["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert!(rows[0]["name"].is_null());
    assert_eq!(rows[1]["name"], "outer");
    assert_eq!(rows[2]["kind"], "anonymous");
    assert_eq!(rows[2]["parent"], 1);
    assert_eq!(rows[3]["name"], first);
    assert_eq!(rows[4]["name"], second);
    assert_eq!(rows[3]["label"], rows[4]["label"]);
    assert_eq!(rows[3]["parent"], 2);
    assert_eq!(rows[4]["parent"], 2);
    assert_eq!(rows[3]["first"], 4);
    assert_eq!(rows[3]["last"], 4);
    assert_eq!(rows[3]["change"], "added");
    assert_eq!(rows[2]["change"], "modified");
    assert!(rows[5]["name"].is_null());

    let mut recovered = Vec::new();
    let mut token = None::<String>;
    for _ in 0..rows.len() {
        let mut request = args.to_vec();
        if let Some(token) = &token {
            request.extend(["--continuation", token]);
        }
        let output = invoke(&ws, &request, Some(1600));
        assert!(output.stdout.len() <= 1600);
        let page = json(&output, 0);
        let page = &page["result"];
        recovered.extend(page["rows"].as_array().unwrap().iter().cloned());
        token = page["continuation"].as_str().map(str::to_owned);
        if token.is_none() {
            break;
        }
    }
    assert_eq!(&recovered, rows);
    let clipped = json(&invoke(&ws, &args, Some(1600)), 0);
    let token = clipped["result"]["continuation"].as_str().unwrap();
    for request in [
        vec!["cli", "overview", "names.ts", "--continuation", token],
        vec![
            "cli",
            "enclosing",
            "names.ts",
            "--line",
            "4",
            "--continuation",
            token,
        ],
    ] {
        assert!(
            json(&invoke(&ws, &request, None), 1)["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("stale")
        );
    }
    let mut resume = args.to_vec();
    resume.extend(["--continuation", token]);
    let mut text = resume.clone();
    text.push("--text");
    assert_eq!(invoke(&ws, &text, None).status.code(), Some(1));
    ws.write_text("names.ts", &source.replace("outer", "other"));
    assert!(
        json(&invoke(&ws, &resume, None), 1)["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("stale")
    );
}

#[test]
fn cli_navigation_selection_and_fallbacks() {
    let ws = TestWorkspace::new();
    for (path, source, names) in [
        (
            "qualified.cpp",
            "int ns::run() { return 0; }\nint proto();\n",
            vec!["ns::run", "proto"],
        ),
        (
            "single.rb",
            "class C\n  def self.run\n    1\n  end\nend\n",
            vec!["C", "run"],
        ),
    ] {
        ws.write_text(path, source);
        let result = json(&invoke(&ws, &["cli", "overview", path], None), 0);
        let rows = result["result"]["rows"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            names
        );
    }
    let proto = json(
        &invoke(
            &ws,
            &[
                "cli",
                "enclosing",
                "qualified.cpp",
                "--line",
                "2",
                "--context-lines",
                "1",
            ],
            None,
        ),
        0,
    );
    assert_eq!(proto["result"]["fallback"], "top_level");
    assert_eq!(proto["result"]["span"], serde_json::json!([2, 2]));

    let source = "# Parent\r\n## Child\r```\r\n## ignored\r\n```\n##\n";
    ws.write_text("headings.md", source);
    let args = ["cli", "overview", "headings.md"].map(OsStr::new);
    let markdown = json(
        &invoke_with_env(
            &ws,
            &args,
            None,
            &[("LARGEFILE_ENABLE_TREE_SITTER", "false")],
        ),
        0,
    );
    let rows = markdown["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["last"], 5);
    assert_eq!(rows[1]["name"], "Child");
    assert_eq!(rows[1]["parent"], 0);
    assert!(rows[2]["name"].is_null());

    for (path, content, reason) in [
        ("bad.py", "def broken(:\n", "syntax_error"),
        ("notes.txt", "TODO item\n", "unsupported_language"),
    ] {
        ws.write_text(path, content);
        let result = json(&invoke(&ws, &["cli", "overview", path], None), 0);
        assert_eq!(result["result"]["fallback"], reason);
        assert_eq!(result["result"]["text_fallback"], true);
        assert!(result["result"]["rows"][0]["name"].is_null());
    }
    ws.write_text("disabled.rs", "fn ok() {}\n");
    let args = ["cli", "overview", "disabled.rs"].map(OsStr::new);
    let disabled = json(
        &invoke_with_env(
            &ws,
            &args,
            None,
            &[("LARGEFILE_ENABLE_TREE_SITTER", "false")],
        ),
        0,
    );
    assert_eq!(disabled["result"]["fallback"], "disabled");
    ws.write_text("empty.rs", "");
    let empty = json(&invoke(&ws, &["cli", "overview", "empty.rs"], None), 0);
    assert_eq!(empty["result"]["total_lines"], 0);
    assert_eq!(empty["result"]["rows"], serde_json::json!([]));
    ws.write_bytes("binary.png", b"\x89PNG\r\n\x1a\n");
    let binary = json(&invoke(&ws, &["cli", "overview", "binary.png"], None), 0);
    assert_eq!(binary["result"]["scope"], "sample");
    assert!(binary["result"]["content_hash"].is_null());
    assert!(binary["result"]["total_lines"].is_null());
}

#[test]
fn cli_enclosing_depth_and_utf8_pages() {
    let ws = TestWorkspace::new();
    let source = format!(
        "const outer = () => {{\n  const a = () => {{\n    let v = \"{}\";\n  }};\n  function b() {{}} function c() {{}}\n}};\n",
        "🙂".repeat(1000)
    );
    ws.write_text("nested.ts", &source);
    let outer = json(
        &invoke(
            &ws,
            &[
                "cli",
                "enclosing",
                "nested.ts",
                "--line",
                "3",
                "--depth",
                "2",
            ],
            None,
        ),
        0,
    );
    assert_eq!(outer["result"]["span"], serde_json::json!([1, 6]));
    let sibling = json(
        &invoke(&ws, &["cli", "enclosing", "nested.ts", "--line", "5"], None),
        0,
    );
    assert_eq!(sibling["result"]["enclosing_symbol"], "function b()");
    let args = ["cli", "enclosing", "nested.ts", "--line", "3"];
    let mut token = None::<String>;
    let mut body = String::new();
    for _ in 0..20 {
        let mut request = args.to_vec();
        if let Some(token) = &token {
            request.extend(["--continuation", token]);
        }
        let output = invoke(&ws, &request, Some(1000));
        assert!(output.stdout.len() <= 1000);
        let page = json(&output, 0);
        let result = &page["result"];
        assert_eq!(result["span"], serde_json::json!([2, 4]));
        body.push_str(result["text"].as_str().unwrap());
        token = result["continuation"].as_str().map(str::to_owned);
        if token.is_none() {
            break;
        }
        assert_eq!(result["next_byte"], body.len());
    }
    assert_eq!(
        body,
        source
            .lines()
            .skip(1)
            .take(3)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    );
}

#[test]
fn cli_list_find_selection_and_limits() {
    let ws = TestWorkspace::new();
    ws.write_text("tree/.gitignore", "ignored.txt\n");
    ws.write_text("tree/.hidden.txt", "h");
    ws.write_text("tree/ignored.txt", "i");
    ws.write_text("tree/sub/child.txt", "c");
    let latest = ws.write_text("tree/new file.txt", "data");
    std::fs::File::options()
        .write(true)
        .open(&latest)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(2_000_000_000))
        .unwrap();
    let list = json(&invoke(&ws, &["cli", "list", "tree"], None), 0);
    let result = &list["result"];
    assert_eq!(result["scope"], "complete");
    assert_eq!(result["rows"][0]["type"], "dir");
    assert_eq!(result["rows"][0]["path"], "sub");
    assert_eq!(result["rows"][0]["child_count"], 1);
    assert_eq!(result["rows"][1]["path"], "new file.txt");
    assert_eq!(result["rows"][1]["size_bytes"], 4);
    let partial = json(
        &invoke(&ws, &["cli", "list", "tree", "--max-entries", "1"], None),
        0,
    );
    assert_eq!(partial["result"]["scope"], "incomplete");
    assert_eq!(partial["result"]["report"]["unchecked"], "new file.txt");
    let find = json(
        &invoke(
            &ws,
            &[
                "cli",
                "find",
                "tree",
                "--pattern",
                "*.txt",
                "--include-hidden",
                "--respect-gitignore",
                "false",
            ],
            None,
        ),
        0,
    );
    assert_eq!(find["result"]["total_matches"], 4);
    assert_eq!(find["result"]["order"], "newest_first");
    assert_eq!(
        std::path::Path::new(find["result"]["rows"][0]["path"].as_str().unwrap()),
        latest
    );
    assert_eq!(
        find["result"]["rows"][0]["modified_unix_ns"],
        2_000_000_000_000_000_000u64
    );
    let fuzzy = json(
        &invoke(
            &ws,
            &[
                "cli",
                "find",
                "tree",
                "--pattern",
                "new file.tx",
                "--fuzzy",
                "--max-depth",
                "1",
            ],
            None,
        ),
        0,
    );
    assert_eq!(fuzzy["result"]["total_matches"], 1);
    let args = ["cli", "find", "tree", "--pattern", "*.txt"].map(OsStr::new);
    let cap = json(
        &invoke_with_env(&ws, &args, None, &[("LARGEFILE_MAX_DIR_SEARCH_FILES", "1")]),
        0,
    );
    assert_eq!(cap["result"]["scope"], "incomplete");
    assert_eq!(cap["result"]["order"], "traversal");
    for command in ["list", "find"] {
        let mut args = vec!["cli", command, "tree", "--text"];
        if command == "find" {
            args.extend(["--pattern", "*.txt"]);
        }
        let out = invoke(&ws, &args, None);
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(&format!("command={command}")));
        assert!(serde_json::from_str::<Value>(text.lines().nth(1).unwrap()).is_ok());
    }
}

#[test]
fn cli_list_find_wide_modification_time() {
    #[derive(serde::Deserialize)]
    struct Row {
        modified_unix_ns: i128,
    }
    #[derive(serde::Deserialize)]
    struct ResultBody {
        rows: Vec<Row>,
    }
    #[derive(serde::Deserialize)]
    struct Response {
        result: ResultBody,
    }

    let ws = TestWorkspace::new();
    let path = ws.write_text("tree/old.txt", "data");
    let Some(time) = std::time::UNIX_EPOCH.checked_sub(Duration::from_secs(10_000_000_000)) else {
        eprintln!("Host cannot represent a wide modification time");
        return;
    };
    let file = std::fs::File::options().write(true).open(path).unwrap();
    if file.set_modified(time).is_err() {
        eprintln!("Filesystem cannot set a wide modification time");
        return;
    }
    let actual = file.metadata().unwrap().modified().unwrap();
    let Ok(before_epoch) = std::time::UNIX_EPOCH.duration_since(actual) else {
        eprintln!("Filesystem did not retain a pre-epoch modification time");
        return;
    };
    let expected = -(before_epoch.as_nanos() as i128);
    if expected >= i64::MIN as i128 {
        eprintln!("Filesystem did not retain a wide modification time");
        return;
    }

    for args in [
        &["cli", "list", "tree"][..],
        &["cli", "find", "tree", "--pattern", "*.txt"],
    ] {
        let output = invoke(&ws, args, None);
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response: Response = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response.result.rows.len(), 1);
        assert_eq!(response.result.rows[0].modified_unix_ns, expected);
        let exact = invoke(&ws, args, Some(output.stdout.len()));
        assert_eq!(exact.stdout, output.stdout);
        assert!(exact.status.success());

        let mut args = args.to_vec();
        args.push("--text");
        let output = invoke(&ws, &args, None);
        assert!(output.status.success() && output.stderr.is_empty());
        let text = String::from_utf8_lossy(&output.stdout);
        let row: Row = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(row.modified_unix_ns, expected);
        let exact = invoke(&ws, &args, Some(output.stdout.len()));
        assert_eq!(exact.stdout, output.stdout);
        assert!(exact.status.success());
    }
}

#[test]
fn cli_search_locations_counts_and_context() {
    let ws = TestWorkspace::new();
    let fixture = common::test_data_path("typescript/vscode-extension.ts");
    let fixture = ws.write_bytes("fixture.ts", &std::fs::read(fixture).unwrap());
    let result = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "wrap",
                fixture.to_str().unwrap(),
                "--locations-only",
            ],
            None,
        ),
        0,
    );
    let rows = result["result"]["rows"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["line"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [45, 54, 58]
    );
    assert!(
        rows.iter()
            .all(|r| r["root"] == 1 && r.get("snippet").is_none())
    );
    let ws = TestWorkspace::new();
    let source = ws.write_text("root/data.txt", "before\n🌎needle needle\nafter\n");
    ws.write_text("root/.gitignore", "ignored.txt\n");
    ws.write_text("root/.hidden.txt", "needle");
    ws.write_text("root/ignored.txt", "needle");
    let result = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--regex",
                "needle",
                "root",
                source.to_str().unwrap(),
                "--context-lines",
                "1",
            ],
            None,
        ),
        0,
    );
    let result = &result["result"];
    assert_eq!(result["total_matches"], 1);
    assert_eq!(result["report"]["overlaps"], 1);
    let row = &result["rows"][0];
    assert_eq!(row["line"], 2);
    assert_eq!(row["column"], 2);
    assert_eq!(row["snippet"], "🌎needle needle");
    assert_eq!(
        row["context"],
        serde_json::json!([{"line":1,"text":"before"},{"line":3,"text":"after"}])
    );
    let counts = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "needle",
                "root",
                "--count-only",
                "--include-hidden",
                "--respect-gitignore",
                "false",
                "--include-pattern",
                "*.txt",
            ],
            None,
        ),
        0,
    );
    assert_eq!(counts["result"]["total_matches"], 3);
    assert!(
        counts["result"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["matches"] == 1 && r.get("line").is_none())
    );
    for path in ["root/.hidden.txt", "root/ignored.txt"] {
        let explicit = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "search",
                    "--literal",
                    "needle",
                    path,
                    "--include-hidden",
                    "--respect-gitignore",
                    "false",
                ],
                None,
            ),
            0,
        );
        assert_eq!(explicit["result"]["total_matches"], 1);
    }
    let out = invoke(
        &ws,
        &[
            "cli",
            "search",
            "--literal",
            "needle",
            "root",
            "--locations-only",
            "--text",
        ],
        None,
    );
    assert!(out.status.success());
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("\"column\":2")
    );
    for args in [
        &["cli", "search", "root"][..],
        &[
            "cli",
            "search",
            "--literal",
            "needle",
            "--regex",
            "needle",
            "root",
        ],
        &[
            "cli",
            "search",
            "--literal",
            "needle",
            "root",
            "--count-only",
            "--locations-only",
        ],
        &[
            "cli",
            "find",
            "root",
            "--pattern",
            "*",
            "--respect-gitignore",
            "maybe",
        ],
        &["cli", "list", "root", "--max-depth", "0"],
    ] {
        let out = invoke(&ws, args, None);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn cli_search_paging_and_provisional_evidence() {
    let ws = TestWorkspace::new();
    let filename = if cfg!(windows) {
        "a space.txt"
    } else {
        "a \"space\".txt"
    };
    let path = ws.write_text(
        format!("tree/folder/{filename}"),
        "hit\nhit\nhit\nhit\nhit\nhit\nhit\nhit\nhit\nhit\n",
    );
    ws.write_text("tree/folder/b.txt", "hit\n");
    let args = [
        "cli",
        "search",
        "--literal",
        "hit",
        "tree",
        "--locations-only",
        "--max-results",
        "2",
    ];
    let first = invoke(&ws, &args, None);
    let first_size = first.stdout.len();
    let first = json(&first, 0);
    assert_eq!(first["result"]["total_matches"], 11);
    assert_eq!(first["result"]["delivery"], "clipped");
    assert_eq!(
        std::path::Path::new(first["result"]["rows"][0]["path"].as_str().unwrap()),
        std::path::Path::new("folder").join(filename)
    );
    let exact = invoke(&ws, &args, Some(first_size));
    assert_eq!(exact.stdout.len(), first_size);
    let clipped = json(&invoke(&ws, &args, Some(first_size - 1)), 0);
    assert_eq!(clipped["result"]["shown"], 1);
    let token = clipped["result"]["continuation"].as_str().unwrap();
    let mut resumed = args.to_vec();
    resumed.extend(["--continuation", token]);
    let next = json(&invoke(&ws, &resumed, None), 0);
    assert_eq!(next["result"]["scope"], "suffix");
    assert!(next["result"]["total_matches"].is_null());
    assert_eq!(next["result"]["rows"][0]["line"], 2);
    let mut different_format = resumed.clone();
    different_format.push("--text");
    assert_eq!(invoke(&ws, &different_format, None).status.code(), Some(1));
    std::fs::write(&path, "hit\nhit\nchanged\n").unwrap();
    assert!(
        json(&invoke(&ws, &resumed, None), 1)["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("stale")
    );
    ws.write_text(
        "long.txt",
        &format!("hit\nhit\n{}\nhit\n", "x".repeat(300_000)),
    );
    let partial = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--regex",
                "hit",
                "long.txt",
                "--max-results",
                "1",
            ],
            None,
        ),
        0,
    );
    let result = &partial["result"];
    assert_eq!(result["scope"], "incomplete");
    assert_eq!(result["observed_matches"], 2);
    assert_eq!(
        result["incomplete"]["checked_lines"],
        serde_json::json!([1, 2])
    );
    assert_eq!(result["incomplete"]["restart_line"], 3);
    assert_eq!(result["omitted_line"], 2);
    assert_eq!(result["rows"][0]["provisional"], true);
    assert!(result["continuation"].is_null());

    let capped = [
        "cli",
        "search",
        "--literal",
        "hit",
        "tree",
        "--locations-only",
    ];
    let limit = [("LARGEFILE_MAX_DIR_SEARCH_FILES", "1")];
    let out = invoke_with_env(&ws, &capped.map(OsStr::new), None, &limit);
    let result = json(&out, 0);
    assert_eq!(result["result"]["scope"], "incomplete");
    assert_eq!(result["result"]["delivery"], "complete");
    assert_eq!(result["result"]["observed_matches"], 2);
    assert_eq!(result["result"]["incomplete"]["reason"], "file_limit");
    let token = result["result"]["continuation"].as_str().unwrap();
    let mut resume = capped.to_vec();
    resume.extend(["--continuation", token]);
    let out = invoke_with_env(
        &ws,
        &resume.iter().map(OsStr::new).collect::<Vec<_>>(),
        None,
        &limit,
    );
    let result = json(&out, 0);
    assert_eq!(result["result"]["scope"], "suffix");
    assert_eq!(result["result"]["observed_matches"], 1);

    ws.write_text(
        "snippet.txt",
        &format!("{} hit {}", "x".repeat(600), "x".repeat(600)),
    );
    let args = [
        "cli",
        "search",
        "--literal",
        "hit",
        "snippet.txt",
        "--context-lines",
        "0",
    ];
    let compact = json(&invoke(&ws, &args, Some(750)), 0);
    assert_eq!(compact["result"]["snippets"], "omitted");
    assert_eq!(compact["result"]["delivery"], "clipped");
    assert_eq!(compact["result"]["rows"][0]["column"], 602);
    assert!(compact["result"]["rows"][0].get("snippet").is_none());
}

#[test]
fn cli_c_prototypes_in_one_declaration_are_live_and_saved() {
    let ws = TestWorkspace::new();
    ws.write_text(
        "api.h",
        "int first(void), (*callback)(void),\n    second(void), *third(void);\n",
    );
    write_manifest(&ws, &["api.h"]);
    let overview = json(&invoke(&ws, &["cli", "overview", "api.h"], None), 0);
    let rows = overview["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let receipt = json(&invoke(&ws, &index_args("saved"), None), 0);
    let id = receipt["result"]["snapshot_id"].as_str().unwrap();
    for (row, name) in rows.iter().zip(["first", "second", "third"]) {
        assert_eq!(row["name"], name);
        let live = lookup_args(&["--name", name]);
        let saved = [
            "cli",
            "lookup",
            "--file",
            "saved",
            "--expect-id",
            id,
            "--name",
            name,
        ];
        for args in [live.as_slice(), saved.as_slice()] {
            let page = json(&invoke(&ws, args, None), 0);
            let result = &page["result"];
            assert_eq!(result["snapshot_id"], id);
            assert_eq!(result["total_matches"], 1);
            let found = &result["rows"][0];
            assert_eq!(found["name"], name);
            assert_eq!(found["kind"], "prototype");
            assert_eq!(found["first"], 1);
            assert_eq!(found["last"], 2);
        }
    }
}

#[test]
fn cli_overview_clips_before_overlapping_computed_names() {
    let ws = TestWorkspace::new();
    let source = format!(
        "function small() {{}}\nconst obj = {}'{}'{};",
        "{[".repeat(128),
        "x".repeat(1024 * 1024),
        "]() {}}".repeat(128)
    );
    ws.write_text("nested.js", &source);
    for text in [false, true] {
        let mut args = vec!["cli", "overview", "nested.js"];
        if text {
            args.push("--text");
        }
        let output = invoke(&ws, &args, Some(1600));
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.len() <= 1600);
        let token = if text {
            let text = std::str::from_utf8(&output.stdout).unwrap();
            let mut lines = text.lines();
            let header = lines.next().unwrap();
            assert!(
                header
                    .split_whitespace()
                    .any(|field| field == "symbols=129")
            );
            assert!(header.contains("delivery=\"clipped\""));
            assert!(lines.next().unwrap().contains("\"name\":\"small\""));
            assert!(lines.next().is_none());
            let value = header
                .split_whitespace()
                .find_map(|field| field.strip_prefix("continuation="))
                .unwrap();
            serde_json::from_str::<String>(value).unwrap()
        } else {
            let page = json(&output, 0);
            let result = &page["result"];
            assert_eq!(result["symbols"], 129);
            assert_eq!(result["shown"], 1);
            assert_eq!(result["delivery"], "clipped");
            assert_eq!(result["rows"][0]["name"], "small");
            result["continuation"].as_str().unwrap().to_owned()
        };
        args.extend(["--continuation", &token]);
        assert_budget_failure(&invoke(&ws, &args, Some(1600)));
    }
}

#[test]
fn cli_index_rejects_occupied_destination_before_opening_root() {
    let ws = TestWorkspace::new();
    write_manifest(&ws, &["api.h"]);
    let dest = ws.write_text("occupied", "keep");
    #[cfg(unix)]
    std::os::unix::fs::symlink("missing", ws.path("dangling")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file("missing", ws.path("dangling")).unwrap();
    for path in ["occupied", "dangling"] {
        let mut args = index_args(path);
        args[3] = "absent-root";
        let failure = json(&invoke(&ws, &args, None), 1);
        assert!(
            failure["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("destination already exists")
        );
    }
    assert_eq!(std::fs::read(dest).unwrap(), b"keep");
    assert!(ws.path("dangling").is_symlink());
}

#[test]
fn cli_search_budget_at_provisional_boundary() {
    let ws = TestWorkspace::new();
    ws.write_text("a", "hit\nhit\n");
    ws.write_text("b", &format!("hit\n{}\n", "x".repeat(300_000)));
    let args = [
        "cli",
        "search",
        "--regex",
        "hit",
        "a",
        "b",
        "--locations-only",
        "--respect-gitignore",
        "false",
    ];
    let full = json(&invoke(&ws, &args, None), 0);
    assert_eq!(full["result"]["shown"], 3);
    assert_eq!(full["result"]["rows"][2]["provisional"], true);

    let clipped = invoke(&ws, &args, Some(750));
    assert!(clipped.stdout.len() <= 750);
    let result = json(&clipped, 0);
    let body = &result["result"];
    assert_eq!(body["scope"], "incomplete");
    assert_eq!(body["delivery"], "clipped");
    assert!(body["total_matches"].is_null());
    assert_eq!(body["observed_matches"], 3);
    assert_eq!(body["shown"], 2);
    assert_eq!(
        body["rows"].as_array().unwrap(),
        &full["result"]["rows"].as_array().unwrap()[..2]
    );
    assert!(body["continuation"].is_null());
    assert_eq!(body["omitted_line"], 1);
    assert_eq!(body["incomplete"]["unchecked"], "b");
    assert_eq!(body["incomplete"]["restart_line"], 2);
    assert_eq!(
        body["incomplete"]["checked_lines"],
        serde_json::json!([1, 1])
    );
    assert_eq!(
        invoke(&ws, &args, Some(clipped.stdout.len())).stdout,
        clipped.stdout
    );

    let mut text_args = args.to_vec();
    text_args.push("--text");
    let full_text = invoke(&ws, &text_args, None);
    assert!(full_text.status.success());
    let budget = full_text.stdout.len() - 1;
    let clipped_text = invoke(&ws, &text_args, Some(budget));
    assert!(clipped_text.status.success() && clipped_text.stderr.is_empty());
    assert!(clipped_text.stdout.len() <= budget);
    let text = String::from_utf8_lossy(&clipped_text.stdout);
    assert_eq!(text.lines().count(), 3);
    assert!(text.contains("shown=2") && text.contains("omitted_line=1"));
    assert!(!text.contains("continuation="));

    ws.write_text("a", &"hit\n".repeat(8));
    let prefix = json(&invoke(&ws, &args, Some(900)), 0);
    let body = &prefix["result"];
    let shown = body["shown"].as_u64().unwrap();
    assert!((1..8).contains(&shown));
    let token = body["continuation"].as_str().unwrap();
    let mut resumed = args.to_vec();
    resumed.extend(["--continuation", token]);
    let next = json(&invoke(&ws, &resumed, None), 0);
    assert_eq!(next["result"]["rows"][0]["line"], shown + 1);
    assert_eq!(next["result"]["rows"][0]["path"], "a");
    assert!(next["result"]["total_matches"].is_null());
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
    assert_eq!(body["text"], "two\rthree\nfour\n");
    assert_eq!(body["content_hash"], sha256_hex(raw));
    assert_eq!(body["total_lines"], 7);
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
    assert_eq!(result["result"]["match_line"], 6);
    assert_eq!(result["result"]["start_line"], 1);
    let result = json(
        &invoke(
            &ws,
            &["cli", "read", absolute, "--mode", "tail", "--limit", "1"],
            None,
        ),
        0,
    );
    assert_eq!(result["result"]["text"], "last");
    assert_eq!(result["result"]["start_line"], 7);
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

#[cfg(windows)]
#[test]
fn windows_snapshot_paths_reject_device_namespace_and_allow_verbatim_paths() {
    let ws = TestWorkspace::new();
    ws.write_text("a.rs", "fn example() {}");
    write_manifest(&ws, &["a.rs"]);
    let device_root = format!(r"\\.\{}", ws.root().display());
    let device_dest = format!(r"{device_root}\snapshot");
    let mut bad_root = index_args("snapshot");
    bad_root[3] = &device_root;
    for args in [
        bad_root.as_slice(),
        &index_args(&device_dest),
        &["cli", "info", "--file", &device_dest],
        &["cli", "lookup", "--file", &device_dest, "--name", "example"],
    ] {
        let output = invoke(&ws, args, None);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("drive or UNC share"));
        assert!(!ws.path("snapshot").try_exists().unwrap());
    }

    let root = ws.root().canonicalize().unwrap();
    let dest = root.join("snapshot");
    let dest = dest.to_str().unwrap();
    let mut args = index_args(dest);
    args[3] = root.to_str().unwrap();
    let receipt = json(&invoke(&ws, &args, None), 0);
    assert_eq!(receipt["result"]["parsed"], 1);
    let info = json(&invoke(&ws, &["cli", "info", "--file", dest], None), 0);
    assert_eq!(info["result"], receipt["result"]);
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
fn lookup_args<'a>(query: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["cli", "lookup", "--root", ".", "--manifest", "files.json"];
    args.extend_from_slice(query);
    args
}

fn write_manifest(ws: &TestWorkspace, files: &[&str]) {
    ws.write_text(
        "files.json",
        &serde_json::json!({"revision":"rev-1","files":files}).to_string(),
    );
}

#[test]
fn parser_rows_preserve_literal_selection_and_source_names() {
    let ws = TestWorkspace::new();
    let run = |args: &[&str]| json(&invoke(&ws, args, None), 0)["result"].take();
    ws.write_text("keys.js", "const obj = { [\r'key']() {} };\n");
    write_manifest(&ws, &["keys.js"]);
    let name = "[\r'key']";
    let overview = run(&["cli", "overview", "keys.js"]);
    assert_eq!(overview["rows"][0]["name"], name);
    let live = run(&lookup_args(&["--name", name]));
    assert_eq!(live["rows"][0]["name"], name);
    run(&index_args("saved"));
    let saved = run(&["cli", "lookup", "--file", "saved", "--name", name]);
    assert_eq!(live["rows"], saved["rows"]);

    let text = "# One\r# Two\nbody\n";
    ws.write_text("sections.md", text);
    let read = run(&[
        "cli",
        "read",
        "sections.md",
        "--mode",
        "semantic",
        "--pattern",
        "# Two",
    ]);
    assert_eq!(read["match_line"], 1);
    assert_eq!(read["enclosing_symbol"], "# Two");
    assert_eq!(read["text"], text);
}

#[test]
fn git_line_selection_survives_saved_lookup() {
    let ws = TestWorkspace::new();
    let raw = "def bare():\r    x = 1\n    return 2\n";
    ws.write_text("sample.py", raw);
    write_manifest(&ws, &["sample.py"]);
    let run = |args: &[&str]| json(&invoke(&ws, args, None), 0)["result"].take();
    let search = run(&["cli", "search", "--literal", "return 2", "sample.py"]);
    assert_eq!(search["rows"][0]["line"], 2);
    assert_eq!(search["rows"][0]["column"], 5);
    let read = run(&["cli", "read", "sample.py", "--offset", "2", "--limit", "1"]);
    assert_eq!(read["text"], "    return 2\n");
    let overview = run(&["cli", "overview", "sample.py", "--changed-lines", "[[2,2]]"]);
    assert_eq!(overview["rows"][0]["change"], "modified");
    let enclosing = run(&["cli", "enclosing", "sample.py", "--line", "2"]);
    assert_eq!(enclosing["text"], raw);
    assert_eq!(enclosing["enclosing_symbol"], "def bare()");
    let query = ["--path", "sample.py", "--line", "2"];
    let live = run(&lookup_args(&query));
    assert_eq!(live["rows"][0]["name"], "bare");
    assert_eq!(live["rows"][0]["last"], 2);
    run(&index_args("saved"));
    let saved = run(&[
        "cli",
        "lookup",
        "--file",
        "saved",
        "--path",
        "sample.py",
        "--line",
        "2",
    ]);
    assert_eq!(saved["rows"], live["rows"]);
    assert_eq!(saved["snapshot_id"], live["snapshot_id"]);
}

#[test]
fn lookup_live_source_facts_and_identity() {
    let ws = TestWorkspace::new();
    let bytes = include_bytes!("test_data/typescript/vscode-extension.ts");
    ws.write_bytes("fixture.ts", bytes);
    write_manifest(&ws, &["fixture.ts"]);
    let result = json(&invoke(&ws, &lookup_args(&["--name", "wrap"]), None), 0);
    let body = &result["result"];
    assert_eq!(body["scope"], "complete");
    assert_eq!(body["requested"], 1);
    assert_eq!(body["parsed"], 1);
    let row = &body["rows"][0];
    assert_eq!(row["name"], "wrap");
    assert_eq!(row["first"], 45);
    assert_eq!(row["last"], 56);
    assert_eq!(row["parent"]["first"], 39);
    assert_eq!(row["parent"]["last"], 60);
    assert_eq!(row["content_hash"], sha256_hex(bytes));
    let read = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "fixture.ts",
                "--offset",
                "45",
                "--limit",
                "12",
            ],
            None,
        ),
        0,
    );
    assert_eq!(row["content_hash"], read["result"]["content_hash"]);
    for (line, first, last) in [("52", 45, 56), ("58", 39, 60)] {
        let data = json(
            &invoke(
                &ws,
                &lookup_args(&["--path", "fixture.ts", "--line", line]),
                None,
            ),
            0,
        );
        assert_eq!(data["result"]["snapshot_id"], body["snapshot_id"]);
        let selected = &data["result"]["rows"][0];
        assert_eq!(selected["first"], first);
        assert_eq!(selected["last"], last);
        assert_eq!(selected["content_hash"], row["content_hash"]);
    }
    assert_eq!(ws.root().read_dir().unwrap().count(), 2);
    let second_root = TestWorkspace::new();
    second_root.write_bytes("fixture.ts", bytes);
    write_manifest(&second_root, &["fixture.ts"]);
    let second = json(
        &invoke(&second_root, &lookup_args(&["--name", "wrap"]), None),
        0,
    );
    assert_eq!(second["result"]["snapshot_id"], body["snapshot_id"]);
}

#[test]
fn saved_outline_survives_source_changes_and_exit() {
    let consumer = TestWorkspace::new();
    let source = TestWorkspace::new();
    let fixture = include_bytes!("test_data/typescript/vscode-extension.ts");
    source.write_bytes("fixture.ts", fixture);
    source.write_text("empty.rs", "");
    write_manifest(&source, &["fixture.ts", "empty.rs", "missing.rs"]);
    let live = json(&invoke(&source, &lookup_args(&["--name", "wrap"]), None), 0);
    let dest = consumer.root().join("saved.outline");
    let index = [
        "cli",
        "index",
        "--root",
        ".",
        "--manifest",
        "files.json",
        "--out",
        dest.to_str().unwrap(),
    ];
    let receipt = json(&invoke(&source, &index, None), 0);
    let summary = &receipt["result"];
    let id = summary["snapshot_id"].as_str().unwrap();
    assert_eq!(summary["snapshot_id"], live["result"]["snapshot_id"]);
    assert_eq!(summary["parsed"], 2);
    assert_eq!(summary["omitted"], 1);
    let original = std::fs::read(&dest).unwrap();
    assert_eq!(invoke(&source, &index, None).status.code(), Some(1));
    assert_eq!(std::fs::read(&dest).unwrap(), original);
    for (path, line, code, status) in [
        ("fixture.ts", "1", 0, "no_match"),
        ("fixture.ts", "611", 0, "matched"),
        ("fixture.ts", "612", 1, ""),
        ("empty.rs", "1", 1, ""),
    ] {
        let live = json(
            &invoke(
                &source,
                &lookup_args(&["--path", path, "--line", line]),
                None,
            ),
            code,
        );
        let saved = json(
            &invoke(
                &consumer,
                &[
                    "cli",
                    "lookup",
                    "--file",
                    "saved.outline",
                    "--expect-id",
                    id,
                    "--path",
                    path,
                    "--line",
                    line,
                ],
                None,
            ),
            code,
        );
        if code == 0 {
            assert_eq!(saved["result"]["rows"], live["result"]["rows"]);
            assert_eq!(saved["result"]["match_status"], status);
        } else {
            assert_eq!(saved["failure"], live["failure"]);
        }
    }
    let live_read = [
        "cli",
        "read",
        "fixture.ts",
        "--offset",
        "45",
        "--limit",
        "12",
    ];
    let read = json(&invoke(&source, &live_read, None), 0);
    assert_eq!(
        read["result"]["content_hash"],
        live["result"]["rows"][0]["content_hash"]
    );
    source.write_text("fixture.ts", "// edited\n");
    let stale = json(&invoke(&source, &live_read, None), 0);
    assert_ne!(
        stale["result"]["content_hash"],
        read["result"]["content_hash"]
    );
    drop(source);
    let info = ["cli", "info", "--file", "saved.outline", "--expect-id", id];
    let inspected = json(&invoke(&consumer, &info, None), 0);
    assert_eq!(inspected["result"], *summary);
    let mut text_info = info.to_vec();
    text_info.push("--text");
    let text_result = invoke(&consumer, &text_info, None);
    assert!(text_result.status.success());
    assert!(String::from_utf8(text_result.stdout).unwrap().contains(id));
    let mut omissions = info.to_vec();
    omissions.push("--omissions");
    let omitted = json(&invoke(&consumer, &omissions, None), 0);
    assert_eq!(
        omitted["result"]["rows"],
        serde_json::json!([{"path":"missing.rs","reason":"missing"}])
    );
    let lookup = [
        "cli",
        "lookup",
        "--file",
        "saved.outline",
        "--expect-id",
        id,
    ];
    let mut name = lookup.to_vec();
    name.extend(["--name", "wrap"]);
    let saved = json(&invoke(&consumer, &name, None), 0);
    assert_eq!(saved["result"]["rows"], live["result"]["rows"]);
    let mut text_name = name.clone();
    text_name.push("--text");
    let text_result = invoke(&consumer, &text_name, None);
    assert!(text_result.status.success());
    let text = String::from_utf8(text_result.stdout).unwrap();
    let mut text_lines = text.lines();
    assert!(text_lines.next().unwrap().contains(id));
    let text_rows: Vec<Value> = text_lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(text_rows, *saved["result"]["rows"].as_array().unwrap());
    let row = &saved["result"]["rows"][0];
    assert_eq!(row["first"], 45);
    assert_eq!(row["last"], 56);
    assert_eq!(row["parent"]["first"], 39);
    assert_eq!(row["parent"]["last"], 60);
    assert_eq!(row["parent"]["name"], Value::Null);
    let native: Vec<_> = name.iter().map(OsStr::new).collect();
    let disabled = json(
        &invoke_with_env(
            &consumer,
            &native,
            None,
            &[("LARGEFILE_ENABLE_TREE_SITTER", "false")],
        ),
        0,
    );
    assert_eq!(disabled, saved);
    for (path, line, status, expected) in [
        ("fixture.ts", "58", 0, "matched"),
        ("missing.rs", "900", 0, "unavailable"),
        ("other.rs", "1", 0, "unavailable"),
        ("empty.rs", "1", 1, ""),
    ] {
        let mut args = lookup.to_vec();
        args.extend(["--path", path, "--line", line]);
        let result = json(&invoke(&consumer, &args, None), status);
        if status == 0 {
            assert_eq!(result["result"]["match_status"], expected);
            if path == "fixture.ts" {
                assert_eq!(result["result"]["rows"][0]["first"], 39);
                assert_eq!(result["result"]["rows"][0]["last"], 60);
            }
        }
    }
    for (label, data) in [
        ("truncated", &original[..original.len() - 1]),
        ("incomplete", &original[..original.len() / 2]),
    ] {
        consumer.write_bytes(label, data);
        let response = invoke(&consumer, &["cli", "info", "--file", label], None);
        assert_eq!(response.status.code(), Some(1));
    }
    let mut trailing = original.clone();
    trailing.push(b'\n');
    consumer.write_bytes("trailing", &trailing);
    assert_eq!(
        invoke(&consumer, &["cli", "info", "--file", "trailing"], None)
            .status
            .code(),
        Some(1)
    );
    let mut corrupt = original.clone();
    let position = corrupt
        .windows(b"wrap".len())
        .position(|bytes| bytes == b"wrap")
        .unwrap();
    corrupt[position] = b'x';
    consumer.write_bytes("corrupt", &corrupt);
    assert_eq!(
        invoke(&consumer, &["cli", "info", "--file", "corrupt"], None)
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        invoke(
            &consumer,
            &[
                "cli",
                "info",
                "--file",
                "saved.outline",
                "--expect-id",
                "wrong"
            ],
            None
        )
        .status
        .code(),
        Some(1)
    );
    assert_eq!(
        invoke(
            &consumer,
            &[
                "cli",
                "lookup",
                "--file",
                "saved.outline",
                "--root",
                ".",
                "--name",
                "wrap"
            ],
            None
        )
        .status
        .code(),
        Some(2)
    );
}

#[test]
fn saved_lookup_key_errors_are_usage_errors() {
    let ws = TestWorkspace::new();
    ws.write_text("actual.rs", "fn main() {}");
    for (dest, files) in [("empty", &[][..]), ("populated", &["actual.rs"][..])] {
        write_manifest(&ws, files);
        json(&invoke(&ws, &index_args(dest), None), 0);
        let mut query = [
            "cli",
            "lookup",
            "--file",
            dest,
            "--path",
            "../actual.rs",
            "--name",
            "main",
        ];
        let output = invoke(&ws, &query, None);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty() && !output.stderr.is_empty());

        query[5] = "actual.rs.";
        let output = invoke(&ws, &query, None);
        if cfg!(windows) {
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty() && !output.stderr.is_empty());
        } else {
            assert_eq!(json(&output, 0)["result"]["path_status"], "out_of_set");
        }
        let mut damaged = std::fs::read(ws.path(dest)).unwrap();
        damaged.pop();
        ws.write_bytes(dest, &damaged);
        assert!(json(&invoke(&ws, &query, None), 1)["failure"].is_object());
    }
}

#[test]
fn saved_outline_paging_and_publication() {
    let ws = TestWorkspace::new();
    for file in ["b.rs", "a.rs"] {
        ws.write_text(file, &"fn hit() {}\n".repeat(8));
    }
    let missing: Vec<_> = (0..20).map(|n| format!("missing-{n:02}.rs")).collect();
    let mut paths = vec!["b.rs", "a.rs"];
    paths.extend(missing.iter().map(String::as_str));
    write_manifest(&ws, &paths);
    let mut index = index_args("snapshot");
    #[cfg(windows)]
    assert_missing_stdout_refused(&ws, &index);
    assert_budget_failure(&invoke(&ws, &index, Some(300)));
    assert!(!ws.root().join("snapshot").exists());
    index[7] = "missing-dir/snapshot";
    assert_eq!(invoke(&ws, &index, None).status.code(), Some(1));
    index[7] = "snapshot";
    let receipt = json(&invoke(&ws, &index, None), 0);
    let id = receipt["result"]["snapshot_id"].as_str().unwrap();
    let name = [
        "cli",
        "lookup",
        "--file",
        "snapshot",
        "--expect-id",
        id,
        "--name",
        "hit",
    ];
    let omissions = [
        "cli",
        "info",
        "--file",
        "snapshot",
        "--expect-id",
        id,
        "--omissions",
    ];
    let mut first_tokens = Vec::new();
    for args in [&name[..], &omissions[..]] {
        let full = json(&invoke(&ws, args, Some(12000)), 0);
        let mut rows = Vec::new();
        let mut cursor = None::<String>;
        loop {
            let mut request = args.to_vec();
            if let Some(token) = &cursor {
                request.extend(["--continuation", token]);
            }
            let output = invoke(&ws, &request, Some(1250));
            assert!(output.stdout.len() <= 1250);
            let page = json(&output, 0);
            assert_eq!(page["result"]["snapshot_id"], id);
            let batch = page["result"]["rows"].as_array().unwrap();
            assert!(!batch.is_empty());
            if cursor.is_none() {
                first_tokens.push(page["result"]["continuation"].as_str().unwrap().to_owned());
            }
            rows.extend(batch.iter().cloned());
            cursor = page["result"]["continuation"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
            assert!(rows.len() < full["result"]["rows"].as_array().unwrap().len());
        }
        assert_eq!(rows, *full["result"]["rows"].as_array().unwrap());
    }
    let mut cross = name.to_vec();
    cross.extend(["--continuation", &first_tokens[1]]);
    assert_eq!(invoke(&ws, &cross, None).status.code(), Some(1));
    let mut text = name.to_vec();
    text.extend(["--continuation", &first_tokens[0], "--text"]);
    assert_eq!(invoke(&ws, &text, None).status.code(), Some(1));
    let live = lookup_args(&["--name", "hit", "--continuation", &first_tokens[0]]);
    assert_eq!(invoke(&ws, &live, None).status.code(), Some(1));
    for args in [&name[..], &omissions, &omissions[..6]] {
        assert_budget_failure(&invoke(&ws, args, Some(300)));
    }
    ws.write_text(
        "files.json",
        &serde_json::json!({"revision":"rev-2","files":paths}).to_string(),
    );
    index[7] = "second";
    let second = json(&invoke(&ws, &index, None), 0);
    assert_ne!(second["result"]["snapshot_id"], id);
    let mut swap = name;
    swap[3] = "second";
    assert_eq!(invoke(&ws, &swap, None).status.code(), Some(1));
    let mut resumed = vec![
        "cli",
        "lookup",
        "--file",
        "second",
        "--name",
        "hit",
        "--continuation",
        &first_tokens[0],
    ];
    assert_eq!(invoke(&ws, &resumed, None).status.code(), Some(1));
    resumed[3] = "snapshot";
    resumed[5] = "different";
    assert_eq!(invoke(&ws, &resumed, None).status.code(), Some(1));
    index[7] = "third";
    let native: Vec<_> = index.iter().map(OsStr::new).collect();
    let third = json(
        &invoke_with_env(
            &ws,
            &native,
            None,
            &[("LARGEFILE_ENABLE_TREE_SITTER", "false")],
        ),
        0,
    );
    assert_ne!(
        third["result"]["snapshot_id"],
        second["result"]["snapshot_id"]
    );
    assert_eq!(third["result"]["omission_counts"]["parser_disabled"], 2);
    let historical_omission = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "third",
                "--expect-id",
                third["result"]["snapshot_id"].as_str().unwrap(),
                "--path",
                "a.rs",
                "--line",
                "1",
            ],
            None,
        ),
        0,
    );
    assert_eq!(historical_omission["result"]["path_status"], "omitted");
    assert_eq!(
        historical_omission["result"]["path_omission"],
        "parser_disabled"
    );
    let text_dest = [
        "cli",
        "index",
        "--root",
        ".",
        "--manifest",
        "files.json",
        "--out",
        "text.outline",
        "--text",
    ];
    let text_receipt = invoke(&ws, &text_dest, None);
    assert!(text_receipt.status.success());
    assert!(
        String::from_utf8(text_receipt.stdout)
            .unwrap()
            .contains(second["result"]["snapshot_id"].as_str().unwrap())
    );
}
#[test]
fn lookup_live_membership_and_coverage() {
    let ws = TestWorkspace::new();
    ws.write_text(".gitignore", "hidden/\n");
    ws.write_text("hidden/.empty.rs", "");
    ws.write_text("blank.rs", "\r\n\n");
    ws.write_text("bad.py", "def bad(:\n");
    ws.write_text("notes.txt", "TODO\n");
    ws.write_bytes("binary.rs", b"\x89PNG\r\n\x1a\n");
    ws.write_bytes("ambiguous.rs", b"\0\0\0");
    ws.write_bytes("broken.rs", b"\xff\xfe\x61");
    ws.write_text("too_large.rs", &" ".repeat(2 * 1024 * 1024 + 1));
    ws.write_text("too_many.md", &"# a\n".repeat(50_001));
    ws.write_text("valid.rs", "// header\r\nfn hit() {}\r\n\n// end");
    let files = [
        "notes.txt",
        "missing.rs",
        "bad.py",
        "binary.rs",
        "ambiguous.rs",
        "broken.rs",
        "too_large.rs",
        "too_many.md",
        "hidden/.empty.rs",
        "blank.rs",
        "valid.rs",
    ];
    write_manifest(&ws, &files);
    let data = json(&invoke(&ws, &lookup_args(&["--name", "absent"]), None), 0);
    let body = &data["result"];
    assert_eq!(body["scope"], "incomplete");
    assert_eq!(body["delivery"], "complete");
    assert_eq!(body["match_status"], "unknown");
    assert_eq!(body["requested"], 11);
    assert_eq!(body["parsed"], 3);
    assert_eq!(body["omitted"], 8);
    for reason in [
        "unsupported_language",
        "missing",
        "syntax_error",
        "binary",
        "ambiguous",
        "undecodable",
        "size_limit",
        "symbol_limit",
    ] {
        assert_eq!(body["omission_counts"][reason], 1, "{reason}: {body}");
    }
    for (file, line, expected) in [
        ("missing.rs", "100", "omitted"),
        ("different.rs", "100", "out_of_set"),
        ("valid.rs", "4", "parsed"),
        ("blank.rs", "2", "parsed"),
    ] {
        let response = json(
            &invoke(&ws, &lookup_args(&["--path", file, "--line", line]), None),
            0,
        );
        assert_eq!(response["result"]["path_status"], expected);
        assert_eq!(response["result"]["rows"], serde_json::json!([]));
    }
    for (file, line) in [
        ("valid.rs", "5"),
        ("blank.rs", "3"),
        ("hidden/.empty.rs", "1"),
    ] {
        let response = json(
            &invoke(&ws, &lookup_args(&["--path", file, "--line", line]), None),
            1,
        );
        assert!(
            response["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("beyond end")
        );
    }
    let row = json(&invoke(&ws, &lookup_args(&["--name", "hit"]), None), 0);
    assert_eq!(row["result"]["rows"][0]["total_lines"], 4);
    assert_eq!(row["result"]["rows"][0]["first"], 2);
    assert_eq!(
        row["result"]["rows"][0]["content_hash"],
        sha256_hex(b"// header\r\nfn hit() {}\r\n\n// end")
    );
    ws.write_text(".ignored.rs", "fn hidden() {}");
    write_manifest(&ws, &[".ignored.rs"]);
    let visible = json(&invoke(&ws, &lookup_args(&["--name", "hidden"]), None), 0);
    assert_eq!(visible["result"]["scope"], "complete");
    assert_eq!(visible["result"]["rows"][0]["path"], ".ignored.rs");
    write_manifest(&ws, &[]);
    let empty = json(&invoke(&ws, &lookup_args(&["--name", "hit"]), None), 0);
    assert_eq!(empty["result"]["scope"], "complete");
    assert_eq!(empty["result"]["requested"], 0);
    assert_eq!(empty["result"]["match_status"], "no_match");
}

#[test]
fn lookup_live_exact_selection_and_disabled_parser() {
    let ws = TestWorkspace::new();
    let prefix = "é".repeat(165);
    let (first, second) = (format!("{prefix}a"), format!("{prefix}b"));
    ws.write_text("names.ts", &format!("import foo from 'foo';\nconst outer = () => {{\n  [1].map(() => {{\n    function {first}() {{}}\n    function {second}() {{}}\n  }});\n}};\nconst {{ a }} = () => a;"));
    ws.write_text("same.ts", "function outer() {\n function child() {}\n}\nfunction outer() {\n function child() {}\n}\nfunction a() {} function b() {}\n");
    ws.write_text(
        "qualified.cpp",
        "int ns::run() { return 0; }\nint proto();\n",
    );
    ws.write_text("single.rb", "class C\n  def self.run\n    1\n  end\nend\n");
    ws.write_text(
        "headings.md",
        "# Parent\r\n## Child\r```\r\n## ignored\r\n```\n##\n",
    );
    write_manifest(
        &ws,
        &[
            "names.ts",
            "same.ts",
            "qualified.cpp",
            "single.rb",
            "headings.md",
        ],
    );
    for (name, path, first_line, kind) in [
        (&first[..], "names.ts", 4, "function"),
        (&second[..], "names.ts", 5, "function"),
        ("ns::run", "qualified.cpp", 1, "function"),
        ("proto", "qualified.cpp", 2, "prototype"),
        ("run", "single.rb", 2, "method"),
        ("Child", "headings.md", 2, "h2"),
    ] {
        let data = json(
            &invoke(&ws, &lookup_args(&["--name", name, "--path", path]), None),
            0,
        );
        let rows = data["result"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], name);
        assert_eq!(rows[0]["first"], first_line);
        assert_eq!(rows[0]["kind"], kind);
        if path == "names.ts" {
            assert_eq!(rows[0]["parent"]["kind"], "anonymous");
            assert!(rows[0]["parent"]["name"].is_null());
        }
    }
    for absent in ["foo", "a"] {
        let data = json(
            &invoke(
                &ws,
                &lookup_args(&["--name", absent, "--path", "names.ts"]),
                None,
            ),
            0,
        );
        assert_eq!(data["result"]["match_status"], "no_match");
    }
    let result = json(&invoke(&ws, &lookup_args(&["--name", "child"]), None), 0);
    let rows = result["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["parent"]["first"], 1);
    assert_eq!(rows[1]["parent"]["first"], 4);
    let line = json(
        &invoke(
            &ws,
            &lookup_args(&["--path", "same.ts", "--line", "7"]),
            None,
        ),
        0,
    );
    assert_eq!(line["result"]["rows"][0]["name"], "a");
    let proto = json(
        &invoke(
            &ws,
            &lookup_args(&["--path", "qualified.cpp", "--line", "2"]),
            None,
        ),
        0,
    );
    assert_eq!(proto["result"]["match_status"], "no_match");
    let args = lookup_args(&["--name", "Child"]);
    let native: Vec<_> = args.iter().map(OsStr::new).collect();
    let disabled = json(
        &invoke_with_env(
            &ws,
            &native,
            None,
            &[("LARGEFILE_ENABLE_TREE_SITTER", "false")],
        ),
        0,
    );
    assert_eq!(disabled["result"]["parsed"], 1);
    assert_eq!(disabled["result"]["omission_counts"]["parser_disabled"], 4);
    assert_eq!(disabled["result"]["rows"][0]["parent"]["name"], "Parent");
    assert_eq!(disabled["result"]["rows"][0]["last"], 4);
    assert_ne!(
        disabled["result"]["snapshot_id"],
        result["result"]["snapshot_id"]
    );
}

#[test]
fn lookup_live_rejects_invalid_membership_and_aliases() {
    use std::fs;
    let ws = TestWorkspace::new();
    ws.write_text("actual.rs", "fn a() {}");
    for invalid in [
        "",
        "{}",
        r#"["r",["actual.rs"]]"#,
        r#"{"revision":"r","files":[]}{}"#,
        r#"{"revision":"r","revision":"s","files":[]}"#,
        r#"{"revision":"r","files":[],"files":[]}"#,
        r#"{"revision":"","files":[]}"#,
        r#"{"revision":"r","files":null}"#,
        r#"{"revision":"r","files":[],"extra":0}"#,
    ] {
        ws.write_text("files.json", invalid);
        let index = index_args("snapshot");
        for args in [&lookup_args(&["--name", "a"])[..], &index] {
            assert!(json(&invoke(&ws, args, None), 1)["failure"].is_object());
        }
        assert!(!ws.path("snapshot").exists());
    }
    for key in [
        "",
        "..",
        "./actual.rs",
        "sub/../actual.rs",
        "/actual.rs",
        "C:actual.rs",
        "C:/actual.rs",
        r"\\server\share\actual.rs",
        "sub//actual.rs",
        "sub/",
        "a\0b",
    ] {
        write_manifest(&ws, &[key]);
        assert_eq!(
            invoke(&ws, &lookup_args(&["--name", "a"]), None)
                .status
                .code(),
            Some(1),
            "{key:?}"
        );
    }
    for duplicate in ["actual.rs", "missing.rs"] {
        write_manifest(&ws, &[duplicate, duplicate]);
        assert_eq!(
            invoke(&ws, &lookup_args(&["--name", "a"]), None)
                .status
                .code(),
            Some(1)
        );
    }
    fs::hard_link(ws.path("actual.rs"), ws.path("hard.rs")).unwrap();
    write_manifest(&ws, &["actual.rs", "hard.rs"]);
    assert_eq!(
        invoke(&ws, &lookup_args(&["--name", "a"]), None)
            .status
            .code(),
        Some(1)
    );
    #[cfg(windows)]
    {
        for invalid in [
            "dir\\actual.rs",
            "actual.rs:stream",
            "CON",
            "dir/LPT¹.rs",
            "actual.rs.",
            "dir /actual.rs",
        ] {
            write_manifest(&ws, &[invalid]);
            assert_eq!(
                invoke(&ws, &lookup_args(&["--name", "a"]), None)
                    .status
                    .code(),
                Some(1),
                "{invalid}"
            );
        }
        write_manifest(&ws, &["actual.rs", "ACTUAL.RS"]);
        assert_eq!(
            invoke(&ws, &lookup_args(&["--name", "a"]), None)
                .status
                .code(),
            Some(1)
        );
        std::os::windows::fs::symlink_file(ws.path("actual.rs"), ws.path("link.rs")).unwrap();
        std::os::windows::fs::symlink_dir(ws.root(), ws.path("linkdir")).unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(ws.path("actual.rs"), ws.path("link.rs")).unwrap();
        std::os::unix::fs::symlink(ws.root(), ws.path("linkdir")).unwrap();
        ws.write_text("literal\\path.rs", "fn literal() {}");
        write_manifest(&ws, &["literal\\path.rs"]);
        let data = json(
            &invoke(
                &ws,
                &lookup_args(&["--name", "literal", "--path", "literal\\path.rs"]),
                None,
            ),
            0,
        );
        assert_eq!(data["result"]["rows"][0]["path"], "literal\\path.rs");
    }
    fs::create_dir(ws.path("directory.rs")).unwrap();
    write_manifest(
        &ws,
        &["link.rs", "linkdir/actual.rs", "actual.rs", "directory.rs"],
    );
    let data = json(&invoke(&ws, &lookup_args(&["--name", "a"]), None), 0);
    assert_eq!(data["result"]["omission_counts"]["link"], 2);
    assert_eq!(data["result"]["omission_counts"]["nonregular"], 1);
    assert_eq!(data["result"]["rows"][0]["path"], "actual.rs");
    for invalid in [
        vec!["--path", "actual.rs", "--line", "0"],
        vec!["--path", "actual.rs"],
        vec!["--name", ""],
        vec!["--name", "a", "--line", "1"],
        vec!["--path", "../actual.rs", "--name", "a"],
    ] {
        assert_eq!(
            invoke(&ws, &lookup_args(&invalid), None).status.code(),
            Some(2)
        );
    }
    let exact = json(
        &invoke(
            &ws,
            &lookup_args(&["--path", "ACTUAL.rs", "--name", "a"]),
            None,
        ),
        0,
    );
    assert_eq!(exact["result"]["path_status"], "out_of_set");
}

#[test]
fn lookup_live_delivery_and_stale_cursor() {
    let ws = TestWorkspace::new();
    for path in ["z.rs", "a.rs", "é.rs"] {
        ws.write_text(path, &"fn hit() {}\n".repeat(5));
    }
    write_manifest(&ws, &["z.rs", "a.rs", "é.rs"]);
    let args = lookup_args(&["--name", "hit"]);
    let full_output = invoke(&ws, &args, Some(12000));
    let full = json(&full_output, 0);
    let exact = invoke(&ws, &args, Some(full_output.stdout.len()));
    assert_eq!(exact.stdout, full_output.stdout);
    let full = &full["result"];
    assert_eq!(full["observed_matches"], 15);
    assert_eq!(full["rows"][0]["path"], "a.rs");
    let mut delivered = Vec::new();
    let mut token = None::<String>;
    let mut first_token = None;
    for _ in 0..15 {
        let mut request = args.clone();
        if let Some(token) = &token {
            request.extend(["--continuation", token]);
        }
        let output = invoke(&ws, &request, Some(1250));
        assert!(output.stdout.len() <= 1250);
        let result = json(&output, 0);
        let body = &result["result"];
        assert_eq!(body["snapshot_id"], full["snapshot_id"]);
        assert!(body["shown"].as_u64().unwrap() > 0);
        for row in body["rows"].as_array().unwrap() {
            assert_eq!(
                row["content_hash"],
                sha256_hex("fn hit() {}\n".repeat(5).as_bytes())
            );
        }
        delivered.extend(body["rows"].as_array().unwrap().iter().cloned());
        token = body["continuation"].as_str().map(str::to_owned);
        if first_token.is_none() {
            first_token = token.clone();
        }
        if token.is_none() {
            break;
        }
    }
    assert_eq!(&delivered, full["rows"].as_array().unwrap());
    let mut text_rows = Vec::new();
    let mut text_token = None::<String>;
    for _ in 0..15 {
        let mut request = args.clone();
        request.push("--text");
        if let Some(next) = &text_token {
            request.extend(["--continuation", next]);
        }
        let page = invoke(&ws, &request, Some(1250));
        assert!(
            page.status.success(),
            "{}",
            String::from_utf8_lossy(&page.stderr)
        );
        assert!(page.stdout.len() <= 1250);
        let text = String::from_utf8(page.stdout).unwrap();
        let mut lines = text.lines();
        let header = lines.next().unwrap();
        assert!(header.contains(full["snapshot_id"].as_str().unwrap()));
        text_rows.extend(lines.map(|line| serde_json::from_str::<Value>(line).unwrap()));
        text_token = header
            .split_whitespace()
            .find_map(|field| field.strip_prefix("continuation="))
            .map(|value| serde_json::from_str(value).unwrap());
        if text_token.is_none() {
            break;
        }
    }
    assert_eq!(&text_rows, full["rows"].as_array().unwrap());
    let token = first_token.as_deref().unwrap();
    let mut resumed = args.clone();
    resumed.extend(["--continuation", token]);
    let mut text = resumed.clone();
    text.push("--text");
    assert_eq!(invoke(&ws, &text, None).status.code(), Some(1));
    assert_eq!(
        invoke(
            &ws,
            &lookup_args(&["--name", "other", "--continuation", token]),
            None
        )
        .status
        .code(),
        Some(1)
    );
    assert_eq!(
        invoke(
            &ws,
            &lookup_args(&["--name", "hit", "--continuation", "bad"]),
            None
        )
        .status
        .code(),
        Some(1)
    );
    write_manifest(&ws, &["a.rs", "é.rs", "z.rs"]);
    let reordered = json(&invoke(&ws, &args, Some(12000)), 0);
    assert_eq!(reordered["result"]["snapshot_id"], full["snapshot_id"]);
    ws.write_text("z.rs", &"fn hit() {}\r\n".repeat(5));
    assert_eq!(invoke(&ws, &resumed, None).status.code(), Some(1));
    let long = "é".repeat(1000);
    ws.write_text("long.ts", &format!("function {long}() {{}}"));
    write_manifest(&ws, &["long.ts"]);
    let oversized = invoke(&ws, &lookup_args(&["--name", &long]), Some(1000));
    assert_budget_failure(&oversized);
    assert!(String::from_utf8_lossy(&oversized.stderr).contains("complete row"));
}

#[cfg(unix)]
#[test]
fn lookup_traverses_search_only_directories() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let ws = TestWorkspace::new();
    ws.write_text("source/nested/main.rs", "fn main() {}");
    write_manifest(&ws, &["nested/main.rs"]);
    let args = [
        "cli",
        "lookup",
        "--root",
        "source",
        "--manifest",
        "files.json",
        "--name",
        "main",
    ];
    for directory in [ws.path("source"), ws.path("source/nested")] {
        let original = fs::metadata(&directory).unwrap().permissions();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o111)).unwrap();
        if fs::read_dir(&directory).is_ok() {
            fs::set_permissions(&directory, original).unwrap();
            return;
        }
        let output = invoke(&ws, &args, None);
        fs::set_permissions(&directory, original).unwrap();
        let response = json(&output, 0);
        assert_eq!(response["result"]["scope"], "complete");
        assert_eq!(response["result"]["rows"][0]["path"], "nested/main.rs");
    }
}

#[test]
fn lookup_live_denied_member() {
    use std::fs;
    let ws = TestWorkspace::new();
    let path = ws.write_text("denied.rs", "fn secret() {}");
    ws.write_text("ok.rs", "fn good() {}");
    write_manifest(&ws, &["denied.rs", "ok.rs"]);
    #[cfg(windows)]
    let _guard = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap()
    };
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        let original = fs::metadata(&path).unwrap().permissions();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&path).is_ok() {
            fs::set_permissions(&path, original).unwrap();
            return;
        }
        original
    };
    let output = invoke(&ws, &lookup_args(&["--name", "good"]), None);
    #[cfg(unix)]
    fs::set_permissions(&path, permissions).unwrap();
    let data = json(&output, 0);
    assert_eq!(data["result"]["omission_counts"]["denied"], 1);
    assert_eq!(data["result"]["rows"][0]["path"], "ok.rs");
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn cli_discovery_keeps_siblings_of_unreadable_non_utf8_entries() {
    use std::{
        fs,
        os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    };
    let ws = TestWorkspace::new();
    ws.write_text("tree/ok.txt", "hit");
    ws.write_text(OsStr::from_bytes(b"tree/limited/\xff"), "hit");
    let dir = ws.path("tree/limited");
    let original = fs::metadata(&dir).unwrap().permissions();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o400)).unwrap();
    let outputs = [
        &["cli", "list", "tree"][..],
        &["cli", "find", "tree", "--pattern", "*"],
        &["cli", "search", "tree", "--literal", "hit"],
    ]
    .map(|args| {
        let mut args = args.to_vec();
        args.extend(["--respect-gitignore", "false"]);
        invoke(&ws, &args, None)
    });
    fs::set_permissions(&dir, original).unwrap();
    for output in outputs {
        let response = json(&output, 0);
        let result = &response["result"];
        assert_eq!(result["scope"], "incomplete");
        assert_eq!(result["report"]["skipped"], 1);
        assert_eq!(
            result["report"]["issue"],
            serde_json::json!(["non_utf8_path", dir])
        );
        assert!(result["rows"].as_array().unwrap().iter().any(|row| {
            std::path::Path::new(row["path"].as_str().unwrap()).ends_with("ok.txt")
        }));
    }
}

#[test]
fn cli_search_rejects_invalid_expression_and_include_pattern() {
    let ws = TestWorkspace::new();
    let long = "a".repeat(8193);
    for (options, reason) in [
        (&["--regex", "("][..], "expression"),
        (
            &["--literal", "x", "--include-pattern", ""],
            "filename glob",
        ),
        (
            &["--literal", "x", "--include-pattern", long.as_str()],
            "filename glob",
        ),
    ] {
        let mut args = vec!["cli", "search", "."];
        args.extend_from_slice(options);
        let out = invoke(&ws, &args, None);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains(reason));
    }
}

#[test]
fn cli_edit_distinguishes_changes_file_access_from_invalid_contents() {
    let ws = TestWorkspace::new();
    let target = ws.write_text("data.txt", "before");
    let hash = sha256_hex(b"before");
    let args = [
        "cli",
        "edit",
        "data.txt",
        "--changes",
        "changes.json",
        "--apply",
        "--expected-hash",
        &hash,
    ];
    let failed = json(&invoke(&ws, &args, None), 1);
    assert_eq!(failed["command"], "edit");
    assert_eq!(failed["failure"]["scope"], "incomplete");
    assert!(
        failed["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Cannot read changes file")
    );
    ws.write_text("changes.json", r#"[{"search":"before"}]"#);
    let invalid = invoke(&ws, &args, None);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    assert!(!invalid.stderr.is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), b"before");
    assert!(!ws.backups().exists());
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn cli_edit_reads_utf8_changes_from_native_path() {
    use std::os::unix::ffi::OsStrExt;
    let ws = TestWorkspace::new();
    let target = ws.write_text("data.txt", "before");
    let changes = OsStr::from_bytes(b"changes-\xff.json");
    ws.write_text(changes, r#"[{"search":"before","replace":"after"}]"#);
    let mut args = ["cli", "edit", "data.txt", "--changes"]
        .map(OsStr::new)
        .to_vec();
    args.push(changes);
    let result = json(&invoke_native(&ws, &args, None), 0);
    assert_eq!(result["result"]["preview"], true);
    assert_eq!(result["result"]["proposed_hash"], sha256_hex(b"after"));
    assert_eq!(std::fs::read(&target).unwrap(), b"before");
    assert!(!ws.backups().exists());
}

#[test]
fn cli_discovery_rejects_file_as_directory_at_runtime() {
    let ws = TestWorkspace::new();
    ws.write_text("data.txt", "text");
    for args in [
        &["cli", "list", "data.txt"][..],
        &["cli", "find", "data.txt", "--pattern", "*"],
    ] {
        let response = json(&invoke(&ws, args, None), 1);
        assert_eq!(response["command"], args[1]);
        assert_eq!(response["failure"]["scope"], "incomplete");
        assert!(
            response["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("directory")
        );
    }
}

fn encode_utf16le(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn encode_utf32le(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 4);
    for ch in text.chars() {
        out.extend_from_slice(&(ch as u32).to_le_bytes());
    }
    out
}

#[test]
fn cli_explicit_encoding_read_overview_enclosing_and_search() {
    let ws = TestWorkspace::new();

    // Short Shift-JIS sample: automatic inference falls back to windows-1252,
    // while explicit --encoding shift_jis decodes exact text with declared provenance.
    let sjis_short = b"\x93\xfa\x96\x7b\x8c\xea\n";
    let sjis_sha = "09c6c0869c6ace4e25a384825744cd9004c0a1d706d036ace11671cfea9a010f";
    assert_eq!(sha256_hex(sjis_short), sjis_sha);
    ws.write_bytes("short.sjis", sjis_short);

    let declared_json = json(
        &invoke(
            &ws,
            &["cli", "read", "short.sjis", "--encoding", "shift_jis"],
            None,
        ),
        0,
    );
    assert_eq!(declared_json["result"]["text"], "日本語\n");
    assert_eq!(declared_json["result"]["content_hash"], sjis_sha);
    assert_eq!(declared_json["result"]["encoding"], "Shift_JIS");
    assert_eq!(declared_json["result"]["encoding_source"], "declared");
    assert!(declared_json["result"]["encoding_warning"].is_null());

    let declared_text_out = invoke(
        &ws,
        &[
            "cli",
            "read",
            "short.sjis",
            "--encoding",
            "shift_jis",
            "--text",
        ],
        None,
    );
    assert_eq!(declared_text_out.status.code(), Some(0));
    let declared_text = String::from_utf8(declared_text_out.stdout).unwrap();
    let (header, body) = declared_text.split_once('\n').unwrap();
    assert!(header.contains("encoding=\"Shift_JIS\""), "{header}");
    assert!(header.contains("encoding_source=\"declared\""), "{header}");
    assert!(!header.contains("encoding_warning="), "{header}");
    assert_eq!(body, "日本語\n\n");

    let auto_json = json(&invoke(&ws, &["cli", "read", "short.sjis"], None), 0);
    assert_eq!(auto_json["result"]["encoding"], "windows-1252");
    assert_eq!(auto_json["result"]["encoding_source"], "inferred");
    assert_eq!(
        auto_json["result"]["encoding_warning"],
        "inferred-read-only"
    );

    let auto_text_out = invoke(&ws, &["cli", "read", "short.sjis", "--text"], None);
    assert_eq!(auto_text_out.status.code(), Some(0));
    let auto_text = String::from_utf8(auto_text_out.stdout).unwrap();
    let (auto_header, _) = auto_text.split_once('\n').unwrap();
    assert!(
        auto_header.contains("encoding=\"windows-1252\""),
        "{auto_header}"
    );
    assert!(
        auto_header.contains("encoding_source=\"inferred\""),
        "{auto_header}"
    );
    assert!(
        auto_header.contains("encoding_warning=\"inferred-read-only\""),
        "{auto_header}"
    );

    // Provenance for BOM and detected UTF-8 reads.
    ws.write_bytes("bom.txt", b"\xef\xbb\xbfhello\n");
    let bom = json(&invoke(&ws, &["cli", "read", "bom.txt"], None), 0);
    assert_eq!(bom["result"]["encoding"], "UTF-8");
    assert_eq!(bom["result"]["encoding_source"], "bom");
    ws.write_text("plain.txt", "hello\n");
    let detected = json(&invoke(&ws, &["cli", "read", "plain.txt"], None), 0);
    assert_eq!(detected["result"]["encoding"], "UTF-8");
    assert_eq!(detected["result"]["encoding_source"], "detected");

    // Shift-JIS, BOM-less UTF-16LE, and BOM-less UTF-32LE source files across
    // read (head/tail/fast/semantic), overview, enclosing, and single-file search.
    let sjis_py = b"def greet():\n    return \"\x93\xfa\x96\x7b\x8c\xea\"\n\ndef farewell():\n    return \"bye\"\n";
    let utf16_py_text =
        "def greet():\n    return \"日本語\"\n\ndef farewell():\n    return \"bye\"\n";
    let utf32_rs_text = "fn greet() -> &'static str {\n    \"日本語\"\n}\n\nfn farewell() -> &'static str {\n    \"bye\"\n}\n";
    ws.write_bytes("app_sjis.py", sjis_py);
    ws.write_bytes("app_u16.py", &encode_utf16le(utf16_py_text));
    ws.write_bytes("app_u32.rs", &encode_utf32le(utf32_rs_text));

    for (file, flag_enc, canonical, needle) in [
        ("app_sjis.py", "cp932", "Shift_JIS", "日本語"),
        ("app_u16.py", "utf-16le", "UTF-16LE", "日本語"),
        ("app_u32.rs", "utf-32le", "UTF-32LE", "日本語"),
    ] {
        for mode_args in [
            &["--mode", "head", "--limit", "2"][..],
            &["--mode", "head", "--fast", "--limit", "2"],
            &["--mode", "tail", "--limit", "2"],
            &["--mode", "tail", "--fast", "--limit", "2"],
            &["--mode", "semantic", "--pattern", needle],
        ] {
            let mut args = vec!["cli", "read", file, "--encoding", flag_enc];
            args.extend_from_slice(mode_args);
            let res = json(&invoke(&ws, &args, None), 0);
            assert_eq!(res["result"]["encoding"], canonical, "{file} {mode_args:?}");
            assert_eq!(
                res["result"]["encoding_source"], "declared",
                "{file} {mode_args:?}"
            );
            assert!(
                res["result"]["encoding_warning"].is_null(),
                "{file} {mode_args:?}"
            );
            if mode_args.contains(&"head") || mode_args.contains(&"semantic") {
                assert!(
                    res["result"]["text"].as_str().unwrap().contains(needle),
                    "{file} {mode_args:?}: {}",
                    res["result"]["text"]
                );
            }
        }

        let ov = json(
            &invoke(
                &ws,
                &["cli", "overview", file, "--encoding", flag_enc],
                None,
            ),
            0,
        );
        assert_eq!(ov["result"]["encoding"], canonical, "{file}");
        assert_eq!(ov["result"]["encoding_source"], "declared", "{file}");
        assert!(ov["result"]["encoding_warning"].is_null(), "{file}");
        assert_eq!(ov["result"]["outline_status"], "ok", "{file}");
        assert!(
            ov["result"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "greet"),
            "{file}: {}",
            ov["result"]["rows"]
        );

        let enc = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "enclosing",
                    file,
                    "--line",
                    "2",
                    "--encoding",
                    flag_enc,
                ],
                None,
            ),
            0,
        );
        assert_eq!(enc["result"]["encoding"], canonical, "{file}");
        assert_eq!(enc["result"]["encoding_source"], "declared", "{file}");
        assert!(enc["result"]["encoding_warning"].is_null(), "{file}");
        assert!(
            enc["result"]["text"].as_str().unwrap().contains(needle),
            "{file}"
        );

        let srch = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "search",
                    "--literal",
                    needle,
                    file,
                    "--encoding",
                    flag_enc,
                ],
                None,
            ),
            0,
        );
        assert_eq!(srch["result"]["scope"], "complete", "{file}");
        assert_eq!(srch["result"]["total_matches"], 1, "{file}");
        assert_eq!(srch["result"]["rows"][0]["line"], 2, "{file}");
    }

    // Binary overview sample without --encoding emits encoding_source=null in JSON
    // and omits encoding_source in --text; with --encoding it fails closed (exit 1).
    ws.write_bytes("image.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");
    let bin_ov = json(&invoke(&ws, &["cli", "overview", "image.png"], None), 0);
    assert_eq!(bin_ov["result"]["scope"], "sample");
    assert_eq!(bin_ov["result"]["is_binary"], true);
    assert!(bin_ov["result"]["encoding_source"].is_null());

    let bin_ov_text = invoke(&ws, &["cli", "overview", "image.png", "--text"], None);
    assert_eq!(bin_ov_text.status.code(), Some(0));
    let bin_header = String::from_utf8(bin_ov_text.stdout).unwrap();
    assert!(!bin_header.contains("encoding_source="), "{bin_header}");

    // Fail-closed overview --encoding on binary magic, conflicting BOM, and strict decode errors.
    ws.write_bytes("utf8bom.txt", b"\xef\xbb\xbfhello\n");
    ws.write_bytes("bad_utf8.txt", b"\x80\x81\x82\n");
    ws.write_bytes("bad_sjis.txt", b"\x81\x00\xff\n");
    for (file, enc, expected_msg) in [
        ("image.png", "utf-8", "Binary signature"),
        ("utf8bom.txt", "shift_jis", "Byte order mark conflicts"),
        (
            "bad_utf8.txt",
            "utf-8",
            "Invalid or incomplete encoded text",
        ),
        (
            "bad_sjis.txt",
            "shift_jis",
            "Invalid or incomplete encoded text",
        ),
    ] {
        let failed = json(
            &invoke(&ws, &["cli", "overview", file, "--encoding", enc], None),
            1,
        );
        assert!(
            failed["failure"]["message"]
                .as_str()
                .unwrap()
                .contains(expected_msg),
            "{file} {enc}: {}",
            failed["failure"]["message"]
        );
    }
}

#[test]
fn cli_encoding_rejects_invalid_usage_stateful_fast_tail_and_search_boundaries() {
    let ws = TestWorkspace::new();
    ws.write_text("a.txt", "alpha\n");
    ws.write_text("b.txt", "beta\n");
    ws.write_bytes("iso2022.txt", b"first\n\x1b$BF|K\\8l\x1b(B\n");
    ws.write_bytes("image.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");
    ws.write_bytes("utf8bom.txt", b"\xef\xbb\xbfhello\n");
    ws.write_bytes("bad_utf8.txt", b"\x80\x81\x82\n");
    ws.write_text("sub/inside.txt", "nested\n");
    ws.write_text(".git/config", "hidden\n");
    ws.write_text("changes.json", r#"[{"search":"alpha","replace":"omega"}]"#);

    // Deceptive/invalid/duplicate/missing --encoding values exit 2 on all 4 commands.
    for bad in [
        "latin1",
        "iso-8859-1",
        "ascii",
        "utf-16",
        "utf-32",
        "x-user-defined",
        " utf-8",
        "",
    ] {
        for args in [
            &["cli", "read", "a.txt", "--encoding", bad][..],
            &["cli", "overview", "a.txt", "--encoding", bad],
            &[
                "cli",
                "enclosing",
                "a.txt",
                "--line",
                "1",
                "--encoding",
                bad,
            ],
            &[
                "cli",
                "search",
                "--literal",
                "a",
                "a.txt",
                "--encoding",
                bad,
            ],
        ] {
            let out = invoke(&ws, args, None);
            assert_eq!(out.status.code(), Some(2), "{args:?}");
            assert!(out.stdout.is_empty() && !out.stderr.is_empty());
        }
    }

    // Duplicate --encoding and unsupported commands reject with exit 2.
    let hash = sha256_hex(b"alpha\n");
    for args in [
        &[
            "cli",
            "read",
            "a.txt",
            "--encoding",
            "utf-8",
            "--encoding",
            "utf-8",
        ][..],
        &["cli", "overview", "a.txt", "--encoding"],
        &["cli", "enclosing", "a.txt", "--line", "1", "--encoding"],
        &[
            "cli",
            "search",
            "--literal",
            "a",
            "a.txt",
            "b.txt",
            "--encoding",
            "utf-8",
        ],
        &[
            "cli",
            "edit",
            "a.txt",
            "--changes",
            "changes.json",
            "--encoding",
            "utf-8",
        ],
        &[
            "cli",
            "revert",
            "a.txt",
            "--backup-id",
            "id",
            "--apply",
            "--expected-hash",
            hash.as_str(),
            "--encoding",
            "utf-8",
        ],
        &["cli", "list", "sub", "--encoding", "utf-8"],
        &[
            "cli",
            "find",
            "sub",
            "--pattern",
            "*",
            "--encoding",
            "utf-8",
        ],
    ] {
        let out = invoke(&ws, args, None);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty() && !out.stderr.is_empty());
    }

    // Stateful ISO-2022-JP rejects --fast --mode tail (exit 2) while verified tail succeeds.
    let fast_tail = invoke(
        &ws,
        &[
            "cli",
            "read",
            "iso2022.txt",
            "--mode",
            "tail",
            "--fast",
            "--limit",
            "1",
            "--encoding",
            "iso-2022-jp",
        ],
        None,
    );
    assert_eq!(fast_tail.status.code(), Some(2));
    assert!(fast_tail.stdout.is_empty());
    assert!(String::from_utf8_lossy(&fast_tail.stderr).contains("ISO-2022-JP"));

    let verified_tail = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "iso2022.txt",
                "--mode",
                "tail",
                "--limit",
                "1",
                "--encoding",
                "iso-2022-jp",
            ],
            None,
        ),
        0,
    );
    assert_eq!(verified_tail["result"]["encoding"], "ISO-2022-JP");
    assert_eq!(verified_tail["result"]["encoding_source"], "declared");
    assert_eq!(verified_tail["result"]["text"], "日本語\n");

    // search --encoding rejects directories (including ignored/hidden .git) and dir symlinks with exit 1.
    let dir_link = ws.path("sub_link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(ws.path("sub"), &dir_link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(ws.path("sub"), &dir_link).unwrap();

    for target in ["sub", ".git", "sub_link"] {
        let failed = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "search",
                    "--literal",
                    "nested",
                    target,
                    "--encoding",
                    "utf-8",
                ],
                None,
            ),
            1,
        );
        assert!(
            failed["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("directory"),
            "{target}: {}",
            failed["failure"]["message"]
        );
    }

    // search --encoding fails closed (exit 1) on binary magic, BOM conflict, and decode errors.
    for (file, enc, expected) in [
        ("image.png", "utf-8", "Binary signature"),
        ("utf8bom.txt", "shift_jis", "Byte order mark conflicts"),
        (
            "bad_utf8.txt",
            "utf-8",
            "Invalid or incomplete encoded text",
        ),
    ] {
        let failed = json(
            &invoke(
                &ws,
                &["cli", "search", "--literal", "x", file, "--encoding", enc],
                None,
            ),
            1,
        );
        assert!(
            failed["failure"]["message"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{file} {enc}: {}",
            failed["failure"]["message"]
        );
    }
}

#[test]
fn cli_continuations_reject_cross_codec_and_provenance_switches() {
    let ws = TestWorkspace::new();
    // ASCII source is valid under UTF-8, Shift_JIS, and windows-1252 with identical raw bytes.
    let mut py = String::new();
    for i in 0..40 {
        py.push_str(&format!(
            "def func_{i:02}():\n    return \"needle payload line {i:02} {}\"\n\n",
            "x".repeat(40)
        ));
    }
    ws.write_text("big.py", &py);

    // 1. read (verified lines and --fast --mode head)
    for extra in [&[][..], &["--mode", "head", "--fast"]] {
        let mut p1_args = vec!["cli", "read", "big.py", "--encoding", "utf-8"];
        p1_args.extend_from_slice(extra);
        let page1 = json(&invoke(&ws, &p1_args, Some(650)), 0);
        let token = page1["result"]["continuation"]
            .as_str()
            .expect("clipped read continuation");

        // Same encoding resumes cleanly.
        let mut ok_args = p1_args.clone();
        ok_args.extend(["--continuation", token]);
        let _ = json(&invoke(&ws, &ok_args, Some(650)), 0);

        // Switching to another declared encoding fails (exit 1).
        let mut diff_args = vec![
            "cli",
            "read",
            "big.py",
            "--encoding",
            "windows-1252",
            "--continuation",
            token,
        ];
        diff_args.extend_from_slice(extra);
        let _ = json(&invoke(&ws, &diff_args, Some(650)), 1);

        // Switching from declared to automatic fails (exit 1).
        let mut auto_args = vec!["cli", "read", "big.py", "--continuation", token];
        auto_args.extend_from_slice(extra);
        let _ = json(&invoke(&ws, &auto_args, Some(650)), 1);

        // Switching from automatic to declared fails (exit 1).
        let mut auto_p1_args = vec!["cli", "read", "big.py"];
        auto_p1_args.extend_from_slice(extra);
        let auto_p1 = json(&invoke(&ws, &auto_p1_args, Some(650)), 0);
        let auto_token = auto_p1["result"]["continuation"]
            .as_str()
            .expect("clipped auto read continuation");
        let mut decl_resume = vec![
            "cli",
            "read",
            "big.py",
            "--encoding",
            "utf-8",
            "--continuation",
            auto_token,
        ];
        decl_resume.extend_from_slice(extra);
        let _ = json(&invoke(&ws, &decl_resume, Some(650)), 1);
    }

    // 2. read --mode semantic and enclosing over a long function body
    let mut long_fn = String::from("def big_section():\n");
    for i in 0..40 {
        long_fn.push_str(&format!(
            "    v_{i:02} = \"semantic enclosing content line {i:02} {}\"\n",
            "y".repeat(30)
        ));
    }
    ws.write_text("section.py", &long_fn);

    for base in [
        &[
            "cli",
            "read",
            "section.py",
            "--mode",
            "semantic",
            "--offset",
            "2",
        ][..],
        &["cli", "enclosing", "section.py", "--line", "2"],
    ] {
        let mut decl_args = base.to_vec();
        decl_args.extend(["--encoding", "utf-8"]);
        let p1 = json(&invoke(&ws, &decl_args, Some(650)), 0);
        let token = p1["result"]["continuation"]
            .as_str()
            .expect("clipped nav read continuation");

        let mut same = decl_args.clone();
        same.extend(["--continuation", token]);
        let _ = json(&invoke(&ws, &same, Some(650)), 0);

        let mut other = base.to_vec();
        other.extend(["--encoding", "shift_jis", "--continuation", token]);
        let _ = json(&invoke(&ws, &other, Some(650)), 1);

        let mut auto = base.to_vec();
        auto.extend(["--continuation", token]);
        let _ = json(&invoke(&ws, &auto, Some(650)), 1);
    }

    // 3. overview
    let ov1 = json(
        &invoke(
            &ws,
            &["cli", "overview", "big.py", "--encoding", "utf-8"],
            Some(900),
        ),
        0,
    );
    let ov_token = ov1["result"]["continuation"]
        .as_str()
        .expect("clipped overview continuation");
    let _ = json(
        &invoke(
            &ws,
            &[
                "cli",
                "overview",
                "big.py",
                "--encoding",
                "utf-8",
                "--continuation",
                ov_token,
            ],
            Some(900),
        ),
        0,
    );
    let _ = json(
        &invoke(
            &ws,
            &[
                "cli",
                "overview",
                "big.py",
                "--encoding",
                "windows-1252",
                "--continuation",
                ov_token,
            ],
            Some(900),
        ),
        1,
    );
    let _ = json(
        &invoke(
            &ws,
            &["cli", "overview", "big.py", "--continuation", ov_token],
            Some(900),
        ),
        1,
    );

    // 4. search
    let srch1 = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "needle",
                "big.py",
                "--encoding",
                "utf-8",
                "--max-results",
                "5",
            ],
            None,
        ),
        0,
    );
    let srch_token = srch1["result"]["continuation"]
        .as_str()
        .expect("clipped search continuation");
    let _ = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "needle",
                "big.py",
                "--encoding",
                "utf-8",
                "--max-results",
                "5",
                "--continuation",
                srch_token,
            ],
            None,
        ),
        0,
    );
    let _ = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "needle",
                "big.py",
                "--encoding",
                "shift_jis",
                "--max-results",
                "5",
                "--continuation",
                srch_token,
            ],
            None,
        ),
        1,
    );
    let _ = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "needle",
                "big.py",
                "--max-results",
                "5",
                "--continuation",
                srch_token,
            ],
            None,
        ),
        1,
    );
}

#[test]
fn cli_manifest_encodings_validation_and_fail_fast() {
    let ws = TestWorkspace::new();
    ws.write_text("a.rs", "fn a() {}\n");

    // Manifest without `encodings` remains valid on both lookup and index.
    write_manifest(&ws, &["a.rs"]);
    let live = json(&invoke(&ws, &lookup_args(&["--name", "a"]), None), 0);
    assert_eq!(live["result"]["rows"][0]["encoding"], "UTF-8");
    assert_eq!(live["result"]["rows"][0]["encoding_source"], "detected");
    assert!(live["result"]["rows"][0]["encoding_warning"].is_null());
    let _ = json(&invoke(&ws, &index_args("ok.outline"), None), 0);
    assert!(ws.path("ok.outline").exists());

    // Invalid `encodings` variants fail fast with exit 1 and leave `--out` uncreated.
    let invalid_manifests = [
        (
            "unknown-label",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"a.rs":"not-an-encoding"}}"#,
        ),
        (
            "deceptive-iso-8859-1",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"a.rs":"iso-8859-1"}}"#,
        ),
        (
            "replacement-label",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"a.rs":"replacement"}}"#,
        ),
        (
            "x-user-defined-label",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"a.rs":"x-user-defined"}}"#,
        ),
        (
            "whitespace-label",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"a.rs":" utf-8 "}}"#,
        ),
        (
            "key-not-in-files",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"other.rs":"utf-8"}}"#,
        ),
        (
            "invalid-path-key",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"../a.rs":"utf-8"}}"#,
        ),
        (
            "duplicate-encoding-key",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{"a.rs":"utf-8","a.rs":"shift_jis"}}"#,
        ),
        (
            "duplicate-top-level-encodings",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":{},"encodings":{}}"#,
        ),
        (
            "null-encodings",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":null}"#,
        ),
        (
            "array-encodings",
            r#"{"revision":"rev-1","files":["a.rs"],"encodings":[]}"#,
        ),
    ];

    for (case, raw_json) in invalid_manifests {
        ws.write_text("files.json", raw_json);
        let dest = format!("should-not-exist-{case}.outline");
        let idx = json(&invoke(&ws, &index_args(&dest), None), 1);
        assert!(
            idx["failure"]["message"].is_string(),
            "{case}: expected failure message"
        );
        assert!(
            !ws.path(&dest).exists(),
            "{case}: --out must remain uncreated on manifest validation error"
        );
        let _ = json(&invoke(&ws, &lookup_args(&["--name", "a"]), None), 1);
    }
}

#[test]
fn cli_manifest_mixed_encodings_lookup_index_and_omissions() {
    let ws = TestWorkspace::new();
    let utf8_bytes = b"fn greet() {}\n";
    let latin_bytes = b"// caf\xe9\nfn latin_fn() {}\n";
    // Short Shift-JIS markdown heading `# 日本語\n`: 5 non-ASCII bytes (< 8), so automatic
    // detection falls back to windows-1252 and garbles the heading, whereas declared Shift_JIS
    // decodes the heading cleanly.
    let sjis_bytes = b"# \x93\xfa\x96\x7b\x8c\xea\n\nBody text.\n";
    let bad_utf8_bytes = b"fn bad() { /* \x80\x81 */ }\n";
    let bom_conflict_bytes = b"\xef\xbb\xbffn bom() {}\n";
    let binary_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

    ws.write_bytes("utf8.rs", utf8_bytes);
    ws.write_bytes("latin.rs", latin_bytes);
    ws.write_bytes("short_sjis.md", sjis_bytes);
    ws.write_bytes("bad_utf8.rs", bad_utf8_bytes);
    ws.write_bytes("bom_conflict.rs", bom_conflict_bytes);
    ws.write_bytes("binary.rs", binary_bytes);

    // Without manifest encodings, short_sjis.md is inferred as windows-1252 and misses `日本語`.
    write_manifest(&ws, &["short_sjis.md"]);
    let auto_sjis = json(&invoke(&ws, &lookup_args(&["--name", "日本語"]), None), 0);
    assert_eq!(auto_sjis["result"]["match_status"], "unknown");
    assert_eq!(
        auto_sjis["result"]["encoding_warning"],
        "inferred-read-only"
    );
    let auto_line = json(
        &invoke(
            &ws,
            &lookup_args(&["--path", "short_sjis.md", "--line", "1"]),
            None,
        ),
        0,
    );
    assert_eq!(
        auto_line["result"]["path_identity"]["encoding"],
        "windows-1252"
    );
    assert_eq!(
        auto_line["result"]["path_identity"]["encoding_source"],
        "inferred"
    );
    assert_eq!(
        auto_line["result"]["path_identity"]["encoding_warning"],
        "inferred-read-only"
    );

    // Full mixed-encoding manifest.
    ws.write_text(
        "files.json",
        &serde_json::json!({
            "revision": "mixed-1",
            "files": [
                "utf8.rs",
                "latin.rs",
                "short_sjis.md",
                "bad_utf8.rs",
                "bom_conflict.rs",
                "binary.rs"
            ],
            "encodings": {
                "latin.rs": "cp1252",
                "short_sjis.md": "shift_jis",
                "bad_utf8.rs": "utf-8",
                "bom_conflict.rs": "shift_jis",
                "binary.rs": "utf-8"
            }
        })
        .to_string(),
    );

    let receipt = json(&invoke(&ws, &index_args("mixed.outline"), None), 0);
    let snapshot_id = receipt["result"]["snapshot_id"].as_str().unwrap();
    assert_eq!(receipt["result"]["snapshot_format"], 2);
    assert_eq!(
        receipt["result"]["policy"]["extractor_compatibility"],
        "outline-4"
    );
    assert_eq!(receipt["result"]["parsed"], 3);
    assert_eq!(receipt["result"]["omitted"], 3);
    assert_eq!(receipt["result"]["omission_counts"]["undecodable"], 2);
    assert_eq!(receipt["result"]["omission_counts"]["binary"], 1);

    let saved_info = json(
        &invoke(
            &ws,
            &[
                "cli",
                "info",
                "--file",
                "mixed.outline",
                "--expect-id",
                snapshot_id,
            ],
            None,
        ),
        0,
    );
    assert_eq!(saved_info["result"], receipt["result"]);

    let omissions = json(
        &invoke(
            &ws,
            &[
                "cli",
                "info",
                "--file",
                "mixed.outline",
                "--expect-id",
                snapshot_id,
                "--omissions",
            ],
            None,
        ),
        0,
    );
    assert_eq!(
        omissions["result"]["rows"],
        serde_json::json!([
            {"path": "bad_utf8.rs", "reason": "undecodable"},
            {"path": "binary.rs", "reason": "binary"},
            {"path": "bom_conflict.rs", "reason": "undecodable"}
        ])
    );

    // Check parsed members on both live and saved lookup (JSON and --text).
    let parsed_cases = [
        (
            "utf8.rs",
            "greet",
            sha256_hex(utf8_bytes),
            "UTF-8",
            "detected",
        ),
        (
            "latin.rs",
            "latin_fn",
            sha256_hex(latin_bytes),
            "windows-1252",
            "declared",
        ),
        (
            "short_sjis.md",
            "日本語",
            sha256_hex(sjis_bytes),
            "Shift_JIS",
            "declared",
        ),
    ];
    for (path, name, expected_hash, expected_encoding, expected_source) in parsed_cases {
        let live = json(&invoke(&ws, &lookup_args(&["--name", name]), None), 0);
        assert_eq!(live["result"]["snapshot_id"], snapshot_id);
        let saved = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "lookup",
                    "--file",
                    "mixed.outline",
                    "--expect-id",
                    snapshot_id,
                    "--name",
                    name,
                ],
                None,
            ),
            0,
        );
        assert_eq!(saved["result"]["rows"], live["result"]["rows"]);
        let row = &saved["result"]["rows"][0];
        assert_eq!(row["path"], path);
        assert_eq!(row["name"], name);
        assert_eq!(row["content_hash"], expected_hash);
        assert_eq!(row["encoding"], expected_encoding);
        assert_eq!(row["encoding_source"], expected_source);
        assert!(row["encoding_warning"].is_null());

        let text_out = invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "mixed.outline",
                "--expect-id",
                snapshot_id,
                "--name",
                name,
                "--text",
            ],
            None,
        );
        assert!(text_out.status.success());
        let text = String::from_utf8(text_out.stdout).unwrap();
        let text_row: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(text_row, *row);
    }

    // Check omitted members record exact omission reason and path_identity=null.
    for (path, expected_omission) in [
        ("bad_utf8.rs", "undecodable"),
        ("bom_conflict.rs", "undecodable"),
        ("binary.rs", "binary"),
    ] {
        for args in [
            lookup_args(&["--path", path, "--line", "1"]),
            vec![
                "cli",
                "lookup",
                "--file",
                "mixed.outline",
                "--expect-id",
                snapshot_id,
                "--path",
                path,
                "--line",
                "1",
            ],
        ] {
            let res = json(&invoke(&ws, &args, None), 0);
            assert_eq!(res["result"]["path_status"], "omitted", "{path}");
            assert_eq!(res["result"]["path_omission"], expected_omission, "{path}");
            assert!(res["result"]["path_identity"].is_null(), "{path}");
        }
    }
}

#[test]
fn cli_snapshot_id_and_continuations_distinguish_codec_and_provenance() {
    let ws = TestWorkspace::new();
    let mut doc = b"// \x93\xfa\x96\x7b\x8c\xea\n".to_vec();
    for _ in 0..10 {
        doc.extend_from_slice(b"fn hit() {}\n");
    }
    ws.write_bytes("doc.rs", &doc);

    // 1. Same bytes without encodings (inferred windows-1252) vs declared windows-1252 vs declared Shift_JIS.
    ws.write_text(
        "auto.json",
        &serde_json::json!({"revision":"rev-1","files":["doc.rs"]}).to_string(),
    );
    ws.write_text(
        "win1252.json",
        &serde_json::json!({"revision":"rev-1","files":["doc.rs"],"encodings":{"doc.rs":"windows-1252"}})
            .to_string(),
    );
    ws.write_text(
        "sjis.json",
        &serde_json::json!({"revision":"rev-1","files":["doc.rs"],"encodings":{"doc.rs":"shift_jis"}})
            .to_string(),
    );

    let auto_idx = json(
        &invoke(
            &ws,
            &[
                "cli",
                "index",
                "--root",
                ".",
                "--manifest",
                "auto.json",
                "--out",
                "auto.outline",
            ],
            None,
        ),
        0,
    );
    let win_idx = json(
        &invoke(
            &ws,
            &[
                "cli",
                "index",
                "--root",
                ".",
                "--manifest",
                "win1252.json",
                "--out",
                "win1252.outline",
            ],
            None,
        ),
        0,
    );
    let sjis_idx = json(
        &invoke(
            &ws,
            &[
                "cli",
                "index",
                "--root",
                ".",
                "--manifest",
                "sjis.json",
                "--out",
                "sjis.outline",
            ],
            None,
        ),
        0,
    );

    let auto_id = auto_idx["result"]["snapshot_id"].as_str().unwrap();
    let win_id = win_idx["result"]["snapshot_id"].as_str().unwrap();
    let sjis_id = sjis_idx["result"]["snapshot_id"].as_str().unwrap();
    assert_ne!(auto_id, win_id);
    assert_ne!(auto_id, sjis_id);
    assert_ne!(win_id, sjis_id);

    // Clipped saved lookup continuation from win1252.outline succeeds on win1252.outline
    // and is rejected on auto.outline and sjis.outline.
    let page1 = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "win1252.outline",
                "--name",
                "hit",
            ],
            Some(1400),
        ),
        0,
    );
    let saved_token = page1["result"]["continuation"]
        .as_str()
        .expect("clipped saved lookup continuation");
    let _ = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "win1252.outline",
                "--name",
                "hit",
                "--continuation",
                saved_token,
            ],
            Some(1400),
        ),
        0,
    );
    for other in ["auto.outline", "sjis.outline"] {
        let _ = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "lookup",
                    "--file",
                    other,
                    "--name",
                    "hit",
                    "--continuation",
                    saved_token,
                ],
                Some(1400),
            ),
            1,
        );
    }

    // Same cross-encoding/provenance continuation rejection for live lookup.
    let live_p1 = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--root",
                ".",
                "--manifest",
                "sjis.json",
                "--name",
                "hit",
            ],
            Some(1400),
        ),
        0,
    );
    let live_token = live_p1["result"]["continuation"]
        .as_str()
        .expect("clipped live lookup continuation");
    let _ = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--root",
                ".",
                "--manifest",
                "sjis.json",
                "--name",
                "hit",
                "--continuation",
                live_token,
            ],
            Some(1400),
        ),
        0,
    );
    for other_manifest in ["auto.json", "win1252.json"] {
        let _ = json(
            &invoke(
                &ws,
                &[
                    "cli",
                    "lookup",
                    "--root",
                    ".",
                    "--manifest",
                    other_manifest,
                    "--name",
                    "hit",
                    "--continuation",
                    live_token,
                ],
                Some(1400),
            ),
            1,
        );
    }
}

#[test]
fn cli_rejects_legacy_format1_and_outline2_snapshots() {
    let ws = TestWorkspace::new();
    let convention = if cfg!(windows) { "windows" } else { "posix" };
    let build_snapshot = |format: u32, extractor: &str| -> Vec<u8> {
        let policy = format!(
            r#"{{"extractor_compatibility":{extractor:?},"path_convention":{convention:?},"tree_sitter":true,"max_syntax_bytes":2097152,"max_symbols":50000,"file_timeout_seconds":30}}"#
        );
        let header = format!(
            "{{\"format\":{format},\"revision\":\"rev-1\",\"policy\":{policy},\"requested\":0}}\n"
        );
        let logical_id = sha256_hex(format!("[\"rev-1\",{policy},0]").as_bytes());
        let summary = format!(
            "{{\"snapshot_id\":\"{logical_id}\",\"revision\":\"rev-1\",\"policy\":{policy},\"requested\":0,\"parsed\":0,\"omitted\":0,\"omission_counts\":{{}}}}\n"
        );
        let mut bytes = Vec::new();
        bytes.extend_from_slice(header.as_bytes());
        bytes.extend_from_slice(summary.as_bytes());
        let physical = sha256_hex(&bytes);
        bytes.extend_from_slice(format!("\"{physical}\"\n").as_bytes());
        bytes
    };

    ws.write_bytes("legacy_v1.outline", &build_snapshot(1, "outline-2"));
    ws.write_bytes("legacy_ext.outline", &build_snapshot(2, "outline-2"));

    for (file, expected_msg) in [
        ("legacy_v1.outline", "Unsupported snapshot format"),
        ("legacy_ext.outline", "Unsupported snapshot extractor"),
    ] {
        let info_err = json(&invoke(&ws, &["cli", "info", "--file", file], None), 1);
        assert!(
            info_err["failure"]["message"]
                .as_str()
                .unwrap()
                .contains(expected_msg),
            "{file}: {info_err}"
        );
        let lookup_err = json(
            &invoke(
                &ws,
                &["cli", "lookup", "--file", file, "--name", "foo"],
                None,
            ),
            1,
        );
        assert!(
            lookup_err["failure"]["message"]
                .as_str()
                .unwrap()
                .contains(expected_msg),
            "{file}: {lookup_err}"
        );
    }
}

fn encode_utf32be(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 4);
    for ch in text.chars() {
        out.extend_from_slice(&(ch as u32).to_be_bytes());
    }
    out
}

#[test]
fn cli_acceptance_six_mixed_encoding_fixtures() {
    let ws = TestWorkspace::new();

    const OLD_BYTES: &[u8] = b"old\n";
    const OLD_SHA: &str = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    const NEW_A_BYTES: &[u8] = b"caf\xc3\xa9\n";
    const NEW_A_SHA: &str = "7b49b9e063bd91a4f9252b413261f5557b9c570aa61516989499f64a62dbcdd6";
    const NEW_B_BYTES: &[u8] = b"\x93price \x80\x94\n";
    const NEW_B_SHA: &str = "008e21868cec09b29af18da50792f8f928bdf72dcae680e366a1002bd8ecc484";
    const NEW_C_BYTES: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea\n";
    const NEW_C_SHA: &str = "09c6c0869c6ace4e25a384825744cd9004c0a1d706d036ace11671cfea9a010f";

    let fixtures = [
        (
            "old/a.txt",
            OLD_BYTES,
            OLD_SHA,
            "utf-8",
            "UTF-8",
            "old\n",
            "detected",
            None,
        ),
        (
            "old/b.txt",
            OLD_BYTES,
            OLD_SHA,
            "utf-8",
            "UTF-8",
            "old\n",
            "detected",
            None,
        ),
        (
            "old/c.txt",
            OLD_BYTES,
            OLD_SHA,
            "utf-8",
            "UTF-8",
            "old\n",
            "detected",
            None,
        ),
        (
            "new/a.txt",
            NEW_A_BYTES,
            NEW_A_SHA,
            "utf-8",
            "UTF-8",
            "café\n",
            "detected",
            None,
        ),
        (
            "new/b.txt",
            NEW_B_BYTES,
            NEW_B_SHA,
            "windows-1252",
            "windows-1252",
            "“price €”\n",
            "inferred",
            Some("inferred-read-only"),
        ),
        (
            "new/c.txt",
            NEW_C_BYTES,
            NEW_C_SHA,
            "shift_jis",
            "Shift_JIS",
            "日本語\n",
            "inferred",
            Some("inferred-read-only"),
        ),
    ];

    for (
        path,
        bytes,
        expected_sha,
        flag_enc,
        canonical_enc,
        expected_text,
        auto_source,
        auto_warn,
    ) in fixtures
    {
        assert_eq!(sha256_hex(bytes), expected_sha, "{path}");
        ws.write_bytes(path, bytes);

        let declared = json(
            &invoke(&ws, &["cli", "read", path, "--encoding", flag_enc], None),
            0,
        );
        assert_eq!(declared["result"]["text"], expected_text, "{path}");
        assert_eq!(declared["result"]["content_hash"], expected_sha, "{path}");
        assert_eq!(declared["result"]["encoding"], canonical_enc, "{path}");
        assert_eq!(declared["result"]["encoding_source"], "declared", "{path}");
        assert!(declared["result"]["encoding_warning"].is_null(), "{path}");

        let auto = json(&invoke(&ws, &["cli", "read", path], None), 0);
        assert_eq!(auto["result"]["content_hash"], expected_sha, "{path}");
        assert_eq!(auto["result"]["encoding_source"], auto_source, "{path}");
        match auto_warn {
            Some(warn) => {
                assert_eq!(auto["result"]["encoding"], "windows-1252", "{path}");
                assert_eq!(auto["result"]["encoding_warning"], warn, "{path}");
            }
            None => {
                assert_eq!(auto["result"]["encoding"], "UTF-8", "{path}");
                assert!(auto["result"]["encoding_warning"].is_null(), "{path}");
                assert_eq!(auto["result"]["text"], expected_text, "{path}");
            }
        }
    }
}

#[test]
fn cli_acceptance_label_bom_binary_and_decode_seams() {
    let ws = TestWorkspace::new();
    ws.write_text("plain.txt", "hello\n");

    // Representative exit-2 usage rejections: unknown, whitespace, deceptive, dummy/private-use.
    for bad in [
        "not-an-encoding",
        " utf-8",
        "latin1",
        "utf-16",
        "replacement",
        "x-user-defined",
    ] {
        let out = invoke(&ws, &["cli", "read", "plain.txt", "--encoding", bad], None);
        assert_eq!(out.status.code(), Some(2), "{bad:?}");
        assert!(out.stdout.is_empty() && !out.stderr.is_empty(), "{bad:?}");
    }

    // Faithful aliases cp1252 and cp932.
    let win_bytes = b"\x93price \x80\x94\n";
    let sjis_bytes = b"\x93\xfa\x96\x7b\x8c\xea\n";
    ws.write_bytes("win.txt", win_bytes);
    ws.write_bytes("sjis.txt", sjis_bytes);

    let win = json(
        &invoke(
            &ws,
            &["cli", "read", "win.txt", "--encoding", "cp1252"],
            None,
        ),
        0,
    );
    assert_eq!(win["result"]["encoding"], "windows-1252");
    assert_eq!(win["result"]["encoding_source"], "declared");
    assert!(win["result"]["encoding_warning"].is_null());
    assert_eq!(win["result"]["text"], "“price €”\n");
    assert_eq!(win["result"]["content_hash"], sha256_hex(win_bytes));

    let sjis = json(
        &invoke(
            &ws,
            &["cli", "read", "sjis.txt", "--encoding", "cp932"],
            None,
        ),
        0,
    );
    assert_eq!(sjis["result"]["encoding"], "Shift_JIS");
    assert_eq!(sjis["result"]["encoding_source"], "declared");
    assert!(sjis["result"]["encoding_warning"].is_null());
    assert_eq!(sjis["result"]["text"], "日本語\n");
    assert_eq!(sjis["result"]["content_hash"], sha256_hex(sjis_bytes));

    // Matching BOM stripping preserves raw byte hash while omitting BOM from text.
    let utf8_bom = b"\xef\xbb\xbfcaf\xc3\xa9\n";
    ws.write_bytes("utf8_bom.txt", utf8_bom);
    let u8_res = json(
        &invoke(
            &ws,
            &["cli", "read", "utf8_bom.txt", "--encoding", "utf-8"],
            None,
        ),
        0,
    );
    assert_eq!(u8_res["result"]["text"], "café\n");
    assert_eq!(u8_res["result"]["content_hash"], sha256_hex(utf8_bom));
    assert_eq!(u8_res["result"]["encoding_source"], "declared");

    let mut utf32le_bom = vec![0xff, 0xfe, 0x00, 0x00];
    utf32le_bom.extend_from_slice(&encode_utf32le("ok\n"));
    ws.write_bytes("utf32le_bom.txt", &utf32le_bom);
    let u32_bom_res = json(
        &invoke(
            &ws,
            &["cli", "read", "utf32le_bom.txt", "--encoding", "utf-32le"],
            None,
        ),
        0,
    );
    assert_eq!(u32_bom_res["result"]["text"], "ok\n");
    assert_eq!(
        u32_bom_res["result"]["content_hash"],
        sha256_hex(&utf32le_bom)
    );
    assert_eq!(u32_bom_res["result"]["encoding_source"], "declared");

    // BOM-less UTF-32LE and UTF-32BE decode every character without stripping the first code point.
    let utf32le_raw = encode_utf32le("日本語\n");
    let utf32be_raw = encode_utf32be("日本語\n");
    ws.write_bytes("u32le.txt", &utf32le_raw);
    ws.write_bytes("u32be.txt", &utf32be_raw);
    for (file, enc, canonical, raw) in [
        ("u32le.txt", "utf-32le", "UTF-32LE", utf32le_raw.as_slice()),
        ("u32be.txt", "utf-32be", "UTF-32BE", utf32be_raw.as_slice()),
    ] {
        let res = json(
            &invoke(&ws, &["cli", "read", file, "--encoding", enc], None),
            0,
        );
        assert_eq!(res["result"]["encoding"], canonical);
        assert_eq!(res["result"]["encoding_source"], "declared");
        assert!(res["result"]["encoding_warning"].is_null());
        assert_eq!(res["result"]["text"], "日本語\n");
        assert_eq!(res["result"]["content_hash"], sha256_hex(raw));
    }

    // Exit-1 strict decode errors, binary signatures, and conflicting BOMs without U+FFFD.
    ws.write_bytes("trunc_sjis.txt", b"\x93");
    ws.write_bytes("bad_utf8.txt", b"ok\xff\n");
    ws.write_bytes("image.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");
    ws.write_bytes("utf16be_bom.txt", b"\xfe\xff\x00a\x00\n");

    for (file, enc, expected_msg) in [
        (
            "trunc_sjis.txt",
            "shift_jis",
            "Invalid or incomplete encoded text",
        ),
        (
            "bad_utf8.txt",
            "utf-8",
            "Invalid or incomplete encoded text",
        ),
        ("image.png", "utf-8", "Binary signature"),
        ("utf16be_bom.txt", "utf-16le", "Byte order mark conflicts"),
    ] {
        let out = invoke(&ws, &["cli", "read", file, "--encoding", enc], None);
        let stdout_str = String::from_utf8(out.stdout.clone()).unwrap();
        assert!(!stdout_str.contains('\u{fffd}'), "{file}: {stdout_str}");
        let err = json(&out, 1);
        assert!(
            err["failure"]["message"]
                .as_str()
                .unwrap()
                .contains(expected_msg),
            "{file} {enc}: {err}"
        );
    }
}

#[test]
fn cli_acceptance_block_boundary_streaming_clipping_and_mutation() {
    let ws = TestWorkspace::new();
    const BLOCK: usize = 32 * 1024;

    // 1. Shift-JIS 2-byte character (\x93\xfa = '日') straddling 32 KiB BLOCK boundary.
    // Line 1 is 32766 'a' + '\n' (32767 bytes); byte 32767 is \x93 and byte 32768 is \xfa.
    let mut sjis_boundary = vec![b'a'; BLOCK - 2];
    sjis_boundary.push(b'\n');
    sjis_boundary.extend_from_slice(b"\x93\xfa\x96\x7b\x8c\xea\n");
    ws.write_bytes("sjis_block.txt", &sjis_boundary);

    let sjis_line2 = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "sjis_block.txt",
                "--encoding",
                "shift_jis",
                "--offset",
                "2",
                "--limit",
                "1",
            ],
            None,
        ),
        0,
    );
    assert_eq!(sjis_line2["result"]["total_lines"], 2);
    assert_eq!(sjis_line2["result"]["text"], "日本語\n");
    assert_eq!(
        sjis_line2["result"]["content_hash"],
        sha256_hex(&sjis_boundary)
    );
    assert_eq!(sjis_line2["result"]["encoding"], "Shift_JIS");
    assert_eq!(sjis_line2["result"]["encoding_source"], "declared");

    // 2. UTF-8 3-byte character ('日' = \xe6\x97\xa5) straddling 32 KiB BLOCK boundary.
    let mut utf8_boundary = vec![b'a'; BLOCK - 2];
    utf8_boundary.push(b'\n');
    utf8_boundary.extend_from_slice("日本語\n".as_bytes());
    ws.write_bytes("utf8_block.txt", &utf8_boundary);

    let utf8_line2 = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "utf8_block.txt",
                "--encoding",
                "utf-8",
                "--offset",
                "2",
                "--limit",
                "1",
            ],
            None,
        ),
        0,
    );
    assert_eq!(utf8_line2["result"]["total_lines"], 2);
    assert_eq!(utf8_line2["result"]["text"], "日本語\n");
    assert_eq!(
        utf8_line2["result"]["content_hash"],
        sha256_hex(&utf8_boundary)
    );
    assert_eq!(utf8_line2["result"]["encoding_source"], "declared");

    // 3. Single long Shift-JIS line clipped across pages and reassembled via continuation.
    let unit_sjis = b"\x93\xfa\x96\x7b\x8c\xea";
    let mut long_sjis = Vec::with_capacity(unit_sjis.len() * 300 + 1);
    for _ in 0..300 {
        long_sjis.extend_from_slice(unit_sjis);
    }
    long_sjis.push(b'\n');
    let expected_long = format!("{}\n", "日本語".repeat(300));
    let long_hash = sha256_hex(&long_sjis);
    ws.write_bytes("long_sjis.txt", &long_sjis);

    let mut reassembled = String::new();
    let mut token: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut args = vec!["cli", "read", "long_sjis.txt", "--encoding", "shift_jis"];
        if let Some(ref cur) = token {
            args.extend(["--continuation", cur.as_str()]);
        }
        let page = json(&invoke(&ws, &args, Some(700)), 0);
        pages += 1;
        assert_eq!(page["result"]["encoding"], "Shift_JIS");
        assert_eq!(page["result"]["encoding_source"], "declared");
        assert_eq!(page["result"]["content_hash"], long_hash);
        assert_eq!(page["result"]["total_lines"], 1);
        reassembled.push_str(page["result"]["text"].as_str().unwrap());
        token = page["result"]["continuation"].as_str().map(str::to_owned);
        if token.is_none() {
            break;
        }
        assert!(pages < 50, "continuation loop did not terminate");
    }
    assert!(pages >= 2, "expected clipped paging, got {pages} page");
    assert_eq!(reassembled, expected_long);

    // 4. CRLF folding, embedded CR, unterminated final line, and empty file.
    let mixed_eol = b"\x93\xfa\r\n\x96\x7b\r\x8c\xea\n\x93\xfa";
    ws.write_bytes("mixed_eol.sjis", mixed_eol);
    let eol = json(
        &invoke(
            &ws,
            &["cli", "read", "mixed_eol.sjis", "--encoding", "shift_jis"],
            None,
        ),
        0,
    );
    assert_eq!(eol["result"]["total_lines"], 3);
    assert_eq!(eol["result"]["text"], "日\n本\r語\n日");
    assert_eq!(eol["result"]["content_hash"], sha256_hex(mixed_eol));
    assert_eq!(eol["result"]["encoding_source"], "declared");

    ws.write_bytes("empty.sjis", b"");
    let empty = json(
        &invoke(
            &ws,
            &["cli", "read", "empty.sjis", "--encoding", "shift_jis"],
            None,
        ),
        0,
    );
    assert_eq!(empty["result"]["total_lines"], 0);
    assert_eq!(empty["result"]["text"], "");
    assert_eq!(empty["result"]["encoding"], "Shift_JIS");
    assert_eq!(empty["result"]["encoding_source"], "declared");
    assert!(empty["result"]["encoding_warning"].is_null());

    // 5. Mid-read file mutation invalidates declared continuation token.
    let first_page = json(
        &invoke(
            &ws,
            &["cli", "read", "long_sjis.txt", "--encoding", "shift_jis"],
            Some(700),
        ),
        0,
    );
    let stale_token = first_page["result"]["continuation"]
        .as_str()
        .expect("expected continuation token");
    let mut mutated = long_sjis.clone();
    mutated[0] = b'X';
    mutated[1] = b'Y';
    ws.write_bytes("long_sjis.txt", &mutated);
    let invalidated = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "long_sjis.txt",
                "--encoding",
                "shift_jis",
                "--continuation",
                stale_token,
            ],
            Some(700),
        ),
        1,
    );
    assert!(
        invalidated["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Invalid or stale continuation"),
        "{invalidated}"
    );
}

#[test]
fn cli_acceptance_same_bytes_cross_operation_and_old_new_named_sets() {
    let ws = TestWorkspace::new();

    // 6 non-ASCII bytes (< 8): automatic detection infers windows-1252 while declared Shift_JIS
    // decodes `# 日本語`. Every operation must report the exact same raw SHA-256.
    let mut doc = b"# \x93\xfa\x96\x7b\x8c\xea\n\n".to_vec();
    for i in 1..=25 {
        doc.extend_from_slice(format!("body line {i:02} payload text\n").as_bytes());
    }
    let expected_hash = sha256_hex(&doc);
    ws.write_bytes("doc.md", &doc);

    // 1. Declared Shift_JIS across read modes, enclosing, overview, single-file search,
    // live lookup, and saved index/info/lookup.
    for read_args in [
        &[
            "cli",
            "read",
            "doc.md",
            "--encoding",
            "shift_jis",
            "--offset",
            "1",
            "--limit",
            "3",
        ][..],
        &[
            "cli",
            "read",
            "doc.md",
            "--encoding",
            "shift_jis",
            "--mode",
            "head",
            "--limit",
            "3",
        ],
        &[
            "cli",
            "read",
            "doc.md",
            "--encoding",
            "shift_jis",
            "--mode",
            "tail",
            "--limit",
            "3",
        ],
        &[
            "cli",
            "read",
            "doc.md",
            "--encoding",
            "shift_jis",
            "--mode",
            "semantic",
            "--pattern",
            "日本語",
        ],
        &[
            "cli",
            "read",
            "doc.md",
            "--encoding",
            "shift_jis",
            "--pattern",
            "日本語",
            "--limit",
            "3",
        ],
    ] {
        let res = json(&invoke(&ws, read_args, None), 0);
        assert_eq!(
            res["result"]["content_hash"], expected_hash,
            "{read_args:?}"
        );
        assert_eq!(res["result"]["encoding"], "Shift_JIS", "{read_args:?}");
        assert_eq!(
            res["result"]["encoding_source"], "declared",
            "{read_args:?}"
        );
        assert!(res["result"]["encoding_warning"].is_null(), "{read_args:?}");
    }

    let enc = json(
        &invoke(
            &ws,
            &[
                "cli",
                "enclosing",
                "doc.md",
                "--line",
                "3",
                "--encoding",
                "shift_jis",
            ],
            None,
        ),
        0,
    );
    assert_eq!(enc["result"]["content_hash"], expected_hash);
    assert_eq!(enc["result"]["encoding"], "Shift_JIS");
    assert_eq!(enc["result"]["encoding_source"], "declared");
    assert!(
        enc["result"]["text"]
            .as_str()
            .unwrap()
            .contains("# 日本語\n")
    );

    let ov_decl = json(
        &invoke(
            &ws,
            &["cli", "overview", "doc.md", "--encoding", "shift_jis"],
            None,
        ),
        0,
    );
    assert_eq!(ov_decl["result"]["content_hash"], expected_hash);
    assert_eq!(ov_decl["result"]["encoding"], "Shift_JIS");
    assert_eq!(ov_decl["result"]["encoding_source"], "declared");
    assert_eq!(ov_decl["result"]["rows"][0]["name"], "日本語");

    let ov_auto = json(&invoke(&ws, &["cli", "overview", "doc.md"], None), 0);
    assert_eq!(ov_auto["result"]["content_hash"], expected_hash);
    assert_eq!(ov_auto["result"]["encoding"], "windows-1252");
    assert_eq!(ov_auto["result"]["encoding_source"], "inferred");
    assert_eq!(ov_auto["result"]["encoding_warning"], "inferred-read-only");
    assert_ne!(ov_auto["result"]["rows"][0]["name"], "日本語");

    let srch_decl = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "日本語",
                "doc.md",
                "--encoding",
                "shift_jis",
            ],
            None,
        ),
        0,
    );
    assert_eq!(srch_decl["result"]["total_matches"], 1);
    assert_eq!(srch_decl["result"]["rows"][0]["line"], 1);

    let srch_auto = json(
        &invoke(
            &ws,
            &["cli", "search", "--literal", "日本語", "doc.md"],
            None,
        ),
        0,
    );
    assert_eq!(srch_auto["result"]["scope"], "incomplete");
    assert!(srch_auto["result"]["total_matches"].is_null());
    assert_eq!(srch_auto["result"]["observed_matches"], 0);
    assert_eq!(
        srch_auto["result"]["encoding_warning"],
        "inferred-read-only"
    );
    assert_eq!(
        srch_auto["result"]["report"]["issue"][0],
        "inferred_encoding"
    );

    // Live + saved lookup/index for declared Shift_JIS vs automatic windows-1252 on same bytes.
    ws.write_text(
        "decl.json",
        &serde_json::json!({
            "revision": "same-bytes",
            "files": ["doc.md"],
            "encodings": {"doc.md": "shift_jis"}
        })
        .to_string(),
    );
    ws.write_text(
        "auto.json",
        &serde_json::json!({
            "revision": "same-bytes",
            "files": ["doc.md"]
        })
        .to_string(),
    );

    let live_decl = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--root",
                ".",
                "--manifest",
                "decl.json",
                "--name",
                "日本語",
            ],
            None,
        ),
        0,
    );
    assert_eq!(
        live_decl["result"]["rows"][0]["content_hash"],
        expected_hash
    );
    assert_eq!(live_decl["result"]["rows"][0]["encoding"], "Shift_JIS");
    assert_eq!(
        live_decl["result"]["rows"][0]["encoding_source"],
        "declared"
    );

    let idx_decl = json(
        &invoke(
            &ws,
            &[
                "cli",
                "index",
                "--root",
                ".",
                "--manifest",
                "decl.json",
                "--out",
                "decl.outline",
            ],
            None,
        ),
        0,
    );
    let idx_auto = json(
        &invoke(
            &ws,
            &[
                "cli",
                "index",
                "--root",
                ".",
                "--manifest",
                "auto.json",
                "--out",
                "auto.outline",
            ],
            None,
        ),
        0,
    );
    let decl_id = idx_decl["result"]["snapshot_id"].as_str().unwrap();
    let auto_id = idx_auto["result"]["snapshot_id"].as_str().unwrap();
    assert_ne!(decl_id, auto_id);
    assert_eq!(live_decl["result"]["snapshot_id"], decl_id);

    let info_decl = json(
        &invoke(
            &ws,
            &[
                "cli",
                "info",
                "--file",
                "decl.outline",
                "--expect-id",
                decl_id,
            ],
            None,
        ),
        0,
    );
    assert_eq!(info_decl["result"], idx_decl["result"]);

    let saved_decl = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "decl.outline",
                "--expect-id",
                decl_id,
                "--name",
                "日本語",
            ],
            None,
        ),
        0,
    );
    assert_eq!(saved_decl["result"]["rows"], live_decl["result"]["rows"]);

    for args in [
        &[
            "cli",
            "lookup",
            "--file",
            "auto.outline",
            "--name",
            "日本語",
        ][..],
        &[
            "cli",
            "lookup",
            "--root",
            ".",
            "--manifest",
            "auto.json",
            "--name",
            "日本語",
        ],
    ] {
        let result = json(&invoke(&ws, args, None), 0);
        assert_eq!(result["result"]["match_status"], "unknown");
        assert_eq!(result["result"]["scope"], "incomplete");
        assert!(result["result"]["total_matches"].is_null());
    }
    let saved_auto = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "auto.outline",
                "--expect-id",
                auto_id,
                "--path",
                "doc.md",
                "--line",
                "3",
            ],
            None,
        ),
        0,
    );
    assert_eq!(
        saved_auto["result"]["path_identity"]["content_hash"],
        expected_hash
    );
    assert_eq!(
        saved_auto["result"]["path_identity"]["encoding"],
        "windows-1252"
    );
    assert_eq!(
        saved_auto["result"]["path_identity"]["encoding_source"],
        "inferred"
    );
    assert_eq!(
        saved_auto["result"]["path_identity"]["encoding_warning"],
        "inferred-read-only"
    );

    // Cross-interpretation continuation rejection on clipped read of the same bytes.
    let clipped = json(
        &invoke(
            &ws,
            &["cli", "read", "doc.md", "--encoding", "shift_jis"],
            Some(650),
        ),
        0,
    );
    let token = clipped["result"]["continuation"]
        .as_str()
        .expect("expected clipped read continuation");
    let _ = json(
        &invoke(
            &ws,
            &["cli", "read", "doc.md", "--continuation", token],
            Some(650),
        ),
        1,
    );

    // 2. Old/new same-path named-set parity across two roots with utf-8 vs shift_jis.
    let old_doc = b"# Old\n\nold\n";
    let new_doc = b"# \x93\xfa\x96\x7b\x8c\xea\n\nbody\n";
    ws.write_bytes("rev_old/doc.md", old_doc);
    ws.write_bytes("rev_new/doc.md", new_doc);
    ws.write_text(
        "old_manifest.json",
        &serde_json::json!({
            "revision": "old",
            "files": ["doc.md"],
            "encodings": {"doc.md": "utf-8"}
        })
        .to_string(),
    );
    ws.write_text(
        "new_manifest.json",
        &serde_json::json!({
            "revision": "new",
            "files": ["doc.md"],
            "encodings": {"doc.md": "shift_jis"}
        })
        .to_string(),
    );

    let old_idx = json(
        &invoke(
            &ws,
            &[
                "cli",
                "index",
                "--root",
                "rev_old",
                "--manifest",
                "old_manifest.json",
                "--out",
                "old.outline",
            ],
            None,
        ),
        0,
    );
    let new_idx = json(
        &invoke(
            &ws,
            &[
                "cli",
                "index",
                "--root",
                "rev_new",
                "--manifest",
                "new_manifest.json",
                "--out",
                "new.outline",
            ],
            None,
        ),
        0,
    );
    let old_id = old_idx["result"]["snapshot_id"].as_str().unwrap();
    let new_id = new_idx["result"]["snapshot_id"].as_str().unwrap();
    assert_ne!(old_id, new_id);

    let old_lookup = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "old.outline",
                "--expect-id",
                old_id,
                "--name",
                "Old",
            ],
            None,
        ),
        0,
    );
    assert_eq!(old_lookup["result"]["rows"][0]["path"], "doc.md");
    assert_eq!(
        old_lookup["result"]["rows"][0]["content_hash"],
        sha256_hex(old_doc)
    );
    assert_eq!(old_lookup["result"]["rows"][0]["encoding"], "UTF-8");
    assert_eq!(
        old_lookup["result"]["rows"][0]["encoding_source"],
        "declared"
    );
    assert!(old_lookup["result"]["rows"][0]["encoding_warning"].is_null());

    let new_lookup = json(
        &invoke(
            &ws,
            &[
                "cli",
                "lookup",
                "--file",
                "new.outline",
                "--expect-id",
                new_id,
                "--name",
                "日本語",
            ],
            None,
        ),
        0,
    );
    assert_eq!(new_lookup["result"]["rows"][0]["path"], "doc.md");
    assert_eq!(
        new_lookup["result"]["rows"][0]["content_hash"],
        sha256_hex(new_doc)
    );
    assert_eq!(new_lookup["result"]["rows"][0]["encoding"], "Shift_JIS");
    assert_eq!(
        new_lookup["result"]["rows"][0]["encoding_source"],
        "declared"
    );
    assert!(new_lookup["result"]["rows"][0]["encoding_warning"].is_null());
}

#[test]
fn cli_acceptance_inferred_edit_boundary_and_large_utf8_streaming() {
    let ws = TestWorkspace::new();

    // 1. Inferred-encoding files without --encoding stay read-only on cli edit:
    // non-UTF-8 short Shift-JIS is refused without falling back to windows-1252, and
    // BOM-less UTF-16LE is refused with "Ambiguous encoding is read-only".
    let sjis_short = b"\x93\xfa\x96\x7b\x8c\xea\n";
    let sjis_target = ws.write_bytes("inferred.txt", sjis_short);
    ws.write_text(
        "changes.json",
        &serde_json::json!([{"search": "\u{201c}", "replace": "x"}]).to_string(),
    );
    let sjis_edit_err = json(
        &invoke(
            &ws,
            &["cli", "edit", "inferred.txt", "--changes", "changes.json"],
            None,
        ),
        1,
    );
    assert!(
        sjis_edit_err["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Invalid or incomplete encoded text"),
        "{sjis_edit_err}"
    );
    assert_eq!(std::fs::read(&sjis_target).unwrap(), sjis_short);

    let utf16_nobom = encode_utf16le("hello without a signature\n");
    let utf16_target = ws.write_bytes("inferred_u16.txt", &utf16_nobom);
    ws.write_text(
        "u16_changes.json",
        &serde_json::json!([{"search": "hello", "replace": "bye"}]).to_string(),
    );
    let utf16_edit_err = json(
        &invoke(
            &ws,
            &[
                "cli",
                "edit",
                "inferred_u16.txt",
                "--changes",
                "u16_changes.json",
            ],
            None,
        ),
        1,
    );
    assert!(
        utf16_edit_err["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Ambiguous encoding is read-only"),
        "{utf16_edit_err}"
    );
    assert_eq!(std::fs::read(&utf16_target).unwrap(), utf16_nobom);

    // 2. Large ordinary UTF-8 file (> 256 KiB) streams cleanly through head, tail, fast tail,
    // and explicit UTF-8 search.
    let mut large = String::with_capacity(300 * 1024);
    for i in 1..=4500 {
        if i == 2250 {
            large.push_str("line 02250 NEEDLE_MIDDLE payload 0123456789abcdef0123456789abcdef\n");
        } else {
            large.push_str(&format!(
                "line {i:05} ordinary utf8 streaming payload 0123456789abcdef0123456789abcdef\n"
            ));
        }
    }
    assert!(large.len() > 256 * 1024);
    let large_hash = sha256_hex(large.as_bytes());
    ws.write_text("large.txt", &large);

    let head = json(
        &invoke(
            &ws,
            &["cli", "read", "large.txt", "--mode", "head", "--limit", "2"],
            None,
        ),
        0,
    );
    assert_eq!(head["result"]["content_hash"], large_hash);
    assert_eq!(head["result"]["total_lines"], 4500);
    assert_eq!(head["result"]["encoding"], "UTF-8");
    assert_eq!(head["result"]["encoding_source"], "detected");
    assert!(
        head["result"]["text"]
            .as_str()
            .unwrap()
            .starts_with("line 00001 ")
    );

    let tail = json(
        &invoke(
            &ws,
            &["cli", "read", "large.txt", "--mode", "tail", "--limit", "2"],
            None,
        ),
        0,
    );
    assert_eq!(tail["result"]["content_hash"], large_hash);
    assert_eq!(tail["result"]["total_lines"], 4500);
    assert!(
        tail["result"]["text"]
            .as_str()
            .unwrap()
            .contains("line 04500 ")
    );

    let fast_tail = json(
        &invoke(
            &ws,
            &[
                "cli",
                "read",
                "large.txt",
                "--mode",
                "tail",
                "--fast",
                "--limit",
                "2",
            ],
            None,
        ),
        0,
    );
    assert_eq!(fast_tail["result"]["scope"], "window");
    assert_eq!(fast_tail["result"]["encoding"], "UTF-8");
    assert_eq!(fast_tail["result"]["encoding_source"], "detected");
    assert!(
        fast_tail["result"]["text"]
            .as_str()
            .unwrap()
            .contains("line 04500 ")
    );

    let srch = json(
        &invoke(
            &ws,
            &[
                "cli",
                "search",
                "--literal",
                "NEEDLE_MIDDLE",
                "large.txt",
                "--encoding",
                "utf-8",
            ],
            None,
        ),
        0,
    );
    assert_eq!(srch["result"]["scope"], "complete");
    assert_eq!(srch["result"]["total_matches"], 1);
    assert_eq!(srch["result"]["rows"][0]["line"], 2250);
}
