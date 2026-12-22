use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

use serde::Serialize;

use crate::{
    config::Config,
    navigation,
    read::{self, Mode},
    server::Work,
};

const VERSION: u32 = 1;
const COMMANDS: &[(&str, &str)] = &[
    ("info", "info [--text]"),
    (
        "read",
        "read PATH [--offset N] [--limit N] [--mode lines|head|tail|semantic] [--pattern TEXT] [--fast] [--continuation TOKEN] [--text]",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Json,
    Text,
}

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
struct Info {
    package_version: &'static str,
    commands: Vec<&'static str>,
    readable_snapshot_formats: Vec<u32>,
    writable_snapshot_formats: Vec<u32>,
    extractor_compatibility: Option<&'static str>,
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
    Read(read::Query),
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

fn cli_path(raw: OsString) -> Result<String, String> {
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
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Cannot resolve invocation directory: {e}"))?
            .join(path)
    };
    absolute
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
                "--fast" => query.fast = true,
                _ => return Err(format!("Unexpected option {option}")),
            }
        } else if command == "read" && path.is_none() {
            path = Some(arg);
        } else {
            return Err("Unexpected operand".into());
        }
    }
    let operation = if command == "info" {
        Command::Info
    } else {
        query.absolute_file_path = cli_path(path.ok_or("Missing PATH")?)?;
        query.validate()?;
        Command::Read(query)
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

fn info(format: Format) -> Result<Vec<u8>, String> {
    let result = Info {
        package_version: env!("CARGO_PKG_VERSION"),
        commands: COMMANDS.iter().map(|(name, _)| *name).collect(),
        readable_snapshot_formats: vec![],
        writable_snapshot_formats: vec![],
        extractor_compatibility: None,
    };
    if format == Format::Text {
        Ok(format!("largefile-mcp {}\nresponse_version={} commands={} readable_snapshot_formats=[] writable_snapshot_formats=[] extractor_compatibility=none\n", result.package_version, VERSION, result.commands.join(",")).into_bytes())
    } else {
        encode(&Response {
            response_version: VERSION,
            command: "info",
            result,
        })
    }
}

fn failure(command: &'static str, reason: &str, format: Format, budget: usize) -> i32 {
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

fn read_page(page: &read::Page, format: Format, budget: usize) -> Result<Vec<u8>, String> {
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
                "response_version={VERSION} command=read {fields}\n{}\n",
                result.text
            )
            .into_bytes())
        } else {
            encode(&Response {
                response_version: VERSION,
                command: "read",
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
    best.ok_or_else(|| "Raise output budget: read metadata and forward progress do not fit".into())
}

pub fn run(args: Vec<OsString>) -> i32 {
    let invocation = match parse(args) {
        Ok(invocation) => invocation,
        Err(reason) => {
            report(&reason);
            return 2;
        }
    };
    let config = Config::from_env();
    let budget = config.output_bytes;
    let result = match invocation {
        Invocation::Help(text) => deliver(text.as_bytes(), usize::MAX),
        Invocation::Version => deliver(
            concat!("largefile-mcp ", env!("CARGO_PKG_VERSION"), "\n").as_bytes(),
            usize::MAX,
        ),
        Invocation::Operation(Command::Info, format) => {
            info(format).and_then(|bytes| deliver(&bytes, budget))
        }
        Invocation::Operation(Command::Read(query), format) => {
            let domain = format!(
                "largefile-cli:{VERSION}:read:{}",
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
                    },
                )
            } else {
                read::run(query, &work, budget)
            };
            match operation {
                Ok(page) => {
                    read_page(&page, format, budget).and_then(|bytes| deliver(&bytes, budget))
                }
                Err(reason) => return failure("read", &reason, format, budget),
            }
        }
    };
    match result {
        Ok(()) => 0,
        Err(reason) => {
            report(&reason);
            1
        }
    }
}
