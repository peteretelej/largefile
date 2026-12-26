use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::{self, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use serde::Deserialize;
use similar::TextDiff;

use crate::{config::Config, file, server::Work};

#[cfg(windows)]
pub(crate) fn normcase(text: &str) -> Result<String, String> {
    use std::{ffi::c_void, ptr};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LCMapStringEx(
            locale: *const u16,
            flags: u32,
            source: *const u16,
            source_len: i32,
            output: *mut u16,
            output_len: i32,
            version: *const c_void,
            reserved: *const c_void,
            sort_handle: isize,
        ) -> i32;
    }

    let mut text = text.replace('/', "\\");
    if text.is_ascii() {
        text.make_ascii_lowercase();
        return Ok(text);
    }

    // fnmatch uses Windows invariant filesystem casing, including for range endpoints.
    const LCMAP_LOWERCASE: u32 = 0x100;
    let source: Vec<_> = text.encode_utf16().collect();
    let len = i32::try_from(source.len()).map_err(|_| "Filename too long")?;
    let map = |output: &mut [u16]| {
        // SAFETY: The invariant locale is NUL-terminated. Both live buffers
        // have the specified UTF-16 lengths. Zero capacity queries the size.
        let written = unsafe {
            LCMapStringEx(
                [0].as_ptr(),
                LCMAP_LOWERCASE,
                source.as_ptr(),
                len,
                output.as_mut_ptr(),
                output.len() as i32,
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        if written == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(written as usize)
    };
    let mut output = vec![0; map(&mut [])?];
    let written = map(&mut output)?;
    String::from_utf16(&output[..written]).map_err(|e| e.to_string())
}

pub struct FilenameGlob(Regex);

impl FilenameGlob {
    pub fn is_match(&self, name: &str) -> Result<bool, String> {
        #[cfg(windows)]
        let name = &normcase(name)?;
        Ok(self.0.is_match(name))
    }
}

pub fn glob(pattern: &str) -> Result<FilenameGlob, String> {
    if pattern.is_empty() || pattern.chars().count() > 8192 {
        return Err("Supply a filename glob of 1 to 8192 characters".into());
    }
    #[cfg(windows)]
    let pattern = &normcase(pattern)?;
    // fnmatch treats braces, backslashes and unclosed classes as literals.
    // A class may start with a literal ']' after the optional negation.
    let tokens = Regex::new(r"(?s)\[(?:!.|[^!])[^\]]*\]|\*+|\?").map_err(|e| e.to_string())?;
    let mut expression = String::from("^");
    let mut start = 0;
    for token in tokens.find_iter(pattern) {
        expression.push_str(&regex::escape(&pattern[start..token.start()]));
        start = token.end();
        let part = token.as_str();
        match part.as_bytes()[0] {
            b'*' => expression.push_str(".*"),
            b'?' => expression.push('.'),
            _ => expression.push_str(&filename_class(&part[1..part.len() - 1])),
        }
    }
    expression.push_str(&regex::escape(&pattern[start..]));
    expression.push('$');
    RegexBuilder::new(&expression)
        .dot_matches_new_line(true)
        .build()
        .map(FilenameGlob)
        .map_err(|e| format!("Invalid filename glob. {e}"))
}

fn filename_class(class: &str) -> String {
    let negated = class.starts_with('!');
    let mut chars = class.strip_prefix('!').unwrap_or(class).chars();
    let mut ranges = String::new();
    while let Some(first) = chars.next() {
        if let Some(rest) = chars.as_str().strip_prefix('-')
            && let Some(last) = rest.chars().next()
        {
            chars.nth(1);
            if first <= last {
                ranges.push_str(&regex::escape(&first.to_string()));
                ranges.push('-');
                ranges.push_str(&regex::escape(&last.to_string()));
            }
        } else {
            ranges.push_str(&regex::escape(&first.to_string()));
        }
    }
    // fnmatch drops reversed ranges. A class can therefore be empty.
    match (negated, ranges.is_empty()) {
        (true, true) => ".".to_owned(),
        (false, true) => r"[^\s\S]".to_owned(),
        (true, false) => format!("[^{ranges}]"),
        (false, false) => format!("[{ranges}]"),
    }
}

fn unicode_glob(glob: &globset::Glob, escapes: &Regex) -> Result<String, String> {
    // Globset emits a byte regex. Restore its escaped UTF-8 literals before
    // enabling Unicode wildcards and classes. Keep literal backslashes paired.
    let expression = glob
        .regex()
        .strip_prefix("(?-u)")
        .ok_or("Unsupported glob encoding")?;
    let mut bytes = Vec::new();
    let mut start = 0;
    for escape in escapes.find_iter(expression) {
        if let Some(hex) = escape.as_str().strip_prefix(r"\x") {
            bytes.extend_from_slice(&expression.as_bytes()[start..escape.start()]);
            bytes.push(u8::from_str_radix(hex, 16).map_err(|e| e.to_string())?);
            start = escape.end();
        }
    }
    bytes.extend_from_slice(&expression.as_bytes()[start..]);
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

pub fn validate(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("Supply absolute paths without NUL characters".into());
    }
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && matches!(
            prefix.kind(),
            std::path::Prefix::DeviceNS(_) | std::path::Prefix::Verbatim(_)
        )
    {
        return Err("Supply a path on a drive or UNC share".into());
    }
    Ok(())
}

pub fn name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

pub fn display(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    }
}

pub fn label(path: &Path) -> String {
    let text = display(path);
    let tail = if let Some((at, _)) = text.char_indices().rev().nth(96) {
        format!("…{}", &text[at..])
    } else {
        text
    };
    format!("{tail:?}").replace(' ', "\\u0020")
}

#[derive(Default, serde::Serialize)]
pub struct Report {
    pub visited: usize,
    unchecked: Option<PathBuf>,
    excluded: usize,
    links: usize,
    first_link: Option<PathBuf>,
    first_excluded: Option<PathBuf>,
    first_binary: Option<PathBuf>,
    pub skipped: usize,
    pub absent: usize,
    pub denied: usize,
    binary: usize,
    pub overlaps: usize,
    issue: Option<(String, PathBuf)>,
}

impl Report {
    fn skipped_link(&mut self, path: &Path) {
        self.links += 1;
        self.first_link.get_or_insert_with(|| path.to_owned());
    }
    pub fn exclude(&mut self, path: &Path) {
        self.excluded += 1;
        self.first_excluded.get_or_insert_with(|| path.to_owned());
    }
    pub fn binary(&mut self, path: &Path) {
        self.binary += 1;
        self.first_binary.get_or_insert_with(|| path.to_owned());
    }
    pub fn issue(&mut self, path: &Path, reason: &str) {
        self.issue
            .get_or_insert_with(|| (reason.to_owned(), path.to_owned()));
    }
    fn io_error(&mut self, path: &Path, err: io::Error) {
        let reason = match err.kind() {
            io::ErrorKind::NotFound => {
                self.absent += 1;
                "absent"
            }
            io::ErrorKind::PermissionDenied => {
                self.denied += 1;
                "denied"
            }
            _ => {
                self.skipped += 1;
                "unreadable"
            }
        };
        self.issue(path, reason);
    }
    pub fn incomplete(&self) -> bool {
        self.issue.is_some()
    }
    pub fn summary(&self) -> String {
        format!(
            "excluded={} skipped_links={} skipped={} absent={} denied={} binary={} overlaps={}{}{}{}{}{}",
            self.excluded,
            self.links,
            self.skipped,
            self.absent,
            self.denied,
            self.binary,
            self.overlaps,
            if self.overlaps > 0 {
                " owner=first_eligible_root"
            } else {
                ""
            },
            self.issue
                .as_ref()
                .map_or_else(String::new, |(reason, path)| format!(
                    " issue={reason} path={}",
                    label(path)
                )),
            self.first_excluded
                .as_ref()
                .map_or_else(String::new, |path| format!(
                    " excluded_path={}",
                    label(path)
                )),
            self.first_link
                .as_ref()
                .map_or_else(String::new, |path| format!(" link={}", label(path))),
            self.first_binary
                .as_ref()
                .map_or_else(String::new, |path| format!(" binary_path={}", label(path))),
        )
    }
}

pub fn link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub struct Entry {
    pub path: PathBuf,
    pub relative: PathBuf,
    kind: Kind,
    children: Option<usize>,
}

enum Kind {
    Directory,
    Link,
    File {
        size: u64,
        modified: io::Result<SystemTime>,
    },
}

impl Kind {
    fn file(metadata: &Metadata) -> Self {
        Self::File {
            size: metadata.len(),
            modified: metadata.modified(),
        }
    }
}

type ChildKey = (bool, String, String);
type Children = BTreeMap<ChildKey, Kind>;

const MAX_BATCH: usize = 4096;

pub enum Traversal<'a> {
    Search(&'a FilenameGlob),
    SearchFile(&'a FilenameGlob),
    Find,
    List(usize),
}

pub struct Walk<'a> {
    pub config: &'a Config,
    pub work: &'a Work<'a>,
    pub include_hidden: bool,
    pub respect_gitignore: bool,
    pub traversal: Traversal<'a>,
    pub max_depth: usize,
}

type Rules = Vec<(PathBuf, IgnoreRules)>;

struct Rule {
    line: usize,
    directory: bool,
    negated: bool,
}

enum IgnoreRules {
    Simple(Gitignore),
    Mixed {
        literals: GlobSet,
        literal_rules: Vec<Rule>,
        patterns: Vec<(RegexSet, Vec<Rule>)>,
    },
}

// Globset treats braces as alternatives. Escape them outside classes only,
// since a backslash inside a class is itself a member.
fn escape_ignore_braces(line: &str) -> Cow<'_, str> {
    if !line.contains(['{', '}']) {
        return Cow::Borrowed(line);
    }
    let mut quoted = String::with_capacity(line.len());
    let mut chars = line.chars();
    let mut classes = true;
    while let Some(c) = chars.next() {
        if matches!(c, '{' | '}') {
            quoted.push('\\');
        }
        quoted.push(c);
        if c == '\\' {
            quoted.extend(chars.next());
        } else if c == '[' && classes {
            let tail = chars.as_str();
            if let Some(end) = ignore_class_end(tail) {
                quoted.push_str(&tail[..end]);
                chars = tail[end..].chars();
            } else {
                // An unclosed '[' is literal. Avoid rescanning the tail.
                classes = false;
            }
        }
    }
    Cow::Owned(quoted)
}

