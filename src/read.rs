use std::path::Path;

use encodify::base64::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    file::{
        BLOCK, CHANGED, Codec, DeclaredEncoding, EncodingSource, INVALID, ResolvedCodec, Scan,
        Source,
    },
    server::Work,
};

const STALE: &str = "Invalid or stale continuation. Restart without continuation and set fast=false for a verified read";
const BAD_CURSOR: &str = "Invalid or stale continuation. Restart without continuation";
pub const NO_MATCH: &str = "Literal pattern not found. Check spelling and case";

#[derive(Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub enum Mode {
    #[default]
    Lines,
    Head,
    Tail,
    Semantic,
}

impl TryFrom<String> for Mode {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "lines" => Ok(Self::Lines),
            "head" => Ok(Self::Head),
            "tail" => Ok(Self::Tail),
            "semantic" => Ok(Self::Semantic),
            _ => Err("Use lines, head, tail or semantic mode"),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub absolute_file_path: String,
    #[serde(default = "first")]
    pub offset: u64,
    #[serde(default = "default_limit")]
    pub limit: u64,
    #[serde(default)]
    pub mode: Mode,
    pub pattern: Option<String>,
    #[serde(default)]
    pub fast: bool,
    #[serde(skip_serializing)]
    pub continuation: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<DeclaredEncoding>,
}

impl Query {
    pub fn semantic(&self) -> bool {
        self.mode == Mode::Semantic
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.offset == 0 || self.limit == 0 {
            return Err("Use a positive one-based offset and limit".into());
        }
        if self.fast && !matches!(self.mode, Mode::Head | Mode::Tail) {
            return Err("Use fast only with head or tail".into());
        }
        if self.fast
            && self.mode == Mode::Tail
            && self.encoding.is_some_and(DeclaredEncoding::is_iso_2022_jp)
        {
            return Err("Use verified tail mode (without --fast) for stateful ISO-2022-JP".into());
        }
        if let Some(pattern) = &self.pattern
            && (!matches!(self.mode, Mode::Lines | Mode::Semantic)
                || pattern.is_empty()
                || pattern.contains(['\r', '\n']))
        {
            return Err("Use a nonempty single-line pattern in lines or semantic mode".into());
        }
        Ok(())
    }
}

fn first() -> u64 {
    1
}
fn default_limit() -> u64 {
    100
}

#[derive(Deserialize)]
struct Cursor(u64, u64, u64, String);

pub struct Page {
    pub text: String,
    status: String,
    line_range: Option<(u64, u64)>,
    position: u64,
    end: u64,
    scan: Scan,
    binding: Sha256,
    pub facts: Option<ReadFacts>,
}

#[derive(Serialize)]
pub struct ReadFacts {
    pub encoding: &'static str,
    pub encoding_source: EncodingSource,
    pub encoding_warning: Option<&'static str>,
    pub scope: &'static str,
    pub content_hash: Option<String>,
    pub total_lines: Option<u64>,
    pub observed_end: u64,
    pub validation: &'static str,
    pub match_line: Option<u64>,
    pub offset_ignored: bool,
    pub span: Option<(u64, u64)>,
    pub mode: &'static str,
    pub enclosing_symbol: Option<String>,
    pub fallback: Option<&'static str>,
}

impl Page {
    fn tag(&self, shown: usize, scan: &Scan) -> String {
        let hash = self
            .binding
            .clone()
            .chain_update(&self.text.as_bytes()[..shown])
            .chain_update(scan.until.to_le_bytes())
            .chain_update(&scan.hash)
            .chain_update((self.position + shown as u64).to_le_bytes())
            .finalize();
        URL_SAFE_NO_PAD.encode(hash)
    }

    pub fn header(&self, shown: usize) -> String {
        let mut header = self.status.clone();
        if let Some((start, total)) = self.line_range {
            let count = self.text[..shown].split_inclusive('\n').count() as u64;
            let end = (start - 1).saturating_add(count).min(total);
            header.push_str(&format!(
                " start_line={start} end_line={end} lines_returned={count}"
            ));
        }
        if shown < self.text.len() {
            let next = self.position + shown as u64;
            let token = self.continuation(shown);
            header.push_str(&format!(
                " slice=incomplete next_byte={next} continuation={token}"
            ));
        } else {
            header.push_str(" slice=complete delivery=complete");
        }
        header
    }

