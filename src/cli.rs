use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use encodify::base64::URL_SAFE_NO_PAD;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    config::Config,
    edit, navigation, outline,
    read::{self, Mode},
    search,
    server::Work,
    walk,
};

const VERSION: u32 = 1;
const COMMANDS: &[(&str, &str)] = &[
    (
        "info",
        "info [--file FILE [--expect-id ID] [--omissions [--continuation TOKEN]]] [--text]",
    ),
    (
        "read",
        "read PATH [--encoding NAME] [--offset N] [--limit N] [--mode lines|head|tail|semantic] [--pattern TEXT] [--fast] [--continuation TOKEN] [--text]",
    ),
    (
        "list",
        "list DIR [--max-depth N] [--max-entries N] [--include-hidden] [--respect-gitignore true|false] [--text]",
    ),
    (
        "find",
        "find DIR --pattern GLOB [--fuzzy] [--max-depth N] [--max-results N] [--include-hidden] [--respect-gitignore true|false] [--text]",
    ),
    (
        "search",
        "search (--literal PATTERN | --regex PATTERN) PATH... [--encoding NAME] [--case-sensitive] [--invert] [--include-pattern GLOB] [--context-lines N] [--max-results N] [--locations-only | --count-only] [--include-hidden] [--respect-gitignore true|false] [--continuation TOKEN] [--text]",
    ),
    (
        "overview",
        "overview PATH [--encoding NAME] [--changed-lines JSON] [--continuation TOKEN] [--text]",
    ),
    (
        "enclosing",
        "enclosing PATH --line N [--encoding NAME] [--depth N] [--context-lines N] [--continuation TOKEN] [--text]",
    ),
    (
        "edit",
        "edit PATH --changes FILE [--expected-hash HASH] [--apply] [--text] (--apply requires --expected-hash)",
    ),
    (
        "revert",
        "revert PATH --backup-id ID --apply --expected-hash HASH [--text]",
    ),
    (
        "lookup",
        "lookup (--root DIR --manifest FILE | --file FILE [--expect-id ID]) (--name NAME [--path PATH] | --path PATH --line N) [--continuation TOKEN] [--text]",
    ),
    (
        "index",
        "index --root DIR --manifest FILE --out DEST [--text]",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Json,
    Text,
}

#[derive(Debug)]
enum CliError {
    Operation(String),
    Usage(String),
    Budget(&'static str),
}

impl From<String> for CliError {
    fn from(reason: String) -> Self {
        Self::Operation(reason)
    }
}

impl From<&str> for CliError {
    fn from(reason: &str) -> Self {
        Self::Operation(reason.into())
    }
}

type PageResult = Result<Vec<u8>, CliError>;
const ROW_TOO_LARGE: CliError = CliError::Budget("metadata and a complete row do not fit");

#[derive(Serialize)]
struct Response<T> {
    response_version: u32,
    command: &'static str,
    result: T,
}

#[derive(Serialize)]
struct Failure<'a> {
    response_version: u32,
    command: &'static str,
    failure: FailureDetail<'a>,
}

#[derive(Serialize)]
struct FailureDetail<'a> {
    message: &'a str,
    scope: &'static str,
}

#[derive(Serialize)]
struct ExplicitEncodingInfo {
    legacy_decoder: &'static str,
    flag: &'static str,
    commands: Vec<&'static str>,
    search_scope: &'static str,
    manifest_field: &'static str,
    manifest_commands: Vec<&'static str>,
}

#[derive(Serialize)]
struct Info {
    package_version: &'static str,
    commands: Vec<&'static str>,
    readable_snapshot_formats: Vec<u32>,
    writable_snapshot_formats: Vec<u32>,
    extractor_compatibility: Option<&'static str>,
    compatible_extractors: Vec<&'static str>,
    extractor_policy: outline::Policy,
    explicit_encoding: ExplicitEncodingInfo,
}

#[derive(Serialize)]
struct ReadResult<'a> {
    #[serde(flatten)]
    facts: &'a read::ReadFacts,
    slice: &'static str,
    delivery: &'static str,
    start_line: Option<u64>,
    end_line: Option<u64>,
    next_byte: Option<u64>,
    continuation: Option<String>,
    text: &'a str,
}

enum Command {
    Info,
    Inspect(Saved, bool, Option<String>),
    Index {
        root: PathBuf,
        manifest: PathBuf,
        dest: PathBuf,
    },
    Read(read::Query),
    List(walk::List),
    Find(walk::Find),
    Search(search::Query),
    Navigate(navigation::Query),
    Edit {
        absolute_file_path: PathBuf,
        changes: PathBuf,
        preview: bool,
        expected_hash: Option<String>,
    },
    Revert(edit::Revert, String),
    Lookup(Lookup),
}

enum Invocation {
    Help(String),
    Version,
    Operation(Command, Format),
}

fn help(command: Option<&str>) -> String {
    if let Some(command) = command
        && let Some((_, usage)) = COMMANDS.iter().find(|(name, _)| *name == command)
    {
        return format!("Usage: largefile-mcp cli {usage}\n");
    }
    let mut text = "Usage: largefile-mcp [--help | --version | cli COMMAND [OPTIONS]]\nWithout arguments, start the MCP server.\nCommands:\n".to_owned();
    for (_, usage) in COMMANDS {
        text.push_str(&format!("  {usage}\n"));
    }
    text
}

fn native_cli_path(raw: OsString) -> Result<PathBuf, String> {
    if raw.is_empty() {
        return Err("Use a nonempty path".into());
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute()
        && (path.has_root()
            || matches!(
                path.components().next(),
                Some(std::path::Component::Prefix(_))
            ))
    {
        return Err("Use a relative or fully qualified absolute path".into());
    }
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Cannot resolve invocation directory: {e}"))?
            .join(path)
    };
    walk::validate(&path)?;
    Ok(path)
}

fn cli_path(raw: OsString) -> Result<String, String> {
    native_cli_path(raw)?
        .into_os_string()
        .into_string()
        .map_err(|_| "Path cannot be represented in UTF-8".into())
}

