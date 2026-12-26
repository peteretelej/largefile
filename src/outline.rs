pub mod snapshot;

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer, Serialize, de};
use sha2::{Digest, Sha256};

use crate::{
    config::Config,
    file::{self, Source},
    navigation,
    server::Work,
    walk,
};

pub const COMPATIBILITY: &str = "outline-3";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathConvention {
    Posix,
    Windows,
}

impl PathConvention {
    pub fn native() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    pub fn validate(self, key: &str) -> Result<(), String> {
        let bytes = key.as_bytes();
        let prefix =
            bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':');
        if prefix
            || key.starts_with('\\')
            || key.split('/').any(|part| {
                matches!(part, "" | "." | "..")
                    || part.contains('\0')
                    || (self == Self::Windows && !windows_component(part))
            })
        {
            return Err(format!("Invalid root-relative key: {key:?}"));
        }
        Ok(())
    }
}

fn windows_component(part: &str) -> bool {
    if part.ends_with([' ', '.'])
        || part
            .chars()
            .any(|c| c <= '\u{1f}' || "\\:*?\"<>|".contains(c))
    {
        return false;
    }
    let device = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    !matches!(
        device.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !device
        .strip_prefix("COM")
        .or_else(|| device.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

pub struct Manifest {
    pub revision: String,
    pub files: Vec<String>,
    pub encodings: BTreeMap<String, file::DeclaredEncoding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    revision: String,
    files: Vec<String>,
    #[serde(default, deserialize_with = "unique_encodings")]
    encodings: BTreeMap<String, String>,
}

fn unique_encodings<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct EncodingsVisitor;

    impl<'de> de::Visitor<'de> for EncodingsVisitor {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an encodings map")
        }

        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut encodings = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, String>()? {
                if encodings.insert(key.clone(), value).is_some() {
                    return Err(de::Error::custom(format!("duplicate encoding key `{key}`")));
                }
            }
            Ok(encodings)
        }
    }

    deserializer.deserialize_map(EncodingsVisitor)
}

// A derived struct also accepts a positional array. Require a map and
// forward its entries directly so duplicate fields remain visible to Serde.
struct ManifestObject;

impl<'de> de::Visitor<'de> for ManifestObject {
    type Value = RawManifest;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a manifest object")
    }

    fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> Result<RawManifest, M::Error> {
        RawManifest::deserialize(de::value::MapAccessDeserializer::new(map))
    }
}