    pub fn continuation(&self, shown: usize) -> String {
        URL_SAFE_NO_PAD.encode(format!(
            "[{},{},{},\"{}\"]",
            self.end,
            self.next_byte(shown),
            self.scan.until,
            self.tag(shown, &self.scan)
        ))
    }

    pub fn next_byte(&self, shown: usize) -> u64 {
        self.position + shown as u64
    }

    pub fn delivered_lines(&self, shown: usize) -> Option<(u64, u64)> {
        let (start, total) = self.line_range?;
        let count = self.text[..shown].split_inclusive('\n').count() as u64;
        (count > 0).then(|| (start, (start - 1).saturating_add(count).min(total)))
    }
}

// A line may span any number of chunks. Emit it in pieces, folding endings
// only for display and keeping a pending LF across block boundaries.
#[derive(Default)]
pub struct Lines {
    count: u64,
    skip_lf: bool,
    partial: bool,
}

impl Lines {
    pub fn feed(
        &mut self,
        mut text: &str,
        mut visit: impl FnMut(u64, &str, bool) -> Result<(), String>,
    ) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        if self.skip_lf {
            text = text.strip_prefix('\n').unwrap_or(text);
            self.skip_lf = false;
        }
        while !text.is_empty() {
            let end = text.find(['\r', '\n']).unwrap_or(text.len());
            let (piece, rest) = text.split_at(end);
            let complete = !rest.is_empty();
            visit(self.count + 1, piece, complete)?;
            self.partial = !complete;
            if !complete {
                break;
            }
            self.count += 1;
            text = &rest[1..];
            if rest.starts_with('\r') {
                self.skip_lf = text.is_empty();
                text = text.strip_prefix('\n').unwrap_or(text);
            }
        }
        Ok(())
    }

    pub fn total(&self) -> u64 {
        self.count + u64::from(self.partial)
    }

    pub fn final_line(&self) -> Option<u64> {
        self.partial.then_some(self.total())
    }
}

#[derive(Default)]
pub struct Literal {
    carry: String,
}

impl Literal {
    pub fn matches(&mut self, pattern: &str, piece: &str, ends_line: bool) -> bool {
        self.find(piece, ends_line, pattern.len(), |s| s.find(pattern))
            .is_some()
    }

    pub fn find<T>(
        &mut self,
        piece: &str,
        ends_line: bool,
        overlap: usize,
        locate: impl FnOnce(&str) -> Option<T>,
    ) -> Option<T> {
        self.carry.push_str(piece);
        let found = locate(&self.carry);
        if ends_line || found.is_some() {
            self.carry.clear();
        } else {
            let mut split = self.carry.len().saturating_sub(overlap);
            while !self.carry.is_char_boundary(split) {
                split -= 1;
            }
            self.carry.drain(..split);
        }
        found
    }
}

fn tail_start(
    source: &mut Source,
    codec: Codec,
    mut limit: u64,
    work: &Work<'_>,
) -> Result<u64, String> {
    // In UTF-7 a direct CR may be followed by a shifted LF. Decode one
    // earlier physical line to establish the first logical boundary.
    if matches!(codec, Codec::Utf7) {
        limit = limit.saturating_add(1);
    }
    let cr = codec.newline(b'\r');
    let lf = codec.newline(b'\n');
    let width = cr.len();
    let mut buf = vec![0; BLOCK];
    let mut pos = source.end;
    if !pos.is_multiple_of(width as u64) {
        return Err(INVALID.into());
    }
    let mut was_lf = false;
    while pos > 0 {
        work.check()?;
        let size = pos.min(BLOCK as u64) as usize;
        pos -= size as u64;
        source.read_at(pos, &mut buf[..size])?;
        for (i, unit) in buf[..size].chunks_exact(width).enumerate().rev() {
            let after = pos + ((i + 1) * width) as u64;
            if after < source.end && (unit == lf || unit == cr && !was_lf) {
                limit -= 1;
                if limit == 0 {
                    return Ok(after);
                }
            }
            was_lf = unit == lf;
        }
    }
    Ok(0)
}

