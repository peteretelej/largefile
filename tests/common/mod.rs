#![allow(dead_code)]

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt::Write as _,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use md5::{Digest as _, Md5};
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::TempDir;

pub const DEFAULT_WIRE_LIMIT: usize = 8000;
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(10);

pub fn resolve_test_binary(env_override: Option<OsString>, cargo_bin: &Path) -> PathBuf {
    if let Some(raw) = env_override {
        assert!(
            !raw.is_empty(),
            "LARGEFILE_TEST_BINARY is set to an empty value"
        );
        let path = std::path::absolute(&raw).unwrap_or_else(|e| {
            panic!("failed to absolutize LARGEFILE_TEST_BINARY ({raw:?}): {e}")
        });
        assert!(
            fs::metadata(&path).is_ok_and(|m| m.is_file()),
            "LARGEFILE_TEST_BINARY does not point to an existing regular file: {}",
            path.display()
        );
        return path;
    }
    assert!(
        fs::metadata(cargo_bin).is_ok_and(|m| m.is_file()),
        "CARGO_BIN_EXE_largefile-mcp does not exist: {}",
        cargo_bin.display()
    );
    cargo_bin.to_path_buf()
}

pub fn test_binary() -> PathBuf {
    resolve_test_binary(
        std::env::var_os("LARGEFILE_TEST_BINARY"),
        Path::new(env!("CARGO_BIN_EXE_largefile-mcp")),
    )
}

pub fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

pub fn test_data_path(rel: &str) -> PathBuf {
    repo_root().join("tests").join("test_data").join(rel)
}

pub fn clean_canonical_path(path: &Path) -> PathBuf {
    let canon = fs::canonicalize(path)
        .unwrap_or_else(|e| panic!("failed to canonicalize {}: {e}", path.display()));
    #[cfg(windows)]
    if let Some(text) = canon.to_str() {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(drive) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(drive);
        }
    }
    canon
}

pub struct TestWorkspace {
    _temp: TempDir,
    root: PathBuf,
    backups: PathBuf,
}