fn parse(args: Vec<OsString>) -> Result<Invocation, String> {
    if args.len() == 1 && args[0] == "--help" {
        return Ok(Invocation::Help(help(None)));
    }
    if args.len() == 1 && args[0] == "--version" {
        return Ok(Invocation::Version);
    }
    let mut args = args.into_iter();
    if args.next().as_deref() != Some(std::ffi::OsStr::new("cli")) {
        return Err("Use --help, --version or cli COMMAND".into());
    }
    let Some(command) = args.next() else {
        return Ok(Invocation::Help(help(None)));
    };
    if command == "--help" && args.len() == 0 {
        return Ok(Invocation::Help(help(None)));
    }
    let command = command.to_str().ok_or("Invalid command")?;
    if !COMMANDS.iter().any(|(name, _)| *name == command) {
        return Err(format!("Unknown command {command}"));
    }
    if args.len() == 1 && args.as_slice()[0] == "--help" {
        return Ok(Invocation::Help(help(Some(command))));
    }
    if matches!(command, "list" | "find" | "search") {
        return parse_discovery(command, args);
    }
    if matches!(command, "overview" | "enclosing") {
        return parse_navigation(command, args);
    }
    if matches!(command, "edit" | "revert") {
        return parse_mutation(command, args);
    }
    if command == "lookup" {
        return parse_lookup(args);
    }
    if matches!(command, "info" | "index") {
        return parse_snapshot(command, args);
    }
    let mut format = Format::Json;
    let mut path = None;
    let mut query = read::Query {
        absolute_file_path: String::new(),
        offset: 1,
        limit: 100,
        mode: Mode::Lines,
        pattern: None,
        fast: false,
        continuation: None,
        encoding: None,
    };
    let mut options = true;
    let mut seen = std::collections::HashSet::new();
    while let Some(arg) = args.next() {
        if options && arg == "--" && command == "read" {
            options = false;
            continue;
        }
        if options && arg.as_encoded_bytes().starts_with(b"-") {
            let option = arg.into_string().map_err(|_| "Invalid option")?;
            if !seen.insert(option.clone()) {
                return Err(format!("Duplicate option {option}"));
            }
            if option == "--text" {
                format = Format::Text;
                continue;
            }
            if command != "read" {
                return Err(format!("Unexpected option {option}"));
            }
            let mut value = || {
                args.next()
                    .ok_or_else(|| format!("Missing value for {option}"))?
                    .into_string()
                    .map_err(|_| format!("Invalid UTF-8 for {option}"))
            };
            match option.as_str() {
                "--offset" => {
                    query.offset = value()?.parse().map_err(|_| "Use a positive offset")?
                }
                "--limit" => query.limit = value()?.parse().map_err(|_| "Use a positive limit")?,
                "--mode" => query.mode = Mode::try_from(value()?)?,
                "--pattern" => query.pattern = Some(value()?),
                "--continuation" => query.continuation = Some(value()?),
                "--encoding" => {
                    query.encoding = Some(crate::file::DeclaredEncoding::parse(&value()?)?)
                }
                "--fast" => query.fast = true,
                _ => return Err(format!("Unexpected option {option}")),
            }
        } else if command == "read" && path.is_none() {
            path = Some(arg);
        } else {
            return Err("Unexpected operand".into());
        }
    }
    query.absolute_file_path = cli_path(path.ok_or("Missing PATH")?)?;
    query.validate()?;
    let operation = Command::Read(query);
    Ok(Invocation::Operation(operation, format))
}

struct Saved {
    file: PathBuf,
    expected: Option<String>,
}

enum LookupSource {
    Live { root: PathBuf, manifest: PathBuf },
    Saved(Saved),
}

struct Lookup {
    source: LookupSource,
    query: outline::Query,
    continuation: Option<String>,
}

fn parse_lookup(mut args: std::vec::IntoIter<OsString>) -> Result<Invocation, String> {
    let (mut root, mut manifest, mut name, mut path, mut line, mut continuation) =
        (None, None, None, None, None, None);
    let mut format = Format::Json;
    let (mut file, mut expected) = (None, None);
    let mut seen = std::collections::HashSet::new();
    while let Some(arg) = args.next() {
        let option = arg.into_string().map_err(|_| "Invalid option")?;
        if !seen.insert(option.clone()) {
            return Err(format!("Duplicate option {option}"));
        }
        if option == "--text" {
            format = Format::Text;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {option}"))?;
        match option.as_str() {
            "--root" => root = Some(native_cli_path(value)?),
            "--manifest" => manifest = Some(native_cli_path(value)?),
            "--file" => file = Some(native_cli_path(value)?),
            _ => {
                let value = value
                    .into_string()
                    .map_err(|_| format!("Invalid UTF-8 for {option}"))?;
                match option.as_str() {
                    "--name" if !value.is_empty() => name = Some(value),
                    "--path" => path = Some(value),
                    "--expect-id" => expected = Some(value),
                    "--line" => {
                        line = Some(
                            value
                                .parse::<u64>()
                                .ok()
                                .filter(|n| *n > 0)
                                .ok_or("Use a positive line")?,
                        )
                    }
                    "--continuation" => continuation = Some(value),
                    _ => return Err(format!("Invalid option or value for {option}")),
                }
            }
        }
    }
    let query = match (name, path, line) {
        (Some(name), path, None) => outline::Query::Name { name, path },
        (None, Some(path), Some(line)) => outline::Query::Line { path, line },
        _ => return Err("Choose --name NAME [--path PATH] or --path PATH --line N".into()),
    };
    let source = match (root, manifest, file, expected) {
        (Some(root), Some(manifest), None, None) => {
            if let Some(path) = query.path() {
                outline::PathConvention::native().validate(path)?;
            }
            LookupSource::Live { root, manifest }
        }
        (None, None, Some(file), expected) => {
            // Both producers require POSIX key syntax. Windows adds restrictions.
            if let Some(path) = query.path() {
                outline::PathConvention::Posix.validate(path)?;
            }
            LookupSource::Saved(Saved { file, expected })
        }
        _ => {
            return Err("Choose --root DIR --manifest FILE or --file FILE [--expect-id ID]".into());
        }
    };
    let lookup = Lookup {
        source,
        query,
        continuation,
    };
    Ok(Invocation::Operation(Command::Lookup(lookup), format))
}

fn parse_snapshot(
    command: &str,
    mut args: std::vec::IntoIter<OsString>,
) -> Result<Invocation, String> {
    let (mut root, mut manifest, mut dest, mut file, mut expected, mut continuation) =
        (None, None, None, None, None, None);
    let mut omissions = false;
    let mut format = Format::Json;
    let mut seen = std::collections::HashSet::new();
    while let Some(arg) = args.next() {
        let option = arg.into_string().map_err(|_| "Invalid option")?;
        if !seen.insert(option.clone()) {
            return Err(format!("Duplicate option {option}"));
        }
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("Missing value for {option}"))
        };
        match option.as_str() {
            "--text" => format = Format::Text,
            "--root" if command == "index" => root = Some(native_cli_path(value()?)?),
            "--manifest" if command == "index" => manifest = Some(native_cli_path(value()?)?),
            "--out" if command == "index" => dest = Some(native_cli_path(value()?)?),
            "--file" if command == "info" => file = Some(native_cli_path(value()?)?),
            "--expect-id" if command == "info" => {
                expected = Some(value()?.into_string().map_err(|_| "Invalid expected ID")?)
            }
            "--omissions" if command == "info" => omissions = true,
            "--continuation" if command == "info" => {
                continuation = Some(value()?.into_string().map_err(|_| "Invalid continuation")?)
            }
            _ => return Err(format!("Unexpected option {option}")),
        }
    }
    let operation = if command == "index" {
        Command::Index {
            root: root.ok_or("Supply --root DIR")?,
            manifest: manifest.ok_or("Supply --manifest FILE")?,
            dest: dest.ok_or("Supply --out DEST")?,
        }
    } else if let Some(file) = file {
        if continuation.is_some() && !omissions {
            return Err("--continuation requires --omissions".into());
        }
        Command::Inspect(Saved { file, expected }, omissions, continuation)
    } else if expected.is_none() && continuation.is_none() && !omissions {
        Command::Info
    } else {
        return Err("Supply --file FILE".into());
    };
    Ok(Invocation::Operation(operation, format))
}

