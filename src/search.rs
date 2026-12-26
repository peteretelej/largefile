use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
};

use encodify::base64::URL_SAFE_NO_PAD;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    config::Config,
    file::{self, DeclaredEncoding, INVALID, ResolvedCodec, Source},
    read::{Lines, Literal},
    server::Work,
    walk::{self, Entry, Report, Walk},
};

const STALE: &str = "Invalid or stale continuation. Restart with the original arguments";
const LINE_LIMIT: usize = 256 * 1024;
const TOO_LONG: &str = "regex_line_limit";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase", try_from = "String")]
enum Mode {
    Literal,
    Regex,
}

impl TryFrom<String> for Mode {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "literal" => Ok(Self::Literal),
            "regex" => Ok(Self::Regex),
            _ => Err("Use literal or regex mode"),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    paths: Vec<PathBuf>,
    pattern: String,
    mode: Mode,
    #[serde(default)]
    case_sensitive: bool,
    include_pattern: Option<String>,
    #[serde(default)]
    include_hidden: bool,
    respect_gitignore: Option<bool>,
    context_lines: Option<usize>,
    #[serde(default)]
    invert: bool,
    max_results: Option<usize>,
    #[serde(default)]
    count_only: bool,
    #[serde(default)]
    locations_only: bool,
    #[serde(skip_serializing)]
    continuation: Option<String>,
    #[serde(
        default,
        deserialize_with = "DeclaredEncoding::deserialize_option",
        skip_serializing_if = "Option::is_none"
    )]
    encoding: Option<DeclaredEncoding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyQuery {
    absolute_file_path: PathBuf,
    #[serde(default, deserialize_with = "DeclaredEncoding::deserialize_option")]
    encoding: Option<DeclaredEncoding>,
    pattern: String,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    case_sensitive: bool,
    #[serde(default)]
    fuzzy: bool,
    context_lines: Option<usize>,
    #[serde(default)]
    invert: bool,
    max_results: Option<usize>,
    #[serde(default)]
    count_only: bool,
    #[serde(default)]
    locations_only: bool,
    continuation: Option<String>,
}

impl TryFrom<LegacyQuery> for Query {
    type Error = String;

    fn try_from(q: LegacyQuery) -> Result<Self, Self::Error> {
        if q.fuzzy {
            return Err(
                "Fuzzy content search was removed in 2.0. Omit fuzzy or use search with mode=literal or mode=regex"
                    .into(),
            );
        }
        walk::validate(&q.absolute_file_path)?;
        if std::fs::metadata(&q.absolute_file_path).is_ok_and(|meta| meta.is_dir()) {
            return Err("Path is a directory. Use search for directory searches".into());
        }
        Ok(Self {
            paths: vec![q.absolute_file_path],
            pattern: q.pattern,
            mode: if q.regex { Mode::Regex } else { Mode::Literal },
            case_sensitive: q.case_sensitive,
            include_pattern: None,
            // Single-file search_content has no hidden/gitignore flags, so search
            // the explicitly named file (including dotfiles and gitignored logs).
            include_hidden: true,
            respect_gitignore: Some(false),
            context_lines: q.context_lines,
            invert: q.invert,
            max_results: q.max_results,
            count_only: q.count_only,
            locations_only: q.locations_only,
            continuation: q.continuation,
            encoding: q.encoding,
        })
    }
}

// Only a digest of a walked candidate can select it. The token never supplies
// a path to open. A zero line denotes the start of an unchecked file.
#[derive(Serialize, Deserialize)]
struct Cursor(String, u64, String);

impl Cursor {
    fn verified(key: &str, line: u64, identity: &str) -> Self {
        let tag = digest(
            Sha256::new()
                .chain_update(key)
                .chain_update(line.to_le_bytes())
                .chain_update(identity),
        );
        Self(key.to_owned(), line, tag)
    }
    fn parse(token: &str) -> Result<Self, &'static str> {
        if token.len() > 256 {
            return Err(STALE);
        }
        let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| STALE)?;
        let cursor: Self = serde_json::from_slice(&bytes).map_err(|_| STALE)?;
        if cursor.0.len() != 43
            || (cursor.1 == 0 && !cursor.2.is_empty())
            || (cursor.1 != 0 && cursor.2.len() != 43)
        {
            return Err(STALE);
        }
        Ok(cursor)
    }
    fn token(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!(r#"["{}",{},"{}"]"#, self.0, self.1, self.2))
    }
}