impl Manifest {
    pub fn read(path: &Path) -> Result<Self, String> {
        let file = file::regular(path, true).map_err(file::access)?;
        let mut input = serde_json::Deserializer::from_reader(io::BufReader::new(file));
        let mut raw = input
            .deserialize_map(ManifestObject)
            .and_then(|manifest| input.end().map(|()| manifest))
            .map_err(|error| format!("Invalid manifest: {error}"))?;
        if raw.revision.is_empty() {
            return Err("Manifest revision must be nonempty".into());
        }
        for key in &raw.files {
            PathConvention::native().validate(key)?;
        }
        raw.files.sort_unstable();
        if raw.files.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err("Duplicate manifest key".into());
        }
        let mut encodings = BTreeMap::new();
        for (key, label) in raw.encodings {
            PathConvention::native().validate(&key)?;
            if raw.files.binary_search(&key).is_err() {
                return Err(format!("Manifest encoding key is not in files: {key:?}"));
            }
            let parsed = file::DeclaredEncoding::parse(&label)?;
            encodings.insert(key, parsed);
        }
        Ok(Self {
            revision: raw.revision,
            files: raw.files,
            encodings,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub struct Policy {
    pub extractor_compatibility: String,
    pub path_convention: PathConvention,
    pub tree_sitter: bool,
    pub max_syntax_bytes: usize,
    pub max_symbols: usize,
    pub file_timeout_seconds: u64,
}

impl Policy {
    pub fn from_config(config: &Config) -> Self {
        Self {
            extractor_compatibility: COMPATIBILITY.into(),
            path_convention: PathConvention::native(),
            tree_sitter: config.enable_tree_sitter,
            max_syntax_bytes: navigation::MAX_SYNTAX_BYTES,
            max_symbols: navigation::MAX_SYMBOLS,
            file_timeout_seconds: config.timeout_seconds(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Omission {
    Missing,
    Denied,
    Binary,
    Ambiguous,
    Undecodable,
    UnsupportedLanguage,
    ParserDisabled,
    Changed,
    SyntaxError,
    GrammarUnavailable,
    ParseInterrupted,
    Interrupted,
    SizeLimit,
    SymbolLimit,
    Link,
    Nonregular,
    Unreadable,
}

impl Omission {
    fn source(reason: &str) -> Self {
        match reason {
            file::MISSING => Self::Missing,
            file::DENIED => Self::Denied,
            file::BINARY => Self::Binary,
            file::AMBIGUOUS => Self::Ambiguous,
            file::INVALID => Self::Undecodable,
            reason if reason.starts_with(file::BOM_CONFLICT_PREFIX) => Self::Undecodable,
            file::CHANGED => Self::Changed,
            "unsupported_language" => Self::UnsupportedLanguage,
            "disabled" => Self::ParserDisabled,
            "syntax_error" => Self::SyntaxError,
            "grammar_unavailable" => Self::GrammarUnavailable,
            "parse_interrupted" => Self::ParseInterrupted,
            "Request cancelled" | "Deadline reached. Narrow the request" => Self::Interrupted,
            "size_limit" => Self::SizeLimit,
            "symbol_limit" => Self::SymbolLimit,
            _ => Self::Unreadable,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Identity {
    pub content_hash: String,
    pub raw_size: u64,
    pub total_lines: u64,
    pub encoding: String,
    pub encoding_source: file::EncodingSource,
    pub encoding_warning: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Declaration {
    pub name: Option<navigation::Name>,
    pub kind: String,
    pub first: u64,
    pub last: u64,
}

#[derive(Serialize, Deserialize)]
pub struct Symbol {
    #[serde(flatten)]
    pub declaration: Declaration,
    pub parent: Option<usize>,
}

#[derive(Serialize, Deserialize)]
pub struct Member {
    pub path: String,
    pub extension: String,
    pub omission: Option<Omission>,
    pub identity: Option<Identity>,
    pub symbols: Vec<Symbol>,
}

impl Member {
    fn omit(&mut self, reason: Omission) {
        self.omission = Some(reason);
        self.identity = None;
        self.symbols.clear();
    }
}

#[cfg(unix)]
fn directory_id(path: &Path) -> io::Result<[u64; 3]> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(io::Error::other("Choose a stable directory"));
    }
    Ok([metadata.dev(), metadata.ino(), 0])
}

#[cfg(windows)]
fn directory_id(path: &Path) -> io::Result<[u64; 3]> {
    use std::os::windows::fs::OpenOptionsExt;
    let handle = fs::File::options()
        .access_mode(0)
        .custom_flags(0x02000000 | 0x00200000)
        .open(path)?;
    let metadata = handle.metadata()?;
    if !metadata.is_dir() || walk::link(&metadata) {
        return Err(io::Error::other("Choose a stable directory"));
    }
    file::identity(&handle)
}

struct Root {
    supplied: PathBuf,
    canonical: PathBuf,
    id: [u64; 3],
}

impl Root {
    fn new(supplied: &Path) -> Result<Self, String> {
        let canonical = supplied.canonicalize().map_err(file::access)?;
        let id = directory_id(&canonical).map_err(file::access)?;
        Ok(Self {
            supplied: supplied.into(),
            canonical,
            id,
        })
    }

    fn verify(&self) -> Result<(), String> {
        if self.supplied.canonicalize().ok().as_ref() != Some(&self.canonical)
            || directory_id(&self.canonical).ok() != Some(self.id)
        {
            return Err("Root changed while preparing source facts".into());
        }
        Ok(())
    }

    fn member(&self, key: &str) -> PathObservation {
        let mut ancestors = Vec::new();
        let target = self.target(key, &mut ancestors);
        PathObservation { ancestors, target }
    }

    fn target(&self, key: &str, ancestors: &mut Vec<[u64; 3]>) -> Result<Target, Omission> {
        let mut path = self.canonical.clone();
        let mut components = key.split('/').peekable();
        while let Some(component) = components.next() {
            path.push(component);
            let metadata = fs::symlink_metadata(&path).map_err(io_omission)?;
            if walk::link(&metadata) {
                return Err(Omission::Link);
            }
            if components.peek().is_some() {
                if !metadata.is_dir() {
                    return Err(Omission::Nonregular);
                }
                ancestors.push(directory_id(&path).map_err(io_omission)?);
            } else if !metadata.is_file() {
                return Err(Omission::Nonregular);
            }
        }
        let canonical = path.canonicalize().map_err(io_omission)?;
        if !canonical.starts_with(&self.canonical) || canonical == self.canonical {
            return Err(Omission::Changed);
        }
        let handle = file::inspect_regular(&canonical).map_err(io_omission)?;
        if walk::link(&handle.metadata().map_err(io_omission)?) {
            return Err(Omission::Link);
        }
        let id = file::identity(&handle).map_err(io_omission)?;
        Ok(Target { canonical, id })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PathObservation {
    ancestors: Vec<[u64; 3]>,
    target: Result<Target, Omission>,
}

#[derive(Debug, PartialEq, Eq)]
struct Target {
    canonical: PathBuf,
    id: [u64; 3],
}

fn io_omission(error: io::Error) -> Omission {
    Omission::source(&file::access(error))
}

fn observe(
    root: &Root,
    key: String,
    declared: Option<file::DeclaredEncoding>,
    config: &Config,
    work: &Work<'_>,
    seen: &mut HashSet<[u64; 3]>,
) -> Result<Member, String> {
    let extension = Path::new(&key)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut member = Member {
        path: key,
        extension,
        omission: None,
        identity: None,
        symbols: Vec::new(),
    };
    root.verify()?;
    let before = root.member(&member.path);
    match &before.target {
        Err(reason) => member.omit(*reason),
        Ok(path) => {
            if !seen.insert(path.id) {
                return Err(format!(
                    "Manifest contains aliases of one physical file: {:?}",
                    member.path
                ));
            }
            let result = (|| {
                let mut source = Source::discovered(&path.canonical)?;
                if source.id != path.id {
                    return Err(file::CHANGED.into());
                }
                let facts =
                    navigation::extract(&mut source, &member.extension, declared, work, config)?;
                member.identity = Some(Identity {
                    content_hash: facts.content_hash,
                    raw_size: source.end,
                    total_lines: facts.total_lines,
                    encoding: facts.encoding.into(),
                    encoding_source: facts.encoding_source,
                    encoding_warning: facts.encoding_warning.map(str::to_owned),
                });
                match facts.symbols {
                    Ok(symbols) => {
                        member.symbols = symbols
                            .into_iter()
                            .map(|symbol| Symbol {
                                declaration: Declaration {
                                    name: symbol.name,
                                    kind: symbol.kind.into(),
                                    first: symbol.first,
                                    last: symbol.last,
                                },
                                parent: symbol.parent,
                            })
                            .collect()
                    }
                    Err(reason) => member.omission = Some(Omission::source(reason)),
                }
                Ok::<(), String>(())
            })();
            if let Err(reason) = result {
                member.omit(Omission::source(&reason));
            }
        }
    }
    if before != root.member(&member.path) {
        member.omit(Omission::Changed);
    }
    root.verify()?;
    if member.omission.is_none() && work.check().is_err() {
        member.omit(Omission::Interrupted);
    }
    Ok(member)
}

#[derive(Serialize, Deserialize)]
pub struct Summary {
    pub snapshot_id: String,
    pub revision: String,
    pub policy: Policy,
    pub requested: usize,
    pub parsed: usize,
    pub omitted: usize,
    pub omission_counts: BTreeMap<Omission, usize>,
}

impl Summary {
    pub fn scope(&self) -> &'static str {
        if self.omitted == 0 {
            "complete"
        } else {
            "incomplete"
        }
    }
}

// Hash the typed JSON stream rather than allocating a second copy of each file's facts.
pub struct SnapshotDigest(Sha256);

impl Write for SnapshotDigest {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl SnapshotDigest {
    pub fn new(revision: &str, policy: &Policy, requested: usize) -> Result<Self, String> {
        let mut hash = Self(Sha256::new());
        serde_json::to_writer(&mut hash, &(revision, policy, requested))
            .map_err(|e| e.to_string())?;
        Ok(hash)
    }

    pub fn add(&mut self, member: &Member) -> Result<(), String> {
        serde_json::to_writer(self, member).map_err(|error| error.to_string())
    }

    pub fn finish(self) -> String {
        self.0
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

pub fn prepare(
    root: &Path,
    manifest: Manifest,
    config: &Config,
    mut consume: impl FnMut(&Member) -> Result<(), String>,
) -> Result<Summary, String> {
    let root = Root::new(root)?;
    let policy = Policy::from_config(config);
    let requested = manifest.files.len();
    let mut hash = SnapshotDigest::new(&manifest.revision, &policy, requested)?;
    let mut seen = HashSet::new();
    let mut parsed = 0;
    let mut omission_counts = BTreeMap::new();
    for key in manifest.files {
        let declared = manifest.encodings.get(&key).copied();
        let work = Work::cli(config, b"");
        let member = observe(&root, key, declared, config, &work, &mut seen)?;
        hash.add(&member)?;
        if let Some(reason) = member.omission {
            *omission_counts.entry(reason).or_insert(0) += 1;
        } else {
            parsed += 1;
        }
        consume(&member)?;
    }
    root.verify()?;
    let snapshot_id = hash.finish();
    Ok(Summary {
        snapshot_id,
        revision: manifest.revision,
        policy,
        requested,
        parsed,
        omitted: requested - parsed,
        omission_counts,
    })
}

#[derive(Serialize)]
pub enum Query {
    Name { name: String, path: Option<String> },
    Line { path: String, line: u64 },
}

impl Query {
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Name { path, .. } => path.as_deref(),
            Self::Line { path, .. } => Some(path),
        }
    }

    pub fn select(
        &self,
        member: &Member,
        mut hit: impl FnMut(Row<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.path().is_some_and(|path| path != member.path) || member.omission.is_some() {
            return Ok(());
        }
        let identity = member
            .identity
            .as_ref()
            .ok_or("Missing verified identity")?;
        let mut emit = |symbol: &Symbol| {
            let parent = symbol
                .parent
                .map(|index| member.symbols.get(index).ok_or("Invalid parent index"))
                .transpose()?;
            hit(Row {
                path: &member.path,
                identity,
                declaration: &symbol.declaration,
                parent: parent.map(|symbol| &symbol.declaration),
            })
        };
        match self {
            Self::Name { name, .. } => {
                for symbol in &member.symbols {
                    if symbol.declaration.name.as_deref() == Some(name.as_str()) {
                        emit(symbol)?;
                    }
                }
            }
            Self::Line { line, .. } => {
                if *line > identity.total_lines {
                    return Err(format!(
                        "Line {line} is beyond end of file ({} lines)",
                        identity.total_lines
                    ));
                }
                let items = member.symbols.iter().map(|symbol| {
                    let decl = &symbol.declaration;
                    (decl.kind.as_str(), decl.first, decl.last, symbol.parent)
                });
                if let Some(index) = navigation::enclosing_index(items, *line) {
                    emit(&member.symbols[index])?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub struct Row<'a> {
    path: &'a str,
    #[serde(flatten)]
    identity: &'a Identity,
    #[serde(flatten)]
    declaration: &'a Declaration,
    parent: Option<&'a Declaration>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn historical_keys_use_the_producer_convention() {
        for key in [
            " a.rs ",
            "dir/literal\\name.rs",
            "dir/file:stream",
            "LPT¹.rs",
        ] {
            assert!(PathConvention::Posix.validate(key).is_ok(), "{key}");
            assert!(PathConvention::Windows.validate(key).is_err(), "{key}");
        }
        for key in [
            "a//b",
            "a/../b",
            "/relative.rs",
            "D:relative.rs",
            "\\root",
            "a\0b",
        ] {
            assert!(PathConvention::Posix.validate(key).is_err(), "{key}");
            assert!(PathConvention::Windows.validate(key).is_err(), "{key}");
        }
        for key in ["a b.rs", "É.rs", "dir/Upper.RS"] {
            assert!(PathConvention::Posix.validate(key).is_ok(), "{key}");
            assert!(PathConvention::Windows.validate(key).is_ok(), "{key}");
        }
    }

    #[test]
    fn interrupted_and_changed_members_discard_unverified_facts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.rs");
        let original = b"fn sample() {}\n";
        fs::write(&path, original).unwrap();
        let root = Root::new(dir.path()).unwrap();
        let mut config = Config::from_env();
        config.enable_tree_sitter = true;
        let interrupted = observe(
            &root,
            "sample.rs".into(),
            None,
            &config,
            &Work::for_test(&|| true),
            &mut HashSet::new(),
        )
        .unwrap();
        assert_eq!(interrupted.omission, Some(Omission::Interrupted));
        assert!(interrupted.identity.is_none());
        assert!(interrupted.symbols.is_empty());

        let checks = Cell::new(0);
        let stop_in_parser = || {
            checks.set(checks.get() + 1);
            checks.get() >= 3
        };
        let parse_interrupted = observe(
            &root,
            "sample.rs".into(),
            None,
            &config,
            &Work::for_test(&stop_in_parser),
            &mut HashSet::new(),
        )
        .unwrap();
        assert_eq!(parse_interrupted.omission, Some(Omission::ParseInterrupted));
        assert!(parse_interrupted.identity.is_none());
        assert!(parse_interrupted.symbols.is_empty());

        checks.set(0);
        let change_during_scan = || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                fs::write(&path, b"fn other_() {}\n").unwrap();
            }
            false
        };
        let changed = observe(
            &root,
            "sample.rs".into(),
            None,
            &config,
            &Work::for_test(&change_during_scan),
            &mut HashSet::new(),
        )
        .unwrap();
        assert_eq!(changed.omission, Some(Omission::Changed));
        assert!(changed.identity.is_none());
        assert!(changed.symbols.is_empty());
    }
}
