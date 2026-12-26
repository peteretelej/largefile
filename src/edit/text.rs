use std::{borrow::Cow, fmt::Write, ops::Range};

use encodify::{base64::STANDARD_NO_PAD, utf7::MAIL};
use encoding_rs::{UTF_8, UTF_16LE};
use similar::TextDiff;

use super::Change;
use crate::{
    file::{BLOCK, Codec, INVALID, Source},
    server::Work,
};

const MEMORY: &str = "Insufficient memory for edit";

fn try_push_str(out: &mut String, part: &str) -> Result<(), String> {
    out.try_reserve(part.len()).map_err(|_| MEMORY)?;
    out.push_str(part);
    Ok(())
}

fn fold(text: &str) -> Result<Cow<'_, str>, String> {
    if !text.contains('\r') {
        return Ok(Cow::Borrowed(text));
    }
    let mut out = String::new();
    out.try_reserve_exact(folded_len(text))
        .map_err(|_| MEMORY)?;
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push_str(&text[start..i]);
            out.push('\n');
            i += 1 + usize::from(bytes.get(i + 1) == Some(&b'\n'));
            start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[start..]);
    Ok(Cow::Owned(out))
}

fn endings(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let next = &rest[rest.find(['\r', '\n'])?..];
        let (eol, tail) = next.split_at(if next.starts_with("\r\n") { 2 } else { 1 });
        rest = tail;
        Some(eol)
    })
}

// A folded LF consumes one or two bytes of the original decoded text.
fn folded_len(text: &str) -> usize {
    text.len() - text.matches("\r\n").count()
}

fn original_len(text: &str, folded_len: usize) -> usize {
    let mut len = folded_len;
    for (at, _) in text.match_indices("\r\n") {
        if at >= len {
            break;
        }
        len += 1;
    }
    len
}

fn locate(text: &str, needle: &str, index: usize, work: &Work<'_>) -> Result<usize, String> {
    let boundary = |mut at: usize| {
        while !text.is_char_boundary(at) {
            at += 1;
        }
        at
    };
    let mut found = None;
    let mut start = 0;
    while start < text.len() {
        work.check()?;
        let end = boundary((start + BLOCK.max(needle.len())).min(text.len()));
        let limit = boundary((end + needle.len()).min(text.len()));
        if let Some(pos) = text[start..limit].find(needle) {
            let at = start + pos;
            start = boundary(at + 1);
            if (needle.ends_with('\r') && text[at + needle.len()..].starts_with('\n'))
                || (needle.starts_with('\n') && text[..at].ends_with('\r'))
            {
                continue;
            }
            if let Some(first) = found {
                return Err(format!(
                    "Change {index} matches at UTF-8 offsets {first} and {at}. Include more context"
                ));
            }
            found = Some(at);
        } else {
            start = end;
        }
    }
    found.ok_or_else(|| {
        let prefix = needle.split(['\n', '=']).next().unwrap_or("").trim();
        let at = text.find(prefix).unwrap_or(0);
        let sample: String = text[at..].chars().take(160).collect();
        format!(
            "Change {index} has no exact match. Read the original near UTF-8 offset {at}: {sample:?}"
        )
    })
}

struct Span {
    range: Range<usize>,
    replacement: String,
}

fn locate_changes(text: &str, changes: Vec<Change>, work: &Work<'_>) -> Result<Vec<Span>, String> {
    let view = fold(text)?;
    let mut matches = Vec::new();
    for (i, change) in changes.into_iter().enumerate() {
        let needle = &change.search;
        let (at, len) = if needle.contains('\r') {
            let start = locate(text, needle, i + 1, work)?;
            (folded_len(&text[..start]), folded_len(needle))
        } else {
            (locate(&view, needle, i + 1, work)?, needle.len())
        };
        matches.push((at, len, change.replace));
    }
    matches.sort_unstable_by_key(|m| m.0);
    let mut spans = Vec::new();
    let (mut raw, mut folded) = (0, 0);
    for (at, len, replacement) in matches {
        work.check()?;
        if at < folded {
            return Err(format!(
                "Changes overlap near UTF-8 offset {at}. Combine the changes"
            ));
        }
        let start = raw + original_len(&text[raw..], at - folded);
        let end = start + original_len(&text[start..], len);
        let mut old = endings(&text[start..end]);
        let mut eol = endings(&text[end..])
            .next()
            .or_else(|| endings(&text[..start]).last())
            .unwrap_or("\n");
        let folded_replacement = fold(&replacement)?;
        let mut adapted = String::new();
        for (i, part) in folded_replacement.split('\n').enumerate() {
            if i > 0 {
                eol = old.next().unwrap_or(eol);
                append(&mut adapted, eol)?;
            }
            try_push_str(&mut adapted, part)?;
        }
        spans.push(Span {
            range: start..end,
            replacement: adapted,
        });
        raw = end;
        folded = at + len;
    }
    Ok(spans)
}

