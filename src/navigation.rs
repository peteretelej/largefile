mod syntax;

use std::{
    ops::{Deref, Range as ByteRange},
    path::Path,
    sync::Arc,
};

use encodify::base64::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    config::Config,
    file::{self, Codec, DeclaredEncoding, EncodingSource, Source},
    read::{self, Lines, Literal},
    server::Work,
};

pub const MAX_SYNTAX_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_SYMBOLS: usize = 50_000;

#[derive(Serialize)]
pub enum Query {
    Overview(Overview),
    Enclosing(Enclosing),
    Semantic(read::Query),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Enclosing {
    pub absolute_file_path: String,
    pub line: u64,
    pub depth: Option<u64>,
    pub context_lines: Option<u64>,
    #[serde(skip_serializing)]
    pub continuation: Option<String>,
    #[serde(
        default,
        deserialize_with = "DeclaredEncoding::deserialize_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub encoding: Option<DeclaredEncoding>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Overview {
    pub absolute_file_path: String,
    #[serde(default)]
    pub changed_lines: Vec<Range>,
    #[serde(skip_serializing)]
    pub continuation: Option<String>,
    #[serde(
        default,
        deserialize_with = "DeclaredEncoding::deserialize_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub encoding: Option<DeclaredEncoding>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub enum Range {
    Modified(u64, u64),
    Typed(u64, u64, String),
}

impl Overview {
    pub fn validate(&self) -> Result<(), String> {
        Changes::parse(&self.changed_lines).map(|_| ())
    }
}

impl Enclosing {
    pub fn validate(&self) -> Result<(), String> {
        if self.line == 0 || self.depth == Some(0) || self.context_lines == Some(0) {
            return Err("Use positive line, depth and context_lines".into());
        }
        Ok(())
    }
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

#[derive(Serialize)]
pub struct Symbol {
    pub first: u64,
    pub last: u64,
    pub kind: &'static str,
    pub label: String,
    pub name: Option<Name>,
    pub parent: Option<usize>,
}

#[derive(Clone)]
pub enum Name {
    Owned(String),
    Source {
        text: Arc<str>,
        range: ByteRange<usize>,
    },
}

impl Name {
    fn source(text: &Arc<str>, name: &str) -> Self {
        // Syntax names are slices of this same normalized source, including nested names.
        let start = name.as_ptr() as usize - text.as_ptr() as usize;
        Self::Source {
            text: text.clone(),
            range: start..start + name.len(),
        }
    }
}

impl Deref for Name {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Owned(name) => name,
            Self::Source { text, range } => &text[range.clone()],
        }
    }
}

impl From<&str> for Name {
    fn from(name: &str) -> Self {
        Self::Owned(name.to_owned())
    }
}

impl Serialize for Name {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self)
    }
}

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::Owned)
    }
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
            name: (!title.trim().is_empty()).then(|| title.trim().into()),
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

    fn parse(&self, ext: &str, enabled: bool, work: &Work<'_>) -> Result<Parsed, &'static str> {
        let parse = |text: &str, total| {
            if matches!(ext, "md" | "markdown") {
                if self.over_limit {
                    return Err("size_limit");
                }
                return markdown(text, total, work);
            }
            let language = syntax::grammar(ext).ok_or("unsupported_language")?;
            if !enabled {
                return Err("disabled");
            }
            if self.over_limit {
                return Err("size_limit");
            }
            syntax::outline(text, &self.text, ext, language, work)
        };
        // These grammars treat bare CR as a line break. Project parser rows
        // back onto the LF lines used for source selection and change marks.
        if !matches!(ext, "py" | "md" | "markdown" | "js" | "jsx" | "ts" | "tsx")
            || self.over_limit
            || !self.text.contains('\r')
        {
            return Ok(Parsed {
                symbols: parse(&self.text, self.total)?,
                extra: Vec::new(),
            });
        }
        let extra: Vec<_> = self
            .text
            .split_inclusive(['\r', '\n'])
            .enumerate()
            .filter_map(|(i, part)| part.ends_with('\r').then_some(i as u64 + 1))
            .collect();
        let text = self.text.replace('\r', "\n");
        Ok(Parsed {
            symbols: parse(&text, text.lines().count() as u64)?,
            extra,
        })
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
                        name: None,
                        first: i as u64 + 1,
                        last: i as u64 + 1,
                        parent: None,
                    })
            })
            .collect()
    }
}