fn digest(hash: Sha256) -> String {
    URL_SAFE_NO_PAD.encode(hash.finalize())
}

fn recovery_path(path: &Path) -> String {
    // Keep the whole JSON string in one whitespace-delimited status field.
    let quoted = serde_json::Value::String(walk::display(path)).to_string();
    let mut field = String::with_capacity(quoted.len());
    for c in quoted.chars() {
        if c.is_whitespace() {
            field.push_str(&format!(r"\u{:04x}", c as u32));
        } else {
            field.push(c);
        }
    }
    field
}

#[derive(Serialize)]
struct ContextLine {
    line: u64,
    text: String,
}

#[derive(Serialize)]
pub struct MatchRow {
    root: usize,
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    matches: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    context: Vec<ContextLine>,
    provisional: bool,
}

struct Row {
    group: String,
    location: String,
    detail: String,
    line: u64,
    cursor: Option<Cursor>,
    facts: MatchRow,
}

#[derive(Serialize)]
pub struct Stop {
    reason: &'static str,
    unchecked_root: usize,
    unchecked: Option<PathBuf>,
    retry: &'static str,
    restart_line: Option<u64>,
    checked_lines: Option<[u64; 2]>,
}

#[derive(Default)]
pub struct Page {
    status: String,
    rows: Vec<Row>,
    next: Option<Cursor>,
    omitted_line: Option<u64>,
    pub observed: u64,
    pub files: usize,
    stop: Option<String>,
    bytes: usize,
    pub report: Report,
    pub scope: &'static str,
    pub incomplete: Option<Stop>,
    pub codec: Option<ResolvedCodec>,
}

impl Page {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    fn append(
        &mut self,
        location: (usize, &Path),
        cursor: Cursor,
        identity: Option<&str>,
        matches: Matches,
        count_only: bool,
        slots: usize,
    ) -> Result<(), String> {
        let verified = |line| identity.map(|id| Cursor::verified(&cursor.0, line, id));
        let (root, path) = location;
        let group = format!("[{root}] {:?}", walk::display(path));
        let provisional = identity.is_none();
        if cursor.1 != 0
            && (verified(cursor.1).is_none_or(|c| c.2 != cursor.2)
                || matches.selected == 0
                || !count_only && matches.hits.first().is_none_or(|h| h.line != cursor.1))
        {
            return Err(STALE.into());
        }
        self.files += usize::from(identity.is_some());
        self.observed += matches.selected;
        if let Some(line) = matches
            .omitted
            .or((count_only && matches.selected > 0 && slots == 0).then_some(1))
        {
            if identity.is_none() {
                self.omitted_line = Some(line);
            } else if self.next.is_none() {
                self.next = verified(line);
            }
        }
        if count_only && matches.selected > 0 && slots > 0 {
            let text = format!("{group} matches={}", matches.selected);
            self.bytes += text.len();
            self.rows.push(Row {
                group: String::new(),
                detail: text.clone(),
                location: text,
                line: 1,
                cursor: verified(1),
                facts: MatchRow {
                    root,
                    path: path.to_owned(),
                    line: None,
                    column: None,
                    matches: Some(matches.selected),
                    snippet: None,
                    context: vec![],
                    provisional,
                },
            });
        } else {
            for hit in matches.hits {
                self.bytes += hit.detail.len();
                self.rows.push(Row {
                    group: group.clone(),
                    location: hit.location,
                    detail: hit.detail,
                    line: hit.line,
                    cursor: verified(hit.line),
                    facts: MatchRow {
                        root,
                        path: path.to_owned(),
                        line: Some(hit.line),
                        column: Some(hit.column),
                        matches: None,
                        snippet: hit.snippet,
                        context: hit.context,
                        provisional,
                    },
                });
            }
        }
        Ok(())
    }

    pub fn render(&self, n: usize, compact: bool) -> String {
        let mut text = format!("{} shown={n}", self.status);
        let (delivery, continuation, omitted_line) = self.delivery(n, compact);
        if let Some(line) = omitted_line {
            text.push_str(&format!(" omitted_line={line}"));
        }
        if compact {
            text.push_str(" snippets=omitted follow_up=read_content");
        }
        text.push_str(&format!(" delivery={delivery}"));
        if let Some(token) = continuation {
            text.push_str(&format!(" continuation={token}"));
        }
        let mut group = "";
        for row in &self.rows[..n] {
            if group != row.group {
                group = &row.group;
                text.push('\n');
                text.push_str(group);
            }
            text.push('\n');
            text.push_str(if compact { &row.location } else { &row.detail });
        }
        text
    }