fn diff(text: &str, spans: &[Span], work: &Work<'_>) -> Result<String, String> {
    let mut out = String::new();
    let (mut line, mut pos) = (1, 0);
    for span in spans {
        work.check()?;
        line += text[pos..span.range.start].matches('\n').count();
        pos = span.range.start;
        let before = fold(&text[span.range.clone()])?;
        let after = fold(&span.replacement)?;
        let header = format!("@@ line {line} @@\n");
        try_push_str(&mut out, &header)?;
        if before.len() + after.len() > 16384 {
            for (tag, part) in [('-', before), ('+', after)] {
                for line in part.lines() {
                    work.check()?;
                    out.try_reserve(line.len().checked_add(2).ok_or(MEMORY)?)
                        .map_err(|_| MEMORY)?;
                    let _ = writeln!(out, "{tag}{line}");
                }
            }
        } else {
            let delta = TextDiff::configure()
                .deadline(work.deadline)
                .diff_lines(before.as_ref(), after.as_ref());
            for change in delta.iter_all_changes() {
                let extra = 1 + usize::from(change.missing_newline());
                out.try_reserve(change.value().len().checked_add(extra).ok_or(MEMORY)?)
                    .map_err(|_| MEMORY)?;
                let _ = write!(out, "{}{}", change.tag(), change.value());
                if change.missing_newline() {
                    out.push('\n');
                }
            }
        }
    }
    Ok(out)
}

// Folding separately is equivalent to folding the result unless a join creates a CRLF.
fn append(out: &mut String, part: &str) -> Result<(), String> {
    if out.ends_with('\r') && part.starts_with('\n') {
        return Err("Edit would merge two line endings. Include more context".into());
    }
    try_push_str(out, part)
}

fn replace(text: &str, spans: &[Span]) -> Result<String, String> {
    let mut total = text.len();
    for span in spans {
        total = total
            .checked_sub(span.range.len())
            .and_then(|n| n.checked_add(span.replacement.len()))
            .ok_or(MEMORY)?;
    }
    let mut result = String::new();
    result.try_reserve_exact(total).map_err(|_| MEMORY)?;
    let mut start = 0;
    for span in spans {
        append(&mut result, &text[start..span.range.start])?;
        append(&mut result, &span.replacement)?;
        start = span.range.end;
    }
    append(&mut result, &text[start..])?;
    Ok(result)
}

const SHIFT_ERROR: &str = "Cannot preserve UTF-7 shift boundaries. Match the whole shifted run";

// Three UTF-16 units occupy eight Base64 symbols. A different alignment
// would rewrite the encoded suffix even if it decoded to the same text.
fn check_alignment(removed: &str, replacement: &str) -> Result<(), String> {
    if removed.encode_utf16().count() % 3 != replacement.encode_utf16().count() % 3 {
        return Err(SHIFT_ERROR.into());
    }
    Ok(())
}