pub fn enclosing_index<'a>(
    items: impl Iterator<Item = (&'a str, u64, u64, Option<usize>)>,
    line: u64,
) -> Option<usize> {
    let mut index = None;
    for (i, (kind, first, last, parent)) in items.enumerate() {
        if first > line {
            break;
        }
        if last >= line && !matches!(kind, "import" | "prototype") && parent == index {
            index = Some(i);
        }
    }
    index
}

struct Parsed {
    symbols: Vec<Symbol>,
    extra: Vec<u64>,
}

impl Parsed {
    fn source_line(&self, row: u64) -> u64 {
        row - self.extra.partition_point(|&end| end < row) as u64
    }

    fn project(&mut self) {
        if self.extra.is_empty() {
            return;
        }
        let mut symbols = std::mem::take(&mut self.symbols);
        for symbol in &mut symbols {
            symbol.first = self.source_line(symbol.first);
            symbol.last = self.source_line(symbol.last);
        }
        self.symbols = symbols;
        self.extra.clear();
    }

    fn into_symbols(mut self) -> Vec<Symbol> {
        self.project();
        self.symbols
    }

    fn select_row(&mut self, doc: &Document, target: &Target<'_>) -> Option<u64> {
        // A literal can distinguish siblings sharing one source line.
        if let Some(pattern) = target.pattern
            && !self.extra.is_empty()
        {
            let at = doc.text.find(pattern)?;
            return Some(doc.text[..at].matches(['\r', '\n']).count() as u64 + 1);
        }
        self.project();
        Some(doc.hit.unwrap_or(target.line))
    }
}

fn enclosing(items: &[Symbol], line: u64, depth: u64) -> Option<&Symbol> {
    let index = enclosing_index(
        items.iter().map(|s| (s.kind, s.first, s.last, s.parent)),
        line,
    )?;
    let mut symbol = &items[index];
    for _ in 1..depth {
        let Some(parent) = symbol.parent else { break };
        symbol = &items[parent];
    }
    Some(symbol)
}

pub struct Extraction {
    pub content_hash: String,
    pub total_lines: u64,
    pub encoding: &'static str,
    pub encoding_source: EncodingSource,
    pub encoding_warning: Option<&'static str>,
    pub symbols: Result<Vec<Symbol>, &'static str>,
}

pub fn extract(
    source: &mut Source,
    ext: &str,
    declared: Option<DeclaredEncoding>,
    work: &Work<'_>,
    config: &Config,
) -> Result<Extraction, String> {
    work.check()?;
    for resolved in source.resolve_codecs(declared)? {
        let doc = match Document::scan(source, resolved.codec, None, config.max_line_length, work) {
            Err(error) if error == file::INVALID => {
                source.verify(false)?;
                continue;
            }
            other => other?,
        };
        let symbols = doc
            .parse(ext, config.enable_tree_sitter, work)
            .map(Parsed::into_symbols);
        if let Err(reason) = symbols
            && (reason == "parse_interrupted" || work.check().is_err())
        {
            return Err("parse_interrupted".into());
        }
        if source.fingerprint(work, 0, source.end)? != doc.scan {
            return Err(file::CHANGED.into());
        }
        source.verify(false)?;
        work.check()?;
        return Ok(Extraction {
            content_hash: doc.scan.hash,
            total_lines: doc.total,
            encoding: resolved.codec.name(),
            encoding_source: resolved.source,
            encoding_warning: resolved.warning(),
            symbols,
        });
    }
    Err(file::INVALID.into())
}

pub enum Output {
    Text(Box<read::Page>),
    Binary(String),
    Overview(Box<OverviewPage>),
}