impl TestWorkspace {
    pub fn new() -> Self {
        // Use a non-dot prefix (`largefile-test-`) instead of `tempfile::tempdir()`'s default
        // `.tmp` prefix so directory tools tested directly on `ws.root()` with default
        // `include_hidden=false` do not treat the workspace root itself as a hidden directory.
        let temp = tempfile::Builder::new()
            .prefix("largefile-test-")
            .tempdir()
            .expect("create temporary test workspace");
        let root = clean_canonical_path(temp.path());
        // Intentionally do not pre-create `backups/` so tests can assert `!ws.backups().exists()`
        // after preview-only or rejected mutations.
        let backups = root.join("backups");
        Self {
            _temp: temp,
            root,
            backups,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn backups(&self) -> &Path {
        &self.backups
    }

    pub fn path(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.root.join(rel)
    }

    pub fn write_bytes(&self, rel: impl AsRef<Path>, data: &[u8]) -> PathBuf {
        let full = self.path(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|e| panic!("create parent dir {}: {e}", parent.display()));
        }
        fs::write(&full, data).unwrap_or_else(|e| panic!("write {}: {e}", full.display()));
        full
    }

    pub fn write_text(&self, rel: impl AsRef<Path>, text: &str) -> PathBuf {
        self.write_bytes(rel, text.as_bytes())
    }

    pub fn seed_search_inputs(&self) -> [PathBuf; 3] {
        let specs: &[(&str, &[(usize, &str)])] = &[
            (
                "src/config.py",
                &[
                    (120, "    max_dir_search_files: int = _env_int("),
                    (
                        121,
                        "        \"LARGEFILE_MAX_DIR_SEARCH_FILES\", 10000, minimum=1",
                    ),
                ],
            ),
            (
                "src/tools.py",
                &[
                    (
                        1414,
                        "        if files_visited > config.max_dir_search_files:",
                    ),
                    (
                        1641,
                        "            if files_visited > config.max_dir_search_files:",
                    ),
                ],
            ),
            (
                "tests/unit/test_tools_find_files.py",
                &[(
                    134,
                    "        with patch.object(config, \"max_dir_search_files\", 10):",
                )],
            ),
            (
                "tests/unit/test_tools_search_directory.py",
                &[
                    (
                        320,
                        "    def test_max_files_cap_truncates(self, tmp_path: Path) -> None:",
                    ),
                    (
                        321,
                        "        \"\"\"files_visited > max_dir_search_files sets truncated=True and stops the walk.\"\"\"",
                    ),
                    (326, "            mock_cfg.max_dir_search_files = 2"),
                ],
            ),
            ("README.md", &[(1, "# Largefile MCP Server")]),
        ];

        for &(rel, rows) in specs {
            let max_line = rows.iter().map(|&(line, _)| line).max().unwrap_or(0);
            let mut content = String::new();
            for line_no in 1..=max_line {
                if let Some(&(_, text)) = rows.iter().find(|&&(n, _)| n == line_no) {
                    content.push_str(text);
                }
                content.push('\n');
            }
            self.write_text(rel, &content);
        }

        [self.path("src"), self.path("tests"), self.path("README.md")]
    }
}

impl Default for TestWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn sha256_file(path: &Path) -> String {
    let bytes =
        fs::read(path).unwrap_or_else(|e| panic!("read {} for sha256: {e}", path.display()));
    sha256_hex(&bytes)
}

pub fn encode_utf8_with_bom(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(3 + text.len());
    out.extend_from_slice(&[0xef, 0xbb, 0xbf]);
    out.extend_from_slice(text.as_bytes());
    out
}

pub fn encode_utf16le(text: &str, with_bom: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if with_bom {
        out.extend_from_slice(&[0xff, 0xfe]);
    }
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

pub fn encode_utf16be(text: &str, with_bom: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if with_bom {
        out.extend_from_slice(&[0xfe, 0xff]);
    }
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

pub fn encode_utf32le(text: &str, with_bom: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if with_bom {
        out.extend_from_slice(&[0xff, 0xfe, 0x00, 0x00]);
    }
    for ch in text.chars() {
        out.extend_from_slice(&(ch as u32).to_le_bytes());
    }
    out
}

pub fn encode_utf32be(text: &str, with_bom: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if with_bom {
        out.extend_from_slice(&[0x00, 0x00, 0xfe, 0xff]);
    }
    for ch in text.chars() {
        out.extend_from_slice(&(ch as u32).to_be_bytes());
    }
    out
}

pub fn encode_utf7(text: &str) -> Vec<u8> {
    let mut out = String::new();
    encodify::utf7::MAIL.encode_append(text, &mut out);
    out.into_bytes()
}

pub fn encode_utf7_with_bom(text: &str) -> Vec<u8> {
    let mut out = b"+/v8-".to_vec();
    let mut body = String::new();
    encodify::utf7::MAIL.encode_append(text, &mut body);
    out.extend_from_slice(body.as_bytes());
    out
}

#[derive(Debug, Clone)]
pub struct RawFrame {
    pub json: Value,
    pub wire_len: usize,
}

#[derive(Debug, Clone)]
pub struct ToolReply {
    pub raw: RawFrame,
    pub header: String,
    pub status: BTreeMap<String, String>,
    pub body: String,
    pub is_error: bool,
}

impl ToolReply {
    pub fn field(&self, key: &str) -> &str {
        self.status
            .get(key)
            .map(String::as_str)
            .unwrap_or_else(|| panic!("missing status key {key:?} in header {:?}", self.header))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.status.get(key).map(String::as_str)
    }

    pub fn has(&self, key: &str) -> bool {
        self.status.contains_key(key)
    }

    pub fn usize_field(&self, key: &str) -> usize {
        self.field(key).parse::<usize>().unwrap_or_else(|e| {
            panic!(
                "invalid usize for status key {key:?} ({:?}): {e}",
                self.field(key)
            )
        })
    }

    pub fn json_str(&self, key: &str) -> String {
        let raw = self.field(key);
        if raw.starts_with('"') && raw.ends_with('"') {
            serde_json::from_str::<String>(raw).unwrap_or_else(|e| {
                panic!("invalid JSON string in status key {key:?} ({raw}): {e}")
            })
        } else {
            raw.to_owned()
        }
    }
}

enum ReadCmd {
    NextLine,
    DrainToEof,
}

pub struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    cmd_tx: Option<SyncSender<ReadCmd>>,
    frame_rx: Receiver<io::Result<Vec<u8>>>,
    reader_thread: Option<JoinHandle<()>>,
    next_id: i64,
}

impl McpSession {
    pub fn spawn(ws: &TestWorkspace) -> Self {
        Self::spawn_with_env(ws, &[])
    }

    pub fn spawn_with_env(ws: &TestWorkspace, overrides: &[(&str, &str)]) -> Self {
        let binary = test_binary();
        let mut cmd = Command::new(&binary);
        cmd.current_dir(ws.root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("LARGEFILE_")
            {
                cmd.env_remove(&key);
            }
        }
        cmd.env("LARGEFILE_BACKUP_DIR", ws.backups());
        for &(key, val) in overrides {
            cmd.env(key, val);
        }

        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", binary.display()));
        let stdin = child.stdin.take().expect("piped child stdin");
        let stdout = child.stdout.take().expect("piped child stdout");
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<ReadCmd>(1);
        let (frame_tx, frame_rx) = mpsc::channel::<io::Result<Vec<u8>>>();
        let reader_thread = Self::spawn_demand_reader(stdout, cmd_rx, frame_tx);

        let mut session = Self {
            child,
            stdin: Some(stdin),
            cmd_tx: Some(cmd_tx),
            frame_rx,
            reader_thread: Some(reader_thread),
            next_id: 1,
        };

        let init = Self::encode_message(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            }),
            Some(json!(0)),
        );
        session.write_raw(&init);
        let initialized = session.recv_frame();
        assert_eq!(initialized.json["id"], json!(0));
        assert_eq!(
            initialized.json["result"]["serverInfo"]["name"],
            json!("largefile")
        );
        assert!(
            initialized.json["result"]["capabilities"]
                .get("tools")
                .is_some(),
            "missing tools capability in initialize response: {}",
            initialized.json
        );
        let note = Self::encode_message("notifications/initialized", json!({}), None);
        session.write_raw(&note);
        session
    }

