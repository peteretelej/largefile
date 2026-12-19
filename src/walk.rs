use std::{
    borrow::Cow,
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

#[derive(Default)]
pub struct Report {
    visited: usize,
    unchecked: Option<String>,
    excluded: usize,
    links: usize,
    first_link: Option<String>,
    first_excluded: Option<String>,
    first_binary: Option<String>,
    pub skipped: usize,
    pub absent: usize,
    pub denied: usize,
    binary: usize,
    pub overlaps: usize,
    issue: Option<String>,
}

impl Report {
    fn skipped_link(&mut self, path: &Path) {
        self.links += 1;
        self.first_link
            .get_or_insert_with(|| format!(" link={}", label(path)));
    }
    pub fn exclude(&mut self, path: &Path) {
        self.excluded += 1;
        self.first_excluded
            .get_or_insert_with(|| format!(" excluded_path={}", label(path)));
    }
    pub fn binary(&mut self, path: &Path) {
        self.binary += 1;
        self.first_binary
            .get_or_insert_with(|| format!(" binary_path={}", label(path)));
    }
    pub fn issue(&mut self, path: &Path, reason: &str) {
        self.issue
            .get_or_insert_with(|| format!(" issue={reason} path={}", label(path)));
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
            self.issue.as_deref().unwrap_or(""),
            self.first_excluded.as_deref().unwrap_or(""),
            self.first_link.as_deref().unwrap_or(""),
            self.first_binary.as_deref().unwrap_or(""),
        )
    }
}

fn link(meta: &Metadata) -> bool {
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
    pub metadata: Metadata,
    children: Option<usize>,
}

pub enum Traversal {
    Search,
    Find,
    List(usize),
}

pub struct Walk<'a> {
    pub config: &'a Config,
    pub work: &'a Work<'a>,
    pub include_hidden: bool,
    pub respect_gitignore: bool,
    pub traversal: Traversal,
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

    fn children(
        &self,
        parent: &mut Entry,
        depth: usize,
        base: &Path,
        chain: &Rules,
        report: &mut Report,
    ) -> Result<Vec<Entry>, String> {
        let dir = &parent.path;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                report.io_error(dir, e);
                return Ok(Vec::new());
            }
        };
        let listing = matches!(self.traversal, Traversal::List(_));
        let mut found = Vec::new();
        let mut count = 0;
        for item in entries {
            self.work.check()?;
            let entry = match item {
                Ok(entry) => entry,
                Err(e) => {
                    report.io_error(dir, e);
                    continue;
                }
            };
            let path = entry.path();
            let metadata = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) => {
                    report.io_error(&path, e);
                    continue;
                }
            };
            if path.to_str().is_none() {
                report.skipped += 1;
                report.issue(dir, "non_utf8_path");
                continue;
            }
            if self.excluded(&path, metadata.is_dir() && !link(&metadata), chain) {
                report.exclude(&path);
                continue;
            }
            if link(&metadata) {
                if !self.respect_gitignore || !matches!(name(&path), ".ignore" | ".gitignore") {
                    report.skipped_link(&path);
                }
                if !listing {
                    continue;
                }
            } else if !metadata.is_dir() && !metadata.is_file() {
                report.skipped += 1;
                continue;
            }
            count += 1;
            if depth == self.max_depth {
                continue;
            }
            let relative = path
                .strip_prefix(base)
                .map_err(|_| "Directory path changed")?
                .to_owned();
            found.push(Entry {
                path,
                relative,
                metadata,
                children: None,
            });
        }
        parent.children = Some(count);
        if depth < self.max_depth {
            found.sort_by_cached_key(|entry| {
                let dir = entry.metadata.is_dir() && !link(&entry.metadata);
                let filename = name(&entry.path);
                (dir != listing, filename.to_lowercase(), filename.to_owned())
            });
        }
        Ok(found)
    }

    pub fn visit(
        &self,
        root: &Path,
        report: &mut Report,
        mut visit: impl FnMut(Entry, &mut Report) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.work.check()?;
        let allow_file = matches!(self.traversal, Traversal::Search);
        let listing = matches!(self.traversal, Traversal::List(_));
        let meta = match fs::symlink_metadata(root) {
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
            if !allow_file || !base.is_file() {
                report.skipped_link(root);
                report.issue(root, "directory_link");
                return Ok(());
            }
            fs::metadata(&base).map_err(|e| e.to_string())?
        } else {
            meta
        };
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
                visit(
                    Entry {
                        relative: PathBuf::from(name(root)),
                        path: base,
                        metadata,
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
            Enter(Entry, usize),
            Leave(usize),
        }
        let mut stack = vec![Step::Enter(
            Entry {
                path: base.clone(),
                relative: PathBuf::new(),
                metadata,
                children: None,
            },
            0,
        )];
        while let Some(step) = stack.pop() {
            self.work.check()?;
            let (mut entry, depth) = match step {
                Step::Leave(n) => {
                    chain.truncate(n);
                    continue;
                }
                Step::Enter(entry, depth) => (entry, depth),
            };
            let directory = entry.metadata.is_dir() && !link(&entry.metadata);
            let limit = match self.traversal {
                Traversal::List(limit) if depth > 0 => Some(limit),
                Traversal::Find if !directory => Some(self.config.max_files),
                _ => None,
            };
            if let Some(limit) = limit {
                if report.visited == limit {
                    report.unchecked = Some(label(&entry.relative));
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
            stack.push(Step::Leave(chain.len()));
            self.rules(&entry.path, &mut chain, report)?;
            let children = self.children(&mut entry, depth, &base, &chain, report)?;
            if listing && depth > 0 && !visit(entry, report)? {
                break;
            }
            stack.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|child| Step::Enter(child, depth + 1)),
            );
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

pub struct Page {
    pub rows: Vec<String>,
    status: String,
    clipped: bool,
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
            text.push_str(row);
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
        let info = &entry.metadata;
        if let Some((glob, query)) = &matcher {
            let filename = name(&entry.path);
            if glob.is_match(filename)?
                || query.fuzzy
                    && TextDiff::from_chars(&query.pattern, filename).ratio()
                        >= config.fuzzy_threshold
            {
                match info.modified() {
                    Ok(time) => found.push((time, entry.relative, info.len())),
                    Err(e) => report.io_error(&entry.path, e),
                }
            }
        } else {
            let metadata = if link(info) {
                "type=link".to_owned()
            } else if info.is_dir() {
                format!(
                    "type=dir child_count={}",
                    entry.children.map_or("unknown".into(), |n| n.to_string())
                )
            } else {
                format!("type=file size_bytes={}", info.len())
            };
            rows.push(format!("{:?} {metadata}", display(&entry.relative)));
        }
        Ok(true)
    })?;
    let complete = report.unchecked.is_none() && !report.incomplete();
    let scope = if complete { "complete" } else { "incomplete" };
    let visited = report.visited;
    let mut status = format!("scope={scope} visited={visited} {}", report.summary());
    if let Some(next) = report.unchecked {
        let reason = if listing { "entry_limit" } else { "file_limit" };
        status.push_str(&format!(
            " reason={reason} unchecked={next} narrow_to=subdirectory"
        ));
    }
    let clipped = found.len() > limit;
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
            let modified = epoch(time);
            rows.push(format!(
                "{:?} size_bytes={size} modified_unix_ns={modified}",
                path.join(relative)
            ));
        }
    }
    Ok(Page {
        rows,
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
}