fn parse_mutation(
    command: &str,
    mut args: std::vec::IntoIter<OsString>,
) -> Result<Invocation, String> {
    let (mut path, mut changes, mut backup_id, mut expected_hash) = (None, None, None, None);
    let mut apply = false;
    let mut format = Format::Json;
    let mut options = true;
    let mut seen = std::collections::HashSet::new();
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if !options || !arg.as_encoded_bytes().starts_with(b"-") {
            if path.is_some() {
                return Err("Supply exactly one PATH".into());
            }
            path = Some(PathBuf::from(cli_path(arg)?));
            continue;
        }
        let option = arg.into_string().map_err(|_| "Invalid option")?;
        if !seen.insert(option.clone()) {
            return Err(format!("Duplicate option {option}"));
        }
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("Missing value for {option}"))
        };
        match option.as_str() {
            "--text" => format = Format::Text,
            "--apply" => apply = true,
            "--changes" if command == "edit" => changes = Some(native_cli_path(value()?)?),
            "--backup-id" if command == "revert" => {
                backup_id = Some(value()?.into_string().map_err(|_| "Invalid backup ID")?);
            }
            "--expected-hash" => {
                let hash = value()?
                    .into_string()
                    .map_err(|_| "Invalid expected hash")?;
                if hash.len() != 64
                    || !hash
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                {
                    return Err("Use a 64-character lowercase hex --expected-hash".into());
                }
                expected_hash = Some(hash);
            }
            _ => return Err(format!("Unexpected option {option}")),
        }
    }
    let absolute_file_path = path.ok_or("Missing PATH")?;
    if apply && expected_hash.is_none() {
        return Err("--apply requires --expected-hash".into());
    }
    let operation = if command == "edit" {
        Command::Edit {
            absolute_file_path,
            changes: changes.ok_or("Supply --changes FILE")?,
            preview: !apply,
            expected_hash,
        }
    } else {
        if !apply {
            return Err("Revert requires --apply and --expected-hash".into());
        }
        let backup_id = backup_id
            .filter(|id| !id.is_empty())
            .ok_or("Revert requires --backup-id ID")?;
        Command::Revert(
            edit::Revert {
                absolute_file_path,
                backup_id: Some(backup_id),
            },
            expected_hash.ok_or("Revert requires --expected-hash")?,
        )
    };
    Ok(Invocation::Operation(operation, format))
}

fn parse_navigation(
    command: &str,
    mut args: std::vec::IntoIter<OsString>,
) -> Result<Invocation, String> {
    let mut path = None;
    let mut format = Format::Json;
    let mut options = true;
    let mut seen = std::collections::HashSet::new();
    let mut changed_lines = Vec::new();
    let (mut line, mut depth, mut context_lines, mut continuation, mut encoding) =
        (None, None, None, None, None);
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if !options || !arg.as_encoded_bytes().starts_with(b"-") {
            if path.is_some() {
                return Err("Supply exactly one PATH".into());
            }
            path = Some(cli_path(arg)?);
            continue;
        }
        let option = arg.into_string().map_err(|_| "Invalid option")?;
        if !seen.insert(option.clone()) {
            return Err(format!("Duplicate option {option}"));
        }
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("Missing value for {option}"))?
                .into_string()
                .map_err(|_| format!("Invalid UTF-8 for {option}"))
        };
        match option.as_str() {
            "--text" => format = Format::Text,
            "--continuation" => continuation = Some(value()?),
            "--encoding" => encoding = Some(crate::file::DeclaredEncoding::parse(&value()?)?),
            "--changed-lines" if command == "overview" => {
                changed_lines = serde_json::from_str(&value()?).map_err(|e| e.to_string())?;
            }
            "--line" | "--depth" | "--context-lines" if command == "enclosing" => {
                let number = value()?
                    .parse::<u64>()
                    .map_err(|_| "Use a positive line, depth or context-lines")?;
                match option.as_str() {
                    "--line" => line = Some(number),
                    "--depth" => depth = Some(number),
                    _ => context_lines = Some(number),
                }
            }
            _ => return Err(format!("Unexpected option {option}")),
        }
    }
    let absolute_file_path = path.ok_or("Missing PATH")?;
    let query = if command == "overview" {
        let query = navigation::Overview {
            absolute_file_path,
            changed_lines,
            continuation,
            encoding,
        };
        query.validate()?;
        navigation::Query::Overview(query)
    } else {
        let query = navigation::Enclosing {
            absolute_file_path,
            line: line.ok_or("Supply --line N")?,
            depth,
            context_lines,
            continuation,
            encoding,
        };
        query.validate()?;
        navigation::Query::Enclosing(query)
    };
    Ok(Invocation::Operation(Command::Navigate(query), format))
}

