use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
};

use encodify::base64::URL_SAFE_NO_PAD;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    config::Config,
    file::{self, INVALID, Source},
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

struct Row {
    group: String,
    location: String,
    detail: String,
    cursor: Cursor,
}

#[derive(Default)]
pub struct Page {
    status: String,
    rows: Vec<Row>,
    next: Option<Cursor>,
    observed: u64,
    files: usize,
    stop: Option<String>,
    bytes: usize,
}

impl Page {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    fn append(
        &mut self,
        group: String,
        cursor: Cursor,
        identity: String,
        matches: Matches,
        count_only: bool,
        slots: usize,
    ) -> Result<(), String> {
        let key = &cursor.0;
        if cursor.1 != 0
            && (cursor.2 != Cursor::verified(key, cursor.1, &identity).2
                || matches.selected == 0
                || !count_only && matches.hits.first().is_none_or(|h| h.line != cursor.1))
        {
            return Err(STALE.into());
        }
        self.files += 1;
        self.observed += matches.selected;
        if let Some(line) = matches
            .omitted
            .or((count_only && matches.selected > 0 && slots == 0).then_some(1))
        {
            self.next
                .get_or_insert_with(|| Cursor::verified(key, line, &identity));
        }
        if count_only && matches.selected > 0 && slots > 0 {
            let text = format!("{group} matches={}", matches.selected);
            self.bytes += text.len();
            self.rows.push(Row {
                group: String::new(),
                detail: text.clone(),
                location: text,
                cursor: Cursor::verified(key, 1, &identity),
            });
        } else {
            for hit in matches.hits {
                self.bytes += hit.detail.len();
                self.rows.push(Row {
                    group: group.clone(),
                    location: hit.location,
                    detail: hit.detail,
                    cursor: Cursor::verified(key, hit.line, &identity),
                });
            }
        }
        Ok(())
    }