fn utf7(
    source: &mut Source,
    text: &str,
    spans: &[Span],
    changed: &str,
    work: &Work<'_>,
) -> Result<Vec<u8>, String> {
    let raw = super::read_bytes(source, work)?;
    let input = std::str::from_utf8(&raw).map_err(|_| INVALID)?;
    let runs = regex::Regex::new(r"\+[a-zA-Z0-9+/]+-?|\+-|[^+]+").map_err(|e| e.to_string())?;
    let mut out = String::new();
    out.try_reserve(raw.len()).map_err(|_| MEMORY)?;
    let mut pos = 0;
    let mut pending = spans.iter().peekable();
    let mut skip = 0;
    for token in runs.find_iter(input) {
        work.check()?;
        let bytes = token.as_str();
        let decoded = MAIL.decode(bytes.as_bytes()).map_err(|_| INVALID)?;
        let body = if token.start() == 0 {
            decoded.strip_prefix('\u{feff}').ok_or(INVALID)?
        } else {
            &decoded
        };
        let end = pos + body.len();
        if text.get(pos..end) != Some(body) {
            return Err(INVALID.into());
        }
        if skip <= pos && pending.peek().is_none_or(|s| s.range.start >= end) {
            try_push_str(&mut out, bytes)?;
        } else {
            let shifted = bytes.starts_with('+') && bytes != "+-";
            let mut run = String::new();
            if token.start() == 0 {
                try_push_str(&mut run, "\u{feff}")?;
            }
            let mut start = pos.max(skip);
            if shifted && start < end {
                check_alignment(&text[pos..start], "")?;
            }
            while let Some(span) = pending.next_if(|s| s.range.start < end) {
                try_push_str(&mut run, &text[start..span.range.start])?;
                if shifted {
                    if span.range.end < end {
                        check_alignment(&text[span.range.clone()], &span.replacement)?;
                    }
                    try_push_str(&mut run, &span.replacement)?;
                } else {
                    let needed = span
                        .replacement
                        .len()
                        .checked_mul(4)
                        .and_then(|n| n.checked_add(4))
                        .ok_or(MEMORY)?;
                    run.try_reserve(needed).map_err(|_| MEMORY)?;
                    MAIL.encode_append(&span.replacement, &mut run);
                }
                start = span.range.end;
                skip = start;
            }
            if start < end {
                try_push_str(&mut run, &text[start..end])?;
            }
            if shifted && !run.is_empty() {
                let unit_bytes = run.encode_utf16().count().checked_mul(2).ok_or(MEMORY)?;
                let mut units = Vec::new();
                units.try_reserve_exact(unit_bytes).map_err(|_| MEMORY)?;
                for unit in run.encode_utf16() {
                    units.extend_from_slice(&unit.to_be_bytes());
                }
                let encoded = unit_bytes
                    .checked_mul(4)
                    .map(|n| n.div_ceil(3))
                    .and_then(|n| n.checked_add(2))
                    .ok_or(MEMORY)?;
                out.try_reserve(encoded).map_err(|_| MEMORY)?;
                out.push('+');
                STANDARD_NO_PAD.encode_append(units, &mut out);
                if bytes.ends_with('-') {
                    out.push('-');
                }
            } else {
                try_push_str(&mut out, &run)?;
            }
        }
        pos = end;
    }
    let decoded = MAIL.decode(out.as_bytes()).map_err(|_| INVALID)?;
    if out.get(..4) != input.get(..4) || decoded.strip_prefix('\u{feff}') != Some(changed) {
        return Err(SHIFT_ERROR.into());
    }
    Ok(out.into_bytes())
}