    pub fn delivery(&self, n: usize, compact: bool) -> (&'static str, Option<String>, Option<u64>) {
        let pending = self
            .rows
            .get(n)
            .and_then(|row| row.cursor.as_ref())
            .or(self.next.as_ref());
        // Serialization can omit provisional rows before the scan's result limit.
        let omitted = self.rows[n..]
            .iter()
            .find(|row| row.cursor.is_none())
            .map(|row| row.line)
            .or(self.omitted_line);
        let clipped = compact || pending.map_or(omitted.is_some(), |cursor| cursor.1 != 0);
        (
            if clipped { "clipped" } else { "complete" },
            pending.map(Cursor::token),
            omitted,
        )
    }

    pub fn facts(&self, n: usize) -> impl Iterator<Item = &MatchRow> {
        self.rows[..n].iter().map(|row| &row.facts)
    }

    pub fn first_provisional(&self) -> Option<usize> {
        self.rows.iter().position(|row| row.cursor.is_none())
    }

    pub fn has_snippets(&self) -> bool {
        self.rows
            .first()
            .is_some_and(|row| row.facts.snippet.is_some())
    }
}

struct Matcher<'a> {
    query: &'a Query,
    expression: Option<Regex>,
    work: &'a Work<'a>,
    chars: usize,
    context: usize,
}

impl Matcher<'_> {
    fn locate(&self, text: &str) -> Option<usize> {
        match &self.expression {
            Some(re) => re.find(text).map(|m| m.start()),
            None => text.find(&self.query.pattern),
        }
    }
}

fn snippet(text: &str, hit: usize, limit: usize, prior: bool) -> String {
    let start = if limit == 1 {
        hit
    } else {
        text[..hit]
            .char_indices()
            .rev()
            .nth((limit / 2).saturating_sub(1))
            .map_or(0, |(i, _)| i)
    };
    let end = text[start..]
        .char_indices()
        .nth(limit)
        .map_or(text.len(), |(i, _)| start + i);
    let mut result = String::new();
    if start > 0 || prior {
        result.push('…');
    }
    result.push_str(&text[start..end]);
    if end < text.len() {
        result.push('…');
    }
    result
}

#[derive(Default)]
struct Line {
    carry: Literal,
    text: String,
    chars: usize,
    hit: Option<(usize, String)>,
}

impl Line {
    fn feed(&mut self, m: &Matcher<'_>, piece: &str, end: bool) -> Result<(), String> {
        if m.query.mode == Mode::Regex {
            if self.text.len() + piece.len() > LINE_LIMIT {
                return Err(TOO_LONG.into());
            }
            self.text.push_str(piece);
            if end {
                m.work.check()?;
                self.hit = m.locate(&self.text).map(|at| {
                    (
                        self.text[..at].chars().count() + 1,
                        snippet(&self.text, at, m.chars, false),
                    )
                });
                m.work.check()?;
            }
        } else if self.hit.is_none() {
            self.chars += piece.chars().count();
            // Retain the leading context plus either a split pattern or a pending snippet.
            let overlap = (m.chars / 2 + m.query.pattern.len().max(m.chars)) * 4;
            self.hit = self.carry.find(piece, end, overlap, |window| {
                let at = m.locate(window)?;
                if !end && window[at..].chars().nth(m.chars).is_none() {
                    return None;
                }
                let column = self.chars - window[at..].chars().count() + 1;
                let prior = column - 1 > window[..at].chars().count();
                Some((column, snippet(window, at, m.chars, prior)))
            });
            if (m.context > 0 || m.query.invert) && self.text.len() <= m.chars * 4 {
                self.text.extend(piece.chars().take(m.chars + 1));
            }
        }
        Ok(())
    }
}

struct Hit {
    line: u64,
    location: String,
    detail: String,
    column: usize,
    snippet: Option<String>,
    context: Vec<ContextLine>,
}

#[derive(Default)]
struct Matches {
    selected: u64,
    omitted: Option<u64>,
    hits: Vec<Hit>,
    before: VecDeque<ContextLine>,
    after: usize,
    bytes: usize,
}

enum Coverage {
    Complete(String),
    LineLimit(u64),
}

