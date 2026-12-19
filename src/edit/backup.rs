use md5::Md5;
use sha2::Digest;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{digest, hex, read_bytes};
use crate::{
    file::{self, Source},
    server::Work,
};

pub struct Backup {
    id: String,
    path: PathBuf,
    time: u128,
    identity: [u64; 3],
    hash: Option<String>,
}

fn legacy(path: &Path) -> Result<Option<String>, String> {
    let Some(name) = path.to_str() else {
        return Ok(None);
    };
    #[cfg(windows)]
    let name = &crate::walk::normcase(name)?;
    let key = hex(&Md5::digest(name.as_bytes())[..4]);
    Ok(Path::new(name)
        .file_name()
        .and_then(|base| base.to_str())
        .map(|base| format!("{base}.{key}")))
}

#[cfg(unix)]
fn normalized(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for item in path.components() {
        if item == Component::ParentDir {
            out.pop();
        } else {
            out.push(item);
        }
    }
    out
}

#[cfg(windows)]
fn normalized(path: &Path) -> PathBuf {
    let Some(name) = path.to_str() else {
        return path.to_owned();
    };
    if let Some(unc) = name.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    PathBuf::from(name.strip_prefix(r"\\?\").unwrap_or(name))
}

fn stamp(id: &str) -> Option<u128> {
    if id.len() > 20 || id.starts_with('0') || !id.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = id.parse::<u64>().ok()? as u128;
    Some(if n <= 1_000_000_000_000 {
        n * 1_000_000_000
    } else {
        n
    })
}

fn open(path: &Path) -> Result<Source, String> {
    let source = Source::discovered(path)?;
    if !super::single_link(&source.file).map_err(|e| e.to_string())? {
        return Err("Refusing linked backup".into());
    }
    Ok(source)
}

pub struct Store {
    dir: PathBuf,
    prefix: String,
    entries: Vec<Backup>,
}

fn direct_dir(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir() && !meta.is_symlink()
}

impl Store {
    pub fn inspect(
        root: &Path,
        supplied: &Path,
        target: &Path,
        work: &Work<'_>,
    ) -> Result<Self, String> {
        if root.as_os_str().is_empty() {
            return Err("Set LARGEFILE_BACKUP_DIR to a directory".into());
        }
        let absolute = std::path::absolute(root).map_err(|e| e.to_string())?;
        let dir = match fs::symlink_metadata(absolute.components().as_path()) {
            Ok(meta) if direct_dir(&meta) => absolute.canonicalize().map_err(|e| e.to_string())?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => absolute,
            _ => return Err("Backup directory unavailable or linked".into()),
        };
        let prefix = format!("lf2.{}.", digest(target.as_os_str().as_encoded_bytes()));
        let mut store = Self {
            dir,
            prefix,
            entries: vec![],
        };
        let contents = match store.dir.read_dir() {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(store),
            Err(e) => return Err(format!("Cannot list backups. {e}")),
        };
        let absolute = std::path::absolute(supplied).map_err(|e| e.to_string())?;
        let folded = normalized(&absolute);
        #[cfg(windows)]
        let extra = Some(absolute);
        // Python and std::path::absolute preserve exactly two initial slashes,
        // but folding components above reduced the root to one.
        #[cfg(unix)]
        let extra = absolute
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"//")
            .then(|| {
                let mut name = std::ffi::OsString::from("/");
                name.push(&folded);
                PathBuf::from(name)
            });
        // Python collapsed ".." before opening the file. Following a directory
        // symlink first can put the actual target under a different parent.
        let mut keys = Vec::new();
        for path in [Some(folded), Some(normalized(target)), extra]
            .into_iter()
            .flatten()
        {
            if path.canonicalize().ok().as_deref() == Some(target)
                && let Some(key) = legacy(&path)?
            {
                keys.push(key);
            }
        }
        for entry in contents {
            work.check()?;
            let entry = entry.map_err(|e| e.to_string())?;
            let filename = entry.file_name();
            let Some(name) = filename.to_str() else {
                continue;
            };
            let (id, time, hash) = if let Some(id) = name.strip_prefix(&store.prefix) {
                let Some((n, sum)) = id.split_once('.') else {
                    continue;
                };
                let Some(time) = stamp(n) else { continue };
                if sum.len() != 64
                    || !sum
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                {
                    continue;
                }
                (name, time, Some(sum.to_owned()))
            } else {
                let Some((base, id)) = name.rsplit_once('.') else {
                    continue;
                };
                let Some(time) = stamp(id) else { continue };
                #[cfg(windows)]
                let base = &crate::walk::normcase(base)?;
                if !keys.iter().any(|key| base == key) {
                    continue;
                }
                (id, time, None)
            };
            if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
                continue;
            }
            let path = entry.path();
            let file =
                file::inspect_regular(&path).map_err(|e| format!("Cannot open backup. {e}"))?;
            if !super::single_link(&file).map_err(|e| e.to_string())? {
                continue;
            }
            store.entries.push(Backup {
                id: id.to_owned(),
                path,
                time,
                identity: file::identity(&file).map_err(|e| e.to_string())?,
                hash,
            });
        }
        store
            .entries
            .sort_unstable_by_key(|b| std::cmp::Reverse(b.time));
        Ok(store)
    }

    pub fn next(&self, before: &str) -> Result<String, String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let time = now.max(self.entries.first().map_or(0, |b| b.time + 1));
        if time > u64::MAX as u128 {
            return Err("Backup timestamp out of range".into());
        }
        Ok(format!("{}{time}.{before}", self.prefix))
    }

    pub fn create(&self) -> Result<PathBuf, String> {
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        let mut missing = Vec::new();
        for dir in self.dir.ancestors() {
            if dir.try_exists().map_err(|e| e.to_string())? {
                break;
            }
            missing.push(dir);
        }
        for dir in missing.into_iter().rev() {
            builder
                .create(dir)
                .map_err(|e| format!("Cannot create backup directory. {e}"))?;
            sync(dir.parent().ok_or("Missing backup parent")?)
                .map_err(|e| format!("Cannot sync backup parent. {e}"))?;
        }
        if !direct_dir(&self.dir.symlink_metadata().map_err(|e| e.to_string())?) {
            return Err("Refusing linked backup directory".into());
        }
        self.dir.canonicalize().map_err(|e| e.to_string())
    }

    pub fn select(&self, id: Option<&str>, work: &Work<'_>) -> Result<Vec<u8>, String> {
        let mut choices = self
            .entries
            .iter()
            .filter(|b| id.is_none_or(|id| id == b.id));
        let Some(backup) = choices.next() else {
            let ids = self
                .entries
                .iter()
                .take(5)
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>();
            return Err(format!(
                "No matching backup. Available IDs: {}",
                ids.join(", ")
            ));
        };
        if choices
            .next()
            .is_some_and(|other| id.is_some() || other.time == backup.time)
        {
            return Err("Ambiguous backup selection. Check backup IDs".into());
        }
        let mut source = open(&backup.path)?;
        if source.id != backup.identity {
            return Err("Backup was replaced".into());
        }
        let bytes = read_bytes(&mut source, work)?;
        if let Some(hash) = &backup.hash {
            if digest(&bytes) != *hash {
                return Err("Backup content hash mismatch".into());
            }
        } else {
            let sum = digest(&bytes);
            if source.fingerprint(work, 0, source.end)?.hash != sum {
                return Err("Backup content changed".into());
            }
        }
        source.verify(false)?;
        Ok(bytes)
    }

    pub fn prune(&self, keep: usize, work: &Work<'_>) -> Result<(), String> {
        for backup in self.entries.iter().skip(keep - 1) {
            work.check()?;
            if open(&backup.path)?.id != backup.identity {
                return Err("Backup was replaced".into());
            }
            fs::remove_file(&backup.path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

pub fn sync(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    #[cfg(windows)]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, io::Write};

    #[test]
    fn legacy_backup_select_re_fingerprints_full_contents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("data.txt");
        let backups = root.join("backups");
        fs::create_dir(&backups).unwrap();
        fs::write(&target, b"current").unwrap();

        let prefix = legacy(&normalized(&target)).unwrap().unwrap();
        let legacy_path = backups.join(format!("{prefix}.1730000000"));
        let original = vec![b'a'; crate::file::BLOCK * 2];
        fs::write(&legacy_path, &original).unwrap();
        let mtime = fs::metadata(&legacy_path).unwrap().modified().unwrap();

        let work = Work::for_test(&|| false);
        let store = Store::inspect(&backups, &target, &target, &work).unwrap();
        assert_eq!(store.select(None, &work).unwrap(), original);

        // Mutate a byte past the 8 KiB sample with identical length and mtime
        // after read_bytes finishes (2 BLOCK checks) and during fingerprint.
        let checks = Cell::new(0usize);
        let mutated = Cell::new(false);
        let interrupt = || {
            let n = checks.get() + 1;
            checks.set(n);
            if n == 3 && !mutated.replace(true) {
                let mut f = fs::File::options()
                    .read(true)
                    .write(true)
                    .open(&legacy_path)
                    .unwrap();
                use std::io::{Seek, SeekFrom};
                f.seek(SeekFrom::Start(crate::file::BLOCK as u64)).unwrap();
                f.write_all(b"Z").unwrap();
                f.flush().unwrap();
                f.set_modified(mtime).unwrap();
            }
            false
        };
        let err = store.select(None, &Work::for_test(&interrupt)).unwrap_err();
        assert!(mutated.get());
        assert_eq!(err, "Backup content changed");
    }
}
