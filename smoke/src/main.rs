#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const SMOKEPOD_VERSION: &str = "1.4.0";
const SMOKEPOD_CHECK_TIMEOUT: Duration = Duration::from_secs(150);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_TIMEOUT: Duration = Duration::from_secs(45);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

const EXPECTED_TOOLS: &[&str] = &[
    "edit_content",
    "find_files",
    "get_overview",
    "list_directory",
    "read_content",
    "read_enclosing",
    "revert_edit",
    "search",
    "search_content",
];

const WRITE_TOOLS: &[&str] = &["edit_content", "revert_edit"];

#[derive(Debug, PartialEq, Eq)]
enum SmokeError {
    Mismatch(String),
    Usage(String),
    Execution(String),
}

impl SmokeError {
    fn exit_code(&self) -> i32 {
        match self {
            Self::Mismatch(_) => 1,
            Self::Usage(_) => 2,
            Self::Execution(_) => 3,
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::Mismatch(msg) | Self::Usage(msg) | Self::Execution(msg) => msg,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CliCommand {
    Help,
    Check {
        target: PathBuf,
        smokepod: PathBuf,
        suite: PathBuf,
    },
    Directories {
        target: PathBuf,
    },
}

fn print_usage() {
    println!(
        "\
Largefile black-box contract driver

Usage:
  cargo run --locked --manifest-path smoke/Cargo.toml -- check [v2] <target> [--smokepod <path>] [--suite <dir>]
  cargo run --locked --manifest-path smoke/Cargo.toml -- directories [v2] <target>

Subcommands:
  check         Verify Smokepod {SMOKEPOD_VERSION}, stage a single-link target copy, run the declarative
                Smokepod v2 file suite, verify target SHA-256 immutability, and run companion
                MCP stdio discovery and directory checks (even after a file mismatch).
  directories   Run companion MCP 2025-11-25 stdio checks for tools/list schemas, directory
                traversal, gitignore rules, directory pagination, and retired/unlisted tools.

Options (check):
  --smokepod <path>   Path to Smokepod {SMOKEPOD_VERSION} CLI (default: smokepod)
  --suite <dir>       Path to Smokepod suite directory (default: smoke/v2)
  -h, --help          Print this help text

Exit codes:
  0   All checks passed
  1   Observed contract mismatch
  2   CLI usage, target path, or Smokepod configuration error
  3   Subprocess, transport, or immutability execution error"
    );
}

fn default_suite_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("v2")
}

fn resolve_target_positional(positionals: &[OsString]) -> Result<PathBuf, SmokeError> {
    match positionals {
        [] => Err(SmokeError::Usage(
            "missing <target> executable path (run with --help for usage)".into(),
        )),
        [single] if single == "v1" => Err(SmokeError::Usage(
            "profile v1 was retired; pass <target> directly (or optional legacy v2 <target>)"
                .into(),
        )),
        [single] if single == "v2" => Err(SmokeError::Usage(
            "missing <target> executable path after legacy v2 argument".into(),
        )),
        [single] => Ok(PathBuf::from(single)),
        [profile, _] if profile == "v1" => Err(SmokeError::Usage(
            "profile v1 was retired; pass <target> directly (or optional legacy v2 <target>)"
                .into(),
        )),
        [profile, target] if profile == "v2" => Ok(PathBuf::from(target)),
        _ => Err(SmokeError::Usage(
            "unexpected positional arguments (run with --help for usage)".into(),
        )),
    }
}

fn parse_args<I>(args: I, default_suite: &Path) -> Result<CliCommand, SmokeError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter();
    let Some(sub) = iter.next() else {
        return Err(SmokeError::Usage(
            "missing subcommand: expected `check` or `directories` (run with --help)".into(),
        ));
    };
    let Some(sub_str) = sub.to_str() else {
        return Err(SmokeError::Usage("subcommand must be valid UTF-8".into()));
    };
    match sub_str {
        "-h" | "--help" | "help" => Ok(CliCommand::Help),
        "check" => {
            let mut smokepod = PathBuf::from("smokepod");
            let mut suite = default_suite.to_path_buf();
            let mut positionals = Vec::new();
            while let Some(arg) = iter.next() {
                if let Some(s) = arg.to_str() {
                    if s == "-h" || s == "--help" {
                        return Ok(CliCommand::Help);
                    }
                    if s == "--smokepod" {
                        let val = iter.next().ok_or_else(|| {
                            SmokeError::Usage("missing value for --smokepod".into())
                        })?;
                        smokepod = PathBuf::from(val);
                        continue;
                    }
                    if let Some(val) = s.strip_prefix("--smokepod=") {
                        if val.is_empty() {
                            return Err(SmokeError::Usage("missing value for --smokepod".into()));
                        }
                        smokepod = PathBuf::from(val);
                        continue;
                    }
                    if s == "--suite" {
                        let val = iter
                            .next()
                            .ok_or_else(|| SmokeError::Usage("missing value for --suite".into()))?;
                        suite = PathBuf::from(val);
                        continue;
                    }
                    if let Some(val) = s.strip_prefix("--suite=") {
                        if val.is_empty() {
                            return Err(SmokeError::Usage("missing value for --suite".into()));
                        }
                        suite = PathBuf::from(val);
                        continue;
                    }
                    if s.starts_with('-') {
                        return Err(SmokeError::Usage(format!(
                            "unknown option `{s}` for `check`"
                        )));
                    }
                }
                positionals.push(arg);
            }
            let target = resolve_target_positional(&positionals)?;
            Ok(CliCommand::Check {
                target,
                smokepod,
                suite,
            })
        }
        "directories" => {
            let mut positionals = Vec::new();
            for arg in iter {
                if let Some(s) = arg.to_str() {
                    if s == "-h" || s == "--help" {
                        return Ok(CliCommand::Help);
                    }
                    if s.starts_with('-') {
                        return Err(SmokeError::Usage(format!(
                            "unknown option `{s}` for `directories`"
                        )));
                    }
                }
                positionals.push(arg);
            }
            let target = resolve_target_positional(&positionals)?;
            Ok(CliCommand::Directories { target })
        }
        other => Err(SmokeError::Usage(format!(
            "unknown subcommand `{other}`: expected `check` or `directories`"
        ))),
    }
}

fn validate_target(target: &Path, require_windows_exe: bool) -> Result<PathBuf, SmokeError> {
    let meta = fs::symlink_metadata(target).map_err(|_| {
        SmokeError::Usage(format!(
            "expected a regular executable at {}",
            target.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(SmokeError::Usage(format!(
            "expected a regular executable at {}",
            target.display()
        )));
    }
    if require_windows_exe
        && !target
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(SmokeError::Usage("supply the .exe path on Windows".into()));
    }
    std::path::absolute(target).map_err(|e| {
        SmokeError::Usage(format!(
            "cannot resolve target path {}: {e}",
            target.display()
        ))
    })
}

fn matches_smokepod_version(version_output: &str) -> bool {
    let mut parts = version_output.split_whitespace();
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some("smokepod"), Some("version"), Some(SMOKEPOD_VERSION))
    )
}

#[derive(Debug)]
enum WaitFailure {
    Timeout,
    Io(std::io::Error),
}

fn wait_with_deadline(child: &mut Child, deadline: Instant) -> Result<ExitStatus, WaitFailure> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(WaitFailure::Timeout);
                }
                thread::sleep(
                    deadline
                        .saturating_duration_since(now)
                        .min(Duration::from_millis(10)),
                );
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(WaitFailure::Io(e));
            }
        }
    }
}