fn parse_discovery(
    command: &str,
    mut args: std::vec::IntoIter<OsString>,
) -> Result<Invocation, String> {
    use serde_json::{Map, Value, json};
    let mut fields = Map::new();
    let mut paths = Vec::new();
    let mut format = Format::Json;
    let mut options = true;
    let mut seen = std::collections::HashSet::new();
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if !options || !arg.as_encoded_bytes().starts_with(b"-") {
            paths.push(cli_path(arg)?);
            continue;
        }
        let option = arg.into_string().map_err(|_| "Invalid option")?;
        if !seen.insert(option.clone()) {
            return Err(format!("Duplicate option {option}"));
        }
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("Missing value for {option}"))?
                .into_string()
                .map_err(|_| format!("Invalid UTF-8 for {option}"))
        };
        let field = match option.as_str() {
            "--text" => {
                format = Format::Text;
                continue;
            }
            "--encoding" if command == "search" => json!(value()?),
            "--include-hidden" => json!(true),
            "--respect-gitignore" => match value()?.as_str() {
                "true" => json!(true),
                "false" => json!(false),
                _ => return Err("Use true or false for --respect-gitignore".into()),
            },
            "--fuzzy" if command == "find" => json!(true),
            "--case-sensitive" | "--invert" | "--locations-only" | "--count-only"
                if command == "search" =>
            {
                json!(true)
            }
            "--pattern" if command == "find" => json!(value()?),
            "--include-pattern" | "--continuation" if command == "search" => json!(value()?),
            "--literal" | "--regex" if command == "search" => {
                if fields.contains_key("mode") {
                    return Err("Choose one search mode".into());
                }
                fields.insert("mode".into(), json!(&option[2..]));
                fields.insert("pattern".into(), json!(value()?));
                continue;
            }
            "--max-depth" if command != "search" => json!(
                value()?
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("Use a positive depth")?
            ),
            "--max-entries" if command == "list" => json!(
                value()?
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=1000).contains(n))
                    .ok_or("Use 1 to 1000 entries")?
            ),
            "--max-results" if command != "list" => json!(
                value()?
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=500).contains(n))
                    .ok_or("Use 1 to 500 results")?
            ),
            "--context-lines" if command == "search" => json!(
                value()?
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= 50)
                    .ok_or("Use 0 to 50 context lines")?
            ),
            _ => return Err(format!("Unexpected option {option}")),
        };
        fields.insert(option[2..].replace('-', "_"), field);
    }
    let operation = if command == "search" {
        if paths.is_empty()
            || !fields.contains_key("mode")
            || fields["pattern"]
                .as_str()
                .is_none_or(|p| p.is_empty() || p.chars().count() > 8192)
        {
            return Err(
                "Supply paths and one nonempty search pattern of at most 8192 characters".into(),
            );
        }
        if fields.contains_key("locations_only") && fields.contains_key("count_only") {
            return Err("Choose one output mode".into());
        }
        if fields.contains_key("encoding") && paths.len() != 1 {
            return Err("Use --encoding with a single file path".into());
        }
        fields.insert("paths".into(), json!(paths));
        let query: search::Query =
            serde_json::from_value(Value::Object(fields)).map_err(|e| e.to_string())?;
        Command::Search(query)
    } else {
        if paths.len() != 1 {
            return Err("Supply exactly one directory".into());
        }
        fields.insert("absolute_dir_path".into(), json!(paths[0]));
        if command == "list" {
            Command::List(serde_json::from_value(Value::Object(fields)).map_err(|e| e.to_string())?)
        } else {
            if fields
                .get("pattern")
                .and_then(Value::as_str)
                .is_none_or(|p| {
                    p.is_empty()
                        || p.chars().count()
                            > if fields.contains_key("fuzzy") {
                                512
                            } else {
                                8192
                            }
                })
            {
                return Err(
                    "Supply a nonempty glob (up to 512 characters with --fuzzy, otherwise 8192)"
                        .into(),
                );
            }
            Command::Find(serde_json::from_value(Value::Object(fields)).map_err(|e| e.to_string())?)
        }
    };
    Ok(Invocation::Operation(operation, format))
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut bytes =
        serde_json::to_vec(value).map_err(|e| format!("Cannot encode response: {e}"))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn report(message: &str) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

#[cfg(windows)]
fn stdout_available() -> bool {
    use std::os::windows::io::{AsRawHandle, RawHandle};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileType(handle: RawHandle) -> u32;
    }
    // Rust's stdout silently accepts writes to a detached console.
    let stdout = io::stdout();
    let handle = stdout.as_raw_handle();
    if handle.is_null() {
        return false;
    }
    // SAFETY: GetFileType queries the borrowed handle without taking ownership.
    // A zero type is valid when the call sets no error.
    unsafe { GetFileType(handle) != 0 || io::Error::last_os_error().raw_os_error() == Some(0) }
}

fn deliver(bytes: &[u8], budget: usize) -> Result<(), String> {
    if bytes.len() > budget {
        return Err("Raise output budget: response does not fit".into());
    }
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(bytes)
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("Cannot deliver response: {e}"))
}

fn delivery_status(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(reason) => {
            report(&reason);
            1
        }
    }
}

fn info(format: Format, config: &Config) -> Result<Vec<u8>, String> {
    let result = Info {
        package_version: env!("CARGO_PKG_VERSION"),
        commands: COMMANDS.iter().map(|(name, _)| *name).collect(),
        readable_snapshot_formats: vec![outline::snapshot::FORMAT],
        writable_snapshot_formats: vec![outline::snapshot::FORMAT],
        extractor_compatibility: Some(outline::COMPATIBILITY),
        compatible_extractors: vec![outline::COMPATIBILITY],
        extractor_policy: outline::Policy::from_config(config),
        explicit_encoding: ExplicitEncodingInfo {
            legacy_decoder: "encoding_rs",
            flag: "--encoding",
            commands: vec!["read", "overview", "enclosing", "search"],
            search_scope: "single_file",
            manifest_field: "encodings",
            manifest_commands: vec!["lookup", "index"],
        },
    };
    if format == Format::Text {
        let policy =
            serde_json::to_string(&result.extractor_policy).map_err(|error| error.to_string())?;
        let explicit_encoding =
            serde_json::to_string(&result.explicit_encoding).map_err(|error| error.to_string())?;
        Ok(format!("largefile-mcp {}\nresponse_version={} commands={} readable_snapshot_formats=[{}] writable_snapshot_formats=[{}] compatible_extractors=[\"{}\"] extractor_compatibility={} extractor_policy={} explicit_encoding={}\n", result.package_version, VERSION, result.commands.join(","), outline::snapshot::FORMAT, outline::snapshot::FORMAT, outline::COMPATIBILITY, outline::COMPATIBILITY, policy, explicit_encoding).into_bytes())
    } else {
        encode(&Response {
            response_version: VERSION,
            command: "info",
            result,
        })
    }
}

fn failure(command: &'static str, error: CliError, format: Format, budget: usize) -> i32 {
    let reason = match &error {
        CliError::Usage(reason) => {
            report(reason);
            return 2;
        }
        CliError::Budget(reason) => {
            report(&format!("Raise output budget: {reason}"));
            return 1;
        }
        CliError::Operation(reason) => reason.as_str(),
    };
    let scope = if reason == read::NO_MATCH {
        "complete"
    } else {
        "incomplete"
    };
    report(reason);
    let record =
        if format == Format::Text {
            Ok(format!(
                "response_version={VERSION} command={command} scope={scope} failed\n{reason}\n"
            )
            .into_bytes())
        } else {
            encode(&Failure {
                response_version: VERSION,
                command,
                failure: FailureDetail {
                    scope,
                    message: reason,
                },
            })
        };
    if let Err(error) = record.and_then(|bytes| deliver(&bytes, budget)) {
        report(&error);
    }
    1
}