    fn spawn_demand_reader(
        stdout: ChildStdout,
        cmd_rx: Receiver<ReadCmd>,
        frame_tx: mpsc::Sender<io::Result<Vec<u8>>>,
    ) -> JoinHandle<()> {
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    ReadCmd::NextLine => {
                        let mut line = Vec::new();
                        let res = reader.read_until(b'\n', &mut line).map(|_| line);
                        if frame_tx.send(res).is_err() {
                            break;
                        }
                    }
                    ReadCmd::DrainToEof => {
                        let mut rest = Vec::new();
                        let res = reader.read_to_end(&mut rest).map(|_| rest);
                        let _ = frame_tx.send(res);
                        break;
                    }
                }
            }
        })
    }

    pub fn alloc_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn encode_message(method: &str, params: Value, id: Option<Value>) -> Vec<u8> {
        let mut obj = serde_json::Map::new();
        obj.insert("jsonrpc".to_owned(), json!("2.0"));
        obj.insert("method".to_owned(), json!(method));
        obj.insert("params".to_owned(), params);
        if let Some(id_val) = id {
            obj.insert("id".to_owned(), id_val);
        }
        let mut bytes = serde_json::to_vec(&Value::Object(obj)).expect("serialize JSON-RPC frame");
        bytes.push(b'\n');
        bytes
    }

    pub fn encode_tool_call(id: Value, name: &str, args: Value) -> Vec<u8> {
        Self::encode_message(
            "tools/call",
            json!({
                "name": name,
                "arguments": args,
            }),
            Some(id),
        )
    }

    pub fn write_raw(&mut self, bytes: &[u8]) {
        let stdin = self
            .stdin
            .as_mut()
            .expect("child stdin is not currently owned by McpSession");
        stdin
            .write_all(bytes)
            .and_then(|()| stdin.flush())
            .expect("write JSON-RPC bytes to child stdin");
    }

    pub fn take_stdin(&mut self) -> ChildStdin {
        self.stdin.take().expect("child stdin already taken")
    }

    pub fn restore_stdin(&mut self, stdin: ChildStdin) {
        assert!(self.stdin.is_none(), "child stdin already present");
        self.stdin = Some(stdin);
    }

    pub fn recv_frame(&mut self) -> RawFrame {
        self.recv_frame_timeout(DEFAULT_IO_TIMEOUT)
    }

    pub fn recv_frame_timeout(&mut self, timeout: Duration) -> RawFrame {
        self.cmd_tx
            .as_ref()
            .expect("reader command channel closed")
            .send(ReadCmd::NextLine)
            .expect("reader thread terminated unexpectedly");

        let raw = match self.frame_rx.recv_timeout(timeout) {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => {
                self.kill_child();
                panic!("I/O error reading child stdout frame: {e}");
            }
            Err(RecvTimeoutError::Timeout) => {
                self.kill_child();
                panic!("timed out after {timeout:?} waiting for JSON-RPC stdout frame");
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.kill_child();
                panic!("stdout reader thread disconnected before delivering frame");
            }
        };

        assert!(
            raw.ends_with(b"\n"),
            "missing newline terminator on JSON-RPC frame (got {} bytes: {:?})",
            raw.len(),
            String::from_utf8_lossy(&raw)
        );
        let wire_len = raw.len();
        let parsed: Value = serde_json::from_slice(&raw).unwrap_or_else(|e| {
            panic!(
                "invalid JSON-RPC response ({e}): {:?}",
                String::from_utf8_lossy(&raw)
            )
        });
        assert_eq!(parsed["jsonrpc"], json!("2.0"));
        RawFrame {
            json: parsed,
            wire_len,
        }
    }

    pub fn list_tools(&mut self) -> Vec<Value> {
        let id = json!(self.alloc_id());
        let msg = Self::encode_message("tools/list", json!({}), Some(id.clone()));
        self.write_raw(&msg);
        let frame = self.recv_frame();
        assert_eq!(frame.json["id"], id);
        frame.json["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("missing tools array in tools/list: {}", frame.json))
            .clone()
    }

    pub fn ping(&mut self) -> Value {
        let id = json!(self.alloc_id());
        let msg = Self::encode_message("ping", json!({}), Some(id.clone()));
        self.write_raw(&msg);
        let frame = self.recv_frame();
        assert_eq!(frame.json["id"], id);
        assert!(
            frame.json.get("result").is_some(),
            "expected ping result, got: {}",
            frame.json
        );
        frame.json
    }

    pub fn call_tool_raw(&mut self, name: &str, args: Value) -> RawFrame {
        let id = json!(self.alloc_id());
        let msg = Self::encode_tool_call(id.clone(), name, args);
        self.write_raw(&msg);
        let frame = self.recv_frame();
        assert_eq!(frame.json["id"], id);
        frame
    }

    pub fn call_tool(&mut self, name: &str, args: Value) -> ToolReply {
        self.call_tool_with_limit(name, args, DEFAULT_WIRE_LIMIT)
    }

    pub fn call_tool_with_limit(
        &mut self,
        name: &str,
        args: Value,
        max_wire_bytes: usize,
    ) -> ToolReply {
        let frame = self.call_tool_raw(name, args);
        assert!(
            frame.wire_len <= max_wire_bytes,
            "tool {name} wire frame ({} bytes) exceeded limit ({max_wire_bytes} bytes)",
            frame.wire_len
        );
        assert!(
            frame.json.get("error").is_none(),
            "unexpected JSON-RPC error from {name}: {}",
            frame.json
        );
        let result = &frame.json["result"];
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("missing content[0].text in {name} reply: {}", frame.json));
        assert!(!is_error, "unexpected tool isError from {name}: {text}");
        let (header, body) = match text.split_once('\n') {
            Some((h, b)) => (h, b),
            None => (text, ""),
        };
        let unquote = matches!(name, "get_overview" | "read_enclosing" | "read_content");
        let status = parse_status_header(header, unquote);
        let header = header.to_owned();
        let body = body.to_owned();
        ToolReply {
            raw: frame,
            header,
            status,
            body,
            is_error,
        }
    }

    pub fn read_content(
        &mut self,
        path: &Path,
        extra_args: Value,
    ) -> (BTreeMap<String, String>, String) {
        let args = merge_file_path_arg(path.to_str().expect("UTF-8 path"), extra_args);
        let reply = self.call_tool("read_content", args);
        let mut content = reply.body;
        if reply.status.contains_key("continuation") {
            assert!(
                content.starts_with("delivery=clipped\n"),
                "expected clipped delivery marker with continuation, got: {content:?}"
            );
            content = content
                .strip_prefix("delivery=clipped\n")
                .expect("checked prefix")
                .to_owned();
            assert!(
                !content.is_empty(),
                "clipped continuation page returned empty content"
            );
        }
        (reply.status, content)
    }

    pub fn read_error(&mut self, path: &Path, extra_args: Value) -> String {
        self.read_error_path(path.to_str().expect("UTF-8 path"), extra_args)
    }

    pub fn read_error_path(&mut self, path: &str, extra_args: Value) -> String {
        let args = merge_file_path_arg(path, extra_args);
        self.call_tool_err("read_content", args)
    }

    pub fn call_tool_err(&mut self, name: &str, args: Value) -> String {
        let frame = self.call_tool_raw(name, args);
        if let Some(err) = frame.json.get("error") {
            assert_eq!(
                err["code"],
                json!(-32602),
                "expected JSON-RPC -32602 invalid params for {name}, got: {}",
                frame.json
            );
            return err["message"]
                .as_str()
                .expect("JSON-RPC error message string")
                .to_owned();
        }
        let result = &frame.json["result"];
        assert_eq!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "expected error or isError=true from {name}, got: {}",
            frame.json
        );
        result["content"][0]["text"]
            .as_str()
            .expect("error content[0].text")
            .to_owned()
    }

    pub fn call_tool_invalid_params(&mut self, name: &str, args: Value) -> String {
        let frame = self.call_tool_raw(name, args);
        let err = frame.json.get("error").unwrap_or_else(|| {
            panic!(
                "expected JSON-RPC -32602 error from {name}, got result: {}",
                frame.json
            )
        });
        assert_eq!(
            err["code"],
            json!(-32602),
            "expected -32602 from {name}, got: {}",
            frame.json
        );
        err["message"]
            .as_str()
            .expect("JSON-RPC error message string")
            .to_owned()
    }

    pub fn close_and_wait(mut self) {
        drop(self.stdin.take());
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(ReadCmd::DrainToEof);
        }
        match self.frame_rx.recv_timeout(DEFAULT_IO_TIMEOUT) {
            Ok(Ok(trailing)) => {
                assert!(
                    trailing.is_empty(),
                    "unexpected trailing stdout bytes after closing stdin: {:?}",
                    String::from_utf8_lossy(&trailing)
                );
            }
            Ok(Err(e)) => {
                self.kill_child();
                panic!("I/O error draining child stdout on close: {e}");
            }
            Err(e) => {
                self.kill_child();
                panic!("timed out draining child stdout on close: {e}");
            }
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }

        let deadline = Instant::now() + DEFAULT_IO_TIMEOUT;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    assert!(
                        status.success(),
                        "largefile-mcp exited with non-zero status: {status}"
                    );
                    return;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        self.kill_child();
                        panic!("largefile-mcp did not exit within {DEFAULT_IO_TIMEOUT:?}");
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => {
                    self.kill_child();
                    panic!("error waiting for largefile-mcp exit: {e}");
                }
            }
        }
    }

    fn kill_child(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        drop(self.stdin.take());
        drop(self.cmd_tx.take());
        self.kill_child();
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

fn merge_file_path_arg(path: &str, extra_args: Value) -> Value {
    let mut map = match extra_args {
        Value::Null => serde_json::Map::new(),
        Value::Object(m) => m,
        other => panic!("extra_args must be a JSON object or null, got: {other}"),
    };
    map.insert("absolute_file_path".to_owned(), json!(path));
    Value::Object(map)
}

pub fn parse_status_header(header: &str, unquote_json_strings: bool) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let mut tokens = Vec::new();
    let mut start = None;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut bracket_depth = 0usize;

    for (idx, ch) in header.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }

        match ch {
            '"' => {
                start.get_or_insert(idx);
                in_quotes = true;
            }
            '[' => {
                start.get_or_insert(idx);
                bracket_depth += 1;
            }
            ']' if bracket_depth > 0 => {
                bracket_depth -= 1;
            }
            c if c.is_ascii_whitespace() && bracket_depth == 0 => {
                if let Some(s) = start.take() {
                    tokens.push(&header[s..idx]);
                }
            }
            _ => {
                start.get_or_insert(idx);
            }
        }
    }
    if let Some(s) = start {
        tokens.push(&header[s..]);
    }

    for token in tokens {
        let Some((key, raw_val)) = token.split_once('=') else {
            panic!("malformed status token {token:?} in header {header:?}");
        };
        let value = if unquote_json_strings && raw_val.starts_with('"') && raw_val.ends_with('"') {
            serde_json::from_str::<String>(raw_val).unwrap_or_else(|_| raw_val.to_owned())
        } else {
            raw_val.to_owned()
        };
        fields.insert(key.to_owned(), value);
    }
    fields
}

