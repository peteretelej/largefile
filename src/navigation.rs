mod syntax;

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{
    config::Config,
    file::{self, Codec, Source},
    read::{self, Lines, Literal},
    server::Work,
};

const MAX_SYNTAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_SYMBOLS: usize = 50_000;

#[derive(Serialize)]
pub enum Query {
    Overview(Overview),
    Enclosing(Enclosing),
    Semantic(read::Query),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Enclosing {
    absolute_file_path: String,
    line: u64,
    depth: Option<u64>,
    context_lines: Option<u64>,
    #[serde(skip_serializing)]
    continuation: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Overview {
    absolute_file_path: String,
    #[serde(default)]
    changed_lines: Vec<Range>,
    #[serde(skip_serializing)]
    continuation: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Range {
    Modified(u64, u64),
    Typed(u64, u64, String),
}

type Intervals = Vec<(u64, u64)>;

#[derive(Default)]
struct Changes {
    added: Intervals,
    modified: Intervals,
    removed: Intervals,
}

impl Changes {
    fn parse(ranges: &[Range]) -> Result<Self, String> {
        let mut changes = Self::default();
        for entry in ranges {
            let (first, last, kind) = match entry {
                Range::Modified(a, b) => (*a, *b, "modified"),
                Range::Typed(a, b, kind) => (*a, *b, kind.as_str()),
            };
            if first == 0 || last < first {
                return Err("Use one-based inclusive changed_lines with start <= end".into());
            }
            match kind {
                "added" => &mut changes.added,
                "modified" => &mut changes.modified,
                "removed" => &mut changes.removed,
                _ => return Err("Use added, modified or removed in changed_lines".into()),
            }
            .push((first, last));
        }
        for group in [
            &mut changes.added,
            &mut changes.modified,
            &mut changes.removed,
        ] {
            group.sort_unstable();
            group.dedup_by(|next, prev| {
                if next.0 - 1 <= prev.1 {
                    prev.1 = prev.1.max(next.1);
                    true
                } else {
                    false
                }
            });
        }
        Ok(changes)
    }

    fn mark(&self, symbol: &Symbol) -> Option<&'static str> {
        let overlap = |ranges: &Intervals| {
            let i = ranges.partition_point(|&(_, last)| last < symbol.first);
            ranges
                .get(i)
                .copied()
                .filter(|&(first, _)| first <= symbol.last)
        };
        match (
            overlap(&self.added),
            overlap(&self.modified),
            overlap(&self.removed),
        ) {
            (None, None, None) => None,
            (None, None, Some(_)) => Some("removed"),
            (Some((a, b)), None, None) if a <= symbol.first && b >= symbol.last => Some("added"),
            _ => Some("modified"),
        }
    }
}

struct Symbol {
    first: u64,
    last: u64,
    kind: &'static str,
    label: String,
    parent: Option<usize>,
}

fn label(text: &str) -> String {
    let mut chars = text.chars();
    let mut value: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        value.push_str("...");
    }
    value
}

fn markdown(text: &str, lines: u64, work: &Work<'_>) -> Result<Vec<Symbol>, &'static str> {
    let mut headings: Vec<Symbol> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut fence = None;
    for (i, raw) in text.lines().enumerate() {
        work.check()?;
        let line = raw.trim_start_matches(' ');
        if raw.len() - line.len() > 3 {
            continue;
        }
        let Some(marker @ ('#' | '~' | '`')) = line.chars().next() else {
            continue;
        };
        let rest = line.trim_start_matches(marker);
        let level = line.len() - rest.len();
        if let Some((opening, length)) = fence {
            if marker == opening && level >= length && rest.trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if marker != '#' {
            if level >= 3 && (marker != '`' || !rest.contains('`')) {
                fence = Some((marker, level));
            }
            continue;
        }
        if level > 6 || !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
            continue;
        }
        let line_number = i as u64 + 1;
        let title = rest.trim_end();
        let stripped = title.trim_end_matches('#');
        let title = if stripped.ends_with(char::is_whitespace) {
            stripped
        } else {
            title
        };
        while let Some(&(previous, index)) = stack.last() {
            if previous < level {
                break;
            }
            headings[index].last = line_number - 1;
            stack.pop();
        }
        if headings.len() == MAX_SYMBOLS {
            return Err("symbol_limit");
        }
        let kind = ["h1", "h2", "h3", "h4", "h5", "h6"][level - 1];
        headings.push(Symbol {
            first: line_number,
            last: lines,
            kind,
            label: label(title.trim()),
            parent: stack.last().map(|&(_, index)| index),
        });
        stack.push((level, headings.len() - 1));
    }
    Ok(headings)
}

fn hints(ext: &str) -> &'static [&'static str] {
    match ext {
        "py" => &["def ", "class ", "import ", "from "],
        "js" | "jsx" | "ts" | "tsx" => &["function ", "class ", "const ", "import ", "export "],
        "go" => &["func ", "type ", "import ", "package "],
        "rs" => &["fn ", "struct ", "impl ", "use "],
        "java" => &["class ", "interface ", "enum ", "import ", "@interface "],
        "cs" => &[
            "class ",
            "interface ",
            "record ",
            "namespace ",
            "using ",
            "struct ",
            "enum ",
        ],
        "ps1" | "psm1" => &["function ", "param(", "enum ", "class "],
        "sh" | "bash" => &["function ", "local ", "export ", "echo ", "set -"],
        "c" | "h" => &["#include ", "struct ", "enum ", "static ", "void ", "int "],
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => &[
            "#include ",
            "class ",
            "namespace ",
            "template ",
            "struct ",
            "void ",
            "int ",
        ],
        "rb" => &["def ", "class ", "module ", "require ", "attr_"],
        "php" => &[
            "function ",
            "class ",
            "public ",
            "namespace ",
            "use ",
            "interface ",
            "trait ",
        ],
        "kt" | "kts" => &[
            "fun ",
            "class ",
            "object ",
            "val ",
            "import ",
            "interface ",
            "package ",
        ],
        "md" | "markdown" => &["# ", "## ", "### "],
        _ => &["TODO", "FIXME", "NOTE", "HACK"],
    }
}

struct Document {
    text: String,
    over_limit: bool,
    total: u64,
    longest: usize,
    long_lines: u64,
    hit: Option<u64>,
    scan: file::Scan,
}

impl Document {
    fn scan(
        source: &mut Source,
        codec: Codec,
        pattern: Option<&str>,
        threshold: usize,
        work: &Work<'_>,
    ) -> Result<Self, String> {
        let mut lines = Lines::default();
        let mut matcher = Literal::default();
        let mut hit = None;
        let mut text = String::new();
        let mut over_limit = false;
        let mut long_lines = 0;
        let mut longest = 0;
        let mut length = 0;
        let scan = source.stream(work, codec, 0, |fragment| {
            lines.feed(fragment, |line, piece, end| {
                if hit.is_none()
                    && let Some(pattern) = pattern
                    && matcher.matches(pattern, piece, end)
                {
                    hit = Some(line);
                }
                if !over_limit {
                    if text.len() + piece.len() + usize::from(end) > MAX_SYNTAX_BYTES {
                        over_limit = true;
                    } else {
                        text.push_str(piece);
                        if end {
                            text.push('\n');
                        }
                    }
                }
                length += piece.chars().count();
                if end {
                    if length > threshold {
                        long_lines += 1;
                    }
                    longest = longest.max(length);
                    length = 0;
                }
                Ok(())
            })?;
            Ok(true)
        })?;
        if length > threshold {
            long_lines += 1;
        }
        Ok(Self {
            text,
            over_limit,
            total: lines.total(),
            longest: longest.max(length),
            long_lines,
            hit,
            scan,
        })
    }