fn ignore_class_end(tail: &str) -> Option<usize> {
    let body = tail.strip_prefix(['!', '^']).unwrap_or(tail);
    let mut chars = body.chars();
    let mut first = true;
    let mut in_range = false;
    while let Some(c) = chars.next() {
        if c == ']' && !first {
            return Some(tail.len() - chars.as_str().len());
        }
        // Globset consumes [:name:] as one member unless '[' ends a range.
        if c == '['
            && !in_range
            && let Some(name) = chars.as_str().strip_prefix(':')
        {
            let n = name
                .bytes()
                .take(9)
                .take_while(u8::is_ascii_lowercase)
                .count();
            if n <= 8
                && let Some(rest) = name[n..].strip_prefix(":]")
            {
                chars = rest.chars();
            }
        }
        in_range = c == '-' && !first && !in_range;
        first = false;
    }
    None
}

impl IgnoreRules {
    fn compile(text: &str, work: &Work<'_>) -> Result<Self, String> {
        // Gitignore matches bytes. Only '?' and classes need character boundaries.
        if !text.contains(['?', '[']) {
            let mut builder = GitignoreBuilder::new(".");
            for line in text.lines() {
                work.check()?;
                builder
                    .add_line(None, &escape_ignore_braces(line))
                    .map_err(|e| e.to_string())?;
            }
            return builder.build().map(Self::Simple).map_err(|e| e.to_string());
        }

        let escapes = Regex::new(r"\\\\|\\x[89a-f][0-9a-f]").map_err(|e| e.to_string())?;
        let mut literals = GlobSetBuilder::new();
        let mut literal_rules = Vec::new();
        let mut patterns = Vec::new();
        let mut expressions = Vec::new();
        let mut rules = Vec::new();
        let mut bytes = 0;
        for (index, line) in text.lines().enumerate() {
            work.check()?;
            if line.starts_with('#') {
                continue;
            }
            let trimmed = line.trim_end_matches(' ');
            let escaped = trimmed.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1;
            let line = if escaped && trimmed.len() < line.len() {
                &line[..trimmed.len() + 1]
            } else {
                trimmed
            };
            let negated = line.starts_with('!');
            let line = line.strip_prefix('!').unwrap_or(line);
            let anchored = line.starts_with('/');
            let line = line.strip_prefix('/').unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let directory = line.ends_with('/');
            let pattern = line
                .strip_suffix('/')
                .map_or(line, |p| p.strip_suffix('\\').unwrap_or(p));
            let mut glob = if !anchored && !pattern.contains('/') && pattern != "**" {
                format!("**/{pattern}")
            } else {
                pattern.to_owned()
            };
            if glob.ends_with("/**") {
                glob.push_str("/*");
            }
            let glob = GlobBuilder::new(&escape_ignore_braces(&glob))
                .literal_separator(true)
                .backslash_escape(true)
                .allow_unclosed_class(true)
                .build()
                .map_err(|e| e.to_string())?;
            let rule = Rule {
                line: index,
                directory,
                negated,
            };
            // GlobSet indexes literals but can send other globs to one large regex.
            if !pattern.contains(['?', '[', '*']) {
                literals.add(glob);
                literal_rules.push(rule);
                continue;
            }
            let expression = unicode_glob(&glob, &escapes)?;
            // Bound each compiler input independently of the number of literal rules.
            if bytes + expression.len() > 32 * 1024 && !rules.is_empty() {
                patterns.push((compile_set(&expressions)?, std::mem::take(&mut rules)));
                expressions.clear();
                bytes = 0;
            }
            bytes += expression.len();
            expressions.push(expression);
            rules.push(rule);
        }
        if !rules.is_empty() {
            patterns.push((compile_set(&expressions)?, rules));
        }
        Ok(Self::Mixed {
            literals: literals.build().map_err(|e| e.to_string())?,
            literal_rules,
            patterns,
        })
    }