fn parse_quoted_prefix(line: &str) -> (String, &str) {
    let mut chars = line.char_indices();
    assert_eq!(
        chars.next(),
        Some((0, '"')),
        "expected quoted path at start of row: {line:?}"
    );
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return (out, &line[idx + 1..]),
            '\\' => {
                let (_, esc) = chars
                    .next()
                    .unwrap_or_else(|| panic!("unterminated escape in row: {line:?}"));
                match esc {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '0' => out.push('\0'),
                    'u' => {
                        let (_, next_ch) = chars
                            .next()
                            .unwrap_or_else(|| panic!("truncated \\u escape in {line:?}"));
                        let hex = if next_ch == '{' {
                            let mut digits = String::new();
                            for (_, d) in chars.by_ref() {
                                if d == '}' {
                                    break;
                                }
                                digits.push(d);
                            }
                            digits
                        } else {
                            let mut digits = String::from(next_ch);
                            for _ in 0..3 {
                                let (_, d) = chars
                                    .next()
                                    .unwrap_or_else(|| panic!("truncated \\uXXXX in {line:?}"));
                                digits.push(d);
                            }
                            digits
                        };
                        let code = u32::from_str_radix(&hex, 16)
                            .unwrap_or_else(|e| panic!("bad unicode escape {hex:?}: {e}"));
                        out.push(char::from_u32(code).expect("valid unicode scalar"));
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    panic!("unterminated quoted string in row: {line:?}");
}

pub fn parse_find_files_rel_paths(root: &Path, body: &str) -> Vec<String> {
    let clean_root = fs::canonicalize(root)
        .map(|p| clean_canonical_path(&p))
        .unwrap_or_else(|_| root.to_path_buf());
    let mut out = Vec::new();
    for line in body.lines() {
        if line.is_empty() || line.starts_with("delivery=clipped") {
            continue;
        }
        let (raw_path, tail) = parse_quoted_prefix(line);
        assert!(
            tail.starts_with(" size_bytes=") && tail.contains(" modified_unix_ns="),
            "unexpected find_files row metadata: {line:?}"
        );
        let candidate = Path::new(&raw_path);
        let rel = candidate
            .strip_prefix(root)
            .or_else(|_| candidate.strip_prefix(&clean_root))
            .unwrap_or_else(|_| {
                panic!(
                    "find_files row path {raw_path:?} is not under root {}",
                    root.display()
                )
            });
        out.push(rel.to_string_lossy().replace('\\', "/"));
    }
    out
}

pub fn parse_list_directory_entries(body: &str) -> Vec<(String, String, Option<u64>)> {
    let mut out = Vec::new();
    for line in body.lines() {
        if line.is_empty() || line.starts_with("delivery=clipped") {
            continue;
        }
        let (rel_path, tail) = parse_quoted_prefix(line);
        let mut parts = tail.split_ascii_whitespace();
        let kind_tok = parts
            .next()
            .unwrap_or_else(|| panic!("missing type=... in list_directory row: {line:?}"));
        let kind = kind_tok
            .strip_prefix("type=")
            .unwrap_or_else(|| panic!("expected type=... in list_directory row: {line:?}"))
            .to_owned();
        let detail = parts.next().and_then(|tok| {
            let (_, val) = tok.split_once('=')?;
            if val == "unknown" {
                None
            } else {
                Some(
                    val.parse::<u64>()
                        .unwrap_or_else(|e| panic!("invalid u64 in {tok:?}: {e}")),
                )
            }
        });
        out.push((rel_path, kind, detail));
    }
    out
}

pub fn parse_list_directory_names(body: &str) -> Vec<String> {
    parse_list_directory_entries(body)
        .into_iter()
        .map(|(name, _, _)| name)
        .collect()
}

// Verified against CPython 3.11 `os.path.normcase(os.path.abspath(path))` + UTF-8 MD5[:8] (Largefile 1.1 backup naming) on Windows:
//   r"C:\Temp\İ.txt"      -> normcase: "c:\\temp\\\u{130}.txt"      -> md5[:8] = "644bcdf0" -> file "İ.txt.644bcdf0.<stamp>"
//   r"C:\Temp\İ\File.TXT" -> normcase: "c:\\temp\\\u{130}\\file.txt" -> md5[:8] = "08216c4d" -> file "File.TXT.08216c4d.<stamp>"
#[cfg(windows)]
pub fn python_1_1_normcase(path: &str) -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LCMapStringEx(
            locale: *const u16,
            flags: u32,
            src: *const u16,
            src_len: i32,
            dst: *mut u16,
            dst_len: i32,
            version: *const std::ffi::c_void,
            reserved: *const std::ffi::c_void,
            sort_handle: isize,
        ) -> i32;
    }

    const LCMAP_LOWERCASE: u32 = 0x0000_0100;
    let replaced = path.replace('/', "\\");
    if replaced.is_empty() {
        return replaced;
    }
    let wide: Vec<u16> = replaced.encode_utf16().collect();
    let invariant = [0u16];
    let len = i32::try_from(wide.len()).expect("path UTF-16 length fits i32");
    // SAFETY: `invariant` is a NUL-terminated empty UTF-16 string (`LOCALE_NAME_INVARIANT`),
    // `wide` is readable for `len` u16 elements, and passing null/0 queries the required output size.
    let needed = unsafe {
        LCMapStringEx(
            invariant.as_ptr(),
            LCMAP_LOWERCASE,
            wide.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    assert!(needed > 0, "LCMapStringEx size query failed");
    let needed_len = usize::try_from(needed).expect("positive LCMapStringEx length");
    let mut out = vec![0u16; needed_len];
    // SAFETY: `invariant` and `wide` remain live, and `out` is writable for `needed` u16 units.
    let written = unsafe {
        LCMapStringEx(
            invariant.as_ptr(),
            LCMAP_LOWERCASE,
            wide.as_ptr(),
            len,
            out.as_mut_ptr(),
            needed,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    assert!(written > 0, "LCMapStringEx conversion failed");
    let written_len = usize::try_from(written).expect("positive LCMapStringEx written count");
    String::from_utf16(&out[..written_len]).expect("valid UTF-16 from LCMapStringEx")
}

#[cfg(not(windows))]
pub fn python_1_1_normcase(path: &str) -> String {
    path.to_owned()
}

pub fn python_1_1_backup_filename(abspath: &str, stamp: &str) -> String {
    let norm = python_1_1_normcase(abspath);
    let digest = Md5::digest(norm.as_bytes());
    let hash8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let base = Path::new(abspath)
        .file_name()
        .and_then(|s| s.to_str())
        .expect("legacy backup target must have a UTF-8 basename");
    format!("{base}.{hash8}.{stamp}")
}

pub fn write_legacy_1_1_backup(
    backup_dir: &Path,
    abspath: &str,
    bytes: &[u8],
    stamp: &str,
) -> (String, PathBuf) {
    fs::create_dir_all(backup_dir).expect("create backup_dir");
    let name = python_1_1_backup_filename(abspath, stamp);
    let full = backup_dir.join(&name);
    fs::write(&full, bytes).expect("write legacy 1.1 backup");
    (stamp.to_owned(), full)
}