impl Matches {
    fn record(&mut self, m: &Matcher<'_>, line: u64, current: Line, limit: usize, budget: usize) {
        let q = m.query;
        let selected = current.hit.is_some() != q.invert;
        self.selected += u64::from(selected);
        if q.count_only || self.omitted.is_some() {
            return;
        }
        if selected {
            if self.hits.len() >= limit || self.bytes > budget {
                self.omitted = Some(line);
                return;
            }
            let (column, text) = current
                .hit
                .unwrap_or_else(|| (1, snippet(&current.text, 0, m.chars, false)));
            let location = format!("{line}:{column}");
            let mut context = Vec::new();
            let detail = if q.locations_only {
                location.clone()
            } else {
                context.extend(self.before.drain(..));
                let mut detail = context
                    .iter()
                    .map(|c| format!("{}- {}\n", c.line, c.text))
                    .collect::<String>();
                detail.push_str(&format!("{location} {text}"));
                self.after = m.context;
                detail
            };
            self.bytes += detail.len();
            self.hits.push(Hit {
                line,
                location,
                detail,
                column,
                snippet: (!q.locations_only).then_some(text),
                context,
            });
        } else if m.context > 0 && !q.locations_only {
            let text = snippet(&current.text, 0, m.chars, false);
            if self.after > 0
                && let Some(last) = self.hits.last_mut()
            {
                self.after -= 1;
                self.bytes += text.len();
                last.detail.push_str(&format!("\n{line}- {text}"));
                last.context.push(ContextLine { line, text });
            } else {
                if self.before.len() == m.context {
                    self.before.pop_front();
                }
                self.before.push_back(ContextLine { line, text });
            }
        }
    }
}

impl Matcher<'_> {
    fn scan(
        &self,
        entry: &Entry,
        start: u64,
        limit: usize,
        budget: usize,
    ) -> Result<(Matches, Coverage, ResolvedCodec), String> {
        let mut source = Source::discovered(&entry.path)?;
        for resolved in source.resolve_codecs(self.query.encoding)? {
            let codec = resolved.codec;
            let mut matches = Matches::default();
            let mut lines = Lines::default();
            let mut current = Line::default();
            let mut checked = 0;
            let mut interrupted = false;
            let mut feed = |line, piece: &str, end| {
                if line < start.saturating_sub(self.context as u64) {
                    return Ok(());
                }
                current.feed(self, piece, end)?;
                if end {
                    checked = line;
                    let finished = std::mem::take(&mut current);
                    if line >= start || finished.hit.is_some() == self.query.invert {
                        matches.record(self, line, finished, limit, budget);
                    }
                }
                Ok(())
            };
            let scan = source.stream(self.work, codec, 0, |text| {
                match lines.feed(text, &mut feed) {
                    Err(e) if e == TOO_LONG => {
                        interrupted = true;
                        Ok(false)
                    }
                    other => other.map(|_| true),
                }
            });
            let scan = match scan {
                Err(e) if e == INVALID => continue,
                other => other?,
            };
            if !interrupted && let Some(last) = lines.final_line() {
                feed(last, "", true)?;
            }
            if source.fingerprint(self.work, 0, scan.until)? != scan {
                return Err(file::CHANGED.into());
            }
            source.verify(false)?;
            self.work.check()?;
            if interrupted {
                return Ok((matches, Coverage::LineLimit(checked + 1), resolved));
            }
            let mut identity = Sha256::new().chain_update(scan.hash);
            for n in source.id {
                identity.update(n.to_le_bytes());
            }
            identity.update(resolved.codec.name().as_bytes());
            identity.update([0]);
            identity.update(resolved.source.as_str().as_bytes());
            return Ok((matches, Coverage::Complete(digest(identity)), resolved));
        }
        Err(INVALID.into())
    }
}

pub enum SearchError {
    InvalidQuery(String),
    Operation(String),
}

pub fn run(q: Query, work: &Work<'_>, config: &Config) -> Result<Page, String> {
    run_checked(q, work, config).map_err(|error| match error {
        SearchError::InvalidQuery(reason) | SearchError::Operation(reason) => reason,
    })
}