    fn excluded(&self, path: &Path, is_dir: bool) -> Option<bool> {
        match self {
            Self::Simple(rules) => {
                let decision = rules.matched_path_or_any_parents(path, is_dir);
                (!decision.is_none()).then(|| decision.is_ignore())
            }
            Self::Mixed {
                literals,
                literal_rules,
                patterns,
            } => {
                for candidate in path.ancestors() {
                    let directory = candidate != path || is_dir;
                    let literal = literals
                        .matches(candidate)
                        .into_iter()
                        .rev()
                        .map(|i| &literal_rules[i])
                        .find(|rule| !rule.directory || directory);
                    let name = display(candidate);
                    let pattern = patterns.iter().rev().find_map(|(set, rules)| {
                        set.matches(&name)
                            .into_iter()
                            .rev()
                            .map(|i| &rules[i])
                            .find(|rule| !rule.directory || directory)
                    });
                    // Resolve this path before considering its parent.
                    if let Some(rule) = literal.into_iter().chain(pattern).max_by_key(|r| r.line) {
                        return Some(!rule.negated);
                    }
                }
                None
            }
        }
    }
}

fn compile_set(expressions: &[String]) -> Result<RegexSet, String> {
    RegexSetBuilder::new(expressions)
        .dot_matches_new_line(true)
        .build()
        .map_err(|e| e.to_string())
}