fn read_page(
    command: &'static str,
    page: &read::Page,
    format: Format,
    budget: usize,
) -> PageResult {
    let facts = page.facts.as_ref().ok_or("Missing read metadata")?;
    let render = |shown: usize| -> Result<Vec<u8>, String> {
        let complete = shown == page.text.len();
        let (start_line, end_line) = page
            .delivered_lines(shown)
            .map_or((None, None), |(a, b)| (Some(a), Some(b)));
        let result = ReadResult {
            facts,
            slice: if complete { "complete" } else { "incomplete" },
            delivery: if complete { "complete" } else { "clipped" },
            start_line,
            end_line,
            next_byte: (!complete).then(|| page.next_byte(shown)),
            continuation: (!complete).then(|| page.continuation(shown)),
            text: &page.text[..shown],
        };
        if format == Format::Text {
            let meta = serde_json::to_value(&result).map_err(|e| e.to_string())?;
            let fields = meta
                .as_object()
                .ok_or("Missing read metadata")?
                .iter()
                .filter(|(key, value)| *key != "text" && !value.is_null())
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(" ");
            Ok(format!(
                "response_version={VERSION} command={command} {fields}\n{}\n",
                result.text
            )
            .into_bytes())
        } else {
            encode(&Response {
                response_version: VERSION,
                command,
                result,
            })
        }
    };
    if page.text.len() <= budget {
        let full = render(page.text.len())?;
        if full.len() <= budget {
            return Ok(full);
        }
    }
    let (mut lo, mut hi) = (0, budget.min(page.text.len().saturating_sub(1)));
    let mut best = None;
    while lo < hi {
        let probe = lo + (hi - lo).div_ceil(2);
        let mut mid = probe;
        while !page.text.is_char_boundary(mid) {
            mid += 1;
        }
        if mid <= hi {
            let bytes = render(mid)?;
            if bytes.len() <= budget {
                lo = mid;
                best = Some(bytes);
                continue;
            }
        }
        hi = probe - 1;
    }
    best.ok_or(CliError::Budget(
        "read metadata and forward progress do not fit",
    ))
}

struct RowBudget(usize);

impl Write for RowBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.0.min(bytes.len());
        self.0 -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn overview_page(page: &navigation::OverviewPage, format: Format, budget: usize) -> PageResult {
    let remaining = &page.rows[page.start..];
    // Nested names can overlap in source. Count whole JSON rows without copying
    // them, then let fit_rows account for the envelope and continuation.
    let mut available = RowBudget(budget);
    let mut count = 0;
    for row in remaining {
        if let Err(error) = serde_json::to_writer(&mut available, row) {
            if error.io_error_kind() == Some(io::ErrorKind::WriteZero) {
                break;
            }
            return Err(format!("Cannot encode response: {error}").into());
        }
        count += 1;
    }
    if count == 0 && !remaining.is_empty() {
        return Err(ROW_TOO_LARGE);
    }
    fit_rows(count, budget, None, |n| {
        let mut metadata = serde_json::to_value(&page.facts).map_err(|e| e.to_string())?;
        let clipped = n < remaining.len();
        metadata["shown"] = serde_json::json!(n);
        metadata["delivery"] = serde_json::json!(if clipped { "clipped" } else { "complete" });
        metadata["slice"] = serde_json::json!(if clipped { "incomplete" } else { "complete" });
        metadata["continuation"] =
            serde_json::json!(clipped.then(|| page.continuation(page.start + n)));
        render_rows("overview", metadata, &remaining[..n], format)
    })
}

fn render_rows(
    command: &'static str,
    metadata: serde_json::Value,
    rows: &[impl Serialize],
    format: Format,
) -> Result<Vec<u8>, String> {
    if format == Format::Json {
        #[derive(Serialize)]
        struct RowsResult<'a, T> {
            #[serde(flatten)]
            metadata: serde_json::Value,
            rows: &'a [T],
        }
        return encode(&Response {
            response_version: VERSION,
            command,
            result: RowsResult { metadata, rows },
        });
    }
    let fields = metadata
        .as_object()
        .ok_or("Missing metadata")?
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut text = format!("response_version={VERSION} command={command} {fields}\n").into_bytes();
    for row in rows {
        text.extend(encode(row)?);
    }
    Ok(text)
}

const LOOKUP_STALE: &str = "Invalid or stale continuation. Restart without continuation";

fn outline_cursor(token: Option<&str>) -> Result<Option<(usize, String)>, String> {
    Ok(token
        .map(|token| {
            if token.len() > 160 {
                return Err(LOOKUP_STALE);
            }
            let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| LOOKUP_STALE)?;
            serde_json::from_slice(&bytes).map_err(|_| LOOKUP_STALE)
        })
        .transpose()?)
}

fn outline_metadata(summary: &outline::Summary, saved: bool) -> Result<serde_json::Value, String> {
    let mut metadata = serde_json::to_value(summary).map_err(|error| error.to_string())?;
    metadata["scope"] = serde_json::json!(summary.scope());
    if saved {
        metadata["snapshot_format"] = serde_json::json!(outline::snapshot::FORMAT);
    }
    Ok(metadata)
}

fn outline_receipt(
    command: &'static str,
    summary: &outline::Summary,
    format: Format,
    budget: usize,
) -> PageResult {
    let metadata = outline_metadata(summary, true)?;
    let bytes = if format == Format::Json {
        encode(&Response {
            response_version: VERSION,
            command,
            result: metadata,
        })?
    } else {
        render_rows(command, metadata, &[] as &[serde_json::Value], format)?
    };
    if bytes.len() > budget {
        return Err(CliError::Budget("snapshot receipt does not fit"));
    }
    Ok(bytes)
}

struct OutlinePage {
    cursor: Option<(usize, String)>,
    remaining: usize,
    budget: usize,
    rows: Vec<serde_json::Value>,
    total: usize,
}

impl OutlinePage {
    fn new(token: Option<&str>, budget: usize) -> Result<Self, String> {
        Ok(Self {
            cursor: outline_cursor(token)?,
            remaining: budget,
            budget,
            rows: Vec::new(),
            total: 0,
        })
    }

    fn start(&self) -> usize {
        self.cursor.as_ref().map_or(0, |cursor| cursor.0)
    }

    fn add(&mut self, row: &impl Serialize) -> Result<(), String> {
        let position = self.total;
        self.total += 1;
        if position < self.start() || self.remaining == 0 {
            return Ok(());
        }
        let encoded = encode(row)?;
        if encoded.len() > self.remaining {
            self.remaining = 0;
        } else {
            self.remaining -= encoded.len();
            self.rows
                .push(serde_json::from_slice(&encoded).map_err(|error| error.to_string())?);
        }
        Ok(())
    }

    fn finish(
        self,
        command: &'static str,
        operation: &str,
        format: Format,
        summary: &outline::Summary,
        query: &impl Serialize,
        metadata: serde_json::Value,
    ) -> PageResult {
        let domain = if format == Format::Json {
            "json"
        } else {
            "text"
        };
        let binding = Sha256::new().chain_update(
            serde_json::to_vec(&(operation, VERSION, domain, query, &summary.snapshot_id))
                .map_err(|error| error.to_string())?,
        );
        let tag = |next: usize| {
            URL_SAFE_NO_PAD.encode(
                binding
                    .clone()
                    .chain_update((next as u64).to_le_bytes())
                    .finalize(),
            )
        };
        if let Some((next, actual_tag)) = &self.cursor
            && (*next == 0 || *next >= self.total || *actual_tag != tag(*next))
        {
            return Err(LOOKUP_STALE.into());
        }
        let start = self.start();
        if self.total > start && self.rows.is_empty() {
            return Err(ROW_TOO_LARGE);
        }
        fit_rows(self.rows.len(), self.budget, None, |n| {
            let mut metadata = metadata.clone();
            let next = start + n;
            let clipped = next < self.total;
            metadata["shown"] = serde_json::json!(n);
            metadata["delivery"] = serde_json::json!(if clipped { "clipped" } else { "complete" });
            metadata["continuation"] = serde_json::json!(
                clipped.then(|| URL_SAFE_NO_PAD.encode(format!("[{next},\"{}\"]", tag(next))))
            );
            render_rows(command, metadata, &self.rows[..n], format)
        })
    }
}