    pub fn render(&self, n: usize, compact: bool) -> String {
        let mut text = format!("{} shown={n}", self.status);
        let pending = self
            .rows
            .get(n)
            .map(|row| &row.cursor)
            .or(self.next.as_ref());
        if compact {
            text.push_str(" snippets=omitted follow_up=read_content");
        }
        if let Some(cursor) = pending {
            let delivery = if compact || cursor.1 != 0 {
                "clipped"
            } else {
                "complete"
            };
            text.push_str(&format!(
                " delivery={delivery} continuation={}",
                cursor.token()
            ));
        } else if compact {
            text.push_str(" delivery=clipped");
        } else {
            text.push_str(" delivery=complete");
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
            let overlap = m.query.pattern.len() * 4 + m.chars.min(4096) * 4;
            self.hit = self.carry.find(piece, end, overlap, |window| {
                let at = m.locate(window)?;
                let column = self.chars - window[at..].chars().count() + 1;
                let prior = column - 1 > window[..at].chars().count();
                let mut evidence = snippet(window, at, m.chars, prior);
                if !end && !evidence.ends_with('…') {
                    evidence.push('…');
                }
                Some((column, evidence))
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
}

#[derive(Default)]
struct Matches {
    selected: u64,
    omitted: Option<u64>,
    hits: Vec<Hit>,
    before: VecDeque<String>,
    after: usize,
    bytes: usize,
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
            let detail = if q.locations_only {
                location.clone()
            } else {
                let mut detail = self.before.drain(..).collect::<String>();
                detail.push_str(&format!("{location} {text}"));
                self.after = m.context;
                detail
            };
            self.bytes += detail.len();
            self.hits.push(Hit {
                line,
                location,
                detail,
            });
        } else if m.context > 0 && !q.locations_only {
            let text = snippet(&current.text, 0, m.chars, false);
            if self.after > 0
                && let Some(last) = self.hits.last_mut()
            {
                self.after -= 1;
                self.bytes += text.len();
                last.detail.push_str(&format!("\n{line}- {text}"));
            } else {
                if self.before.len() == m.context {
                    self.before.pop_front();
                }
                self.before.push_back(format!("{line}- {text}\n"));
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
    ) -> Result<(Matches, String), String> {
        let mut source = Source::discovered(&entry.path)?;
        for codec in source.codecs()? {
            let mut matches = Matches::default();
            let mut lines = Lines::default();
            let mut current = Line::default();
            let mut feed = |line, piece: &str, end| {
                if line < start.saturating_sub(self.context as u64) {
                    return Ok(());
                }
                current.feed(self, piece, end)?;
                if end {
                    let finished = std::mem::take(&mut current);
                    if line >= start || finished.hit.is_some() == self.query.invert {
                        matches.record(self, line, finished, limit, budget);
                    }
                }
                Ok(())
            };
            let scan = source.stream(self.work, codec, 0, |text| {
                lines.feed(text, &mut feed)?;
                Ok(true)
            });
            let scan = match scan {
                Err(e) if e == INVALID => continue,
                other => other?,
            };
            if let Some(last) = lines.final_line() {
                feed(last, "", true)?;
            }
            self.work.check()?;
            source.verify(false)?;
            let mut identity = Sha256::new().chain_update(scan.hash);
            for n in source.id {
                identity.update(n.to_le_bytes());
            }
            return Ok((matches, digest(identity)));
        }
        Err(INVALID.into())
    }
}

pub fn run(q: Query, work: &Work<'_>, config: &Config) -> Result<Page, String> {
    let work = &work.with_timing(q.mode == Mode::Regex);
    if q.paths.is_empty() || q.pattern.is_empty() || q.pattern.chars().count() > 8192 {
        return Err("Supply nonempty paths and a pattern of 1 to 8192 characters".into());
    }
    for path in &q.paths {
        walk::validate(path)?;
    }
    if q.count_only && q.locations_only {
        return Err("Choose either count_only or locations_only".into());
    }
    if q.max_results.is_some_and(|n| !(1..=500).contains(&n))
        || q.context_lines.is_some_and(|n| n > 50)
    {
        return Err("Use 1 to 500 results and 0 to 50 context lines".into());
    }
    let include = walk::glob(q.include_pattern.as_deref().unwrap_or("*"))?;
    let walk = Walk {
        config,
        work,
        include_hidden: q.include_hidden,
        respect_gitignore: q.respect_gitignore.unwrap_or(config.respect_gitignore),
        traversal: walk::Traversal::Search,
        max_depth: usize::MAX,
    };
    let mut resume = q.continuation.as_deref().map(Cursor::parse).transpose()?;
    let binding = Sha256::new().chain_update(
        serde_json::to_vec(&(&q, walk.respect_gitignore, &config.ignored_dirs))
            .map_err(|e| e.to_string())?,
    );
    if work.check().is_err() {
        return Ok(Page {
            status: "scope=incomplete observed_matches=0 reason=timeout unchecked_root=1 retry=raise_timeout".into(),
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
                    .map_err(|e| format!("Invalid or unsupported expression. {e}"))?,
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
            if !include.is_match(walk::name(&entry.relative)) {
                report.exclude(&entry.path);
                return Ok(true);
            }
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
            let stop = |reason: &str| {
                let retry = match reason {
                    TOO_LONG => "use_literal_or_read_content",
                    "timeout" => "raise_timeout_or_use_literal",
                    _ => "narrow_paths",
                };
                format!(
                    "reason={reason} unchecked_root={root} unchecked={} retry={retry}",
                    walk::label(&entry.relative)
                )
            };
            if visited == config.max_files {
                if page.next.is_none() {
                    page.next = Some(cursor);
                }
                page.stop = Some(stop("file_limit"));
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
            let (matches, identity) = match scan {
                Ok(data) => data,
                Err(reason) if work.check().is_err() || reason == TOO_LONG => {
                    let why = if reason == TOO_LONG {
                        TOO_LONG
                    } else {
                        "timeout"
                    };
                    page.stop = Some(format!("{} restart_line={}", stop(why), cursor.1.max(1)));
                    if page.next.is_none() && why == "timeout" {
                        page.next = Some(cursor);
                    }
                    return Ok(false);
                }
                Err(_) if cursor.1 != 0 => return Err(STALE.into()),
                Err(reason) => {
                    if matches!(reason.as_str(), file::BINARY | file::AMBIGUOUS) {
                        report.binary(&entry.path);
                    } else if reason == file::DENIED {
                        report.denied += 1;
                        report.issue(&entry.path, "denied");
                    } else if reason == file::MISSING {
                        report.absent += 1;
                        report.issue(&entry.path, "absent");
                    } else {
                        report.skipped += 1;
                        report.issue(&entry.path, "unreadable");
                    }
                    return Ok(true);
                }
            };
            let group = format!("[{root}] {:?}", walk::display(&entry.relative));
            page.append(group, cursor, identity, matches, q.count_only, slots)?;
            Ok(true)
        });
        if let Err(e) = result {
            if work.check().is_ok() || e == STALE {
                return Err(e);
            }
            page.stop = Some(format!(
                "reason=timeout unchecked_root={root} retry=narrow_paths_or_raise_timeout"
            ));
        }
        if page.stop.is_some() {
            break;
        }
    }
    if resume.is_some() && page.stop.is_none() {
        return Err(STALE.into());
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
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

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
        for (expected, observed) in [("2:1", 2), ("3:1", 1), ("1:1", 1)] {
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
}