pub fn run_checked(q: Query, work: &Work<'_>, config: &Config) -> Result<Page, SearchError> {
    use SearchError::{InvalidQuery, Operation};
    let work = &work.with_timing(q.mode == Mode::Regex);
    if q.paths.is_empty() || q.pattern.is_empty() || q.pattern.chars().count() > 8192 {
        return Err(InvalidQuery(
            "Supply nonempty paths and a pattern of 1 to 8192 characters".into(),
        ));
    }
    for path in &q.paths {
        walk::validate(path).map_err(InvalidQuery)?;
    }
    if q.encoding.is_some() && q.paths.len() != 1 {
        return Err(InvalidQuery(
            "Use --encoding with a single file path".into(),
        ));
    }
    if q.count_only && q.locations_only {
        return Err(InvalidQuery(
            "Choose either count_only or locations_only".into(),
        ));
    }
    if q.max_results.is_some_and(|n| !(1..=500).contains(&n))
        || q.context_lines.is_some_and(|n| n > 50)
    {
        return Err(InvalidQuery(
            "Use 1 to 500 results and 0 to 50 context lines".into(),
        ));
    }
    let include = walk::glob(q.include_pattern.as_deref().unwrap_or("*")).map_err(InvalidQuery)?;
    let walk = Walk {
        config,
        work,
        include_hidden: q.include_hidden,
        respect_gitignore: q.respect_gitignore.unwrap_or(config.respect_gitignore),
        traversal: if q.encoding.is_some() {
            walk::Traversal::SearchFile(&include)
        } else {
            walk::Traversal::Search(&include)
        },
        max_depth: usize::MAX,
    };
    let mut resume = q
        .continuation
        .as_deref()
        .map(Cursor::parse)
        .transpose()
        .map_err(|reason| Operation(reason.into()))?;
    let binding = Sha256::new().chain_update(work.cursor_domain).chain_update(
        serde_json::to_vec(&(&q, walk.respect_gitignore, &config.ignored_dirs))
            .map_err(|e| Operation(e.to_string()))?,
    );
    if work.check().is_err() {
        return Ok(Page {
            status: "scope=incomplete observed_matches=0 reason=timeout unchecked_root=1 retry=raise_timeout".into(),
            scope: "incomplete",
            incomplete: Some(Stop { reason: "timeout", unchecked_root: 1, unchecked: None, retry: "raise_timeout", restart_line: None, checked_lines: None }),
            ..Page::default()
        });
    }
    let expression = match q.mode {
        Mode::Literal if q.case_sensitive => None,
        _ => {
            let pattern = if q.mode == Mode::Literal {
                regex::escape(&q.pattern)
            } else {
                q.pattern.clone()
            };
            Some(
                RegexBuilder::new(&pattern)
                    .case_insensitive(!q.case_sensitive)
                    .size_limit(512 * 1024)
                    .dfa_size_limit(1024 * 1024)
                    .build()
                    .map_err(|e| InvalidQuery(format!("Invalid or unsupported expression. {e}")))?,
            )
        }
    };
    let single = q.paths.len() == 1 && q.paths[0].is_file();
    let limit = q
        .max_results
        .unwrap_or(if single { 20 } else { config.max_results });
    let matcher = Matcher {
        query: &q,
        expression,
        work,
        chars: config.snippet_chars.min(8192),
        context: if q.locations_only || q.count_only {
            0
        } else {
            q.context_lines.unwrap_or(if single { 2 } else { 0 })
        },
    };
    let mut seen = HashSet::new();
    let mut report = Report::default();
    let mut page = Page::default();
    let mut visited = 0;
    for (index, path) in q.paths.iter().enumerate() {
        let root = index + 1;
        let result = walk.visit(path, &mut report, |entry, report| {
            if q.paths.len() > 1 && !seen.insert(entry.path.clone()) {
                report.overlaps += 1;
                return Ok(true);
            }
            let key = digest(
                binding
                    .clone()
                    .chain_update(root.to_le_bytes())
                    .chain_update(entry.path.as_os_str().as_encoded_bytes()),
            );
            if resume.as_ref().is_some_and(|c| c.0 != key) {
                return Ok(true);
            }
            let cursor = resume
                .take()
                .unwrap_or_else(|| Cursor(key, 0, String::new()));
            let stop = |reason: &'static str| {
                let retry = match reason {
                    TOO_LONG => "use_literal_or_read_content",
                    "timeout" => "raise_timeout_or_use_literal",
                    _ => "narrow_paths",
                };
                let unchecked = if reason == TOO_LONG {
                    recovery_path(&entry.relative)
                } else {
                    walk::label(&entry.relative)
                };
                (
                    format!(
                        "reason={reason} unchecked_root={root} unchecked={unchecked} retry={retry}"
                    ),
                    Stop {
                        reason,
                        unchecked_root: root,
                        unchecked: Some(entry.relative.clone()),
                        retry,
                        restart_line: None,
                        checked_lines: None,
                    },
                )
            };
            if visited == config.max_files {
                if page.next.is_none() {
                    page.next = Some(cursor);
                }
                let (message, facts) = stop("file_limit");
                page.stop = Some(message);
                page.incomplete = Some(facts);
                return Ok(false);
            }
            visited += 1;
            let slots = if page.bytes > config.output_bytes || page.next.is_some() {
                0
            } else {
                limit.saturating_sub(page.len())
            };
            let scan = matcher.scan(
                &entry,
                cursor.1,
                slots,
                config.output_bytes.saturating_sub(page.bytes),
            );
            let (matches, coverage, resolved) = match scan {
                Ok(data) => data,
                Err(reason) if reason != file::CHANGED && work.check().is_err() => {
                    let (message, mut facts) = stop("timeout");
                    facts.restart_line = Some(cursor.1.max(1));
                    page.incomplete = Some(facts);
                    page.stop = Some(format!("{} restart_line={}", message, cursor.1.max(1)));
                    if page.next.is_none() {
                        page.next = Some(cursor);
                    }
                    return Ok(false);
                }
                Err(_) if cursor.1 != 0 => return Err(STALE.into()),
                Err(reason) if q.encoding.is_some() => return Err(reason),
                Err(reason) => {
                    if reason == file::BINARY {
                        report.binary(&entry.path);
                    } else if reason == file::AMBIGUOUS {
                        report.skipped += 1;
                        report.issue(&entry.path, "ambiguous_nul");
                    } else if reason == file::DENIED {
                        report.denied += 1;
                        report.issue(&entry.path, "denied");
                    } else if reason == file::MISSING {
                        report.absent += 1;
                        report.issue(&entry.path, "absent");
                    } else if reason == file::CHANGED {
                        report.skipped += 1;
                        report.issue(&entry.path, "changed");
                    } else {
                        report.skipped += 1;
                        report.issue(&entry.path, "unreadable");
                    }
                    return Ok(true);
                }
            };
            if single {
                page.codec = Some(resolved);
            }
            if resolved.warning().is_some() {
                report.issue(&entry.path, "inferred_encoding");
            }
            let identity = match coverage {
                Coverage::Complete(id) => Some(id),
                Coverage::LineLimit(line) => {
                    let checked = if line == 1 {
                        "none".to_owned()
                    } else {
                        format!("1-{}", line - 1)
                    };
                    let (message, mut facts) = stop(TOO_LONG);
                    facts.restart_line = Some(line);
                    facts.checked_lines = (line > 1).then(|| [1, line - 1]);
                    page.incomplete = Some(facts);
                    page.stop = Some(format!(
                        "{} evidence=provisional checked_lines={checked} restart_line={line}",
                        message
                    ));
                    None
                }
            };
            page.append(
                (root, &entry.relative),
                cursor,
                identity.as_deref(),
                matches,
                q.count_only,
                slots,
            )?;
            Ok(page.stop.is_none())
        });
        if let Err(e) = result {
            if work.check().is_ok() || e == STALE {
                return Err(Operation(e));
            }
            page.stop = Some(format!(
                "reason=timeout unchecked_root={root} retry=narrow_paths_or_raise_timeout"
            ));
            page.incomplete = Some(Stop {
                reason: "timeout",
                unchecked_root: root,
                unchecked: None,
                retry: "narrow_paths_or_raise_timeout",
                restart_line: None,
                checked_lines: None,
            });
        }
        if page.stop.is_some() {
            break;
        }
    }
    if resume.is_some() && page.stop.is_none() {
        return Err(Operation(STALE.into()));
    }
    let complete = page.stop.is_none() && !report.incomplete();
    let scope = if !complete {
        "incomplete"
    } else if q.continuation.is_some() {
        "suffix"
    } else {
        "complete"
    };
    let count = if scope == "complete" {
        "total_matches"
    } else {
        "observed_matches"
    };
    page.status = format!(
        "scope={scope} {count}={} files_searched={} {}",
        page.observed,
        page.files,
        report.summary()
    );
    if let Some(resolved) = page.codec
        && (q.encoding.is_some() || resolved.warning().is_some())
    {
        page.status
            .push_str(&format!(" encoding={}", resolved.codec.name()));
        resolved.append_provenance(&mut page.status);
    }
    if let Some(stop) = &page.stop {
        page.status.push(' ');
        page.status.push_str(stop);
    }
    if q.continuation.is_some() {
        page.status.push_str(" counts=from_cursor");
    }
    if q.continuation.is_some() || page.next.is_some() || !page.rows.is_empty() {
        page.status.push_str(" tree=live");
    }
    page.scope = scope;
    report.visited = visited;
    page.report = report;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn mixed_scan_with_restored_timestamp_cannot_prove_absence_or_resume() {
        use std::{
            cell::Cell,
            io::{Seek, SeekFrom, Write},
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        let early = file::BLOCK / 2;
        let late = file::BLOCK * 12;
        for resume in [false, true] {
            let mut bytes = vec![b'x'; file::BLOCK * 16];
            let mut args = json!({"paths":[path],"pattern":"FOUND","mode":"literal",
                "case_sensitive":true,"respect_gitignore":false,"locations_only":true,
                "max_results":1});
            if resume {
                // The mixed stream would exactly match the original cursor's digest.
                bytes[..12].copy_from_slice(b"FOUND\nFOUND\n");
                fs::write(&path, &bytes).unwrap();
                let page = run(
                    serde_json::from_value(args.clone()).unwrap(),
                    &Work::for_test(&|| false),
                    &config,
                )
                .unwrap();
                args["continuation"] = json!(page.next.unwrap().token());
            }
            bytes[late..late + 5].copy_from_slice(b"FOUND");
            fs::write(&path, &bytes).unwrap();
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            let checks = Cell::new(0);
            let move_hit = || {
                checks.set(checks.get() + 1);
                // Two setup checks, then one per block in this literal file scan.
                if checks.get() == 8 {
                    let mut writer = fs::File::options().write(true).open(&path).unwrap();
                    writer.seek(SeekFrom::Start(early as u64)).unwrap();
                    writer.write_all(b"FOUND").unwrap();
                    writer.seek(SeekFrom::Start(late as u64)).unwrap();
                    writer.write_all(b"xxxxx").unwrap();
                    writer.set_modified(modified).unwrap();
                }
                false
            };
            let result = run(
                serde_json::from_value(args).unwrap(),
                &Work::for_test(&move_hit),
                &config,
            );
            let metadata = fs::metadata(&path).unwrap();
            assert_eq!(metadata.modified().unwrap(), modified);
            assert_eq!(metadata.len(), bytes.len() as u64);
            assert_eq!(&fs::read(&path).unwrap()[early..early + 5], b"FOUND");
            if resume {
                assert_eq!(result.err().as_deref(), Some(STALE));
            } else {
                let page = result.unwrap();
                assert!(page.status.contains("scope=incomplete"));
                assert!(page.status.contains("issue=changed"));
                assert!(!page.status.contains("total_matches"));
                assert!(page.next.is_none());
            }
        }
    }

    #[test]
    fn regex_line_limit_preserves_only_provisional_observations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        config.output_bytes = 8000;
        config.snippet_chars = 500;
        let work = Work::for_test(&|| false);
        let mut args = json!({"paths":[path],"pattern":"alpha","mode":"regex",
            "max_results":1,"respect_gitignore":false});
        let search = |args| run(serde_json::from_value(args).unwrap(), &work, &config);
        fs::write(&path, "alpha\nalpha\n").unwrap();
        let token = search(args.clone()).unwrap().next.unwrap().token();
        fs::write(
            &path,
            format!("alpha\nalpha\n{}alpha\nalpha", "x".repeat(LINE_LIMIT)),
        )
        .unwrap();
        let page = search(args.clone()).unwrap();
        let text = page.render(1, false);
        assert!(text.contains("scope=incomplete observed_matches=2 files_searched=0"));
        assert!(text.contains("reason=regex_line_limit"));
        assert!(text.contains("evidence=provisional checked_lines=1-2 restart_line=3"));
        assert!(text.contains("1:1 alpha") && text.contains("delivery=clipped"));
        assert!(
            !text.contains("continuation=") && !page.render(0, false).contains("continuation=")
        );
        args["continuation"] = json!(token);
        assert_eq!(search(args.clone()).err().as_deref(), Some(STALE));
        args.as_object_mut().unwrap().remove("continuation");
        args["count_only"] = json!(true);
        let count = search(args).unwrap().render(1, false);
        assert!(count.contains("delivery=complete") && count.ends_with(" matches=2"));
    }

    #[test]
    fn line_identity_survives_display_and_file_limits() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "start\r🌎.*🌎.*\n🌎.*\r\nend").unwrap();
        fs::write(dir.path().join("b"), "🌎.*").unwrap();
        let mut config = Config::from_env();
        config.max_files = 1;
        config.output_bytes = 8000;
        config.ignored_dirs.clear();
        let work = Work::for_test(&|| false);
        let mut args = json!({"paths":[dir.path()],"pattern":"🌎.*","mode":"literal","max_results":1,
            "include_hidden":true,"respect_gitignore":false,"locations_only":true});
        for (expected, observed) in [("1:7", 2), ("2:1", 1), ("1:1", 1)] {
            let page = run(
                serde_json::from_value(args.clone()).unwrap(),
                &work,
                &config,
            )
            .unwrap();
            assert_eq!(page.observed, observed);
            assert_eq!(page.len(), 1);
            assert_eq!(page.rows[0].detail, expected);
            if let Some(cursor) = page.next {
                args["continuation"] = json!(cursor.token());
            } else {
                assert_eq!(expected, "1:1");
            }
        }
    }

    #[test]
    fn literal_snippets_mark_only_omitted_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        config.snippet_chars = 6;
        let work = Work::for_test(&|| false);
        let prefix = format!("{}\n", "x".repeat(file::BLOCK - 6));
        for (before, after, expected) in [
            ("", "", "1:1 alpha"),
            (prefix.as_str(), "\n", "2:1 alpha"),
            (prefix.as_str(), "🌎", "2:1 alpha🌎"),
            (prefix.as_str(), "🌎!", "2:1 alpha🌎…"),
        ] {
            fs::write(&path, format!("{before}alpha{after}")).unwrap();
            let query = serde_json::from_value(json!({
                "paths":[path], "pattern":"alpha", "mode":"literal", "context_lines":0,
                "include_hidden":true, "respect_gitignore":false
            }))
            .unwrap();
            let page = run(query, &work, &config).unwrap();
            assert_eq!(page.rows[0].detail, expected);
        }
    }

    #[test]
    fn regex_requires_a_whole_line_and_a_live_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        fs::write(&path, format!("{}suffix\nok", "x".repeat(file::BLOCK))).unwrap();
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        let mut work = Work::for_test(&|| false);
        let args = || {
            serde_json::from_value(json!({"paths":[path],"pattern":"^x+$|^ok$","mode":"regex","include_hidden":true,"respect_gitignore":false})).unwrap()
        };
        let page = run(args(), &work, &config).unwrap();
        assert_eq!(page.observed, 1);
        assert_eq!(page.rows[0].location, "2:1");
        work.deadline = std::time::Instant::now();
        let partial = run(args(), &work, &config).unwrap().render(0, false);
        assert!(partial.contains("reason=timeout") && !partial.contains("total_matches"));
    }

    #[test]
    fn long_context_lines_truncate_to_snippet_chars() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("budget.txt");
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        config.snippet_chars = 500;
        let work = Work::for_test(&|| false);

        let literal_body = format!(
            "header\n{}\nMARKER_1 data\n{}\ntail\n",
            "z".repeat(1_000_000),
            "文".repeat(100_000)
        );
        fs::write(&path, literal_body).unwrap();
        let literal_q = serde_json::from_value(json!({
            "paths": [path],
            "pattern": "MARKER_1",
            "mode": "literal",
            "context_lines": 1,
            "include_hidden": true,
            "respect_gitignore": false
        }))
        .unwrap();
        let literal_page = run(literal_q, &work, &config).unwrap();
        assert_eq!(literal_page.rows.len(), 1);
        let expected_before = format!("2- {}…", "z".repeat(500));
        let expected_after = format!("4- {}…", "文".repeat(500));
        let lines: Vec<&str> = literal_page.rows[0].detail.lines().collect();
        assert_eq!(
            lines,
            vec![
                expected_before.as_str(),
                "3:1 MARKER_1 data",
                expected_after.as_str()
            ]
        );

        let regex_body = format!(
            "{}\nMARKER_2 data\n{}\n",
            "a".repeat(10_000),
            "é".repeat(10_000)
        );
        fs::write(&path, regex_body).unwrap();
        let regex_q = serde_json::from_value(json!({
            "paths": [path],
            "pattern": "^MARKER_2",
            "mode": "regex",
            "context_lines": 1,
            "include_hidden": true,
            "respect_gitignore": false
        }))
        .unwrap();
        let regex_page = run(regex_q, &work, &config).unwrap();
        assert_eq!(regex_page.rows.len(), 1);
        let regex_lines: Vec<&str> = regex_page.rows[0].detail.lines().collect();
        assert_eq!(
            regex_lines,
            vec![
                format!("1- {}…", "a".repeat(500)).as_str(),
                "2:1 MARKER_2 data",
                format!("3- {}…", "é".repeat(500)).as_str()
            ]
        );
    }
}
