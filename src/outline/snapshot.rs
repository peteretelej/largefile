use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::{COMPATIBILITY, Manifest, Member, Omission, Policy, SnapshotDigest, Summary, prepare};
use crate::{config::Config, file, navigation};

pub const FORMAT: u32 = 2;
const MAX_RECORD: usize = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Header {
    format: u32,
    revision: String,
    policy: Policy,
    requested: usize,
}

struct Record(Vec<u8>);

impl Write for Record {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_RECORD - self.0.len() {
            return Err(io::Error::other("Snapshot record exceeds storage limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn record(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut bytes = Record(Vec::new());
    serde_json::to_writer(&mut bytes, value).map_err(|e| e.to_string())?;
    bytes.write_all(b"\n").map_err(|e| e.to_string())?;
    Ok(bytes.0)
}

fn write_record(
    output: &mut impl Write,
    hash: &mut Sha256,
    value: &impl Serialize,
) -> Result<(), String> {
    let bytes = record(value)?;
    output.write_all(&bytes).map_err(|e| e.to_string())?;
    hash.update(bytes);
    Ok(())
}

fn read_record<T: DeserializeOwned + Serialize>(
    input: &mut impl BufRead,
    hash: &mut Sha256,
) -> Result<T, String> {
    let mut bytes = Vec::new();
    input
        .take(MAX_RECORD as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_RECORD || !bytes.ends_with(b"\n") {
        return Err("Incomplete or oversized snapshot record".into());
    }
    let value: T =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid snapshot record: {e}"))?;
    // Canonical encoding also rejects duplicate, unknown and absent fields.
    if record(&value)? != bytes {
        return Err("Invalid snapshot record encoding".into());
    }
    hash.update(bytes);
    Ok(value)
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Header {
    fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err("Unsupported snapshot format".into());
        }
        if self.policy.extractor_compatibility != COMPATIBILITY {
            return Err("Unsupported snapshot extractor".into());
        }
        if self.revision.is_empty()
            || self.policy.max_syntax_bytes != navigation::MAX_SYNTAX_BYTES
            || self.policy.max_symbols != navigation::MAX_SYMBOLS
            || self.policy.file_timeout_seconds == 0
        {
            return Err("Invalid snapshot producer policy".into());
        }
        Ok(())
    }
}

fn validate_member(member: &Member, header: &Header) -> Result<(), String> {
    header.policy.path_convention.validate(&member.path)?;
    let basename = member.path.rsplit('/').next().unwrap_or_default();
    let extension = basename
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty() && basename != "..")
        .map_or("", |(_, ext)| ext)
        .to_ascii_lowercase();
    if member.extension != extension || member.symbols.len() > header.policy.max_symbols {
        return Err("Invalid snapshot member".into());
    }
    if member.omission.is_some() {
        if !member.symbols.is_empty() {
            return Err("Omitted snapshot member has declarations".into());
        }
    } else if member.identity.is_none() {
        return Err("Missing snapshot identity".into());
    }
    let verified_omission = matches!(
        member.omission,
        Some(
            Omission::UnsupportedLanguage
                | Omission::ParserDisabled
                | Omission::SyntaxError
                | Omission::GrammarUnavailable
                | Omission::SizeLimit
                | Omission::SymbolLimit
        )
    );
    if member.omission.is_some() && member.identity.is_some() != verified_omission {
        return Err("Invalid snapshot omission identity".into());
    }
    if !header.policy.tree_sitter
        && !matches!(member.extension.as_str(), "md" | "markdown")
        && member.omission.is_none()
    {
        return Err("Parsed snapshot member contradicts producer policy".into());
    }
    if header.policy.tree_sitter && member.omission == Some(Omission::ParserDisabled) {
        return Err("Omitted snapshot member contradicts producer policy".into());
    }
    if let Some(identity) = &member.identity {
        if !is_hash(&identity.content_hash)
            || !file::valid_provenance(
                &identity.encoding,
                identity.encoding_source,
                identity.encoding_warning.as_deref(),
            )
        {
            return Err("Invalid snapshot identity".into());
        }
        let mut first = 0;
        for (index, symbol) in member.symbols.iter().enumerate() {
            let decl = &symbol.declaration;
            if decl.first == 0
                || decl.first < first
                || decl.last < decl.first
                || decl.last > identity.total_lines
                || decl.kind.is_empty()
            {
                return Err("Invalid snapshot declaration span".into());
            }
            first = decl.first;
            if let Some(parent) = symbol.parent {
                let enclosing = member
                    .symbols
                    .get(parent)
                    .filter(|_| parent < index)
                    .ok_or("Invalid snapshot parent ordinal")?;
                let span = &enclosing.declaration;
                if span.first > decl.first
                    || span.last < decl.last
                    || matches!(span.kind.as_str(), "import" | "prototype")
                {
                    return Err("Invalid snapshot parent span".into());
                }
            }
        }
    }
    Ok(())
}

fn inspect_reader(
    mut input: impl BufRead,
    expected: Option<&str>,
    mut consume: impl FnMut(&Member) -> Result<(), String>,
) -> Result<Summary, String> {
    let mut physical = Sha256::new();
    let header: Header = read_record(&mut input, &mut physical)?;
    header.validate()?;
    let mut logical = SnapshotDigest::new(&header.revision, &header.policy, header.requested)?;
    let mut previous = None::<String>;
    let mut parsed = 0;
    let mut counts = std::collections::BTreeMap::new();
    let mut query_error = None;
    for _ in 0..header.requested {
        let member: Member = read_record(&mut input, &mut physical)?;
        validate_member(&member, &header)?;
        if previous.as_ref().is_some_and(|key| key >= &member.path) {
            return Err("Snapshot keys must be sorted and unique".into());
        }
        logical.add(&member)?;
        if let Some(reason) = member.omission {
            *counts.entry(reason).or_insert(0) += 1;
        } else {
            parsed += 1;
        }
        if query_error.is_none() {
            query_error = consume(&member).err();
        }
        previous = Some(member.path);
    }
    let summary: Summary = read_record(&mut input, &mut physical)?;
    let actual = hex(physical);
    let stored: String = read_record(&mut input, &mut Sha256::new())?;
    if actual != stored || !input.fill_buf().map_err(|e| e.to_string())?.is_empty() {
        return Err("Snapshot integrity check failed".into());
    }
    let computed = Summary {
        snapshot_id: logical.finish(),
        revision: header.revision,
        policy: header.policy,
        requested: header.requested,
        parsed,
        omitted: header.requested - parsed,
        omission_counts: counts,
    };
    if record(&summary)? != record(&computed)? {
        return Err("Snapshot summary or logical identity mismatch".into());
    }
    if expected.is_some_and(|id| id != summary.snapshot_id) {
        return Err("Snapshot does not match expected ID".into());
    }
    if let Some(error) = query_error {
        return Err(error);
    }
    Ok(summary)
}

pub fn inspect(
    path: &Path,
    expected: Option<&str>,
    consume: impl FnMut(&Member) -> Result<(), String>,
) -> Result<Summary, String> {
    let file = file::regular(path, true).map_err(file::access)?;
    inspect_reader(BufReader::new(file), expected, consume)
}

pub fn publish<E: From<String>>(
    root: &Path,
    manifest: Manifest,
    dest: &Path,
    config: &Config,
    receipt: impl FnOnce(&Summary) -> Result<Vec<u8>, E>,
) -> Result<(Vec<u8>, String), E> {
    let directory = dest
        .parent()
        .ok_or_else(|| "Choose a snapshot destination directory".to_owned())?;
    match std::fs::symlink_metadata(dest) {
        Ok(_) => return Err("Snapshot destination already exists".to_owned().into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Cannot inspect snapshot destination: {error}").into()),
    }
    let mut output = NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
    let mut physical = Sha256::new();
    let header = Header {
        format: FORMAT,
        revision: manifest.revision.clone(),
        policy: Policy::from_config(config),
        requested: manifest.files.len(),
    };
    write_record(&mut output, &mut physical, &header)?;
    let summary = prepare(root, manifest, config, |member| {
        write_record(&mut output, &mut physical, member)
    })?;
    write_record(&mut output, &mut physical, &summary)?;
    output
        .write_all(&record(&hex(physical))?)
        .map_err(|e| e.to_string())?;
    output.flush().map_err(|e| e.to_string())?;
    output.as_file().sync_all().map_err(|e| e.to_string())?;
    let verified = inspect_reader(
        BufReader::new(output.reopen().map_err(|e| e.to_string())?),
        Some(&summary.snapshot_id),
        |_| Ok(()),
    )?;
    let bytes = receipt(&verified)?;
    output
        .persist_noclobber(dest)
        .map_err(|e| format!("Cannot publish snapshot: {e}"))?;
    Ok((bytes, summary.snapshot_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn publication_rechecks_destination_after_preparation() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("snapshot");
        let manifest = Manifest {
            revision: "pin".into(),
            files: vec![],
            encodings: std::collections::BTreeMap::new(),
        };
        let result = publish(temp.path(), manifest, &dest, &Config::from_env(), |_| {
            std::fs::write(&dest, b"other publisher").unwrap();
            Ok::<_, String>(vec![])
        });
        assert!(result.unwrap_err().contains("Cannot publish snapshot"));
        assert_eq!(std::fs::read(dest).unwrap(), b"other publisher");
    }

    #[test]
    fn well_formed_records_require_supported_policy_and_semantic_invariants() {
        let mut header = Header {
            format: FORMAT,
            revision: "pin".into(),
            policy: Policy::from_config(&Config::from_env()),
            requested: 1,
        };
        header.policy.tree_sitter = true;
        let mut member = Member {
            path: "sample.rs".into(),
            extension: "rs".into(),
            omission: None,
            identity: Some(super::super::Identity {
                content_hash: "0".repeat(64),
                raw_size: 10,
                total_lines: 2,
                encoding: "UTF-8".into(),
                encoding_source: file::EncodingSource::Detected,
                encoding_warning: None,
            }),
            symbols: vec![],
        };
        assert!(validate_member(&member, &header).is_ok());
        member.symbols.push(super::super::Symbol {
            declaration: super::super::Declaration {
                name: Some("name".into()),
                kind: "function".into(),
                first: 1,
                last: 3,
            },
            parent: None,
        });
        assert!(validate_member(&member, &header).is_err());
        member.symbols[0].declaration.last = 2;
        member.symbols[0].parent = Some(0);
        assert!(validate_member(&member, &header).is_err());
        member.symbols[0].parent = None;
        assert!(validate_member(&member, &header).is_ok());
        header.policy.tree_sitter = false;
        assert!(validate_member(&member, &header).is_err());
        header.policy.tree_sitter = true;
        for (format, extractor, timeout) in [
            (1, COMPATIBILITY, 1),
            (3, COMPATIBILITY, 1),
            (FORMAT, "outline-3", 1),
            (FORMAT, "outline-2", 1),
            (FORMAT, "outline-1", 1),
            (FORMAT, "unsupported", 1),
            (FORMAT, COMPATIBILITY, 0),
        ] {
            header.format = format;
            header.policy.extractor_compatibility = extractor.into();
            header.policy.file_timeout_seconds = timeout;
            let mut stream = Vec::new();
            let mut hash = Sha256::new();
            write_record(&mut stream, &mut hash, &header).unwrap();
            write_record(&mut stream, &mut hash, &member).unwrap();
            let mut logical = SnapshotDigest::new(&header.revision, &header.policy, 1).unwrap();
            logical.add(&member).unwrap();
            let summary = Summary {
                snapshot_id: logical.finish(),
                revision: header.revision.clone(),
                policy: serde_json::from_value(serde_json::to_value(&header.policy).unwrap())
                    .unwrap(),
                requested: 1,
                parsed: 1,
                omitted: 0,
                omission_counts: Default::default(),
            };
            write_record(&mut stream, &mut hash, &summary).unwrap();
            stream.extend(record(&hex(hash)).unwrap());
            assert!(inspect_reader(Cursor::new(stream), None, |_| Ok(())).is_err());
        }
    }

    #[test]
    fn validate_member_enforces_canonical_encoding_and_provenance() {
        use file::EncodingSource::{Bom, Declared, Detected, Inferred};

        let mut header = Header {
            format: FORMAT,
            revision: "pin".into(),
            policy: Policy::from_config(&Config::from_env()),
            requested: 1,
        };
        header.policy.tree_sitter = true;
        let check = |encoding: &str, source: file::EncodingSource, warning: Option<&str>| {
            let member = Member {
                path: "sample.rs".into(),
                extension: "rs".into(),
                omission: None,
                identity: Some(super::super::Identity {
                    content_hash: "0".repeat(64),
                    raw_size: 10,
                    total_lines: 2,
                    encoding: encoding.into(),
                    encoding_source: source,
                    encoding_warning: warning.map(str::to_owned),
                }),
                symbols: vec![],
            };
            validate_member(&member, &header)
        };

        for (encoding, source, warning) in [
            ("UTF-8", Declared, None),
            ("UTF-8", Bom, None),
            ("UTF-8", Detected, None),
            ("UTF-16LE", Bom, None),
            ("UTF-16BE", Bom, None),
            ("UTF-32LE", Bom, None),
            ("UTF-32BE", Bom, None),
            ("UTF-7", Bom, None),
            ("UTF-32LE", Declared, None),
            ("UTF-32BE", Declared, None),
            ("UTF-7", Declared, None),
            ("ISO-2022-JP", Declared, None),
            ("Shift_JIS", Declared, None),
            ("windows-1252", Declared, None),
            ("Shift_JIS", Detected, Some("inferred-read-only")),
            ("UTF-16LE", Detected, Some("inferred-read-only")),
            ("UTF-16BE", Detected, Some("inferred-read-only")),
            ("windows-1252", Inferred, Some("inferred-read-only")),
        ] {
            assert!(
                check(encoding, source, warning).is_ok(),
                "expected valid ({encoding}, {source:?}, {warning:?})"
            );
        }

        for (encoding, source, warning) in [
            // Non-canonical aliases, whitespace, deceptive/unsupported names
            ("cp1252", Declared, None),
            ("utf-8", Declared, None),
            (" UTF-8", Declared, None),
            ("iso-8859-1", Declared, None),
            ("replacement", Declared, None),
            ("x-user-defined", Declared, None),
            // Contradictory or unproducible provenance combinations
            ("UTF-8", Declared, Some("inferred-read-only")),
            ("Shift_JIS", Declared, Some("inferred-read-only")),
            ("UTF-8", Bom, Some("inferred-read-only")),
            ("Shift_JIS", Bom, None),
            ("windows-1252", Bom, None),
            ("UTF-8", Detected, Some("inferred-read-only")),
            ("Shift_JIS", Detected, None),
            ("Shift_JIS", Detected, Some("other")),
            ("windows-1252", Detected, Some("inferred-read-only")),
            ("ISO-2022-JP", Detected, Some("inferred-read-only")),
            ("UTF-32LE", Detected, Some("inferred-read-only")),
            ("UTF-32BE", Detected, Some("inferred-read-only")),
            ("UTF-7", Detected, Some("inferred-read-only")),
            ("UTF-8", Inferred, Some("inferred-read-only")),
            ("Shift_JIS", Inferred, Some("inferred-read-only")),
            ("windows-1252", Inferred, None),
            ("windows-1252", Inferred, Some("other")),
        ] {
            assert!(
                check(encoding, source, warning).is_err(),
                "expected invalid ({encoding}, {source:?}, {warning:?})"
            );
        }
    }
}