fn verify_smokepod_version(smokepod: &Path) -> Result<String, SmokeError> {
    let mut child = Command::new(smokepod)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            SmokeError::Usage(format!(
                "cannot run Smokepod at {}. Supply --smokepod PATH ({e})",
                smokepod.display()
            ))
        })?;
    let mut stdout = child.stdout.take().ok_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        SmokeError::Execution("missing piped stdout for smokepod --version".into())
    })?;
    let deadline = Instant::now() + RPC_TIMEOUT;
    let (tx, rx) = mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout.read_to_end(&mut buf).map(|_| buf);
        let _ = tx.send(res);
    });
    let raw = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(SmokeError::Usage(format!(
                "failed reading Smokepod --version output ({e})"
            )));
        }
        Err(RecvTimeoutError::Timeout) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SmokeError::Usage(
                "timed out waiting for `smokepod --version`".into(),
            ));
        }
        Err(RecvTimeoutError::Disconnected) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SmokeError::Usage(
                "failed reading Smokepod --version output (reader exited unexpectedly)".into(),
            ));
        }
    };
    let _ = reader.join();
    let status = wait_with_deadline(&mut child, deadline).map_err(|err| match err {
        WaitFailure::Timeout => {
            SmokeError::Usage("timed out waiting for `smokepod --version`".into())
        }
        WaitFailure::Io(e) => SmokeError::Usage(format!(
            "cannot wait on Smokepod at {} ({e})",
            smokepod.display()
        )),
    })?;
    let text = String::from_utf8(raw)
        .map_err(|e| SmokeError::Usage(format!("non-UTF-8 Smokepod version output ({e})")))?;
    let trimmed = text.trim().to_owned();
    if !status.success() || !matches_smokepod_version(&trimmed) {
        return Err(SmokeError::Usage(format!(
            "expected Smokepod {SMOKEPOD_VERSION}, got {trimmed:?}"
        )));
    }
    Ok(trimmed)
}

fn sha256_hex(path: &Path) -> Result<String, SmokeError> {
    let mut file = File::open(path).map_err(|e| {
        SmokeError::Execution(format!("cannot open {} for hashing: {e}", path.display()))
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 65_536];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            SmokeError::Execution(format!("cannot read {} for hashing: {e}", path.display()))
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn strip_windows_verbatim(raw: &str) -> String {
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.to_owned()
    }
}

fn clean_canonical_dir(dir: &Path) -> Result<PathBuf, SmokeError> {
    let canonical = fs::canonicalize(dir).map_err(|e| {
        SmokeError::Execution(format!(
            "cannot canonicalize temp workspace {}: {e}",
            dir.display()
        ))
    })?;
    if cfg!(windows)
        && let Some(raw) = canonical.to_str()
    {
        return Ok(PathBuf::from(strip_windows_verbatim(raw)));
    }
    Ok(canonical)
}

fn run_check(target: &Path, smokepod: &Path, suite: &Path) -> Result<i32, SmokeError> {
    let abs_target = validate_target(target, cfg!(windows))?;
    let version = verify_smokepod_version(smokepod)?;
    println!("{version}");

    let original_digest = sha256_hex(&abs_target)?;
    let staging = TempDir::new()
        .map_err(|e| SmokeError::Execution(format!("cannot create staging temp directory: {e}")))?;
    let file_name = abs_target.file_name().ok_or_else(|| {
        SmokeError::Usage(format!(
            "target path has no filename: {}",
            abs_target.display()
        ))
    })?;
    // Unconditionally stage a fresh single-link copy; Cargo hard-links release binaries into deps/.
    let staged = staging.path().join(file_name);
    fs::copy(&abs_target, &staged).map_err(|e| {
        SmokeError::Execution(format!(
            "cannot stage target executable to {}: {e}",
            staged.display()
        ))
    })?;
    let staged_digest = sha256_hex(&staged)?;
    if staged_digest != original_digest {
        return Err(SmokeError::Execution(
            "staged executable digest differed from source target before check".into(),
        ));
    }

    let mut child = Command::new(smokepod)
        .arg("check")
        .arg("--suite")
        .arg(suite)
        .arg("--target")
        .arg(&staged)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| {
            SmokeError::Execution(format!(
                "failed executing `{} check`: {e}",
                smokepod.display()
            ))
        })?;
    let status =
        wait_with_deadline(&mut child, Instant::now() + SMOKEPOD_CHECK_TIMEOUT).map_err(|err| {
            match err {
                WaitFailure::Timeout => SmokeError::Execution(format!(
                    "timed out after {}s waiting for `{} check`",
                    SMOKEPOD_CHECK_TIMEOUT.as_secs(),
                    smokepod.display()
                )),
                WaitFailure::Io(e) => SmokeError::Execution(format!(
                    "failed waiting on `{} check`: {e}",
                    smokepod.display()
                )),
            }
        })?;
    let smokepod_rc = status.code().unwrap_or(3);
    if smokepod_rc != 0 && smokepod_rc != 1 {
        return Ok(smokepod_rc);
    }

    if sha256_hex(&staged)? != staged_digest || sha256_hex(&abs_target)? != original_digest {
        return Err(SmokeError::Execution(
            "server executable changed between checks".into(),
        ));
    }

    // Run companion discovery and directory checks even when smokepod check exited 1.
    let dir_rc = match run_directories(&staged) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("{}", err.message());
            err.exit_code()
        }
    };
    if dir_rc >= 2 {
        Ok(dir_rc)
    } else if smokepod_rc != 0 || dir_rc != 0 {
        Ok(1)
    } else {
        Ok(0)
    }
}

struct McpSession {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    rx: Receiver<Result<Vec<u8>, String>>,
    sequence: i64,
    deadline: Instant,
    reaped: bool,
}

impl Drop for McpSession {
    fn drop(&mut self) {
        self.stdin.take();
        if !self.reaped {
            if let Ok(None) = self.child.try_wait() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
            self.reaped = true;
        }
    }
}