pub fn apply(
    source: &mut Source,
    changes: Vec<Change>,
    work: &Work<'_>,
) -> Result<(String, Vec<u8>, String), String> {
    let codec = source.codecs()?[0];
    if codec.ambiguous() {
        return Err("Ambiguous encoding is read-only".into());
    }
    usize::try_from(source.end).map_err(|_| MEMORY)?;
    let mut text = String::new();
    let scan = source.stream(work, codec, 0, |chunk| {
        if chunk.contains('\0') {
            return Err("NUL data is read-only".into());
        }
        try_push_str(&mut text, chunk)?;
        Ok(true)
    })?;
    let spans = locate_changes(&text, changes, work)?;
    let changed = replace(&text, &spans)?;
    let preview = diff(&text, &spans, work)?;
    work.check()?;
    let bom = codec.bom();
    let out = match codec {
        Codec::Utf7 => utf7(source, &text, &spans, &changed, work)?,
        Codec::Text(enc, 0) if enc == UTF_8 => {
            drop(spans);
            drop(text);
            changed.into_bytes()
        }
        Codec::Text(enc, _) if enc == UTF_8 => {
            drop(spans);
            drop(text);
            let total = bom.checked_add(changed.len()).ok_or(MEMORY)?;
            let mut out = Vec::new();
            out.try_reserve_exact(total).map_err(|_| MEMORY)?;
            out.extend_from_slice(&source.sample[..bom]);
            out.extend_from_slice(changed.as_bytes());
            out
        }
        Codec::Text(enc, _) => {
            drop(spans);
            drop(text);
            let total = changed
                .encode_utf16()
                .count()
                .checked_mul(2)
                .and_then(|n| n.checked_add(bom))
                .ok_or(MEMORY)?;
            let mut out = Vec::new();
            out.try_reserve_exact(total).map_err(|_| MEMORY)?;
            out.extend_from_slice(&source.sample[..bom]);
            for (i, unit) in changed.encode_utf16().enumerate() {
                if i.is_multiple_of(BLOCK) {
                    work.check()?;
                }
                out.extend_from_slice(&if enc == UTF_16LE {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            out
        }
        Codec::Utf32Le(_) | Codec::Utf32Be(_) => {
            drop(spans);
            drop(text);
            let total = changed
                .chars()
                .count()
                .checked_mul(4)
                .and_then(|n| n.checked_add(bom))
                .ok_or(MEMORY)?;
            let mut out = Vec::new();
            out.try_reserve_exact(total).map_err(|_| MEMORY)?;
            out.extend_from_slice(&source.sample[..bom]);
            for (i, ch) in changed.chars().enumerate() {
                if i.is_multiple_of(BLOCK) {
                    work.check()?;
                }
                out.extend_from_slice(&if matches!(codec, Codec::Utf32Le(_)) {
                    (ch as u32).to_le_bytes()
                } else {
                    (ch as u32).to_be_bytes()
                });
            }
            out
        }
    };
    if Source::detect(&out[..8192.min(out.len())], out.len() as u64)?[0] != codec {
        return Err("Edit would change the encoding signature".into());
    }
    Ok((scan.hash, out, preview))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_matches_crlf_cr_and_multibyte_sequences() {
        for input in [
            "plain\nlf\n",
            "a\r\nb\rc\r\r\nd\r",
            "é\r\n文\r🎉\r\n",
            "\r\n\r\r\n",
        ] {
            let expected = input.replace("\r\n", "\n").replace('\r', "\n");
            let actual = fold(input).unwrap();
            assert_eq!(actual.as_ref(), expected);
            assert_eq!(actual.len(), folded_len(input));
            assert_eq!(matches!(actual, Cow::Borrowed(_)), !input.contains('\r'));
        }
    }

    #[test]
    fn replace_preserves_exact_length_and_rejects_crlf_merge() {
        let text = "alpha\r\nbeta\r\ngamma";
        let spans = vec![
            Span {
                range: 0..5,
                replacement: "ALPHA_LONG".into(),
            },
            Span {
                range: 7..11,
                replacement: "B".into(),
            },
        ];
        let out = replace(text, &spans).unwrap();
        assert_eq!(out, "ALPHA_LONG\r\nB\r\ngamma");

        let merge = vec![Span {
            range: 5..6,
            replacement: "\r".into(),
        }];
        let err = replace("hello\r\nworld", &merge).unwrap_err();
        assert!(err.contains("merge two line endings"), "{err}");
    }

    #[test]
    fn diff_terminates_lines_without_trailing_newline() {
        let work = Work::for_test(&|| false);
        let single = diff(
            "before",
            &[Span {
                range: 0..6,
                replacement: "after".into(),
            }],
            &work,
        )
        .unwrap();
        assert_eq!(single, "@@ line 1 @@\n-before\n+after\n");

        let multi = diff(
            "first\nmiddle\nthird",
            &[
                Span {
                    range: 0..5,
                    replacement: "FIRST".into(),
                },
                Span {
                    range: 13..18,
                    replacement: "THIRD".into(),
                },
            ],
            &work,
        )
        .unwrap();
        assert_eq!(
            multi,
            "@@ line 1 @@\n-first\n+FIRST\n@@ line 3 @@\n-third\n+THIRD\n"
        );
    }

    #[test]
    fn u2028_literal_and_single_to_multiline_crlf_adaptation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.py");
        let work = Work::for_test(&|| false);

        std::fs::write(&path, "value = \"a\u{2028}b\"\r\nold = 1\r\n").unwrap();
        let mut source = Source::open(&path, None).unwrap();
        let (_, out, preview) = apply(
            &mut source,
            vec![Change {
                search: "old = 1".into(),
                replace: "old = 2".into(),
            }],
            &work,
        )
        .unwrap();
        assert_eq!(out, "value = \"a\u{2028}b\"\r\nold = 2\r\n".as_bytes());
        assert_eq!(preview, "@@ line 2 @@\n-old = 1\n+old = 2\n");

        std::fs::write(&path, "alpha\r\nbeta\r\n").unwrap();
        let mut mid = Source::open(&path, None).unwrap();
        let (_, mid_out, mid_diff) = apply(
            &mut mid,
            vec![Change {
                search: "alpha".into(),
                replace: "alpha_1\nalpha_2".into(),
            }],
            &work,
        )
        .unwrap();
        assert_eq!(mid_out, b"alpha_1\r\nalpha_2\r\nbeta\r\n");
        assert_eq!(mid_diff, "@@ line 1 @@\n-alpha\n+alpha_1\n+alpha_2\n");

        std::fs::write(&path, "alpha\r\nbeta").unwrap();
        let mut eof = Source::open(&path, None).unwrap();
        let (_, eof_out, eof_diff) = apply(
            &mut eof,
            vec![Change {
                search: "beta".into(),
                replace: "beta_1\nbeta_2".into(),
            }],
            &work,
        )
        .unwrap();
        assert_eq!(eof_out, b"alpha\r\nbeta_1\r\nbeta_2");
        assert_eq!(eof_diff, "@@ line 2 @@\n-beta\n+beta_1\n+beta_2\n");
    }
}