impl Walk<'_> {
    fn rules(&self, dir: &Path, chain: &mut Rules, report: &mut Report) -> Result<(), String> {
        if !self.respect_gitignore {
            return Ok(());
        }
        for filename in [".gitignore", ".ignore"] {
            self.work.check()?;
            let path = dir.join(filename);
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    report.io_error(&path, e);
                    continue;
                }
            };
            if link(&meta) {
                report.skipped_link(&path);
                continue;
            }
            if !meta.is_file() {
                report.skipped += 1;
                continue;
            }
            let mut bytes = Vec::new();
            const LIMIT: u64 = 1024 * 1024;
            let read = file::regular(&path, false)
                .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut bytes));
            if let Err(e) = read {
                report.io_error(&path, e);
                continue;
            }
            if bytes.len() as u64 > LIMIT {
                report.issue(&path, "ignore_file_too_large");
                return Err(
                    "Ignore file exceeds 1 MiB. Narrow scope or explicitly disable ignore rules"
                        .into(),
                );
            }
            let text = String::from_utf8_lossy(&bytes);
            let rules = IgnoreRules::compile(text.trim_start_matches('\u{feff}'), self.work)
                .map_err(|e| format!("Invalid ignore rule in {}. {e}", label(&path)))?;
            chain.push((dir.to_owned(), rules));
        }
        Ok(())
    }

    fn excluded(&self, path: &Path, is_dir: bool, chain: &Rules) -> bool {
        let filename = name(path);
        if (!self.include_hidden && filename.starts_with('.'))
            || (is_dir && self.config.ignored_dirs.iter().any(|n| n == filename))
        {
            return true;
        }
        for (dir, rules) in chain.iter().rev() {
            if let Ok(rel) = path.strip_prefix(dir)
                && let Some(excluded) = rules.excluded(rel, is_dir)
            {
                return excluded;
            }
        }
        false
    }

    fn children_batch(
        &self,
        dir: &Path,
        depth: usize,
        chain: &Rules,
        report: &mut Report,
        after: Option<&ChildKey>,
        batch_cap: usize,
    ) -> Result<(Children, Option<usize>, bool), String> {
        let first = after.is_none();
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                report.io_error(dir, e);
                return Ok((Children::new(), None, false));
            }
        };
        let listing = matches!(self.traversal, Traversal::List(_));
        let remaining = match self.traversal {
            Traversal::List(limit) => limit.saturating_sub(report.visited),
            Traversal::Find => self.config.max_files.saturating_sub(report.visited),
            Traversal::Search(_) | Traversal::SearchFile(_) => self.config.max_files,
        };
        let batch_limit = match self.traversal {
            Traversal::List(_) => remaining.saturating_add(1).min(batch_cap),
            Traversal::Find => batch_cap,
            Traversal::Search(_) | Traversal::SearchFile(_) => {
                remaining.saturating_add(1).min(batch_cap)
            }
        };
        let mut found = Children::new();
        let mut files = 0;
        let mut count = 0;
        let mut has_more = false;
        for item in entries {
            self.work.check()?;
            let entry = match item {
                Ok(entry) => entry,
                Err(e) => {
                    if first {
                        report.io_error(dir, e);
                    }
                    continue;
                }
            };
            if let Some(prev) = after {
                let os_name = entry.file_name();
                let Some(filename) = os_name.to_str() else {
                    continue;
                };
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !listing && ft.is_symlink() {
                    continue;
                }
                // On Windows, a junction reports is_dir() && !is_symlink() until
                // metadata() checks FILE_ATTRIBUTE_REPARSE_POINT.
                let known_dir = if !ft.is_dir() || ft.is_symlink() {
                    Some(false)
                } else if cfg!(unix) {
                    Some(true)
                } else {
                    None
                };
                if let Some(directory) = known_dir {
                    let section = directory != listing;
                    if (!section && prev.0)
                        || (section == prev.0 && {
                            let lower = filename.to_lowercase();
                            (lower.as_str(), filename) <= (prev.1.as_str(), prev.2.as_str())
                        })
                    {
                        continue;
                    }
                }
            }
            let path = entry.path();
            if path.to_str().is_none() {
                if first {
                    report.skipped += 1;
                    report.issue(dir, "non_utf8_path");
                }
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) => {
                    if first {
                        report.io_error(&path, e);
                    }
                    continue;
                }
            };
            let is_link = link(&metadata);
            let directory = metadata.is_dir() && !is_link;
            if self.excluded(&path, directory, chain) {
                if first {
                    report.exclude(&path);
                }
                continue;
            }
            if is_link {
                if first
                    && (!self.respect_gitignore || !matches!(name(&path), ".ignore" | ".gitignore"))
                {
                    report.skipped_link(&path);
                }
                if !listing {
                    continue;
                }
            } else if !directory && !metadata.is_file() {
                if first {
                    report.skipped += 1;
                }
                continue;
            } else if !directory
                && let Traversal::Search(include) | Traversal::SearchFile(include) = self.traversal
                && !include.is_match(name(&path))?
            {
                if first {
                    report.exclude(&path);
                }
                continue;
            }
            if first {
                count += 1;
            }
            if depth == self.max_depth {
                continue;
            }
            let filename = name(&path);
            let key = (
                directory != listing,
                filename.to_lowercase(),
                filename.to_owned(),
            );
            if after.is_some_and(|prev| key <= *prev) {
                continue;
            }
            let kind = if is_link {
                Kind::Link
            } else if directory {
                Kind::Directory
            } else {
                Kind::file(&metadata)
            };
            if found.insert(key, kind).is_none() && !directory {
                files += 1;
            }
            // Keep the first unchecked entry. Find visits files before directories,
            // so only a full file budget plus one file can rule out subtrees.
            let cap = if matches!(self.traversal, Traversal::Find) && files > remaining {
                remaining.saturating_add(1).min(batch_limit)
            } else {
                batch_limit
            };
            while found.len() > cap {
                found.pop_last();
                has_more = true;
            }
        }
        if matches!(self.traversal, Traversal::List(_))
            && batch_limit == remaining.saturating_add(1)
        {
            has_more = false;
        }
        if matches!(self.traversal, Traversal::Find)
            && files > remaining
            && remaining.saturating_add(1) <= batch_limit
        {
            has_more = false;
        }
        Ok((found, first.then_some(count), has_more))
    }

    pub fn visit(
        &self,
        root: &Path,
        report: &mut Report,
        visit: impl FnMut(Entry, &mut Report) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.visit_with_batch_cap(root, report, MAX_BATCH, visit)
    }

    fn visit_with_batch_cap(
        &self,
        root: &Path,
        report: &mut Report,
        batch_cap: usize,
        mut visit: impl FnMut(Entry, &mut Report) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.work.check()?;
        let allow_file = matches!(
            self.traversal,
            Traversal::Search(_) | Traversal::SearchFile(_)
        );
        let single_file = matches!(self.traversal, Traversal::SearchFile(_));
        let listing = matches!(self.traversal, Traversal::List(_));
        // A trailing slash would resolve a directory symlink before inspection on Unix.
        let meta = match fs::symlink_metadata(root.components().as_path()) {
            Ok(m) => m,
            Err(e) => {
                report.io_error(root, e);
                return Ok(());
            }
        };
        let base = match fs::canonicalize(root) {
            Ok(path) => path,
            Err(e) => {
                report.io_error(root, e);
                return Ok(());
            }
        };
        let is_link = link(&meta);
        let metadata = if is_link {
            if single_file && !base.is_file() {
                return Err(if base.is_dir() {
                    "Path is a directory. Use --encoding only with a single regular file"
                } else {
                    "Choose a regular file"
                }
                .into());
            }
            if !allow_file || !base.is_file() {
                report.skipped_link(root);
                report.issue(root, "directory_link");
                return Ok(());
            }
            fs::metadata(&base).map_err(|e| e.to_string())?
        } else {
            meta
        };
        if single_file && !metadata.is_file() {
            return Err(if metadata.is_dir() {
                "Path is a directory. Use --encoding only with a single regular file"
            } else {
                "Choose a regular file"
            }
            .into());
        }
        if base.to_str().is_none() {
            return Err("Use a UTF-8 path".into());
        }
        let mut chain = Vec::new();
        let candidate = if is_link { root } else { &base };
        for dir in candidate
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            self.rules(dir, &mut chain, report)?;
        }
        if !allow_file && !metadata.is_dir() {
            return Err("Supply an absolute directory path".into());
        }
        if self.excluded(candidate, metadata.is_dir(), &chain)
            || candidate
                .ancestors()
                .skip(1)
                .any(|p| self.config.ignored_dirs.iter().any(|n| n == name(p)))
        {
            report.exclude(root);
            return Ok(());
        }
        if !metadata.is_dir() {
            if metadata.is_file() {
                if let Traversal::Search(include) | Traversal::SearchFile(include) = self.traversal
                    && !include.is_match(name(root))?
                {
                    report.exclude(&base);
                    return Ok(());
                }
                visit(
                    Entry {
                        relative: PathBuf::from(name(root)),
                        path: base,
                        kind: Kind::file(&metadata),
                        children: None,
                    },
                    report,
                )?;
            } else {
                report.skipped += 1;
                report.issue(root, "not_regular");
            }
            return Ok(());
        }
        enum Step {
            Root,
            Children {
                dir: PathBuf,
                children: Children,
                depth: usize,
                chain_len: usize,
                last_key: Option<ChildKey>,
                has_more: bool,
            },
        }
        let mut stack = vec![Step::Root];
        while let Some(step) = stack.pop() {
            self.work.check()?;
            let (path, kind) = match step {
                Step::Root => (base.clone(), Kind::Directory),
                Step::Children {
                    dir,
                    mut children,
                    depth,
                    chain_len,
                    mut last_key,
                    mut has_more,
                } => {
                    let next = loop {
                        if let Some((key, kind)) = children.pop_first() {
                            let path = dir.join(&key.2);
                            last_key = Some(key);
                            stack.push(Step::Children {
                                dir,
                                children,
                                depth,
                                chain_len,
                                last_key,
                                has_more,
                            });
                            break Some((path, kind));
                        }
                        if !has_more {
                            chain.truncate(chain_len);
                            break None;
                        }
                        let (batch, _, more) = self.children_batch(
                            &dir,
                            depth,
                            &chain,
                            report,
                            last_key.as_ref(),
                            batch_cap,
                        )?;
                        children = batch;
                        has_more = more;
                    };
                    let Some(item) = next else {
                        continue;
                    };
                    item
                }
            };
            let depth = stack.len();
            let directory = matches!(kind, Kind::Directory);
            let mut entry = Entry {
                relative: path
                    .strip_prefix(&base)
                    .map_err(|_| "Directory path changed")?
                    .to_owned(),
                path,
                kind,
                children: None,
            };
            let limit = match self.traversal {
                Traversal::List(limit) if depth > 0 => Some(limit),
                Traversal::Find if !directory => Some(self.config.max_files),
                _ => None,
            };
            if let Some(limit) = limit {
                if report.visited == limit {
                    report.unchecked = Some(entry.relative.clone());
                    break;
                }
                report.visited += 1;
            }
            if !directory {
                if !visit(entry, report)? {
                    break;
                }
                continue;
            }
            if depth == self.max_depth && !listing {
                continue;
            }
            if !matches!(fs::canonicalize(&entry.path),Ok(p) if p==entry.path) {
                report.skipped += 1;
                report.issue(&entry.path, "directory_changed");
                continue;
            }
            let n = chain.len();
            self.rules(&entry.path, &mut chain, report)?;
            let (children, count, has_more) =
                self.children_batch(&entry.path, depth, &chain, report, None, batch_cap)?;
            entry.children = count;
            stack.push(Step::Children {
                dir: entry.path.clone(),
                children,
                depth,
                chain_len: n,
                last_key: None,
                has_more,
            });
            if listing && depth > 0 && !visit(entry, report)? {
                break;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    absolute_dir_path: PathBuf,
    max_depth: Option<usize>,
    max_entries: Option<usize>,
    #[serde(default)]
    include_hidden: bool,
    respect_gitignore: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Find {
    absolute_dir_path: PathBuf,
    pattern: String,
    #[serde(default)]
    fuzzy: bool,
    max_depth: Option<usize>,
    max_results: Option<usize>,
    #[serde(default)]
    include_hidden: bool,
    respect_gitignore: Option<bool>,
}

pub enum Query {
    List(List),
    Find(Find),
}

#[derive(serde::Serialize)]
pub struct DirectoryRow {
    path: PathBuf,
    #[serde(rename = "type")]
    kind: &'static str,
    size_bytes: Option<u64>,
    child_count: Option<usize>,
    modified_unix_ns: Option<i128>,
}

impl DirectoryRow {
    fn render(&self, listing: bool) -> String {
        if !listing {
            return format!(
                "{:?} size_bytes={} modified_unix_ns={}",
                self.path,
                self.size_bytes.unwrap_or_default(),
                self.modified_unix_ns.unwrap_or_default()
            );
        }
        let metadata = match self.kind {
            "dir" => format!(
                " child_count={}",
                self.child_count.map_or("unknown".into(), |n| n.to_string())
            ),
            "file" => format!(" size_bytes={}", self.size_bytes.unwrap_or_default()),
            _ => String::new(),
        };
        format!("{:?} type={}{}", display(&self.path), self.kind, metadata)
    }
}

pub struct Page {
    pub rows: Vec<DirectoryRow>,
    pub report: Report,
    pub scope: &'static str,
    pub matches: Option<usize>,
    pub order: Option<&'static str>,
    pub listing: bool,
    status: String,
    pub clipped: bool,
}

impl Page {
    pub fn render(&self, n: usize) -> String {
        let delivery = if self.clipped || n < self.rows.len() {
            "clipped retry=narrow_directory"
        } else {
            "complete"
        };
        let mut text = format!("{} shown={n} delivery={delivery}", self.status);
        for row in &self.rows[..n] {
            text.push('\n');
            text.push_str(&row.render(self.listing));
        }
        text
    }
}

pub fn discover(query: Query, work: &Work<'_>, config: &Config) -> Result<Page, String> {
    let (path, max_depth, include_hidden, ignore, limit) = match &query {
        Query::List(q) => (
            &q.absolute_dir_path,
            q.max_depth.unwrap_or(1),
            q.include_hidden,
            q.respect_gitignore,
            q.max_entries.unwrap_or(config.max_entries),
        ),
        Query::Find(q) => (
            &q.absolute_dir_path,
            q.max_depth.unwrap_or(usize::MAX),
            q.include_hidden,
            q.respect_gitignore,
            q.max_results.unwrap_or(config.max_results),
        ),
    };
    validate(path)?;
    let listing = matches!(query, Query::List(_));
    if max_depth == 0 || limit == 0 || limit > if listing { 1000 } else { 500 } {
        return Err("Check depth and result limits against tools/list".into());
    }
    let matcher = match &query {
        Query::Find(q) => {
            if q.fuzzy && q.pattern.chars().count() > 512 {
                return Err("Use at most 512 characters for fuzzy filenames".into());
            }
            Some((glob(&q.pattern)?, q))
        }
        _ => None,
    };
    let walk = Walk {
        config,
        work,
        include_hidden,
        respect_gitignore: ignore.unwrap_or(config.respect_gitignore),
        traversal: if listing {
            Traversal::List(limit)
        } else {
            Traversal::Find
        },
        max_depth,
    };
    let mut report = Report::default();
    let mut rows = vec![];
    let mut found = vec![];
    walk.visit(path, &mut report, |entry, report| {
        if let Some((glob, query)) = &matcher {
            let filename = name(&entry.path);
            if glob.is_match(filename)?
                || query.fuzzy
                    && TextDiff::from_chars(&query.pattern, filename).ratio()
                        >= config.fuzzy_threshold
            {
                let Kind::File { size, modified } = entry.kind else {
                    return Ok(true);
                };
                match modified {
                    Ok(time) => found.push((time, entry.relative, size)),
                    Err(e) => report.io_error(&entry.path, e),
                }
            }
        } else {
            let (kind, size_bytes, modified_unix_ns) = match entry.kind {
                Kind::Link => ("link", None, None),
                Kind::Directory => ("dir", None, None),
                Kind::File { size, modified } => ("file", Some(size), modified.ok().map(epoch)),
            };
            rows.push(DirectoryRow {
                path: entry.relative,
                kind,
                size_bytes,
                child_count: entry.children,
                modified_unix_ns,
            });
        }
        Ok(true)
    })?;
    let complete = report.unchecked.is_none() && !report.incomplete();
    let scope = if complete { "complete" } else { "incomplete" };
    let visited = report.visited;
    let mut status = format!("scope={scope} visited={visited} {}", report.summary());
    if let Some(next) = &report.unchecked {
        let reason = if listing { "entry_limit" } else { "file_limit" };
        status.push_str(&format!(
            " reason={reason} unchecked={} narrow_to=subdirectory",
            label(next)
        ));
    }
    let clipped = found.len() > limit;
    let matches = (!listing).then_some(found.len());
    let order = (!listing).then_some(if complete {
        "newest_first"
    } else {
        "traversal"
    });
    if !listing {
        if complete {
            found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            status.push_str(&format!(
                " total_matches={} order=newest_first",
                found.len()
            ));
        } else {
            status.push_str(&format!(
                " observed_matches={} order=traversal",
                found.len()
            ));
        }
        for (time, relative, size) in found.into_iter().take(limit) {
            rows.push(DirectoryRow {
                path: path.join(relative),
                kind: "file",
                size_bytes: Some(size),
                child_count: None,
                modified_unix_ns: Some(epoch(time)),
            });
        }
    }
    Ok(Page {
        rows,
        report,
        scope,
        matches,
        order,
        listing,
        status,
        clipped,
    })
}

fn epoch(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(v) => v.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_count_every_entry_but_retain_only_the_prefix_and_first_unchecked() {
        let dir = tempfile::tempdir().unwrap();
        for filename in [".hidden", "z", "c", "B", "a"] {
            fs::write(dir.path().join(filename), "").unwrap();
        }
        fs::create_dir(dir.path().join("last")).unwrap();
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        config.max_files = 2;
        let work = Work::for_test(&|| false);
        for (traversal, expected) in [
            (Traversal::List(2), ["last", "a"]),
            (Traversal::Find, ["a", "B"]),
        ] {
            let walk = Walk {
                config: &config,
                work: &work,
                include_hidden: false,
                respect_gitignore: false,
                traversal,
                max_depth: 2,
            };
            let mut report = Report {
                visited: 1,
                ..Report::default()
            };
            let (children, count, has_more) = walk
                .children_batch(dir.path(), 1, &Rules::new(), &mut report, None, MAX_BATCH)
                .unwrap();
            let retained: Vec<_> = children.keys().map(|(_, _, name)| name.as_str()).collect();
            assert_eq!(retained, expected);
            assert_eq!(count, Some(5));
            assert!(!has_more);
            assert_eq!(report.excluded, 1);
        }
    }

    #[test]
    fn search_batch_retains_only_bounded_candidates_and_filters_include_pattern() {
        let dir = tempfile::tempdir().unwrap();
        for filename in [".hidden.rs", "d.rs", "c.txt", "b.rs", "a.txt", "a.rs"] {
            fs::write(dir.path().join(filename), "").unwrap();
        }
        fs::create_dir(dir.path().join("sub")).unwrap();
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        config.max_files = 1;
        let work = Work::for_test(&|| false);
        let include = glob("*.rs").unwrap();
        let walk = Walk {
            config: &config,
            work: &work,
            include_hidden: false,
            respect_gitignore: false,
            traversal: Traversal::Search(&include),
            max_depth: usize::MAX,
        };
        let mut report = Report::default();
        let (children, count, has_more) = walk
            .children_batch(dir.path(), 0, &Rules::new(), &mut report, None, MAX_BATCH)
            .unwrap();
        let retained: Vec<_> = children.keys().map(|(_, _, name)| name.as_str()).collect();
        assert_eq!(retained, vec!["a.rs", "b.rs"]);
        assert_eq!(count, Some(4));
        assert!(has_more);
        // .hidden.rs + a.txt + c.txt
        assert_eq!(report.excluded, 3);
    }

    #[test]
    fn batched_directory_traversal_visits_all_entries_in_exact_order_without_duplicate_counts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        for filename in [
            ".hidden", "f.txt", "e.log", "d.txt", "c.txt", "B.txt", "a.txt",
        ] {
            fs::write(root.join(filename), "hit").unwrap();
        }
        fs::create_dir(root.join("sub_a")).unwrap();
        fs::write(root.join("sub_a/1.txt"), "hit").unwrap();
        fs::write(root.join("sub_a/2.txt"), "hit").unwrap();
        fs::write(root.join("sub_a/3.txt"), "hit").unwrap();
        fs::create_dir(root.join("sub_b")).unwrap();
        fs::write(root.join("sub_b/z.txt"), "hit").unwrap();

        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        config.max_files = 100;
        let work = Work::for_test(&|| false);
        let include = glob("*.txt").unwrap();
        let walk = Walk {
            config: &config,
            work: &work,
            include_hidden: false,
            respect_gitignore: false,
            traversal: Traversal::Search(&include),
            max_depth: usize::MAX,
        };

        let mut full_report = Report::default();
        let mut full_order = Vec::new();
        walk.visit(&root, &mut full_report, |entry, _| {
            full_order.push(display(&entry.relative));
            Ok(true)
        })
        .unwrap();

        let mut batched_report = Report::default();
        let mut batched_order = Vec::new();
        walk.visit_with_batch_cap(&root, &mut batched_report, 2, |entry, _| {
            batched_order.push(display(&entry.relative));
            Ok(true)
        })
        .unwrap();

        assert_eq!(
            batched_order,
            vec![
                "a.txt",
                "B.txt",
                "c.txt",
                "d.txt",
                "f.txt",
                "sub_a/1.txt",
                "sub_a/2.txt",
                "sub_a/3.txt",
                "sub_b/z.txt",
            ]
        );
        assert_eq!(batched_order, full_order);
        // .hidden + e.log, counted exactly once across all batches.
        assert_eq!(batched_report.excluded, 2);
        assert_eq!(full_report.excluded, 2);
    }

    #[test]
    fn batched_traversal_matches_full_for_list_find_and_search_with_subdirs_and_ignore() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join(".gitignore"), "*.skip\nignored_dir/\n").unwrap();
        for filename in [".hidden", "a.txt", "B.txt", "c.skip", "d.txt", "e.txt"] {
            fs::write(root.join(filename), "hit").unwrap();
        }
        for sub in ["dir_a", "Dir_B", "dir_c", "ignored_dir"] {
            fs::create_dir(root.join(sub)).unwrap();
            fs::write(root.join(sub).join("leaf.txt"), "hit").unwrap();
        }
        let mut config = Config::from_env();
        config.ignored_dirs.clear();
        config.max_files = 100;
        let work = Work::for_test(&|| false);
        let include = glob("*.txt").unwrap();

        for traversal in [
            Traversal::List(100),
            Traversal::Find,
            Traversal::Search(&include),
        ] {
            let walk = Walk {
                config: &config,
                work: &work,
                include_hidden: false,
                respect_gitignore: true,
                traversal,
                max_depth: usize::MAX,
            };
            let mut full_report = Report::default();
            let mut full_order = Vec::new();
            walk.visit(&root, &mut full_report, |entry, _| {
                full_order.push(display(&entry.relative));
                Ok(true)
            })
            .unwrap();

            let mut batched_report = Report::default();
            let mut batched_order = Vec::new();
            walk.visit_with_batch_cap(&root, &mut batched_report, 2, |entry, _| {
                batched_order.push(display(&entry.relative));
                Ok(true)
            })
            .unwrap();

            assert_eq!(batched_order, full_order);
            assert_eq!(batched_report.excluded, full_report.excluded);
            assert_eq!(batched_report.visited, full_report.visited);
            assert_eq!(batched_report.skipped, full_report.skipped);
        }
    }

    #[test]
    fn ignore_braces_are_literal_with_and_without_unicode_wildcards() {
        let rules = r"file{1,2}.txt
{doc}.txt
open{
}close
escaped\{a,b\}
\!{root}
*.tmp
!keep{1,2}.tmp
/packages/{win,unix}/**/result*.csv
cache{1,2}/";
        for extra in ["", "\n?.log"] {
            let text = format!("{rules}{extra}");
            let rules = IgnoreRules::compile(&text, &Work::for_test(&|| false)).unwrap();
            for (name, expected) in [
                ("file{1,2}.txt", Some(true)),
                ("sub/file{1,2}.txt", Some(true)),
                ("file1.txt", None),
                ("file2.txt", None),
                ("{doc}.txt", Some(true)),
                ("doc.txt", None),
                ("open{", Some(true)),
                ("}close", Some(true)),
                ("escaped{a,b}", Some(true)),
                ("!{root}", Some(true)),
                ("keep1.tmp", Some(true)),
                ("keep{1,2}.tmp", Some(false)),
                ("packages/{win,unix}/pkg/result.csv", Some(true)),
                ("packages/unix/pkg/result.csv", None),
                ("sub/packages/{win,unix}/pkg/result.csv", None),
                ("cache{1,2}/note", Some(true)),
                ("cache1/note", None),
            ] {
                assert_eq!(rules.excluded(Path::new(name), false), expected, "{name}");
            }
        }
    }

    #[test]
    fn ignore_braces_preserve_classes_and_escaped_brackets() {
        let text = r"range[z-}]{x,y}
set[]{}]{x,y}
exclude[!{}]{x}
\[{a,b}]
文?{a,b}
named[[:digit:]z-}]{a,b}
id[A-[:digit:]{1,2}[.]txt";
        let rules = IgnoreRules::compile(text, &Work::for_test(&|| false)).unwrap();
        for name in [
            "range|{x,y}",
            "set]{x,y}",
            "set{{x,y}",
            "excludeé{x}",
            "[{a,b}]",
            "文ø{a,b}",
            "named7{a,b}",
            "named|{a,b}",
            "idA{1,2}.txt",
        ] {
            assert_eq!(rules.excluded(Path::new(name), false), Some(true), "{name}");
        }
        for name in ["range|x", "set}y", "exclude}{x}", "[a]", "文øb", "idA1.txt"] {
            assert_eq!(rules.excluded(Path::new(name), false), None, "{name}");
        }
    }

    #[test]
    fn nested_anchored_rules_comments_blanks_and_unclosed_classes_across_compilers() {
        let work = Work::for_test(&|| false);

        for (extra, expect_mixed) in [("", false), ("\n?.tmp\n", true)] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let root = base.join("root");
            fs::create_dir(&root).unwrap();
            fs::write(
                root.join(".gitignore"),
                format!("# root comment\n\n   \n/cache\n*.log\n{extra}"),
            )
            .unwrap();
            fs::create_dir_all(root.join("cache")).unwrap();
            fs::write(root.join("cache/item.txt"), "x").unwrap();
            fs::create_dir_all(root.join("deep/cache")).unwrap();
            fs::write(root.join("deep/cache/item.txt"), "x").unwrap();
            fs::create_dir_all(root.join("local")).unwrap();
            fs::write(root.join("local/keep.txt"), "x").unwrap();
            fs::create_dir_all(root.join("sub/local")).unwrap();
            fs::write(
                root.join("sub/.gitignore"),
                format!("# nested comment\n\n/local/\n{extra}"),
            )
            .unwrap();
            fs::write(root.join("sub/local/x.txt"), "x").unwrap();
            fs::write(root.join("sub/x.txt"), "x").unwrap();
            fs::write(root.join("debug.log"), "x").unwrap();

            let mut config = Config::from_env();
            config.ignored_dirs.clear();
            let walk = Walk {
                config: &config,
                work: &work,
                include_hidden: false,
                respect_gitignore: true,
                traversal: Traversal::Find,
                max_depth: usize::MAX,
            };

            let mut chain = Rules::new();
            let mut report = Report::default();
            walk.rules(&root, &mut chain, &mut report).unwrap();
            walk.rules(&root.join("sub"), &mut chain, &mut report)
                .unwrap();
            assert_eq!(chain.len(), 2);
            for (_, compiled) in &chain {
                assert_eq!(matches!(compiled, IgnoreRules::Mixed { .. }), expect_mixed);
            }

            assert!(walk.excluded(&root.join("cache"), true, &chain));
            assert!(!walk.excluded(&root.join("deep/cache"), true, &chain));
            assert!(!walk.excluded(&root.join("local"), true, &chain));
            assert!(walk.excluded(&root.join("sub/local"), true, &chain));
            assert!(walk.excluded(&root.join("sub/local/x.txt"), false, &chain));
            assert!(!walk.excluded(&root.join("sub/x.txt"), false, &chain));
            assert!(walk.excluded(&root.join("debug.log"), false, &chain));
            assert!(!walk.excluded(&root.join("# root comment"), false, &chain));

            let mut visited = Vec::new();
            let mut walk_report = Report::default();
            walk.visit(&root, &mut walk_report, |entry, _| {
                visited.push(display(&entry.relative));
                Ok(true)
            })
            .unwrap();
            assert_eq!(
                visited,
                vec!["deep/cache/item.txt", "local/keep.txt", "sub/x.txt"]
            );
        }

        let malformed = IgnoreRules::compile("# header\n\nbuild/\n[!\n*.log\n", &work).unwrap();
        assert!(matches!(malformed, IgnoreRules::Mixed { .. }));
        assert_eq!(malformed.excluded(Path::new("build"), true), Some(true));
        assert_eq!(malformed.excluded(Path::new("build"), false), None);
        assert_eq!(
            malformed.excluded(Path::new("debug.log"), false),
            Some(true)
        );
        assert_eq!(malformed.excluded(Path::new("main.py"), false), None);
        assert_eq!(malformed.excluded(Path::new("# header"), false), None);
    }
}