impl McpSession {
    fn spawn(target: &Path, work: &Path) -> Result<Self, SmokeError> {
        let mut cmd = Command::new(target);
        cmd.current_dir(work)
            .env_clear()
            .env("HOME", work)
            .env("USERPROFILE", work)
            .env("TMP", work)
            .env("TEMP", work)
            .env("TMPDIR", work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if cfg!(windows)
            && let Some(sys_root) = env::var_os("SystemRoot")
        {
            cmd.env("SystemRoot", sys_root);
        }
        let mut child = cmd.spawn().map_err(|e| {
            SmokeError::Execution(format!("failed launching {}: {e}", target.display()))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| SmokeError::Execution("missing child stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| SmokeError::Execution("missing child stdout pipe".into()))?;
        let (tx, rx) = mpsc::sync_channel(8);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            stdin: Some(BufWriter::new(stdin)),
            rx,
            sequence: 0,
            deadline: Instant::now() + SESSION_TIMEOUT,
            reaped: false,
        })
    }

    fn remaining_timeout(&self, cap: Duration) -> Result<Duration, SmokeError> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(SmokeError::Execution(
                "companion MCP session exceeded 45s total deadline".into(),
            ));
        }
        Ok((self.deadline - now).min(cap))
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), SmokeError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_frame(&frame)
    }

    fn write_frame(&mut self, frame: &Value) -> Result<(), SmokeError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| SmokeError::Execution("server stdin already closed".into()))?;
        let encoded = serde_json::to_vec(frame)
            .map_err(|e| SmokeError::Execution(format!("cannot serialize JSON-RPC frame: {e}")))?;
        stdin
            .write_all(&encoded)
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
            .map_err(|e| SmokeError::Execution(format!("failed writing to server stdin: {e}")))
    }

    fn rpc_raw(&mut self, method: &str, params: Value) -> Result<Value, SmokeError> {
        self.sequence += 1;
        let id = self.sequence;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_frame(&frame)?;
        let wait = self.remaining_timeout(RPC_TIMEOUT)?;
        let raw = match self.rx.recv_timeout(wait) {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e)) => {
                return Err(SmokeError::Execution(format!(
                    "error reading reply to {method}: {e}"
                )));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(SmokeError::Execution(format!(
                    "server closed stdout before replying to {method}"
                )));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(SmokeError::Execution(format!(
                    "timed out waiting for reply to {method}"
                )));
            }
        };
        if !raw.ends_with(b"\n") {
            return Err(SmokeError::Mismatch(format!(
                "missing newline terminator on reply to {method}"
            )));
        }
        let reply: Value = serde_json::from_slice(&raw)
            .map_err(|e| SmokeError::Mismatch(format!("invalid JSON reply to {method}: {e}")))?;
        if reply.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(SmokeError::Mismatch(format!(
                "unexpected jsonrpc envelope in reply to {method}: {reply}"
            )));
        }
        if reply.get("id").and_then(Value::as_i64) != Some(id) {
            return Err(SmokeError::Mismatch(format!(
                "mismatched reply id for {method}: expected {id}, got {:?}",
                reply.get("id")
            )));
        }
        Ok(reply)
    }

    fn rpc_ok(&mut self, method: &str, params: Value) -> Result<Value, SmokeError> {
        let mut reply = self.rpc_raw(method, params)?;
        if let Some(err) = reply.get("error") {
            return Err(SmokeError::Mismatch(format!(
                "unexpected JSON-RPC error for {method}: {err}"
            )));
        }
        reply
            .get_mut("result")
            .map(Value::take)
            .ok_or_else(|| SmokeError::Mismatch(format!("missing result in reply to {method}")))
    }

    fn call_tool_raw(&mut self, name: &str, arguments: Value) -> Result<Value, SmokeError> {
        self.rpc_raw(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        )
    }

    fn call_tool_text(&mut self, name: &str, arguments: Value) -> Result<String, SmokeError> {
        let result = self.rpc_ok(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        )?;
        if result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(SmokeError::Mismatch(format!(
                "tool {name} unexpectedly returned isError=true: {result}"
            )));
        }
        extract_single_text_block(name, &result)
    }

    fn finish(mut self) -> Result<(), SmokeError> {
        // Closing stdin signals clean MCP stdio shutdown.
        self.stdin.take();
        let shutdown_deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        match self
            .rx
            .recv_timeout(shutdown_deadline.saturating_duration_since(Instant::now()))
        {
            Err(RecvTimeoutError::Disconnected) => {}
            Ok(Ok(bytes)) => {
                return Err(SmokeError::Mismatch(format!(
                    "unexpected trailing stdout after EOF ({} bytes): {:?}",
                    bytes.len(),
                    String::from_utf8_lossy(&bytes)
                )));
            }
            Ok(Err(e)) => {
                return Err(SmokeError::Execution(format!(
                    "stdout read error during shutdown: {e}"
                )));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(SmokeError::Execution(
                    "timed out waiting for server stdout EOF after closing stdin".into(),
                ));
            }
        }
        let wait_result = wait_with_deadline(&mut self.child, shutdown_deadline);
        self.reaped = true;
        let status = wait_result.map_err(|err| match err {
            WaitFailure::Timeout => SmokeError::Execution(
                "timed out waiting for server exit after closing stdin".into(),
            ),
            WaitFailure::Io(e) => {
                SmokeError::Execution(format!("failed waiting on server exit: {e}"))
            }
        })?;
        if !status.success() {
            return Err(SmokeError::Mismatch(format!(
                "expected exit code 0 on stdin EOF, got {status}"
            )));
        }
        Ok(())
    }
}

fn extract_single_text_block(name: &str, result: &Value) -> Result<String, SmokeError> {
    let blocks = result
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| SmokeError::Mismatch(format!("missing content array in {name} result")))?;
    if blocks.len() != 1 {
        return Err(SmokeError::Mismatch(format!(
            "expected 1 content block for {name}, got {}",
            blocks.len()
        )));
    }
    let block = &blocks[0];
    if block.get("type").and_then(Value::as_str) != Some("text") {
        return Err(SmokeError::Mismatch(format!(
            "expected text content block for {name}, got {block}"
        )));
    }
    block
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| SmokeError::Mismatch(format!("missing text string in {name} content block")))
}

fn parse_page(text: &str) -> Result<(BTreeMap<String, String>, Vec<String>), String> {
    let mut lines = text.split('\n');
    let header = lines
        .next()
        .ok_or_else(|| "missing status header line".to_owned())?;
    let mut status = BTreeMap::new();
    let mut count = 0_usize;
    for token in header.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            return Err(format!("malformed status token `{token}` in `{header}`"));
        };
        if key.is_empty() || value.is_empty() {
            return Err(format!("empty status key/value `{token}` in `{header}`"));
        }
        if status.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(format!("duplicate status key `{key}` in `{header}`"));
        }
        count += 1;
    }
    if count == 0 {
        return Err("empty status header".into());
    }
    let rows = lines.map(str::to_owned).collect();
    Ok((status, rows))
}

fn expect_page(
    text: &str,
    expected_scope: &str,
    expected_delivery: &str,
    allow_continuation: bool,
) -> Result<(BTreeMap<String, String>, Vec<String>), String> {
    let (status, rows) = parse_page(text)?;
    let scope = status.get("scope").map(String::as_str);
    let delivery = status.get("delivery").map(String::as_str);
    if (scope, delivery) != (Some(expected_scope), Some(expected_delivery)) {
        return Err(format!(
            "expected scope={expected_scope} delivery={expected_delivery}, got status {status:?}"
        ));
    }
    if !allow_continuation && status.contains_key("continuation") {
        return Err(format!(
            "unexpected continuation token in status {status:?}"
        ));
    }
    Ok((status, rows))
}

fn parse_list_row(row: &str) -> Result<(String, String, u64), String> {
    let mut rev = row.rsplitn(3, ' ');
    let detail = rev
        .next()
        .ok_or_else(|| format!("missing detail in `{row}`"))?;
    let kind = rev
        .next()
        .ok_or_else(|| format!("missing kind in `{row}`"))?;
    let quoted_path = rev
        .next()
        .ok_or_else(|| format!("missing path in `{row}`"))?;
    let (key, count_str) = detail
        .split_once('=')
        .ok_or_else(|| format!("malformed detail `{detail}` in `{row}`"))?;
    let kind_name = match (kind, key) {
        ("type=dir", "child_count") => "dir",
        ("type=file", "size_bytes") => "file",
        _ => {
            return Err(format!(
                "unexpected kind/detail `({kind}, {key})` in `{row}`"
            ));
        }
    };
    let path: String = serde_json::from_str(quoted_path)
        .map_err(|e| format!("invalid JSON path `{quoted_path}` in `{row}`: {e}"))?;
    let count: u64 = count_str
        .parse()
        .map_err(|e| format!("invalid count `{count_str}` in `{row}`: {e}"))?;
    Ok((path, kind_name.to_owned(), count))
}