    fn symbols(
        &self,
        ext: &str,
        enabled: bool,
        work: &Work<'_>,
    ) -> Result<Vec<Symbol>, &'static str> {
        if matches!(ext, "md" | "markdown") {
            if self.over_limit {
                return Err("size_limit");
            }
            return markdown(&self.text, self.total, work);
        }
        let language = syntax::grammar(ext).ok_or("unsupported_language")?;
        if !enabled {
            return Err("disabled");
        }
        if self.over_limit {
            return Err("size_limit");
        }
        syntax::outline(&self.text, ext, language, work)
    }

    fn fallback(&self, ext: &str, limit: usize) -> Vec<Symbol> {
        self.text
            .lines()
            .take(limit)
            .enumerate()
            .filter_map(|(i, s)| {
                let s = s.trim();
                let plain = s
                    .strip_prefix("public ")
                    .or_else(|| s.strip_prefix("private "))
                    .or_else(|| s.strip_prefix("protected "))
                    .unwrap_or(s);
                hints(ext)
                    .iter()
                    .any(|prefix| s.starts_with(prefix) || plain.starts_with(prefix))
                    .then(|| Symbol {
                        kind: "text",
                        label: label(s),
                        first: i as u64 + 1,
                        last: i as u64 + 1,
                        parent: None,
                    })
            })
            .collect()
    }
}