#[derive(Serialize)]
pub struct OverviewFacts {
    pub scope: &'static str,
    pub validation: &'static str,
    pub encoding: &'static str,
    pub encoding_source: Option<EncodingSource>,
    pub encoding_warning: Option<&'static str>,
    pub content_hash: Option<String>,
    pub file_size: u64,
    pub is_binary: bool,
    pub binary_hint: Option<&'static str>,
    pub total_lines: Option<u64>,
    pub has_long_lines: Option<bool>,
    pub long_lines: Option<u64>,
    pub max_length: Option<usize>,
    pub threshold: usize,
    pub outline_status: &'static str,
    pub fallback: Option<&'static str>,
    pub fallback_line_limit: Option<usize>,
    pub text_fallback: bool,
    pub search_hints: &'static [&'static str],
    pub symbols: usize,
    pub changed_symbols: usize,
}

#[derive(Serialize)]
pub struct OutlineRow {
    pub index: usize,
    #[serde(flatten)]
    pub symbol: Symbol,
    pub change: Option<&'static str>,
}

pub struct OverviewPage {
    pub facts: OverviewFacts,
    pub rows: Vec<OutlineRow>,
    pub start: usize,
    binding: Sha256,
}

const STALE: &str = "Invalid or stale continuation. Restart without continuation";

impl OverviewPage {
    fn new(
        facts: OverviewFacts,
        rows: Vec<OutlineRow>,
        identity: impl Serialize,
        token: Option<&str>,
        domain: &[u8],
    ) -> Result<Self, String> {
        let binding = Sha256::new()
            .chain_update(domain)
            .chain_update(serde_json::to_vec(&(identity, &facts)).map_err(|_| STALE)?);
        let mut page = Self {
            facts,
            rows,
            start: 0,
            binding,
        };
        if let Some(token) = token {
            if token.len() > 160 {
                return Err(STALE.into());
            }
            let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| STALE)?;
            let (start, tag): (usize, String) =
                serde_json::from_slice(&bytes).map_err(|_| STALE)?;
            if start == 0 || start >= page.rows.len() || tag != page.tag(start) {
                return Err(STALE.into());
            }
            page.start = start;
        }
        Ok(page)
    }

    fn tag(&self, next: usize) -> String {
        URL_SAFE_NO_PAD.encode(
            self.binding
                .clone()
                .chain_update((next as u64).to_le_bytes())
                .finalize(),
        )
    }

    pub fn continuation(&self, next: usize) -> String {
        URL_SAFE_NO_PAD.encode(format!("[{next},\"{}\"]", self.tag(next)))
    }
}

struct Target<'a> {
    line: u64,
    pattern: Option<&'a str>,
    depth: u64,
    context: u64,
    mode: &'static str,
}

struct Selection {
    first: u64,
    last: u64,
    mode: &'static str,
    symbol: Option<String>,
    fallback: Option<&'static str>,
}

impl Target<'_> {
    fn span(
        &self,
        doc: &Document,
        ext: &str,
        mut result: Result<Parsed, &'static str>,
    ) -> Selection {
        let line = doc.hit.unwrap_or(self.line);
        if let Ok(parsed) = &mut result
            && let Some(row) = parsed.select_row(doc, self)
            && let Some(symbol) = enclosing(&parsed.symbols, row, self.depth)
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
            Selection {
                first: parsed.source_line(symbol.first),
                last: parsed.source_line(symbol.last),
                mode,
                symbol: Some(title),
                fallback: None,
            }
        } else {
            let fallback = result.err().unwrap_or(if matches!(ext, "md" | "markdown") {
                "preamble"
            } else {
                "top_level"
            });
            let first = line
                .saturating_sub(self.context / 2)
                .max(1)
                .min(doc.total.saturating_sub(self.context) + 1);
            Selection {
                first,
                last: first.saturating_add(self.context - 1).min(doc.total),
                mode: "context_window",
                symbol: None,
                fallback: Some(fallback),
            }
        }
    }
}

pub fn run(query: &Query, work: &Work<'_>, config: &Config) -> Result<Output, String> {
    run_inner(query, work, config, false)
}

pub fn run_structured(query: &Query, work: &Work<'_>, config: &Config) -> Result<Output, String> {
    run_inner(query, work, config, true)
}