fn parse_find_row(row: &str, expected_size: u64) -> Result<String, String> {
    let mut rev = row.rsplitn(3, ' ');
    let modified = rev
        .next()
        .ok_or_else(|| format!("missing modified field in `{row}`"))?;
    let size = rev
        .next()
        .ok_or_else(|| format!("missing size field in `{row}`"))?;
    let quoted_path = rev
        .next()
        .ok_or_else(|| format!("missing path in `{row}`"))?;
    if size != format!("size_bytes={expected_size}") {
        return Err(format!(
            "expected size_bytes={expected_size}, got `{size}` in `{row}`"
        ));
    }
    let Some((key, ts)) = modified.split_once('=') else {
        return Err(format!("malformed modified field `{modified}` in `{row}`"));
    };
    if key != "modified_unix_ns" || ts.is_empty() || !ts.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("invalid modified_unix_ns `{modified}` in `{row}`"));
    }
    serde_json::from_str(quoted_path)
        .map_err(|e| format!("invalid JSON path `{quoted_path}` in `{row}`: {e}"))
}

fn relative_slash_path(root: &Path, full: &str) -> Result<String, String> {
    let rel = Path::new(full)
        .strip_prefix(root)
        .map_err(|_| format!("returned path `{full}` is outside `{}`", root.display()))?;
    let text = rel
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 relative path under `{full}`"))?;
    if text.is_empty() {
        return Err(format!("empty relative path for `{full}`"));
    }
    Ok(text.replace('\\', "/"))
}

#[derive(Default)]
struct Tracker {
    failures: Vec<String>,
}

impl Tracker {
    fn check<T: PartialEq + std::fmt::Debug>(&mut self, label: &str, actual: T, expected: T) {
        if actual == expected {
            println!("PASS {label}");
        } else {
            println!("FAIL {label} expected {expected:?}, observed {actual:?}");
            self.failures.push(label.to_owned());
        }
    }

    fn record_result(&mut self, label: &str, outcome: Result<(), String>) {
        match outcome {
            Ok(()) => println!("PASS {label}"),
            Err(reason) => {
                println!("FAIL {label} {reason}");
                self.failures.push(label.to_owned());
            }
        }
    }
}

fn stage_project(
    root: &Path,
    hit_files: &[&str],
    custom_files: &[(&str, &[u8])],
) -> Result<(), SmokeError> {
    for &rel in hit_files {
        write_fixture(root, rel, b"hit\n")?;
    }
    for &(rel, bytes) in custom_files {
        write_fixture(root, rel, bytes)?;
    }
    Ok(())
}

fn write_fixture(root: &Path, rel: &str, bytes: &[u8]) -> Result<PathBuf, SmokeError> {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            SmokeError::Execution(format!("cannot create directory {}: {e}", parent.display()))
        })?;
    }
    fs::write(&path, bytes).map_err(|e| {
        SmokeError::Execution(format!("cannot write fixture {}: {e}", path.display()))
    })?;
    Ok(path)
}

fn set_mtime_secs(path: &Path, unix_secs: u64) -> Result<(), SmokeError> {
    let ts = UNIX_EPOCH + Duration::from_secs(unix_secs);
    let file = File::options().write(true).open(path).map_err(|e| {
        SmokeError::Execution(format!("cannot open {} to set mtime: {e}", path.display()))
    })?;
    file.set_modified(ts)
        .map_err(|e| SmokeError::Execution(format!("cannot set mtime on {}: {e}", path.display())))
}

fn path_str(path: &Path) -> Result<&str, SmokeError> {
    path.to_str().ok_or_else(|| {
        SmokeError::Execution(format!(
            "workspace path is not valid UTF-8: {}",
            path.display()
        ))
    })
}

/// Smokepod gap 1: Declarative `tools/list` inventory, schema, and annotation assertions.
fn gap_tools_list_contract(
    session: &mut McpSession,
    tracker: &mut Tracker,
) -> Result<(), SmokeError> {
    let listing = session.rpc_ok("tools/list", json!({}))?;
    let check_tools = || -> Result<Vec<String>, String> {
        if listing.get("nextCursor").is_some() {
            return Err(format!("unexpected nextCursor in tools/list: {listing}"));
        }
        let tools = listing
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing tools array in tools/list".to_owned())?;
        let mut names: Vec<String> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect();
        names.sort();
        let expected: Vec<String> = EXPECTED_TOOLS.iter().map(|&s| s.to_owned()).collect();
        if names != expected {
            return Err(format!("expected tools {expected:?}, observed {names:?}"));
        }
        for tool in tools {
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("missing tool name in {tool}"))?;
            let desc = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if desc.trim().is_empty() {
                return Err(format!("empty description on tool `{name}`"));
            }
            if tool.get("outputSchema").is_some() {
                return Err(format!("unexpected outputSchema on tool `{name}`"));
            }
            let schema = tool
                .get("inputSchema")
                .ok_or_else(|| format!("missing inputSchema on tool `{name}`"))?;
            if schema.get("type").and_then(Value::as_str) != Some("object") {
                return Err(format!("inputSchema.type != object on tool `{name}`"));
            }
            let props_nonempty = schema
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|m| !m.is_empty());
            if !props_nonempty {
                return Err(format!("empty inputSchema.properties on tool `{name}`"));
            }
            if schema.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
                return Err(format!(
                    "expected inputSchema.additionalProperties=false on tool `{name}`"
                ));
            }
            let hints = tool
                .get("annotations")
                .ok_or_else(|| format!("missing annotations on tool `{name}`"))?;
            let is_write = WRITE_TOOLS.contains(&name);
            if hints.get("readOnlyHint").and_then(Value::as_bool) != Some(!is_write) {
                return Err(format!("wrong readOnlyHint on tool `{name}`: {hints}"));
            }
            if hints.get("destructiveHint").and_then(Value::as_bool) != Some(is_write) {
                return Err(format!("wrong destructiveHint on tool `{name}`: {hints}"));
            }
            if hints.get("openWorldHint").and_then(Value::as_bool) != Some(false) {
                return Err(format!("expected openWorldHint=false on tool `{name}`"));
            }
        }
        Ok(names)
    };
    match check_tools() {
        Ok(names) => println!("PASS tools/list {}", names.join(" ")),
        Err(reason) => tracker.record_result("tools/list", Err(reason)),
    }
    Ok(())
}