fn enclosing(items: &[Symbol], line: u64, depth: u64) -> Option<&Symbol> {
    let mut index = None;
    for (i, s) in items.iter().enumerate() {
        if s.first > line {
            break;
        }
        if s.last >= line && !matches!(s.kind, "import" | "prototype") && s.parent == index {
            index = Some(i);
        }
    }
    let mut symbol = &items[index?];
    for _ in 1..depth {
        let Some(parent) = symbol.parent else { break };
        symbol = &items[parent];
    }
    Some(symbol)
}

pub enum Output {
    Text(Box<read::Page>),
    Binary(String),
}

struct Target<'a> {
    line: u64,
    pattern: Option<&'a str>,
    depth: u64,
    context: u64,
    mode: &'static str,
}

impl Target<'_> {
    fn span(
        &self,
        doc: &Document,
        ext: &str,
        result: Result<Vec<Symbol>, &'static str>,
        status: &mut String,
    ) -> (u64, u64) {
        let line = doc.hit.unwrap_or(self.line);
        if doc.hit.is_some() {
            status.push_str(&format!(" match_line={line}"));
            if self.line != 1 {
                status.push_str(" offset=ignored");
            }
        }
        if let Some(symbol) = result
            .as_ref()
            .ok()
            .and_then(|s| enclosing(s, line, self.depth))
        {
            let mode = self.mode;
            let title = if let Some(level) = symbol.kind.strip_prefix('h') {
                format!(
                    "{} {}",
                    "#".repeat(level.parse().unwrap_or(1)),
                    symbol.label
                )
                .trim_end()
                .to_string()
            } else {
                symbol.label.clone()
            };
            status.push_str(&format!(
                " mode={mode} enclosing_symbol={}",
                serde_json::json!(title)
            ));
            (symbol.first, symbol.last)
        } else {
            let fallback = result.err().unwrap_or(if matches!(ext, "md" | "markdown") {
                "preamble"
            } else {
                "top_level"
            });
            status.push_str(&format!(" mode=context_window fallback={fallback}"));
            let first = line
                .saturating_sub(self.context / 2)
                .max(1)
                .min(doc.total.saturating_sub(self.context) + 1);
            (first, first.saturating_add(self.context - 1).min(doc.total))
        }
    }
}