fn locate(
    source: &mut Source,
    codec: Codec,
    start: u64,
    query: &Query,
    work: &Work<'_>,
) -> Result<(u64, Option<u64>, Scan), String> {
    let mut lines = Lines::default();
    let mut matcher = Literal::default();
    let mut hit = None;
    let scan = source.stream(work, codec, start, |text| {
        lines.feed(text, |line, piece, complete| {
            if hit.is_none()
                && let Some(pattern) = &query.pattern
                && matcher.matches(pattern, piece, complete)
            {
                hit = Some(line);
            }
            Ok(())
        })?;
        Ok(true)
    })?;
    let first = if query.mode == Mode::Tail {
        lines.total().saturating_sub(query.limit) + 1
    } else if let Some(line) = hit {
        line.saturating_sub(5.min(query.limit - 1)).max(1)
    } else {
        if query.continuation.is_some() {
            return Err(STALE.into());
        }
        if source.fingerprint(work, start, scan.until)? != scan {
            return Err(CHANGED.into());
        }
        return Err(NO_MATCH.into());
    };
    Ok((first, hit, scan))
}

pub struct Slice {
    skip: u64,
    binding: Sha256,
    first_line: u64,
    text: String,
    budget: usize,
}

impl Slice {
    pub fn append(&mut self, line: u64, text: &str) -> Result<(), String> {
        if self.text.len() > self.budget {
            return Ok(());
        }
        let skip = self.skip.min(text.len() as u64) as usize;
        if skip > 0 {
            self.binding.update(&text.as_bytes()[..skip]);
            self.skip -= skip as u64;
        }
        if skip == text.len() {
            return Ok(());
        }
        let rest = text.get(skip..).ok_or(BAD_CURSOR)?;
        if self.text.is_empty() {
            self.first_line = line;
        }
        let mut length = (self.budget - self.text.len())
            .saturating_add(1)
            .min(rest.len());
        while !rest.is_char_boundary(length) {
            length += 1;
        }
        self.text.push_str(&rest[..length]);
        Ok(())
    }
}

fn cursor(token: Option<&str>) -> Result<Option<Cursor>, String> {
    Ok(token
        .map(|token| {
            if token.len() > 160 {
                return Err(BAD_CURSOR);
            }
            let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| BAD_CURSOR)?;
            serde_json::from_slice(&bytes).map_err(|_| BAD_CURSOR)
        })
        .transpose()?)
}

pub fn verified_page(
    identity: impl Serialize,
    status: String,
    scan: Scan,
    continuation: Option<&str>,
    budget: usize,
    domain: &[u8],
    fill: impl FnOnce(&mut Slice, &Scan) -> Result<Option<u64>, String>,
) -> Result<Page, String> {
    let cursor = cursor(continuation)?;
    let position = cursor.as_ref().map_or(0, |c| c.1);
    let mut slice = Slice {
        skip: position,
        binding: Sha256::new()
            .chain_update(domain)
            .chain_update(serde_json::to_vec(&(identity, &status)).map_err(|_| BAD_CURSOR)?),
        first_line: 1,
        text: String::new(),
        budget,
    };
    let total = fill(&mut slice, &scan)?;
    let page = Page {
        text: slice.text,
        binding: slice.binding,
        line_range: total.map(|n| (slice.first_line, n)),
        position,
        end: scan.until,
        scan,
        status,
        facts: None,
    };
    if let Some(Cursor(end, _, until, tag)) = cursor
        && (position == 0
            || slice.skip != 0
            || page.text.is_empty()
            || end != page.end
            || until != page.end
            || page.tag(0, &page.scan) != tag)
    {
        return Err(BAD_CURSOR.into());
    }
    Ok(page)
}

pub fn run(query: Query, work: &Work<'_>, bytes: usize) -> Result<Page, String> {
    query.validate()?;
    let cursor = cursor(query.continuation.as_deref())?;
    let end = cursor.as_ref().map(|c| c.0);
    let mut source = Source::open(
        Path::new(&query.absolute_file_path),
        end.filter(|_| query.fast),
    )?;
    if end.is_some_and(|end| end != source.end) {
        return Err(STALE.into());
    }
    let codecs = source.resolve_codecs(query.encoding)?;
    for resolved in codecs {
        let result = read(&query, &mut source, resolved, cursor.as_ref(), bytes, work);
        work.check()?;
        source.verify(query.fast)?;
        match result {
            Err(e) if e == INVALID => continue,
            other => return other,
        }
    }
    Err(INVALID.into())
}