/// Smokepod gap 2: Absolute directory-path operations (`list_directory`, `find_files`,
/// directory-root `search`, directory-path `search_content` rejection, and directory pagination).
fn gap_directory_workspaces(
    session: &mut McpSession,
    work: &Path,
    tracker: &mut Tracker,
) -> Result<(), SmokeError> {
    let check_listed = |session: &mut McpSession,
                        tracker: &mut Tracker,
                        root: &Path,
                        label_suffix: &str,
                        expected_files: &[&str],
                        src_children: Option<u64>,
                        extra_args: Value|
     -> Result<(), SmokeError> {
        let root_name = root.file_name().and_then(|s| s.to_str()).unwrap_or("dir");
        let label = if label_suffix.is_empty() {
            format!("{root_name} list_directory")
        } else {
            format!("{root_name} list_directory {label_suffix}")
        };
        let limited = extra_args.get("max_entries").is_some();
        let mut args = json!({ "absolute_dir_path": path_str(root)? });
        if let (Some(dst), Some(src)) = (args.as_object_mut(), extra_args.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let text = session.call_tool_text("list_directory", args)?;
        let expected_scope = if limited { "incomplete" } else { "complete" };
        let parsed = (|| -> Result<Vec<(String, String, u64)>, String> {
            let (status, rows) = expect_page(&text, expected_scope, "complete", false)?;
            let shown: usize = status
                .get("shown")
                .ok_or_else(|| "missing shown count".to_owned())?
                .parse()
                .map_err(|e| format!("invalid shown count: {e}"))?;
            if shown != rows.len() {
                return Err(format!("shown={shown} != rows.len()={}", rows.len()));
            }
            if limited && status.get("reason").map(String::as_str) != Some("entry_limit") {
                return Err(format!("expected reason=entry_limit, got {status:?}"));
            }
            let mut actual = Vec::with_capacity(rows.len());
            for row in &rows {
                actual.push(parse_list_row(row)?);
            }
            actual.sort();
            Ok(actual)
        })();
        let mut expected: Vec<(String, String, u64)> = expected_files
            .iter()
            .map(|&name| (name.to_owned(), "file".to_owned(), 4))
            .collect();
        if let Some(children) = src_children {
            expected.push(("src".to_owned(), "dir".to_owned(), children));
        }
        expected.sort();
        match parsed {
            Ok(actual) => tracker.check(&label, actual, expected),
            Err(reason) => tracker.record_result(&label, Err(reason)),
        }
        Ok(())
    };

    let check_found = |session: &mut McpSession,
                       tracker: &mut Tracker,
                       root: &Path,
                       pattern: &str,
                       label_suffix: &str,
                       all_matches: &[&str],
                       extra_args: Value|
     -> Result<(), SmokeError> {
        let root_name = root.file_name().and_then(|s| s.to_str()).unwrap_or("dir");
        let label = if label_suffix.is_empty() {
            format!("{root_name} find_files {pattern}")
        } else {
            format!("{root_name} find_files {pattern} {label_suffix}")
        };
        let max_results = extra_args
            .get("max_results")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let limited = max_results.is_some_and(|cap| all_matches.len() > cap);
        let mut args = json!({
            "absolute_dir_path": path_str(root)?,
            "pattern": pattern,
        });
        if let (Some(dst), Some(src)) = (args.as_object_mut(), extra_args.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let text = session.call_tool_text("find_files", args)?;
        let expected_delivery = if limited { "clipped" } else { "complete" };
        let parsed = (|| -> Result<(usize, Vec<String>), String> {
            let (status, rows) = expect_page(&text, "complete", expected_delivery, false)?;
            let shown: usize = status
                .get("shown")
                .ok_or_else(|| "missing shown count".to_owned())?
                .parse()
                .map_err(|e| format!("invalid shown count: {e}"))?;
            if shown != rows.len() {
                return Err(format!("shown={shown} != rows.len()={}", rows.len()));
            }
            if status.get("order").map(String::as_str) != Some("newest_first") {
                return Err(format!("expected order=newest_first, got {status:?}"));
            }
            if limited && status.get("retry").map(String::as_str) != Some("narrow_directory") {
                return Err(format!(
                    "expected retry=narrow_directory when clipped, got {status:?}"
                ));
            }
            let total: usize = status
                .get("total_matches")
                .ok_or_else(|| "missing total_matches".to_owned())?
                .parse()
                .map_err(|e| format!("invalid total_matches: {e}"))?;
            let mut actual = Vec::with_capacity(rows.len());
            for row in &rows {
                let full = parse_find_row(row, 4)?;
                actual.push(relative_slash_path(root, &full)?);
            }
            actual.sort();
            Ok((total, actual))
        })();
        let take_n = max_results.unwrap_or(all_matches.len());
        let mut expected_slice: Vec<String> = all_matches
            .iter()
            .take(take_n)
            .map(|&s| s.to_owned())
            .collect();
        expected_slice.sort();
        match parsed {
            Ok(actual) => tracker.check(&label, actual, (all_matches.len(), expected_slice)),
            Err(reason) => tracker.record_result(&label, Err(reason)),
        }
        Ok(())
    };

    let check_searched = |session: &mut McpSession,
                          tracker: &mut Tracker,
                          root: &Path,
                          pattern: &str,
                          label_suffix: &str,
                          expected_files: &[&str],
                          scanned_override: Option<usize>,
                          extra_args: Value|
     -> Result<(), SmokeError> {
        let root_name = root.file_name().and_then(|s| s.to_str()).unwrap_or("dir");
        let label = if label_suffix.is_empty() {
            format!("{root_name} search {pattern}")
        } else {
            format!("{root_name} search {pattern} {label_suffix}")
        };
        let mut args = json!({
            "paths": [path_str(root)?],
            "pattern": pattern,
            "mode": "literal",
        });
        if let (Some(dst), Some(src)) = (args.as_object_mut(), extra_args.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let text = session.call_tool_text("search", args)?;
        let parsed = (|| -> Result<(usize, usize, Vec<String>), String> {
            let (status, rows) = expect_page(&text, "complete", "complete", false)?;
            let shown: usize = status
                .get("shown")
                .ok_or_else(|| "missing shown count".to_owned())?
                .parse()
                .map_err(|e| format!("invalid shown count: {e}"))?;
            if rows.len() != shown * 2 {
                return Err(format!("expected {} rows, got {}", shown * 2, rows.len()));
            }
            let mut actual = Vec::with_capacity(shown);
            for [group, line] in rows.as_chunks::<2>().0 {
                let Some(quoted) = group.strip_prefix("[1] ") else {
                    return Err(format!("expected `[1] ` group prefix, got `{group}`"));
                };
                if line != "1:1 hit" {
                    return Err(format!("expected `1:1 hit`, got `{line}`"));
                }
                let rel: String = serde_json::from_str(quoted)
                    .map_err(|e| format!("invalid group path `{quoted}`: {e}"))?;
                actual.push(rel);
            }
            actual.sort();
            let total: usize = status
                .get("total_matches")
                .ok_or_else(|| "missing total_matches".to_owned())?
                .parse()
                .map_err(|e| format!("invalid total_matches: {e}"))?;
            let scanned: usize = status
                .get("files_searched")
                .ok_or_else(|| "missing files_searched".to_owned())?
                .parse()
                .map_err(|e| format!("invalid files_searched: {e}"))?;
            Ok((total, scanned, actual))
        })();
        let mut expected_sorted: Vec<String> =
            expected_files.iter().map(|&s| s.to_owned()).collect();
        expected_sorted.sort();
        let expected_scanned = scanned_override.unwrap_or(expected_files.len());
        match parsed {
            Ok(actual) => tracker.check(
                &label,
                actual,
                (expected_files.len(), expected_scanned, expected_sorted),
            ),
            Err(reason) => tracker.record_result(&label, Err(reason)),
        }
        Ok(())
    };

    // 1. Literal braces in .gitignore: plain, mixed glob metacharacters, and UTF-8 BOM prefix.
    let keep = ["file1.txt", "file2.txt"];
    let literal = "file{1,2}.txt";
    for (variant, gitignore_bytes) in [
        ("plain", b"file{1,2}.txt\n".as_slice()),
        ("mixed", b"file{1,2}.txt\n?.log\n".as_slice()),
        ("bom", "\u{feff}file{1,2}.txt\n".as_bytes()),
    ] {
        let root = work.join(format!("ignore.literal-braces.{variant}"));
        stage_project(
            &root,
            &[keep[0], keep[1], literal],
            &[(".gitignore", gitignore_bytes)],
        )?;
        check_listed(session, tracker, &root, "", &keep, None, json!({}))?;
        check_found(session, tracker, &root, "*", "", &keep, json!({}))?;
        check_searched(session, tracker, &root, "hit", "", &keep, None, json!({}))?;
        check_found(
            session,
            tracker,
            &root,
            literal,
            "respect_gitignore=false",
            &[literal],
            json!({ "respect_gitignore": false }),
        )?;
    }

    // 2. Directory traversal, static ignored dirs, nested .ignore override, fuzzy filenames, and mtimes.
    let tree = work.join("tree");
    let visible = ["main.txt", "src/config.py", "src/keep.log"];
    stage_project(
        &tree,
        &[
            visible[0],
            visible[1],
            visible[2],
            ".hidden.txt",
            "src/drop.log",
            "node_modules/vendor.py",
        ],
        &[(".gitignore", b"*.log\n"), ("src/.ignore", b"!keep.log\n")],
    )?;
    set_mtime_secs(&tree.join("main.txt"), 1_600_000_000)?;

    check_listed(
        session,
        tracker,
        &tree,
        "",
        &["main.txt"],
        Some(2),
        json!({}),
    )?;
    check_listed(
        session,
        tracker,
        &tree,
        "max_depth=2",
        &visible,
        Some(2),
        json!({ "max_depth": 2 }),
    )?;
    check_listed(
        session,
        tracker,
        &tree,
        "max_entries=1",
        &[],
        Some(2),
        json!({ "max_entries": 1 }),
    )?;
    check_found(
        session,
        tracker,
        &tree,
        "*",
        "max_depth=1",
        &["main.txt"],
        json!({ "max_depth": 1 }),
    )?;
    check_found(
        session,
        tracker,
        &tree,
        "*.py",
        "respect_gitignore=false",
        &["src/config.py"],
        json!({ "respect_gitignore": false }),
    )?;
    check_found(session, tracker, &tree, "confg.py", "", &[], json!({}))?;
    check_found(
        session,
        tracker,
        &tree,
        "confg.py",
        "fuzzy=true",
        &["src/config.py"],
        json!({ "fuzzy": true }),
    )?;
    let hidden = [".hidden.txt", "main.txt"];
    check_found(
        session,
        tracker,
        &tree,
        "*.txt",
        "include_hidden=true max_results=1",
        &hidden,
        json!({ "include_hidden": true, "max_results": 1 }),
    )?;
    check_searched(
        session,
        tracker,
        &tree,
        "hit",
        "",
        &visible,
        None,
        json!({}),
    )?;
    check_searched(
        session,
        tracker,
        &tree,
        "absent",
        "",
        &[],
        Some(visible.len()),
        json!({}),
    )?;
    check_searched(
        session,
        tracker,
        &tree,
        "hit",
        "respect_gitignore=false",
        &[visible[0], visible[1], visible[2], "src/drop.log"],
        None,
        json!({ "respect_gitignore": false }),
    )?;
    check_searched(
        session,
        tracker,
        &tree,
        "hit",
        "include_hidden=true include_pattern=*.txt",
        &hidden,
        None,
        json!({ "include_hidden": true, "include_pattern": "*.txt" }),
    )?;

    // 3. Multi-root directory + file deduplication.
    let other = work.join("other");
    stage_project(&other, &[], &[("config.py", b"hit hit\nskip\nhit\n")])?;
    let dup_file = tree.join("src").join("config.py");
    let roots = json!([path_str(&tree)?, path_str(&other)?, path_str(&dup_file)?]);
    for (option, expected_shown, expected_rows) in [
        (
            "count_only",
            "2",
            vec![
                "[1] \"src/config.py\" matches=1".to_owned(),
                "[2] \"config.py\" matches=2".to_owned(),
            ],
        ),
        (
            "locations_only",
            "3",
            vec![
                "[1] \"src/config.py\"".to_owned(),
                "1:1".to_owned(),
                "[2] \"config.py\"".to_owned(),
                "1:1".to_owned(),
                "3:1".to_owned(),
            ],
        ),
    ] {
        let mut args = json!({
            "paths": roots,
            "pattern": "hit",
            "mode": "literal",
            "include_pattern": "*.py",
        });
        if let Some(obj) = args.as_object_mut() {
            obj.insert(option.to_owned(), Value::Bool(true));
        }
        let text = session.call_tool_text("search", args)?;
        let label = format!("overlapping roots {option}");
        let parsed = (|| -> Result<Vec<String>, String> {
            let (status, rows) = expect_page(&text, "complete", "complete", false)?;
            if status.get("total_matches").map(String::as_str) != Some("3")
                || status.get("files_searched").map(String::as_str) != Some("2")
                || status.get("overlaps").map(String::as_str) != Some("1")
                || status.get("shown").map(String::as_str) != Some(expected_shown)
            {
                return Err(format!("unexpected overlap status {status:?}"));
            }
            Ok(rows)
        })();
        match parsed {
            Ok(actual) => tracker.check(&label, actual, expected_rows),
            Err(reason) => tracker.record_result(&label, Err(reason)),
        }
    }

    // 4. `search_content` rejects directory paths with JSON-RPC -32602 guiding callers to `search`.
    let dir_reject_reply = session.call_tool_raw(
        "search_content",
        json!({
            "absolute_file_path": path_str(&tree)?,
            "pattern": "hit",
        }),
    )?;
    let dir_reject_check = (|| -> Result<(), String> {
        let err = dir_reject_reply
            .get("error")
            .ok_or_else(|| format!("expected JSON-RPC error, got {dir_reject_reply}"))?;
        let code = err.get("code").and_then(Value::as_i64);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if code != Some(-32602) {
            return Err(format!("expected code -32602, got {code:?} ({err})"));
        }
        if !msg.contains("Path is a directory. Use search for directory searches") {
            return Err(format!("unexpected error message: {msg:?}"));
        }
        Ok(())
    })();
    tracker.record_result("search_content directory rejection", dir_reject_check);

    // 5. Directory pagination across 3 files (`find_files` newest_first clipping + `search` continuation loop).
    let paged = work.join("paged");
    stage_project(&paged, &["a.txt", "sub1/b.txt", "sub2/c.txt"], &[])?;
    set_mtime_secs(&paged.join("a.txt"), 1_600_000_100)?;
    set_mtime_secs(&paged.join("sub1/b.txt"), 1_600_000_200)?;
    set_mtime_secs(&paged.join("sub2/c.txt"), 1_600_000_300)?;

    // 5a. `find_files` clips at max_results=1 with retry=narrow_directory and preserves newest_first order across all 3.
    check_found(
        session,
        tracker,
        &paged,
        "*.txt",
        "max_results=1",
        &["sub2/c.txt", "sub1/b.txt", "a.txt"],
        json!({ "max_results": 1 }),
    )?;
    let ordered_find_text = session.call_tool_text(
        "find_files",
        json!({
            "absolute_dir_path": path_str(&paged)?,
            "pattern": "*.txt",
            "max_results": 3,
        }),
    )?;
    let ordered_find_check = (|| -> Result<Vec<String>, String> {
        let (status, rows) = expect_page(&ordered_find_text, "complete", "complete", false)?;
        if status.get("total_matches").map(String::as_str) != Some("3")
            || status.get("order").map(String::as_str) != Some("newest_first")
        {
            return Err(format!("unexpected status {status:?}"));
        }
        let mut rels = Vec::with_capacity(rows.len());
        for row in &rows {
            let full = parse_find_row(row, 4)?;
            rels.push(relative_slash_path(&paged, &full)?);
        }
        Ok(rels)
    })();
    match ordered_find_check {
        Ok(actual) => tracker.check(
            "paged find_files newest_first order",
            actual,
            vec![
                "sub2/c.txt".to_owned(),
                "sub1/b.txt".to_owned(),
                "a.txt".to_owned(),
            ],
        ),
        Err(reason) => tracker.record_result("paged find_files newest_first order", Err(reason)),
    }

    // 5b. Directory `search` with max_results=1 follows `continuation` across all 3 files with zero duplicates.
    let mut cursor: Option<String> = None;
    let mut delivered = Vec::new();
    let mut page_count = 0_usize;
    loop {
        page_count += 1;
        if page_count > 5 {
            tracker.record_result(
                "paged directory search continuation",
                Err("exceeded expected 3 continuation pages".into()),
            );
            break;
        }
        let mut args = json!({
            "paths": [path_str(&paged)?],
            "pattern": "hit",
            "mode": "literal",
            "max_results": 1,
        });
        if let (Some(token), Some(obj)) = (&cursor, args.as_object_mut()) {
            obj.insert("continuation".into(), Value::String(token.clone()));
        }
        let text = session.call_tool_text("search", args)?;
        let expected_scope = if page_count == 1 {
            "complete"
        } else {
            "suffix"
        };
        let expected_delivery = if page_count < 3 {
            "clipped"
        } else {
            "complete"
        };
        let step = (|| -> Result<Option<String>, String> {
            let (status, rows) = expect_page(&text, expected_scope, expected_delivery, true)?;
            if rows.len() != 2 {
                return Err(format!(
                    "expected 2 rows on page {page_count}, got {rows:?}"
                ));
            }
            let Some(quoted) = rows[0].strip_prefix("[1] ") else {
                return Err(format!("unexpected group header `{}`", rows[0]));
            };
            if rows[1] != "1:1 hit" {
                return Err(format!("unexpected hit line `{}`", rows[1]));
            }
            let rel: String = serde_json::from_str(quoted)
                .map_err(|e| format!("invalid group path `{quoted}`: {e}"))?;
            delivered.push(rel);
            Ok(status.get("continuation").cloned())
        })();
        match step {
            Ok(Some(next)) if page_count < 3 => cursor = Some(next),
            Ok(None) if page_count == 3 => {
                let unique: BTreeSet<String> = delivered.iter().cloned().collect();
                let expected: BTreeSet<String> = ["a.txt", "sub1/b.txt", "sub2/c.txt"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                tracker.check(
                    "paged directory search continuation",
                    (page_count, delivered.len(), unique),
                    (3, 3, expected),
                );
                break;
            }
            Ok(other) => {
                tracker.record_result(
                    "paged directory search continuation",
                    Err(format!(
                        "unexpected continuation state {other:?} on page {page_count}"
                    )),
                );
                break;
            }
            Err(reason) => {
                tracker.record_result("paged directory search continuation", Err(reason));
                break;
            }
        }
    }

    Ok(())
}

/// Smokepod gap 3: Unlisted/retired tool calls (`search_directory`, `unknown_tool`)
/// and post-error stdio transport health.
fn gap_undiscovered_and_unordered_protocol(
    session: &mut McpSession,
    work: &Path,
    tracker: &mut Tracker,
) -> Result<(), SmokeError> {
    // 1. Retired `search_directory` returns tool-level `isError=true` with migration instructions.
    let retired_reply = session.call_tool_raw(
        "search_directory",
        json!({
            "absolute_dir_path": path_str(work)?,
            "pattern": "hit",
        }),
    )?;
    let retired_check = (|| -> Result<(), String> {
        if let Some(err) = retired_reply.get("error") {
            return Err(format!("expected tool result, got JSON-RPC error {err}"));
        }
        let result = retired_reply
            .get("result")
            .ok_or_else(|| format!("missing result in {retired_reply}"))?;
        if result.get("isError").and_then(Value::as_bool) != Some(true) {
            return Err(format!("expected isError=true, got {result}"));
        }
        let text = extract_single_text_block("search_directory", result)
            .map_err(|e| e.message().to_owned())?;
        if !text.contains("Retired search tool")
            || !text.contains("Use search with absolute paths, pattern and mode")
        {
            return Err(format!("unexpected retired tool message: {text:?}"));
        }
        Ok(())
    })();
    tracker.record_result("retired search_directory migration", retired_check);

    // 2. Unlisted `unknown_tool` returns JSON-RPC -32601 (Method not found).
    let unknown_reply = session.call_tool_raw("unknown_tool", json!({}))?;
    let unknown_check = (|| -> Result<(), String> {
        let err = unknown_reply
            .get("error")
            .ok_or_else(|| format!("expected JSON-RPC error, got {unknown_reply}"))?;
        let code = err.get("code").and_then(Value::as_i64);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if code != Some(-32601) {
            return Err(format!("expected code -32601, got {code:?} ({err})"));
        }
        if !msg.contains("Unknown tool") {
            return Err(format!("unexpected unknown_tool error message: {msg:?}"));
        }
        Ok(())
    })();
    tracker.record_result("unknown_tool -32601 rejection", unknown_check);

    // 3. Raw `null` argument value (`fuzzy: null`) returns JSON-RPC -32602
    // (Smokepod's suite.json schema forbids JSON `null` inside declarative `arguments`).
    let sample_file = work.join("tree").join("main.txt");
    let null_arg_reply = session.call_tool_raw(
        "search_content",
        json!({
            "absolute_file_path": path_str(&sample_file)?,
            "pattern": "hit",
            "fuzzy": null,
        }),
    )?;
    let null_arg_check = (|| -> Result<(), String> {
        let err = null_arg_reply
            .get("error")
            .ok_or_else(|| format!("expected JSON-RPC error, got {null_arg_reply}"))?;
        let code = err.get("code").and_then(Value::as_i64);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if code != Some(-32602) {
            return Err(format!("expected code -32602, got {code:?} ({err})"));
        }
        if !msg.contains("Omit unused arguments instead of null") {
            return Err(format!("unexpected null-arg message: {msg:?}"));
        }
        Ok(())
    })();
    tracker.record_result("search_content fuzzy=null -32602 rejection", null_arg_check);

    // 4. Transport health check after tool and JSON-RPC error frames.
    let tree = work.join("tree");
    let recovery = session.call_tool_text(
        "list_directory",
        json!({
            "absolute_dir_path": path_str(&tree)?,
            "max_entries": 1,
        }),
    )?;
    let recovery_check = expect_page(&recovery, "incomplete", "complete", false).map(|_| ());
    tracker.record_result("post-error stdio transport recovery", recovery_check);
    Ok(())
}

fn run_directories(target: &Path) -> Result<(), SmokeError> {
    let abs_target = validate_target(target, cfg!(windows))?;
    let digest = sha256_hex(&abs_target)?;
    println!("v2 target SHA-256 {digest}");

    let tmp = TempDir::new()
        .map_err(|e| SmokeError::Execution(format!("cannot create workspace temp dir: {e}")))?;
    let work = clean_canonical_dir(tmp.path())?;
    let mut session = McpSession::spawn(&abs_target, &work)?;

    let info = session.rpc_ok(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "directory-check", "version": "1" },
        }),
    )?;
    if info.get("protocolVersion").and_then(Value::as_str) != Some("2025-11-25")
        || info
            .get("capabilities")
            .and_then(|c| c.get("tools"))
            .is_none()
        || info
            .get("serverInfo")
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str)
            != Some("largefile")
        || info
            .get("serverInfo")
            .and_then(|s| s.get("version"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .is_empty()
        || info
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .is_empty()
    {
        return Err(SmokeError::Mismatch(format!(
            "unexpected initialize response: {info}"
        )));
    }
    session.notify("notifications/initialized", json!({}))?;

    let mut tracker = Tracker::default();
    gap_tools_list_contract(&mut session, &mut tracker)?;
    gap_directory_workspaces(&mut session, &work, &mut tracker)?;
    gap_undiscovered_and_unordered_protocol(&mut session, &work, &mut tracker)?;
    session.finish()?;

    if !tracker.failures.is_empty() {
        return Err(SmokeError::Mismatch(format!(
            "{} directory checks failed",
            tracker.failures.len()
        )));
    }
    Ok(())
}

fn run() -> Result<i32, SmokeError> {
    let default_suite = default_suite_dir();
    match parse_args(env::args_os().skip(1), &default_suite)? {
        CliCommand::Help => {
            print_usage();
            Ok(0)
        }
        CliCommand::Check {
            target,
            smokepod,
            suite,
        } => run_check(&target, &smokepod, &suite),
        CliCommand::Directories { target } => {
            run_directories(&target)?;
            Ok(0)
        }
    }
}

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{}", err.message());
            err.exit_code()
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_direct_and_legacy_v2_cli_forms() {
        let suite = Path::new("/repo/smoke/v2");
        assert_eq!(
            parse_args(os_args(&["check", "bin/largefile-mcp"]), suite),
            Ok(CliCommand::Check {
                target: PathBuf::from("bin/largefile-mcp"),
                smokepod: PathBuf::from("smokepod"),
                suite: suite.to_path_buf(),
            })
        );
        assert_eq!(
            parse_args(
                os_args(&[
                    "check",
                    "v2",
                    "bin/largefile-mcp.exe",
                    "--smokepod",
                    "D:/tools/smokepod.exe",
                    "--suite=D:/tmp/suite",
                ]),
                suite,
            ),
            Ok(CliCommand::Check {
                target: PathBuf::from("bin/largefile-mcp.exe"),
                smokepod: PathBuf::from("D:/tools/smokepod.exe"),
                suite: PathBuf::from("D:/tmp/suite"),
            })
        );
        assert_eq!(
            parse_args(os_args(&["directories", "bin/largefile-mcp"]), suite),
            Ok(CliCommand::Directories {
                target: PathBuf::from("bin/largefile-mcp"),
            })
        );
        assert_eq!(
            parse_args(os_args(&["directories", "v2", "bin/largefile-mcp"]), suite),
            Ok(CliCommand::Directories {
                target: PathBuf::from("bin/largefile-mcp"),
            })
        );
        assert_eq!(
            parse_args(os_args(&["--help"]), suite),
            Ok(CliCommand::Help)
        );
        assert_eq!(
            parse_args(os_args(&["check", "-h"]), suite),
            Ok(CliCommand::Help)
        );
    }

    #[test]
    fn rejects_retired_v1_and_malformed_cli_invocations() {
        let suite = Path::new("/repo/smoke/v2");
        for invalid in [
            &[][..],
            &["v2", "bin/largefile-mcp"][..],
            &["check"][..],
            &["check", "v2"][..],
            &["check", "v1", "bin/largefile-mcp"][..],
            &["check", "bin/largefile-mcp", "--smokepod"][..],
            &["check", "--unknown", "bin/largefile-mcp"][..],
            &["directories"][..],
            &["directories", "v1", "bin/largefile-mcp"][..],
            &["directories", "--smokepod", "x", "bin/largefile-mcp"][..],
        ] {
            let err = parse_args(os_args(invalid), suite).unwrap_err();
            assert_eq!(err.exit_code(), 2, "case {invalid:?}");
        }
    }

    #[test]
    fn validates_smokepod_version_banner() {
        assert!(matches_smokepod_version(
            "smokepod version 1.4.0 (commit: e804a64, built: 2026-12-20T00:44:14Z)"
        ));
        assert!(matches_smokepod_version("smokepod version 1.4.0"));
        assert!(!matches_smokepod_version(
            "smokepod version dev (commit: unknown, built: unknown)"
        ));
        assert!(!matches_smokepod_version("smokepod version 1.3.0"));
    }

    #[test]
    fn strips_windows_verbatim_prefixes_cleanly() {
        let verbatim = concat!(r"\\?\", r"C:\example\work");
        assert_eq!(strip_windows_verbatim(verbatim), r"C:\example\work");
        assert_eq!(
            strip_windows_verbatim(r"\\?\UNC\server\share\dir"),
            r"\\server\share\dir"
        );
        assert_eq!(strip_windows_verbatim("/tmp/work"), "/tmp/work");
    }

    #[test]
    fn parses_status_headers_and_tool_rows() {
        let text = "scope=complete visited=2 shown=2 delivery=clipped retry=narrow_directory\n\"src\" type=dir child_count=3\n\"a b.txt\" type=file size_bytes=4";
        let (status, rows) = expect_page(text, "complete", "clipped", false).unwrap();
        assert_eq!(
            status.get("retry").map(String::as_str),
            Some("narrow_directory")
        );
        assert_eq!(
            parse_list_row(&rows[0]).unwrap(),
            ("src".into(), "dir".into(), 3)
        );
        assert_eq!(
            parse_list_row(&rows[1]).unwrap(),
            ("a b.txt".into(), "file".into(), 4)
        );

        let find_row =
            "\"/tmp/root/sub/item.txt\" size_bytes=4 modified_unix_ns=1600000000000000000";
        let path = parse_find_row(find_row, 4).unwrap();
        assert_eq!(
            relative_slash_path(Path::new("/tmp/root"), &path).unwrap(),
            "sub/item.txt"
        );

        assert!(parse_page("scope=complete scope=duplicate delivery=complete").is_err());
        assert!(
            expect_page(
                "scope=complete delivery=clipped continuation=abc",
                "complete",
                "clipped",
                false
            )
            .is_err()
        );
    }

    fn spawn_sleeping_child() -> Child {
        #[cfg(unix)]
        let mut cmd = {
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            cmd
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut cmd = Command::new("ping");
            cmd.args(["-n", "30", "127.0.0.1"]);
            cmd
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleeping child")
    }

    #[test]
    fn wait_with_deadline_handles_fast_exit_and_timeout() {
        let mut fast = Command::new(env::current_exe().expect("current test binary"))
            .arg("--help")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fast child");
        let status = wait_with_deadline(&mut fast, Instant::now() + Duration::from_secs(5))
            .expect("fast child should exit before deadline");
        assert!(status.success(), "expected exit 0, got {status}");

        let mut slow = spawn_sleeping_child();
        let started = Instant::now();
        let err = wait_with_deadline(&mut slow, started + Duration::from_millis(50))
            .expect_err("sleeping child should time out");
        assert!(matches!(err, WaitFailure::Timeout), "got {err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "wait_with_deadline took too long: {:?}",
            started.elapsed()
        );
        assert!(
            matches!(slow.try_wait(), Ok(Some(_))),
            "timed-out child should already be killed and reaped"
        );
    }
}