pub fn run(query: &Query, work: &Work<'_>, config: &Config) -> Result<Output, String> {
    work.check()?;
    let mut changes = Changes::default();
    let (path, continuation, target) = match query {
        Query::Overview(q) => {
            changes = Changes::parse(&q.changed_lines)?;
            (&q.absolute_file_path, q.continuation.as_deref(), None)
        }
        Query::Semantic(q) => {
            q.validate()?;
            let target = Target {
                line: q.offset,
                pattern: q.pattern.as_deref(),
                depth: 1,
                context: 21,
                mode: "semantic",
            };
            (
                &q.absolute_file_path,
                q.continuation.as_deref(),
                Some(target),
            )
        }
        Query::Enclosing(q) => {
            let target = Target {
                line: q.line,
                pattern: None,
                depth: q.depth.unwrap_or(1),
                context: q.context_lines.unwrap_or(40),
                mode: "enclosing",
            };
            if q.line == 0 || target.depth == 0 || target.context == 0 {
                return Err("Use positive line, depth and context_lines".into());
            }
            (
                &q.absolute_file_path,
                q.continuation.as_deref(),
                Some(target),
            )
        }
    };
    let pattern = target.as_ref().and_then(|t| t.pattern);
    let path = Path::new(path);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut source = Source::open(path, None)?;
    let codecs = match source.codecs() {
        Err(reason)
            if target.is_none() && matches!(reason.as_str(), file::BINARY | file::AMBIGUOUS) =>
        {
            if continuation.is_some() {
                return Err("Stale continuation. Restart without continuation".into());
            }
            source.verify(false)?;
            let hint = if reason == file::BINARY {
                "signature"
            } else {
                "ambiguous_nul"
            };
            return Ok(Output::Binary(format!(
                "scope=sample is_binary=true binary_hint={hint} file_size={} encoding=unknown line_count=unknown outline_status=unsupported_language slice=complete delivery=complete",
                source.end
            )));
        }
        other => other?,
    };
    for codec in codecs {
        let doc = match Document::scan(&mut source, codec, pattern, config.max_line_length, work) {
            Err(e) if e == file::INVALID => {
                source.verify(false)?;
                continue;
            }
            other => other?,
        };
        if let Some(target) = &target {
            let line = doc.hit.unwrap_or(target.line);
            if pattern.is_some() && doc.hit.is_none() || line > doc.total {
                if continuation.is_some() {
                    return Err("Stale continuation. Restart without continuation".into());
                }
                if source.fingerprint(work, 0, source.end)? != doc.scan {
                    return Err(file::CHANGED.into());
                }
                source.verify(false)?;
                if pattern.is_some() {
                    return Err(read::NO_MATCH.into());
                }
                return Err(format!(
                    "Line {line} is beyond end of file ({} lines)",
                    doc.total
                ));
            }
        }
        let result = doc.symbols(&ext, config.enable_tree_sitter, work);
        work.check()?;
        let mut status = format!(
            "scope=complete encoding={} content_hash={} total_lines={}",
            codec.name(),
            doc.scan.hash,
            doc.total
        );
        if codec.ambiguous() {
            status.push_str(" encoding_warning=inferred-read-only");
        }
        let id = (query, source.id);
        let page = if let Some(target) = target {
            let (first, last) = target.span(&doc, &ext, result, &mut status);
            status.push_str(&format!(" span={first}-{last}"));
            let mut lines = Lines::default();
            read::verified_page(
                id,
                status,
                doc.scan,
                continuation,
                config.output_bytes,
                |slice, scan| {
                    let actual = source.stream(work, codec, 0, |fragment| {
                        lines.feed(fragment, |line, piece, end| {
                            if (first..=last).contains(&line) {
                                slice.append(line, piece)?;
                                if end {
                                    slice.append(line, "\n")?;
                                }
                            }
                            Ok(())
                        })?;
                        Ok(true)
                    })?;
                    if &actual != scan {
                        return Err(file::CHANGED.into());
                    }
                    Ok(Some(doc.total))
                },
            )?
        } else {
            if source.fingerprint(work, 0, source.end)? != doc.scan {
                return Err(file::CHANGED.into());
            }
            let items = match result {
                Ok(mut items) => {
                    status.push_str(" outline_status=ok");
                    items.retain(|item| item.kind != "anonymous");
                    items
                }
                Err(reason) => {
                    let state = if reason == "unsupported_language" {
                        reason
                    } else {
                        "parse_failed"
                    };
                    let limit = if ext == "java" { 200 } else { 50 };
                    status.push_str(&format!(
                        " outline_status={state} fallback={reason} text_fallback=true fallback_line_limit={limit}"
                    ));
                    doc.fallback(&ext, limit)
                }
            };
            let count = items.iter().filter(|s| changes.mark(s).is_some()).count();
            status.push_str(&format!(
                " is_binary=false file_size={} line_count={} has_long_lines={} long_lines={} max_length={} threshold={} symbols={} changed_symbols={count} search_hints={}",
                source.end,doc.total,doc.long_lines>0,doc.long_lines,doc.longest,
                config.max_line_length,items.len(),serde_json::json!(hints(&ext))
            ));
            read::verified_page(
                id,
                status,
                doc.scan,
                continuation,
                config.output_bytes,
                |slice, _| {
                    for item in &items {
                        work.check()?;
                        let change = changes.mark(item).unwrap_or("-");
                        let title = if item.label.is_empty() {
                            item.kind
                        } else {
                            &item.label
                        };
                        let clean = title.replace(['\n', '\r'], " ");
                        let kind = if item.kind == "prototype" {
                            "function"
                        } else {
                            item.kind
                        };
                        slice.append(
                            1,
                            &format!("{}-{} {kind} {change} {clean}\n", item.first, item.last),
                        )?;
                    }
                    Ok(None)
                },
            )?
        };
        source.verify(false)?;
        work.check()?;
        return Ok(Output::Text(Box::new(page)));
    }
    Err(file::INVALID.into())
}