fn run_inner(
    query: &Query,
    work: &Work<'_>,
    config: &Config,
    structured: bool,
) -> Result<Output, String> {
    work.check()?;
    let mut changes = Changes::default();
    let (path, continuation, declared, target) = match query {
        Query::Overview(q) => {
            changes = Changes::parse(&q.changed_lines)?;
            (
                &q.absolute_file_path,
                q.continuation.as_deref(),
                q.encoding,
                None,
            )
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
                q.encoding,
                Some(target),
            )
        }
        Query::Enclosing(q) => {
            q.validate()?;
            let target = Target {
                line: q.line,
                pattern: None,
                depth: q.depth.unwrap_or(1),
                context: q.context_lines.unwrap_or(40),
                mode: "enclosing",
            };
            (
                &q.absolute_file_path,
                q.continuation.as_deref(),
                q.encoding,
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
    let codecs = match source.resolve_codecs(declared) {
        Err(reason)
            if target.is_none()
                && declared.is_none()
                && matches!(reason.as_str(), file::BINARY | file::AMBIGUOUS) =>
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
            if structured {
                let facts = OverviewFacts {
                    scope: "sample",
                    validation: "sample",
                    encoding: "unknown",
                    encoding_source: None,
                    encoding_warning: None,
                    content_hash: None,
                    file_size: source.end,
                    is_binary: true,
                    binary_hint: Some(hint),
                    total_lines: None,
                    has_long_lines: None,
                    long_lines: None,
                    max_length: None,
                    threshold: config.max_line_length,
                    outline_status: "unsupported_language",
                    fallback: None,
                    fallback_line_limit: None,
                    text_fallback: false,
                    search_hints: &[],
                    symbols: 0,
                    changed_symbols: 0,
                };
                return Ok(Output::Overview(Box::new(OverviewPage::new(
                    facts,
                    vec![],
                    (query, source.id),
                    None,
                    work.cursor_domain,
                )?)));
            }
            return Ok(Output::Binary(format!(
                "scope=sample is_binary=true binary_hint={hint} file_size={} encoding=unknown line_count=unknown outline_status=unsupported_language slice=complete delivery=complete",
                source.end
            )));
        }
        other => other?,
    };
    for resolved in codecs {
        let codec = resolved.codec;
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
                    return Err(read::no_match(resolved));
                }
                return Err(format!(
                    "Line {line} is beyond end of file ({} lines)",
                    doc.total
                ));
            }
        }
        let result = doc.parse(&ext, config.enable_tree_sitter, work);
        work.check()?;
        let id = (query, source.id, resolved.codec.name(), resolved.source);
        let page = if let Some(target) = target {
            let selection = target.span(&doc, &ext, result);
            let (first, last) = (selection.first, selection.last);
            let facts = read::ReadFacts {
                encoding: resolved.codec.name(),
                encoding_source: resolved.source,
                encoding_warning: resolved.warning(),
                scope: "complete",
                content_hash: Some(doc.scan.hash.clone()),
                total_lines: Some(doc.total),
                observed_end: source.end,
                validation: "verified",
                match_line: doc.hit,
                offset_ignored: doc.hit.is_some() && target.line != 1,
                span: Some((first, last)),
                mode: selection.mode,
                enclosing_symbol: selection.symbol,
                fallback: selection.fallback,
            };
            let (Some(hash), Some(total)) = (&facts.content_hash, facts.total_lines) else {
                return Err("Missing verified read metadata".into());
            };
            let mut status = format!(
                "scope={} encoding={} content_hash={hash} total_lines={total}",
                facts.scope, facts.encoding
            );
            resolved.append_provenance(&mut status);
            if let Some(line) = facts.match_line {
                status.push_str(&format!(" match_line={line}"));
                if facts.offset_ignored {
                    status.push_str(" offset=ignored");
                }
            }
            status.push_str(&format!(" mode={}", facts.mode));
            if let Some(symbol) = &facts.enclosing_symbol {
                status.push_str(&format!(" enclosing_symbol={}", serde_json::json!(symbol)));
            } else if let Some(fallback) = facts.fallback {
                status.push_str(&format!(" fallback={fallback}"));
            }
            status.push_str(&format!(" span={first}-{last}"));
            let mut lines = Lines::default();
            let mut page = read::verified_page(
                id,
                status,
                doc.scan,
                continuation,
                config.output_bytes,
                work.cursor_domain,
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
                    Ok(Some(total))
                },
            )?;
            page.facts = Some(facts);
            page
        } else {
            let mut status = format!(
                "scope=complete encoding={} content_hash={} total_lines={}",
                resolved.codec.name(),
                doc.scan.hash,
                doc.total
            );
            resolved.append_provenance(&mut status);
            if source.fingerprint(work, 0, source.end)? != doc.scan {
                return Err(file::CHANGED.into());
            }
            let mut fallback = None;
            let mut fallback_limit = None;
            let outline_status;
            let items = match result {
                Ok(parsed) => {
                    outline_status = "ok";
                    status.push_str(" outline_status=ok");
                    parsed.into_symbols()
                }
                Err(reason) => {
                    let state = if reason == "unsupported_language" {
                        reason
                    } else {
                        "parse_failed"
                    };
                    let limit = if ext == "java" { 200 } else { 50 };
                    outline_status = state;
                    fallback = Some(reason);
                    fallback_limit = Some(limit);
                    status.push_str(&format!(
                        " outline_status={state} fallback={reason} text_fallback=true fallback_line_limit={limit}"
                    ));
                    doc.fallback(&ext, limit)
                }
            };
            if structured {
                let rows: Vec<_> = items
                    .into_iter()
                    .enumerate()
                    .map(|(index, symbol)| {
                        let change = changes.mark(&symbol);
                        OutlineRow {
                            index,
                            symbol,
                            change,
                        }
                    })
                    .collect();
                let facts = OverviewFacts {
                    scope: "complete",
                    validation: "verified",
                    encoding: resolved.codec.name(),
                    encoding_source: Some(resolved.source),
                    encoding_warning: resolved.warning(),
                    content_hash: Some(doc.scan.hash),
                    file_size: source.end,
                    is_binary: false,
                    binary_hint: None,
                    total_lines: Some(doc.total),
                    has_long_lines: Some(doc.long_lines > 0),
                    long_lines: Some(doc.long_lines),
                    max_length: Some(doc.longest),
                    threshold: config.max_line_length,
                    outline_status,
                    fallback,
                    fallback_line_limit: fallback_limit,
                    text_fallback: fallback.is_some(),
                    search_hints: hints(&ext),
                    symbols: rows.len(),
                    changed_symbols: rows.iter().filter(|r| r.change.is_some()).count(),
                };
                source.verify(false)?;
                work.check()?;
                return Ok(Output::Overview(Box::new(OverviewPage::new(
                    facts,
                    rows,
                    id,
                    continuation,
                    work.cursor_domain,
                )?)));
            }
            let items: Vec<_> = items
                .iter()
                .filter(|item| item.kind != "anonymous")
                .collect();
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
                work.cursor_domain,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn symbol(first: u64, last: u64) -> Symbol {
        Symbol {
            first,
            last,
            kind: "function",
            label: "f()".into(),
            name: Some("f".into()),
            parent: None,
        }
    }

    fn text_page(out: Output) -> read::Page {
        match out {
            Output::Text(page) => *page,
            Output::Binary(status) => panic!("unexpected binary output: {status}"),
            Output::Overview(_) => panic!("unexpected structured overview"),
        }
    }

    #[test]
    fn changes_parse_and_mark_interval_classification_matrix() {
        for invalid in [
            json!([[0, 1, "added"]]),
            json!([[5, 4, "modified"]]),
            json!([[1, 2, "deleted"]]),
        ] {
            let ranges: Vec<Range> = serde_json::from_value(invalid).unwrap();
            assert!(Changes::parse(&ranges).is_err());
        }

        let cases = [
            (
                "full added overlapped by modified",
                json!([[1, 10, "added"], [5, 15, "modified"]]),
                (1, 10),
                Some("modified"),
            ),
            (
                "full added overlapped by removed",
                json!([[1, 10, "added"], [5, 15, "removed"]]),
                (1, 10),
                Some("modified"),
            ),
            (
                "strictly enclosing added",
                json!([[1, 20, "added"]]),
                (5, 10),
                Some("added"),
            ),
            (
                "partial trailing added only",
                json!([[5, 10, "added"]]),
                (1, 10),
                Some("modified"),
            ),
            (
                "partial leading added only",
                json!([[1, 5, "added"]]),
                (1, 10),
                Some("modified"),
            ),
            (
                "mixed added and modified",
                json!([[1, 5, "added"], [6, 10, "modified"]]),
                (1, 10),
                Some("modified"),
            ),
            (
                "single-line symbol overlapping added",
                json!([[5, 10, "added"]]),
                (5, 5),
                Some("added"),
            ),
            (
                "single-line symbol immediately before range",
                json!([[5, 10, "added"]]),
                (4, 4),
                None,
            ),
            (
                "single-line symbol immediately after range",
                json!([[5, 10, "added"]]),
                (11, 11),
                None,
            ),
            (
                "disjoint modified ranges",
                json!([[1, 3, "modified"], [7, 10, "modified"]]),
                (1, 10),
                Some("modified"),
            ),
            (
                "disjoint removed ranges",
                json!([[1, 5, "removed"], [8, 12, "removed"]]),
                (1, 12),
                Some("removed"),
            ),
            (
                "added with untouched gap downgrades to modified",
                json!([[1, 3, "added"], [7, 10, "added"]]),
                (1, 10),
                Some("modified"),
            ),
            (
                "unsorted adjacent added ranges merge to cover symbol",
                json!([[6, 10, "added"], [1, 5, "added"]]),
                (1, 10),
                Some("added"),
            ),
        ];
        for (name, raw_ranges, (first, last), expected) in cases {
            let ranges: Vec<Range> = serde_json::from_value(raw_ranges).unwrap();
            let changes = Changes::parse(&ranges).unwrap();
            assert_eq!(changes.mark(&symbol(first, last)), expected, "{name}");
        }

        let dir = tempfile::tempdir().unwrap();
        let py = dir.path().join("outline.py");
        fs::write(
            &py,
            "def alpha():\n    return 1\n\ndef beta():\n    return 2\n",
        )
        .unwrap();
        let config = Config::from_env();
        let work = Work::for_test(&|| false);
        let overview: Overview = serde_json::from_value(json!({
            "absolute_file_path": py,
            "changed_lines": [[50, 60, "removed"], [100, 200, "modified"]]
        }))
        .unwrap();
        let page = text_page(run(&Query::Overview(overview), &work, &config).unwrap());
        let header = page.header(page.text.len());
        assert!(header.contains("symbols=2 changed_symbols=0"), "{header}");
        assert_eq!(
            page.text,
            "1-2 function - def alpha()\n4-5 function - def beta()\n"
        );
    }

    #[test]
    fn long_line_threshold_hints_table_and_context_window_backfill() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::from_env();
        config.max_line_length = 100;
        let work = Work::for_test(&|| false);

        let exact_100 = format!("{}{}\r\nok\r\n", "é".repeat(50), "🙂".repeat(50));
        let path = dir.path().join("notes.txt");
        fs::write(&path, exact_100).unwrap();
        let q_exact: Overview =
            serde_json::from_value(json!({ "absolute_file_path": path })).unwrap();
        let page_exact = text_page(run(&Query::Overview(q_exact), &work, &config).unwrap());
        let h_exact = page_exact.header(page_exact.text.len());
        assert!(
            h_exact.contains("has_long_lines=false long_lines=0 max_length=100 threshold=100"),
            "{h_exact}"
        );

        for over_101 in [
            format!("{}{}\r\nok\r\n", "é".repeat(50), "🙂".repeat(51)),
            format!("ok\r\n{}{}", "é".repeat(50), "🙂".repeat(51)),
        ] {
            fs::write(&path, over_101).unwrap();
            let q_over: Overview =
                serde_json::from_value(json!({ "absolute_file_path": path })).unwrap();
            let page_over = text_page(run(&Query::Overview(q_over), &work, &config).unwrap());
            let h_over = page_over.header(page_over.text.len());
            assert!(
                h_over.contains("has_long_lines=true long_lines=1 max_length=101 threshold=100"),
                "{h_over}"
            );
        }

        assert_eq!(hints("py"), &["def ", "class ", "import ", "from "]);
        assert_eq!(
            hints("js"),
            &["function ", "class ", "const ", "import ", "export "]
        );
        assert_eq!(hints("tsx"), hints("js"));
        assert_eq!(hints("rs"), &["fn ", "struct ", "impl ", "use "]);
        assert_eq!(hints("go"), &["func ", "type ", "import ", "package "]);
        assert!(hints("java").contains(&"@interface "));
        assert_eq!(hints("md"), &["# ", "## ", "### "]);
        assert_eq!(hints("markdown"), hints("md"));
        assert_eq!(hints("txt"), &["TODO", "FIXME", "NOTE", "HACK"]);

        fs::write(&path, "l1\nl2\nl3\nl4\nl5\n").unwrap();
        for (line, ctx, expected_span, expected_text) in [
            (3u64, 2u64, "span=2-3", "l2\nl3\n"),
            (3, 10, "span=1-5", "l1\nl2\nl3\nl4\nl5\n"),
            (5, 4, "span=2-5", "l2\nl3\nl4\nl5\n"),
        ] {
            let enc: Enclosing = serde_json::from_value(json!({
                "absolute_file_path": path,
                "line": line,
                "context_lines": ctx
            }))
            .unwrap();
            let page = text_page(run(&Query::Enclosing(enc), &work, &config).unwrap());
            let header = page.header(page.text.len());
            assert!(
                header.contains("mode=context_window fallback=unsupported_language"),
                "{header}"
            );
            assert!(header.contains(expected_span), "{header}");
            assert_eq!(page.text, expected_text);
        }
    }

    #[test]
    fn markdown_fences_headings_form_feed_and_fallback_limits() {
        let work = Work::for_test(&|| false);
        let md_names = |src: &str| -> Vec<(String, &'static str, u64, u64)> {
            let count = src.lines().count() as u64;
            markdown(src, count, &work)
                .unwrap()
                .into_iter()
                .map(|s| (s.label, s.kind, s.first, s.last))
                .collect()
        };

        // Line-leading inline triple-backtick code span must not open a fence.
        assert_eq!(
            md_names("# First\n```inline``` code span on a line\n## Second\nbody\n"),
            vec![("First".into(), "h1", 1, 4), ("Second".into(), "h2", 3, 4)]
        );

        // 0-3 leading spaces recognized; 4+ spaces is indented code.
        assert_eq!(
            md_names("# Zero\n # One\n  ## Two\n   ### Three\n    ## Four\n"),
            vec![
                ("Zero".into(), "h1", 1, 1),
                ("One".into(), "h1", 2, 5),
                ("Two".into(), "h2", 3, 5),
                ("Three".into(), "h3", 4, 5),
            ]
        );

        // Closing fence with info string, 4-space fences, unclosed fence, mismatched fence.
        assert_eq!(
            md_names("# Top\n\n```\n```python\n# Inside\n```\n\n# After\n"),
            vec![("Top".into(), "h1", 1, 7), ("After".into(), "h1", 8, 8)]
        );
        assert_eq!(
            md_names("# A\n\n    ```\n# B\n```\n# C\n"),
            vec![("A".into(), "h1", 1, 3), ("B".into(), "h1", 4, 6)]
        );
        assert_eq!(
            md_names("# A\n\n```\n# B\n    ```\n# C\n"),
            vec![("A".into(), "h1", 1, 6)]
        );
        assert_eq!(
            md_names("# A\n\n```\n# B\n# C\n"),
            vec![("A".into(), "h1", 1, 5)]
        );
        assert_eq!(
            md_names("~~~\n```\n# B\n~~~\n# A\n"),
            vec![("A".into(), "h1", 5, 5)]
        );
        assert_eq!(
            md_names("# Title\nline\x0cwith ff\n## Next\nbody\n"),
            vec![("Title".into(), "h1", 1, 4), ("Next".into(), "h2", 3, 4)]
        );

        // Bare ATX heading `#\n` ends previous section; `#hashtag` and 7-hash `#######` do not.
        let dir = tempfile::tempdir().unwrap();
        let config = Config::from_env();
        let bare_md = dir.path().join("bare.md");
        fs::write(&bare_md, "# A\nbody\n#\nother\n#hashtag\n####### seven\n").unwrap();
        let bare_ov: Overview =
            serde_json::from_value(json!({ "absolute_file_path": bare_md })).unwrap();
        let bare_page = text_page(run(&Query::Overview(bare_ov), &work, &config).unwrap());
        assert_eq!(bare_page.text, "1-2 h1 - A\n3-6 h1 - h1\n");
        let bare_enc: Enclosing = serde_json::from_value(json!({
            "absolute_file_path": bare_md,
            "line": 4
        }))
        .unwrap();
        let bare_enc_page = text_page(run(&Query::Enclosing(bare_enc), &work, &config).unwrap());
        let bare_enc_hdr = bare_enc_page.header(bare_enc_page.text.len());
        assert!(
            bare_enc_hdr.contains("mode=enclosing enclosing_symbol=\"#\" span=3-6"),
            "{bare_enc_hdr}"
        );

        // Form feed `\x0c` in code does not shift overview, read_enclosing, or semantic spans.
        let ff_py = dir.path().join("ff.py");
        fs::write(&ff_py, "s = \"a\x0cb\"\ndef target():\n    return 42\n").unwrap();
        let ff_enc: Enclosing = serde_json::from_value(json!({
            "absolute_file_path": ff_py,
            "line": 3
        }))
        .unwrap();
        let ff_enc_page = text_page(run(&Query::Enclosing(ff_enc), &work, &config).unwrap());
        assert!(
            ff_enc_page
                .header(ff_enc_page.text.len())
                .contains("enclosing_symbol=\"def target()\" span=2-3")
        );
        assert_eq!(ff_enc_page.text, "def target():\n    return 42\n");

        let ff_sem: read::Query = serde_json::from_value(json!({
            "absolute_file_path": ff_py,
            "mode": "semantic",
            "offset": 3
        }))
        .unwrap();
        let ff_sem_page = text_page(run(&Query::Semantic(ff_sem), &work, &config).unwrap());
        assert!(
            ff_sem_page
                .header(ff_sem_page.text.len())
                .contains("mode=semantic enclosing_symbol=\"def target()\" span=2-3")
        );
        assert_eq!(ff_sem_page.text, "def target():\n    return 42\n");

        // Document::fallback 50-line non-Java cap vs 200-line Java cap + modifier & @interface matching.
        let mut disabled = Config::from_env();
        disabled.enable_tree_sitter = false;
        let many_py = dir.path().join("many.py");
        let py_100: String = (0..100).map(|i| format!("def func{i}():\n")).collect();
        fs::write(&many_py, py_100).unwrap();
        let py_ov: Overview =
            serde_json::from_value(json!({ "absolute_file_path": many_py })).unwrap();
        let py_fb = text_page(run(&Query::Overview(py_ov), &work, &disabled).unwrap());
        let py_hdr = py_fb.header(py_fb.text.len());
        assert!(
            py_hdr.contains("fallback=disabled text_fallback=true fallback_line_limit=50")
                && py_hdr.contains("symbols=50"),
            "{py_hdr}"
        );
        assert!(py_fb.text.contains("50-50 text - def func49():\n"));
        assert!(!py_fb.text.contains("func50"));

        let java_path = dir.path().join("Service.java");
        let mut java_lines = vec![
            "import java.util.List;".to_owned(),
            "public class Service {".to_owned(),
            "    private interface Handler {}".to_owned(),
            "    protected enum Status { OK, FAIL }".to_owned(),
            "@interface Transactional {}".to_owned(),
            "public @interface Audited {}".to_owned(),
        ];
        while java_lines.len() < 210 {
            java_lines.push(format!("class Extra{} {{}}", java_lines.len() + 1));
        }
        fs::write(&java_path, java_lines.join("\n")).unwrap();
        let java_ov: Overview =
            serde_json::from_value(json!({ "absolute_file_path": java_path })).unwrap();
        let java_fb = text_page(run(&Query::Overview(java_ov), &work, &disabled).unwrap());
        let java_hdr = java_fb.header(java_fb.text.len());
        assert!(
            java_hdr.contains("fallback_line_limit=200") && java_hdr.contains("symbols=200"),
            "{java_hdr}"
        );
        for expected in [
            "1-1 text - import java.util.List;",
            "2-2 text - public class Service {",
            "3-3 text - private interface Handler {}",
            "4-4 text - protected enum Status { OK, FAIL }",
            "5-5 text - @interface Transactional {}",
            "6-6 text - public @interface Audited {}",
            "200-200 text - class Extra200 {}",
        ] {
            assert!(java_fb.text.contains(expected), "missing {expected}");
        }
        assert!(!java_fb.text.contains("Extra201"));
    }
}