fn lookup_page(lookup: Lookup, format: Format, config: &Config) -> PageResult {
    let mut page = OutlinePage::new(lookup.continuation.as_deref(), config.output_bytes)?;
    let mut path_state = lookup.query.path().map(|_| "out_of_set");
    let mut omission = None;
    let mut path_identity = serde_json::Value::Null;
    let mut inferred = false;
    let consume = |member: &outline::Member| {
        if lookup.query.path().is_none_or(|path| path == member.path)
            && member
                .identity
                .as_ref()
                .is_some_and(|id| id.encoding_warning.is_some())
        {
            inferred = true;
        }
        if lookup.query.path() == Some(member.path.as_str()) {
            omission = member.omission;
            path_identity =
                serde_json::to_value(&member.identity).map_err(|error| error.to_string())?;
            path_state = Some(if omission.is_some() {
                "omitted"
            } else {
                "parsed"
            });
        }
        lookup.query.select(member, |row| page.add(&row))
    };
    let (summary, saved, operation) = match &lookup.source {
        LookupSource::Live { root, manifest } => {
            let manifest = outline::Manifest::read(manifest)?;
            (
                outline::prepare(root, manifest, config, consume)?,
                false,
                "live-lookup",
            )
        }
        LookupSource::Saved(saved) => {
            let summary =
                outline::snapshot::inspect(&saved.file, saved.expected.as_deref(), consume)?;
            if let Some(path) = lookup.query.path() {
                summary
                    .policy
                    .path_convention
                    .validate(path)
                    .map_err(CliError::Usage)?;
            }
            (summary, true, "saved-lookup-2")
        }
    };
    let total = page.total;
    let mut metadata = outline_metadata(&summary, saved)?;
    metadata["observed_matches"] = serde_json::json!(total);
    if inferred {
        metadata["scope"] = serde_json::json!("incomplete");
        metadata["encoding_warning"] = serde_json::json!("inferred-read-only");
    }
    metadata["total_matches"] =
        serde_json::json!((summary.omitted == 0 && !inferred).then_some(total));
    metadata["path"] = serde_json::json!(lookup.query.path());
    metadata["path_status"] = serde_json::json!(path_state);
    metadata["path_omission"] = serde_json::json!(omission);
    metadata["path_identity"] = path_identity;
    metadata["match_status"] = serde_json::json!(if total > 0 {
        "matched"
    } else if matches!(path_state, Some("omitted" | "out_of_set")) {
        "unavailable"
    } else if inferred || path_state.is_none() && summary.omitted != 0 {
        "unknown"
    } else {
        "no_match"
    });
    page.finish(
        "lookup",
        operation,
        format,
        &summary,
        &lookup.query,
        metadata,
    )
}

fn inspect_page(
    saved: Saved,
    omissions: bool,
    continuation: Option<String>,
    format: Format,
    budget: usize,
) -> PageResult {
    let mut page = OutlinePage::new(continuation.as_deref(), budget)?;
    let summary = outline::snapshot::inspect(&saved.file, saved.expected.as_deref(), |member| {
        if omissions && let Some(reason) = member.omission {
            page.add(&serde_json::json!({"path": member.path, "reason": reason}))?;
        }
        Ok(())
    })?;
    if !omissions {
        return outline_receipt("info", &summary, format, budget);
    }
    let metadata = outline_metadata(&summary, true)?;
    page.finish(
        "info",
        "saved-omissions-2",
        format,
        &summary,
        &omissions,
        metadata,
    )
}

fn fit_rows(
    count: usize,
    budget: usize,
    recovery_boundary: Option<usize>,
    render: impl Fn(usize) -> Result<Vec<u8>, String>,
) -> PageResult {
    let full = render(count)?;
    if full.len() <= budget {
        return Ok(full);
    }
    let (mut lo, mut hi) = (0, count.saturating_sub(1));
    let mut best = None;
    // The continuation can disappear when the first undelivered row becomes provisional.
    // Probe that boundary before searching within either monotonic range.
    if let Some(n) = recovery_boundary.filter(|&n| n > 0 && n < count) {
        let bytes = render(n)?;
        if bytes.len() <= budget {
            lo = n;
            best = Some(bytes);
        } else {
            hi = n - 1;
        }
    }
    while lo < hi {
        let n = lo + (hi - lo).div_ceil(2);
        let bytes = render(n)?;
        if bytes.len() <= budget {
            lo = n;
            best = Some(bytes);
        } else {
            hi = n - 1;
        }
    }
    best.ok_or(ROW_TOO_LARGE)
}

fn walk_page(
    command: &'static str,
    page: &walk::Page,
    format: Format,
    budget: usize,
) -> PageResult {
    let report = serde_json::to_value(&page.report).map_err(|e| e.to_string())?;
    fit_rows(page.rows.len(), budget, None, |n| {
        let clipped = page.clipped || n < page.rows.len();
        render_rows(
            command,
            serde_json::json!({
                "scope": page.scope,
                "report": report,
                "reason": if !report["unchecked"].is_null() { Some(if page.listing { "entry_limit" } else { "file_limit" }) } else { None },
                "total_matches": if page.scope == "complete" { page.matches } else { None },
                "observed_matches": if page.scope == "incomplete" { page.matches } else { None },
                "order": page.order,
                "shown": n,
                "delivery": if clipped { "clipped" } else { "complete" },
                "retry": (clipped || page.scope == "incomplete").then_some("narrow_directory"),
            }),
            &page.rows[..n],
            format,
        )
    })
}