fn read(
    query: &Query,
    source: &mut Source,
    resolved: ResolvedCodec,
    cursor: Option<&Cursor>,
    bytes: usize,
    work: &Work<'_>,
) -> Result<Page, String> {
    let codec = resolved.codec;
    let tail = query.mode == Mode::Tail;
    let start = if query.fast && tail {
        tail_start(source, codec, query.limit, work)?
    } else {
        0
    };
    let mut hit = None;
    let mut reference = None;
    let first = if query.pattern.is_some() || tail && (!query.fast || matches!(codec, Codec::Utf7))
    {
        let (line, found, scan) = locate(source, codec, start, query, work)?;
        reference = Some(scan);
        hit = found;
        line
    } else if query.mode == Mode::Lines {
        query.offset
    } else {
        1
    };
    let position = cursor.map_or(0, |c| c.1);
    // A later fast head page may require a different codec. Bind the
    // delivered UTF-8 prefix so a retry must reproduce it byte for byte.
    let encoding = (!query.fast || tail || query.encoding.is_some())
        .then_some((resolved.codec.name(), resolved.source));
    let binding = Sha256::new().chain_update(work.cursor_domain).chain_update(
        serde_json::to_vec(&(query, source.id, source.end, start, encoding, first))
            .map_err(|_| STALE)?,
    );
    let mut slice = Slice {
        skip: position,
        binding,
        first_line: first,
        text: String::new(),
        budget: bytes,
    };
    let mut lines = Lines::default();
    let scan = source.stream(work, codec, start, |text| {
        lines.feed(text, |line, piece, complete| {
            if line >= first && line - first < query.limit {
                slice.append(line, piece)?;
                if complete {
                    slice.append(line, "\n")?;
                }
            }
            Ok(())
        })?;
        Ok(!query.fast || tail || (lines.count < query.limit && slice.text.len() <= bytes))
    })?;
    if reference.as_ref().is_some_and(|r| r != &scan) {
        return Err(CHANGED.into());
    }
    if query.fast
        && tail
        && (tail_start(source, codec, query.limit, work)? != start
            || start != 0 && lines.total() < query.limit)
    {
        return Err(CHANGED.into());
    }
    if (query.fast || reference.is_none()) && source.fingerprint(work, start, scan.until)? != scan {
        return Err(CHANGED.into());
    }
    let total = lines.total();
    let facts = ReadFacts {
        encoding: resolved.codec.name(),
        encoding_source: resolved.source,
        encoding_warning: resolved.warning(),
        scope: if query.fast { "window" } else { "complete" },
        content_hash: (!query.fast).then(|| scan.hash.clone()),
        total_lines: (!query.fast).then_some(total),
        observed_end: source.end,
        validation: if query.fast { "local-only" } else { "verified" },
        match_line: hit,
        offset_ignored: query.offset != 1 && (tail || query.mode == Mode::Head || hit.is_some()),
        span: (!query.fast && first <= total)
            .then(|| (first, first.saturating_add(query.limit - 1).min(total))),
        mode: match query.mode {
            Mode::Lines => "lines",
            Mode::Head => "head",
            Mode::Tail => "tail",
            Mode::Semantic => "semantic",
        },
        enclosing_symbol: None,
        fallback: None,
    };
    let mut status = format!("encoding={}", facts.encoding);
    if let Some(warning) = facts.encoding_warning {
        status.push_str(&format!(" encoding_warning={warning}"));
    }
    if facts.offset_ignored {
        status.push_str(" offset=ignored");
    }
    if let Some(line) = facts.match_line {
        status.push_str(&format!(" match_line={line}"));
    }
    if let (Some(total), Some(hash)) = (facts.total_lines, &facts.content_hash) {
        status.push_str(&format!(
            " scope={} total_lines={total} content_hash={hash}",
            facts.scope
        ));
    } else {
        status.push_str(&format!(
            " scope={} observed_end={} validation={} distant_changes=unchecked",
            facts.scope, facts.observed_end, facts.validation
        ));
    }
    let page = Page {
        status,
        position,
        end: source.end,
        binding: slice.binding,
        text: slice.text,
        line_range: facts.total_lines.map(|total| (slice.first_line, total)),
        facts: Some(facts),
        scan,
    };
    if let Some(Cursor(_, _, until, tag)) = cursor {
        if position == 0 || slice.skip != 0 || page.text.is_empty() {
            return Err(STALE.into());
        }
        let previous;
        let checkpoint = if *until == page.scan.until {
            &page.scan
        } else if query.fast && !tail {
            previous = source.fingerprint(work, start, *until)?;
            &previous
        } else {
            return Err(STALE.into());
        };
        if page.tag(0, checkpoint) != *tag {
            return Err(STALE.into());
        }
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        fs,
        io::{Seek, SeekFrom, Write},
    };

    fn work() -> Work<'static> {
        Work::for_test(&|| false)
    }

    fn query(path: &Path, mode: Mode) -> Query {
        Query {
            absolute_file_path: path.to_str().unwrap().to_owned(),
            mode,
            offset: 1,
            limit: 2,
            pattern: None,
            fast: false,
            continuation: None,
            encoding: None,
        }
    }

    #[test]
    fn verified_reads_detect_same_size_rewrites_with_restored_timestamp() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("log");
        for (mode, pattern) in [
            (Mode::Lines, None),
            (Mode::Head, None),
            (Mode::Lines, Some("missing".into())),
        ] {
            fs::write(&path, vec![b'a'; BLOCK * 3]).unwrap();
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            let mut q = query(&path, mode);
            q.pattern = pattern;
            let checks = Cell::new(0);
            let rewrite = || {
                checks.set(checks.get() + 1);
                if checks.get() == 2 {
                    // Change bytes on both sides of the first block boundary.
                    let mut file = fs::File::options().write(true).open(&path).unwrap();
                    for offset in [BLOCK / 2, BLOCK * 2] {
                        file.seek(SeekFrom::Start(offset as u64)).unwrap();
                        file.write_all(b"X").unwrap();
                    }
                    file.set_modified(modified).unwrap();
                }
                false
            };
            let result = run(q, &Work::for_test(&rewrite), 8000);
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
            assert_eq!(result.err().as_deref(), Some(CHANGED));
        }
    }

    #[test]
    fn split_text_and_line_endings() {
        let file = tempfile::NamedTempFile::new().unwrap();
        for prefix in [BLOCK - 1, BLOCK - 2, BLOCK - 3] {
            let text = format!("{}🙂\r\nfound\ra\nlast", "a".repeat(prefix));
            fs::write(file.path(), &text).unwrap();
            let mut q = query(file.path(), Mode::Lines);
            q.pattern = Some("a🙂".into());
            let page = run(q, &work(), BLOCK + 30).unwrap();
            assert_eq!(page.text, format!("{}🙂\nfound\n", "a".repeat(prefix)));
            assert!(page.status.contains("total_lines=4"));
        }
        let text = format!("{}\r\n{}z", "x".repeat(BLOCK - 1), "a".repeat(BLOCK - 2));
        fs::write(file.path(), &text).unwrap();
        for fast in [false, true] {
            let mut q = query(file.path(), Mode::Tail);
            q.fast = fast;
            q.limit = 1;
            let page = run(q, &work(), BLOCK).unwrap();
            assert_eq!(page.text, &text[BLOCK + 1..]);
            if !fast {
                assert!(page.status.contains("total_lines=2"));
            }
        }
    }

    #[test]
    fn long_utf7_shift_with_split_surrogates_and_truncated_suffix() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let expected = "文🙂".repeat(BLOCK);
        let mut bytes = format!("+/v8-{}", encodify::utf7::MAIL.encode(&expected));
        fs::write(file.path(), &bytes).unwrap();
        let page = run(query(file.path(), Mode::Lines), &work(), expected.len()).unwrap();
        assert_eq!(page.text, expected);
        bytes.truncate(bytes.len() - 2);
        fs::write(file.path(), bytes).unwrap();
        assert_eq!(
            run(query(file.path(), Mode::Lines), &work(), 200)
                .err()
                .unwrap(),
            INVALID
        );
    }

    #[test]
    fn captured_end_excludes_growth_and_detects_truncation_and_rotation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("active");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(b"prefix\nlast").unwrap();
        let mut source = Source::open(&path, None).unwrap();
        file.write_all(b"new\nmore").unwrap();
        let mut q = query(&path, Mode::Tail);
        q.fast = true;
        q.limit = 1;
        let resolved = source.resolve_codecs(None).unwrap()[0];
        let page = read(&q, &mut source, resolved, None, 100, &work()).unwrap();
        assert_eq!(page.text, "last");
        assert!(source.verify(true).is_ok());
        assert!(source.verify(false).is_err());
        file.set_len(3).unwrap();
        assert!(source.verify(true).is_err());
        fs::rename(&path, directory.path().join("rotated")).unwrap();
        fs::write(&path, "prefix\nlast\nmore").unwrap();
        assert!(source.verify(true).is_err());
    }

    #[test]
    fn fast_head_stops_after_a_bounded_prefix() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), vec![b'a'; BLOCK * 10]).unwrap();
        let mut q = query(file.path(), Mode::Head);
        q.fast = true;
        let page = run(q, &work(), 8000).unwrap();
        assert_eq!(page.scan.until, BLOCK as u64);
        assert_eq!(page.text.len(), 8001);
    }

    #[test]
    fn late_cp1252_retry_and_over_limit_head_tail_windows() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut raw = b"first\r\nsecond\n".to_vec();
        while raw.len() <= BLOCK + 128 {
            raw.extend_from_slice(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n");
        }
        raw.extend_from_slice(b"caf\xe9\r\nfinal \x80\n");
        fs::write(file.path(), &raw).unwrap();

        let expected_hash: String = Sha256::digest(&raw)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let total_lines = raw.iter().filter(|&&b| b == b'\n').count();

        let mut tail_q = query(file.path(), Mode::Tail);
        tail_q.limit = 2;
        let tail_page = run(tail_q, &work(), 8000).unwrap();
        let tail_header = tail_page.header(tail_page.text.len());
        assert_eq!(tail_page.text, "café\nfinal €\n");
        assert!(
            tail_header.contains("encoding=windows-1252 encoding_warning=inferred-read-only"),
            "{tail_header}"
        );
        assert!(
            tail_header.contains(&format!(
                "total_lines={total_lines} content_hash={expected_hash}"
            )),
            "{tail_header}"
        );
        assert!(
            tail_header.contains(&format!(
                "start_line={} end_line={total_lines} lines_returned=2",
                total_lines - 1
            )),
            "{tail_header}"
        );

        let mut head_q = query(file.path(), Mode::Head);
        head_q.limit = 2;
        let head_page = run(head_q, &work(), 8000).unwrap();
        let head_header = head_page.header(head_page.text.len());
        assert_eq!(head_page.text, "first\nsecond\n");
        assert!(
            head_header.contains("encoding=windows-1252 encoding_warning=inferred-read-only"),
            "{head_header}"
        );
        assert!(
            head_header.contains(&format!(
                "total_lines={total_lines} content_hash={expected_hash}"
            )),
            "{head_header}"
        );
        assert!(
            head_header.contains("start_line=1 end_line=2 lines_returned=2"),
            "{head_header}"
        );

        for (raw_short, expected_text) in [
            ("one\r\ntwo\nthree", "one\ntwo\nthree"),
            ("one\ntwo\nthree\n", "one\ntwo\nthree\n"),
        ] {
            fs::write(file.path(), raw_short).unwrap();
            for fast in [false, true] {
                for mode in [Mode::Head, Mode::Tail] {
                    let mut q = query(file.path(), mode);
                    q.limit = 100;
                    q.fast = fast;
                    let page = run(q, &work(), 8000).unwrap();
                    let header = page.header(page.text.len());
                    assert_eq!(page.text, expected_text);
                    if fast {
                        assert!(header.contains("scope=window"), "{header}");
                    } else {
                        assert!(
                            header.contains("total_lines=3")
                                && header.contains("start_line=1 end_line=3 lines_returned=3"),
                            "{header}"
                        );
                    }
                    assert!(
                        header.contains("slice=complete delivery=complete"),
                        "{header}"
                    );
                }
            }
        }
    }
}