fn search_page(page: &search::Page, format: Format, budget: usize) -> PageResult {
    let report = serde_json::to_value(&page.report).map_err(|e| e.to_string())?;
    let incomplete = serde_json::to_value(&page.incomplete).map_err(|e| e.to_string())?;
    let render = |n, compact| {
        let (delivery, continuation, omitted_line) = page.delivery(n, compact);
        let rows = page
            .facts(n)
            .map(|facts| {
                let mut value = serde_json::to_value(facts).map_err(|e| e.to_string())?;
                if compact && let Some(fields) = value.as_object_mut() {
                    fields.remove("snippet");
                    fields.remove("context");
                }
                Ok(value)
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut metadata = serde_json::json!({
            "scope": page.scope,
            "total_matches": (page.scope == "complete").then_some(page.observed),
            "observed_matches": (page.scope != "complete").then_some(page.observed),
            "files_searched": page.files,
            "report": report,
            "incomplete": incomplete,
            "shown": n,
            "delivery": delivery,
            "continuation": continuation,
            "omitted_line": omitted_line,
            "snippets": compact.then_some("omitted"),
            "follow_up": compact.then_some("read"),
            "tree": "live",
        });
        if let Some(codec) = page.codec {
            metadata["encoding"] = serde_json::json!(codec.codec.name());
            metadata["encoding_source"] = serde_json::json!(codec.source);
            metadata["encoding_warning"] = serde_json::json!(codec.warning());
        }
        render_rows("search", metadata, &rows, format)
    };
    fit_rows(page.len(), budget, page.first_provisional(), |n| {
        render(n, false)
    })
    .or_else(|error| {
        if matches!(error, CliError::Budget(_)) && page.has_snippets() {
            fit_rows(1, budget, None, |n| render(n, true))
        } else {
            Err(error)
        }
    })
}

fn run_discovery(
    query: walk::Query,
    command: &'static str,
    format: Format,
    config: &Config,
) -> PageResult {
    let work = Work::cli(config, b"").with_timing(false);
    let page = walk::discover(query, &work, config)?;
    walk_page(command, &page, format, config.output_bytes)
}

fn mutation_receipt(
    command: &'static str,
    plan: &edit::Plan,
    outcome: Option<edit::Committed>,
    format: Format,
    budget: usize,
) -> PageResult {
    let committed = outcome.is_some();
    let (sync, retention) = match outcome {
        None => (None, None),
        Some(edit::Committed::Complete) => (Some("complete"), Some("complete")),
        Some(edit::Committed::SyncFailed) => (Some("failed"), Some("skipped")),
        Some(edit::Committed::RetentionIncomplete) => (Some("complete"), Some("incomplete")),
    };
    let render = |shown: usize| {
        let mut result = serde_json::json!({
            "committed": committed,
            "preview": plan.preview,
            "content_hash": if committed { &plan.after } else { &plan.before },
            "proposed_hash": (!committed).then_some(&plan.after),
            "backup_id": committed.then_some(&plan.id),
            "sync": sync,
            "retention": retention,
            "delivery": if shown == plan.diff.len() { "complete" } else { "clipped" },
        });
        if format == Format::Text {
            let fields = result
                .as_object()
                .ok_or("Missing mutation metadata")?
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(" ");
            Ok(format!(
                "response_version={VERSION} command={command} {fields}\n{}\n",
                &plan.diff[..shown]
            )
            .into_bytes())
        } else {
            result["diff"] = serde_json::json!(&plan.diff[..shown]);
            encode(&Response {
                response_version: VERSION,
                command,
                result,
            })
        }
    };
    if plan.diff.len() <= budget {
        let full = render(plan.diff.len())?;
        if full.len() <= budget {
            return Ok(full);
        }
    }
    let mut best = render(0)?;
    if best.len() > budget {
        return Err(CliError::Budget("mutation receipt does not fit"));
    }
    let (mut lo, mut hi) = (0, budget.min(plan.diff.len().saturating_sub(1)));
    while lo < hi {
        let probe = lo + (hi - lo).div_ceil(2);
        let mut mid = probe;
        while !plan.diff.is_char_boundary(mid) {
            mid += 1;
        }
        if mid <= hi {
            let bytes = render(mid)?;
            if bytes.len() <= budget {
                lo = mid;
                best = bytes;
                continue;
            }
        }
        hi = probe - 1;
    }
    Ok(best)
}

fn read_changes(path: &Path, config: &Config) -> Result<Vec<edit::Change>, CliError> {
    let mut input = Vec::new();
    crate::file::regular(path, true)
        .and_then(|mut file| file.read_to_end(&mut input))
        .map_err(|e| format!("Cannot read changes file: {e}"))?;
    let invalid = |e| CliError::Usage(format!("Invalid changes file: {e}"));
    let pairs: Vec<serde_json::Value> = serde_json::from_slice(&input).map_err(invalid)?;
    if pairs.is_empty()
        || pairs.len() > config.max_batch_changes
        || pairs.iter().any(|pair| !pair.is_object())
    {
        return Err(CliError::Usage(format!(
            "Provide 1 to {} search and replace objects",
            config.max_batch_changes
        )));
    }
    serde_json::from_slice(&input).map_err(invalid)
}

fn run_mutation(
    command: &'static str,
    query: edit::Query,
    restore_hash: Option<&str>,
    format: Format,
    config: &Config,
) -> i32 {
    let work = Work::cli(config, b"");
    let budget = config.output_bytes;
    let plan = match edit::prepare(query, config, &work) {
        Ok(plan) => plan,
        Err(reason) => return failure(command, reason.into(), format, budget),
    };
    if let Some(expected) = restore_hash
        && let Err(reason) = plan.require_hash(expected)
    {
        return failure(command, reason.into(), format, budget);
    }
    let render = |outcome| mutation_receipt(command, &plan, outcome, format, budget);
    if plan.preview {
        return match render(None) {
            Ok(bytes) => delivery_status(deliver(&bytes, budget)),
            Err(error) => failure(command, error, format, budget),
        };
    }
    let reserved = || {
        Ok::<_, CliError>((
            render(Some(edit::Committed::Complete))?,
            render(Some(edit::Committed::SyncFailed))?,
            render(Some(edit::Committed::RetentionIncomplete))?,
        ))
    };
    let (success, sync, retention) = match reserved() {
        Ok(receipts) => receipts,
        Err(error) => return failure(command, error, format, budget),
    };
    let recovery = format!(
        "Replacement committed. backup_id={} content_hash={}",
        plan.id, plan.after
    );
    let (bytes, status) = match plan.commit(config, &work) {
        Ok(edit::Committed::Complete) => (success, 0),
        Ok(edit::Committed::SyncFailed) => {
            report("Replacement committed; sync failed and retention was skipped");
            (sync, 1)
        }
        Ok(edit::Committed::RetentionIncomplete) => {
            report("Replacement committed; backup retention incomplete");
            (retention, 1)
        }
        Err(reason) => return failure(command, reason.into(), format, budget),
    };
    if let Err(reason) = deliver(&bytes, budget) {
        report(&reason);
        report(&recovery);
        return 1;
    }
    status
}

pub fn run(args: Vec<OsString>) -> i32 {
    let config = Config::from_env();
    let invocation = match parse(args) {
        Ok(invocation) => invocation,
        Err(reason) => {
            report(&reason);
            return 2;
        }
    };
    #[cfg(windows)]
    if !stdout_available() {
        report("Cannot deliver response: stdout is unavailable");
        return 1;
    }
    let budget = config.output_bytes;
    let result = match invocation {
        Invocation::Help(text) => deliver(text.as_bytes(), usize::MAX),
        Invocation::Version => deliver(
            concat!("largefile-mcp ", env!("CARGO_PKG_VERSION"), "\n").as_bytes(),
            usize::MAX,
        ),
        Invocation::Operation(Command::Info, format) => {
            info(format, &config).and_then(|bytes| deliver(&bytes, budget))
        }
        Invocation::Operation(Command::Inspect(saved, omissions, continuation), format) => {
            match inspect_page(saved, omissions, continuation, format, budget) {
                Ok(bytes) => deliver(&bytes, budget),
                Err(error) => return failure("info", error, format, budget),
            }
        }
        Invocation::Operation(
            Command::Index {
                root,
                manifest,
                dest,
            },
            format,
        ) => {
            let result = outline::Manifest::read(&manifest)
                .map_err(CliError::Operation)
                .and_then(|manifest| {
                    outline::snapshot::publish(&root, manifest, &dest, &config, |summary| {
                        outline_receipt("index", summary, format, budget)
                    })
                });
            match result {
                Ok((bytes, id)) => match deliver(&bytes, budget) {
                    Ok(()) => Ok(()),
                    Err(reason) => {
                        report(
                            "Snapshot published; receipt delivery failed. Inspect the destination before retrying.",
                        );
                        report(&format!("snapshot_id={id}"));
                        Err(reason)
                    }
                },
                Err(error) => return failure("index", error, format, budget),
            }
        }
        Invocation::Operation(Command::Lookup(lookup), format) => {
            match lookup_page(lookup, format, &config) {
                Ok(bytes) => deliver(&bytes, budget),
                Err(error) => return failure("lookup", error, format, budget),
            }
        }
        Invocation::Operation(Command::List(query), format) => {
            match run_discovery(walk::Query::List(query), "list", format, &config) {
                Ok(bytes) => deliver(&bytes, budget),
                Err(error) => return failure("list", error, format, budget),
            }
        }
        Invocation::Operation(Command::Find(query), format) => {
            match run_discovery(walk::Query::Find(query), "find", format, &config) {
                Ok(bytes) => deliver(&bytes, budget),
                Err(error) => return failure("find", error, format, budget),
            }
        }
        Invocation::Operation(Command::Search(query), format) => {
            let domain = format!(
                "largefile-cli:lf:{VERSION}:search:{}",
                if format == Format::Json {
                    "json"
                } else {
                    "text"
                }
            );
            let work = Work::cli(&config, domain.as_bytes());
            match search::run_checked(query, &work, &config)
                .map_err(|error| match error {
                    search::SearchError::InvalidQuery(reason) => CliError::Usage(reason),
                    search::SearchError::Operation(reason) => CliError::Operation(reason),
                })
                .and_then(|page| search_page(&page, format, budget))
            {
                Ok(bytes) => deliver(&bytes, budget),
                Err(error) => return failure("search", error, format, budget),
            }
        }
        Invocation::Operation(Command::Read(query), format) => {
            let domain = format!(
                "largefile-cli:lf:{VERSION}:read:{}",
                if format == Format::Json {
                    "json"
                } else {
                    "text"
                }
            );
            let work = Work::cli(&config, domain.as_bytes());
            let operation = if query.semantic() {
                navigation::run(&navigation::Query::Semantic(query), &work, &config).and_then(
                    |output| match output {
                        navigation::Output::Text(page) => Ok(*page),
                        navigation::Output::Binary(_) => Err(crate::file::BINARY.into()),
                        navigation::Output::Overview(_) => Err("Unexpected overview result".into()),
                    },
                )
            } else {
                read::run(query, &work, budget)
            };
            match operation
                .map_err(CliError::Operation)
                .and_then(|page| read_page("read", &page, format, budget))
            {
                Ok(bytes) => deliver(&bytes, budget),
                Err(error) => return failure("read", error, format, budget),
            }
        }
        Invocation::Operation(Command::Navigate(query), format) => {
            let command = if matches!(query, navigation::Query::Overview(_)) {
                "overview"
            } else {
                "enclosing"
            };
            let domain = format!(
                "largefile-cli:lf:{VERSION}:{command}:{}",
                if format == Format::Json {
                    "json"
                } else {
                    "text"
                }
            );
            let work = Work::cli(&config, domain.as_bytes());
            let result = navigation::run_structured(&query, &work, &config)
                .map_err(CliError::Operation)
                .and_then(|output| match output {
                    navigation::Output::Overview(page) => overview_page(&page, format, budget),
                    navigation::Output::Text(page) => read_page(command, &page, format, budget),
                    navigation::Output::Binary(_) => Err(crate::file::BINARY.into()),
                });
            match result {
                Ok(bytes) => deliver(&bytes, budget),
                Err(error) => return failure(command, error, format, budget),
            }
        }
        Invocation::Operation(
            Command::Edit {
                absolute_file_path,
                changes,
                preview,
                expected_hash,
            },
            format,
        ) => {
            let changes = match read_changes(&changes, &config) {
                Ok(changes) => changes,
                Err(error) => return failure("edit", error, format, budget),
            };
            let query = edit::Edit {
                absolute_file_path,
                changes,
                preview,
                expected_hash,
            };
            return run_mutation("edit", edit::Query::Edit(query), None, format, &config);
        }
        Invocation::Operation(Command::Revert(query, hash), format) => {
            return run_mutation(
                "revert",
                edit::Query::Revert(query),
                Some(&hash),
                format,
                &config,
            );
        }
    };
    delivery_status(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn native_cli_path_preserves_unc_paths() {
        for path in [r"\\host\share\file", r"\\?\UNC\host\share\file"] {
            assert_eq!(native_cli_path(path.into()).unwrap(), Path::new(path));
        }
    }

    #[test]
    fn committed_error_receipts_reserve_recovery_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt");
        std::fs::write(&path, b"before").unwrap();
        let mut config = Config::from_env();
        config.backup_dir = Some(dir.path().join("backups"));
        let changes = serde_json::from_str(r#"[{"search":"before","replace":"after"}]"#).unwrap();
        let query = edit::Query::Edit(edit::Edit {
            absolute_file_path: path,
            changes,
            preview: false,
            expected_hash: None,
        });
        let plan = edit::prepare(query, &config, &Work::cli(&config, b"")).unwrap();
        for (outcome, sync, retention) in [
            (edit::Committed::SyncFailed, "failed", "skipped"),
            (
                edit::Committed::RetentionIncomplete,
                "complete",
                "incomplete",
            ),
        ] {
            let bytes = mutation_receipt("edit", &plan, Some(outcome), Format::Json, 8000).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["result"]["committed"], true);
            assert_eq!(value["result"]["sync"], sync);
            assert_eq!(value["result"]["retention"], retention);
            assert_eq!(value["result"]["backup_id"], plan.id);
            assert_eq!(value["result"]["content_hash"], plan.after);
        }
        for (outcome, sync, retention) in [
            (edit::Committed::SyncFailed, "failed", "skipped"),
            (
                edit::Committed::RetentionIncomplete,
                "complete",
                "incomplete",
            ),
        ] {
            let bytes = mutation_receipt("edit", &plan, Some(outcome), Format::Text, 8000).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.contains("committed=true"));
            assert!(text.contains(&format!("sync=\"{sync}\"")));
            assert!(text.contains(&format!("retention=\"{retention}\"")));
            assert!(text.contains(&plan.id));
            assert!(text.contains(&plan.after));
        }
    }
}
