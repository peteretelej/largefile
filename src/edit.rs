mod backup;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod text;
#[cfg(windows)]
mod windows;

use std::{
    fmt::Write as _,
    fs::{self, File, Permissions},
    io::Write,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{
    config::Config,
    file::{self, BLOCK, CHANGED, Source},
    server::Work,
};
use backup::Store;
#[cfg(target_os = "linux")]
use linux as platform_acl;
#[cfg(target_os = "macos")]
use macos as platform_acl;
#[cfg(windows)]
use windows::single_link;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    search: String,
    replace: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub absolute_file_path: PathBuf,
    pub changes: Vec<Change>,
    #[serde(default)]
    pub preview: bool,
    pub expected_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revert {
    pub absolute_file_path: PathBuf,
    pub backup_id: Option<String>,
}

pub enum Query {
    Edit(Edit),
    Revert(Revert),
}

#[cfg(unix)]
fn single_link(file: &File) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() == 1)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn read_bytes(source: &mut Source, work: &Work<'_>) -> Result<Vec<u8>, String> {
    let end = usize::try_from(source.end).map_err(|_| "Insufficient memory for restore")?;
    let mut out = Vec::new();
    while out.len() < end {
        work.check()?;
        let pos = out.len();
        let size = BLOCK.min(end - pos);
        out.try_reserve(size)
            .map_err(|_| "Insufficient memory for restore")?;
        out.resize(pos + size, 0);
        source.read_at(pos as u64, &mut out[pos..])?;
    }
    Ok(out)
}

pub struct Plan {
    path: PathBuf,
    target: PathBuf,
    source: Source,
    permissions: Permissions,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    access: Option<platform_acl::Access>,
    #[cfg(windows)]
    security: Option<windows::Security>,
    store: Option<Store>,
    bytes: Vec<u8>,
    pub before: String,
    pub after: String,
    pub id: String,
    pub diff: String,
    pub preview: bool,
}

pub enum Committed {
    Complete,
    SyncFailed,
    RetentionIncomplete,
}

fn require_hash(expected: &str, actual: &str) -> Result<(), String> {
    if expected != actual {
        return Err(format!(
            "Stale expected_hash. Read again. content_hash={actual}"
        ));
    }
    Ok(())
}

pub fn prepare(query: Query, config: &Config, work: &Work<'_>) -> Result<Plan, String> {
    work.check()?;
    let path = file::absolute(match &query {
        Query::Edit(e) => {
            for (i, change) in e.changes.iter().enumerate() {
                if change.search.is_empty() || change.replace.contains('\0') {
                    return Err("Use nonempty searches and replacements without NUL bytes".into());
                }
                if change.search == change.replace {
                    return Err(format!(
                        "Change {} has identical search and replacement",
                        i + 1
                    ));
                }
            }
            &e.absolute_file_path
        }
        Query::Revert(r) => &r.absolute_file_path,
    })?;
    let mut source = Source::open(&path, None)?;
    let target = path.canonicalize().map_err(|e| e.to_string())?;
    let permissions = source
        .file
        .metadata()
        .map_err(|e| e.to_string())?
        .permissions();
    let preview = matches!(&query,Query::Edit(e) if e.preview);
    let store = if preview {
        None
    } else {
        if permissions.readonly() {
            return Err(file::DENIED.into());
        }
        #[cfg(windows)]
        windows::check_streams(&source.file)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        platform_acl::check_xattrs(&source.file)?;
        let dir = config
            .backup_dir
            .as_deref()
            .ok_or("Set LARGEFILE_BACKUP_DIR")?;
        Some(Store::inspect(dir, &path, &target, work)?)
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let access = if preview {
        None
    } else {
        Some(
            platform_acl::read_access(&source.file)
                .map_err(|e| format!("Cannot read file access. {e}"))?,
        )
    };
    #[cfg(windows)]
    let security = if preview {
        None
    } else {
        Some(windows::snapshot(&source.file).map_err(|e| format!("Cannot read file access. {e}"))?)
    };
    let editing = matches!(&query, Query::Edit(_));
    let (before, bytes, diff) = match query {
        Query::Edit(e) => {
            let result = text::apply(&mut source, e.changes, work)?;
            if let Some(hash) = e.expected_hash {
                require_hash(&hash, &result.0)?;
            }
            result
        }
        Query::Revert(r) => {
            let bytes = store
                .as_ref()
                .ok_or("No backup directory")?
                .select(r.backup_id.as_deref(), work)?;
            let before = source.fingerprint(work, 0, source.end)?.hash;
            (before, bytes, String::new())
        }
    };
    let after = digest(&bytes);
    if editing && after == before {
        return Err("Edit would leave the file unchanged".into());
    }
    let id = match &store {
        Some(s) => s.next(&before)?,
        None => String::new(),
    };
    source.verify(false)?;
    work.check()?;
    Ok(Plan {
        path,
        target,
        source,
        permissions,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        access,
        #[cfg(windows)]
        security,
        store,
        bytes,
        before,
        after,
        id,
        diff,
        preview,
    })
}

struct Cleanup(PathBuf, [u64; 3]);

impl Drop for Cleanup {
    fn drop(&mut self) {
        // The name may now belong to another file.
        if file::regular(&self.0, false)
            .and_then(|f| file::identity(&f))
            .ok()
            == Some(self.1)
        {
            let _ = fs::remove_file(&self.0);
        }
    }
}

fn temp(dir: &Path, original: Option<&File>) -> Result<(NamedTempFile, Cleanup), String> {
    let mut temp =
        NamedTempFile::new_in(dir).map_err(|e| format!("Cannot create temporary file. {e}"))?;
    let guard = Cleanup(
        temp.path().to_owned(),
        file::identity(temp.as_file()).map_err(|e| e.to_string())?,
    );
    temp.disable_cleanup(true);
    #[cfg(windows)]
    windows::permissions(&temp, original)
        .map_err(|e| format!("Cannot preserve file access. {e}"))?;
    #[cfg(unix)]
    let _ = original;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    platform_acl::clear_temp(temp.as_file())
        .map_err(|e| format!("Cannot clear temporary file ACL. {e}"))?;
    Ok((temp, guard))
}

fn staged(temp: &mut NamedTempFile, hash: &str, work: &Work<'_>) -> Result<(), String> {
    temp.flush()
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|e| format!("Cannot sync temporary file. {e}"))?;
    let mut check = Source::discovered(temp.path())?;
    if check.id != file::identity(temp.as_file()).map_err(|e| e.to_string())?
        || !single_link(&check.file).map_err(|e| e.to_string())?
        || check.fingerprint(work, 0, check.end)?.hash != hash
    {
        return Err("Staged bytes changed".into());
    }
    check.verify(false)
}

fn verify_path(path: &Path, original: &File) -> Result<(), String> {
    let current = file::regular(path, false).map_err(|_| CHANGED)?;
    if file::identity(&current).map_err(|_| CHANGED)?
        != file::identity(original).map_err(|_| CHANGED)?
        || !single_link(&current).map_err(|_| CHANGED)?
    {
        return Err(CHANGED.into());
    }
    Ok(())
}

impl Plan {
    pub fn require_hash(&self, expected: &str) -> Result<(), String> {
        require_hash(expected, &self.before)
    }

    fn verify(&mut self, work: &Work<'_>) -> Result<(), String> {
        if self.source.fingerprint(work, 0, self.source.end)?.hash != self.before {
            return Err(CHANGED.into());
        }
        self.source.verify(false)?;
        if self.path.canonicalize().map_err(|_| CHANGED)? != self.target
            || self
                .source
                .file
                .metadata()
                .map_err(|_| CHANGED)?
                .permissions()
                != self.permissions
        {
            return Err(CHANGED.into());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(expected) = &self.access
            && platform_acl::read_access(&self.source.file).map_err(|_| CHANGED)? != *expected
        {
            return Err(CHANGED.into());
        }
        #[cfg(windows)]
        if let Some(expected) = &self.security {
            let current = windows::snapshot(&self.source.file).map_err(|_| CHANGED)?;
            if !expected.matches(&current).map_err(|_| CHANGED)? {
                return Err(CHANGED.into());
            }
        }
        Ok(())
    }

    pub fn commit(mut self, config: &Config, work: &Work<'_>) -> Result<Committed, String> {
        let store = self.store.take().ok_or("Preview cannot be committed")?;
        let parent = self
            .target
            .parent()
            .ok_or("Missing parent directory")?
            .to_owned();
        let writable = file::open_regular(&self.target, false, true).map_err(|_| file::DENIED)?;
        if file::identity(&writable).map_err(|_| CHANGED)? != self.source.id {
            return Err(CHANGED.into());
        }
        work.check()?;
        let (mut replacement, _replacement_guard) = temp(&parent, Some(&self.source.file))?;
        for chunk in self.bytes.chunks(BLOCK) {
            work.check()?;
            replacement
                .write_all(chunk)
                .map_err(|e| format!("Cannot write replacement. {e}"))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, fchown};
            let original = self.source.file.metadata().map_err(|e| e.to_string())?;
            let info = replacement
                .as_file()
                .metadata()
                .map_err(|e| e.to_string())?;
            if original.uid() != info.uid() || original.gid() != info.gid() {
                fchown(
                    replacement.as_file(),
                    Some(original.uid()),
                    Some(original.gid()),
                )
                .map_err(|e| format!("Cannot preserve ownership. {e}"))?;
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if let Some(expected) = &self.access {
                platform_acl::apply_access(replacement.as_file(), expected)
                    .map_err(|e| format!("Cannot preserve file access. {e}"))?;
            }
            replacement
                .as_file()
                .set_permissions(self.permissions.clone())
                .map_err(|e| format!("Cannot preserve permissions. {e}"))?;
            if replacement
                .as_file()
                .metadata()
                .map_err(|e| e.to_string())?
                .permissions()
                != self.permissions
            {
                return Err("Cannot preserve file permissions".into());
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if let Some(expected) = &self.access
                && platform_acl::read_access(replacement.as_file())
                    .map_err(|e| format!("Cannot preserve file access. {e}"))?
                    != *expected
            {
                return Err("Cannot preserve file access".into());
            }
        }
        staged(&mut replacement, &self.after, work)?;

        let dir = store.create()?;
        let id = std::mem::take(&mut self.id);
        let path = dir.join(&id);
        let (mut backup, _backup_guard) = temp(&dir, None)?;
        let mut buf = vec![0; BLOCK];
        let mut pos = 0;
        while pos < self.source.end {
            work.check()?;
            let chunk = &mut buf[..BLOCK.min((self.source.end - pos) as usize)];
            self.source.read_at(pos, chunk)?;
            backup
                .write_all(chunk)
                .map_err(|e| format!("Cannot write backup. {e}"))?;
            pos += chunk.len() as u64;
        }
        staged(&mut backup, &self.before, work)?;
        work.check()?;
        let saved = backup
            .persist_noclobber(&path)
            .map_err(|e| format!("Cannot publish backup. {e}"))?;
        let replace = || -> Result<(), String> {
            backup::sync(&dir).map_err(|e| format!("Cannot sync backup directory. {e}"))?;
            self.verify(work)?;
            verify_path(&path, &saved)?;
            verify_path(replacement.path(), replacement.as_file())?;
            #[cfg(windows)]
            windows::check_streams(&self.source.file)?;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            platform_acl::check_xattrs(&self.source.file)?;
            // Windows refuses to replace a destination with open handles.
            drop(writable);
            drop(self.source.file);
            work.check()?;
            replacement
                .persist(&self.target)
                .map_err(|e| format!("Replacement failed. {e}"))?;
            Ok(())
        };
        if let Err(reason) = replace() {
            if verify_path(&path, &saved).is_err()
                || fs::remove_file(&path).is_err()
                || backup::sync(&dir).is_err()
            {
                return Err(format!(
                    "Check backup_id={id} after incomplete cleanup. {reason}"
                ));
            }
            return Err(reason);
        }
        if backup::sync(&parent).is_err() {
            return Ok(Committed::SyncFailed);
        }
        if store.prune(config.max_backups, work).is_err() || backup::sync(&dir).is_err() {
            return Ok(Committed::RetentionIncomplete);
        }
        Ok(Committed::Complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[cfg(windows)]
    #[test]
    fn locked_backup_write_keeps_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("data");
        let backups = root.join("store");
        fs::write(&target, b"before").unwrap();
        let mut config = Config::from_env();
        config.backup_dir = Some(backups.clone());
        config.max_backups = 1;
        let work = Work::for_test(&|| false);
        let request = Query::Edit(Edit {
            absolute_file_path: target.clone(),
            changes: vec![Change {
                search: "before".into(),
                replace: "after".into(),
            }],
            expected_hash: None,
            preview: false,
        });
        let initial = prepare(request, &config, &work).unwrap();
        let prior = backups.join(&initial.id);
        assert!(matches!(
            initial.commit(&config, &work),
            Ok(Committed::Complete)
        ));
        let revert = Query::Revert(Revert {
            absolute_file_path: target.clone(),
            backup_id: None,
        });
        let plan = prepare(revert, &config, &work).unwrap();
        let lock = std::cell::OnceCell::new();
        let interrupt = || {
            if lock.get().is_none() {
                for entry in backups.read_dir().unwrap() {
                    let path = entry.unwrap().path();
                    if path != prior {
                        let f = File::options().read(true).write(true).open(path).unwrap();
                        f.try_lock().unwrap();
                        lock.set(f).unwrap();
                    }
                }
            }
            false
        };
        let error = plan
            .commit(&config, &Work::for_test(&interrupt))
            .err()
            .unwrap();
        assert!(error.starts_with("Cannot write backup"), "{error}");
        drop(lock);
        assert_eq!(fs::read(target).unwrap(), b"after");
        assert_eq!(fs::read(prior).unwrap(), b"before");
        assert_eq!(backups.read_dir().unwrap().count(), 1);
        assert_eq!(root.read_dir().unwrap().count(), 2);
    }

    #[test]
    fn recheck_before_replace_and_keep_prior_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("data");
        let other = root.join("other");
        let link = root.join("link");
        let backups = root.join("store");
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;
        symlink(&target, &link).unwrap();
        fs::write(&target, b"before").unwrap();
        fs::write(&other, b"other").unwrap();
        let mut config = Config::from_env();
        config.backup_dir = Some(backups.clone());
        config.max_backups = 1;
        let work = Work::for_test(&|| false);
        let query = || {
            Query::Edit(Edit {
                absolute_file_path: link.clone(),
                changes: vec![Change {
                    search: "before".into(),
                    replace: "after".into(),
                }],
                expected_hash: None,
                preview: false,
            })
        };
        let first = prepare(query(), &config, &work).unwrap();
        let prior = backups.join(&first.id);
        assert!(matches!(
            first.commit(&config, &work),
            Ok(Committed::Complete)
        ));
        fs::write(&target, b"before").unwrap();
        for swap in [false, true] {
            let plan = prepare(query(), &config, &work).unwrap();
            let published = backups.join(&plan.id);
            let reached = Cell::new(false);
            let interrupt = || {
                if published.exists() && !reached.replace(true) {
                    if swap {
                        fs::remove_file(&link).unwrap();
                        symlink(&other, &link).unwrap();
                    }
                    return !swap;
                }
                false
            };
            let result = plan.commit(&config, &Work::for_test(&interrupt));
            assert!(reached.get());
            assert_eq!(
                result.err().as_deref(),
                Some(if swap { CHANGED } else { "Request cancelled" })
            );
            assert_eq!(fs::read(&target).unwrap(), b"before");
            assert_eq!(fs::read(&other).unwrap(), b"other");
            assert_eq!(fs::read(&prior).unwrap(), b"before");
            assert_eq!(backups.read_dir().unwrap().count(), 1);
            assert_eq!(root.read_dir().unwrap().count(), 4);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn acl_change_before_replace_aborts_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("secret");
        let backups = root.join("store");
        fs::write(&target, b"before").unwrap();
        let mut acl = Vec::with_capacity(4 + 5 * 8);
        acl.extend_from_slice(&2u32.to_le_bytes());
        for (tag, perm, id) in [
            (0x01u16, 6u16, u32::MAX),
            (0x02, 4, 65533),
            (0x04, 0, u32::MAX),
            (0x10, 4, u32::MAX),
            (0x20, 0, u32::MAX),
        ] {
            acl.extend_from_slice(&tag.to_le_bytes());
            acl.extend_from_slice(&perm.to_le_bytes());
            acl.extend_from_slice(&id.to_le_bytes());
        }
        let file = File::open(&target).unwrap();
        if let Err(err) = linux::apply_acl(&file, Some(&acl)) {
            if err.raw_os_error() == Some(95) {
                return;
            }
            panic!("setup apply_acl failed: {err}");
        }
        let mut config = Config::from_env();
        config.backup_dir = Some(backups.clone());
        let work = Work::for_test(&|| false);
        let plan = prepare(
            Query::Edit(Edit {
                absolute_file_path: target.clone(),
                changes: vec![Change {
                    search: "before".into(),
                    replace: "after".into(),
                }],
                expected_hash: None,
                preview: false,
            }),
            &config,
            &work,
        )
        .unwrap();
        let published = backups.join(&plan.id);
        let mut updated = Vec::with_capacity(4 + 5 * 8);
        updated.extend_from_slice(&2u32.to_le_bytes());
        for (tag, perm, id) in [
            (0x01u16, 6u16, u32::MAX),
            (0x02, 4, 65534),
            (0x04, 0, u32::MAX),
            (0x10, 4, u32::MAX),
            (0x20, 0, u32::MAX),
        ] {
            updated.extend_from_slice(&tag.to_le_bytes());
            updated.extend_from_slice(&perm.to_le_bytes());
            updated.extend_from_slice(&id.to_le_bytes());
        }
        let reached = Cell::new(false);
        let interrupt = || {
            if published.exists() && !reached.replace(true) {
                // Keep st_mode identical (0640) while changing only the ACL entry.
                linux::apply_acl(&file, Some(&updated)).unwrap();
            }
            false
        };
        let result = plan.commit(&config, &Work::for_test(&interrupt));
        assert!(reached.get());
        assert_eq!(result.err().as_deref(), Some(CHANGED));
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert_eq!(
            linux::read_acl(&file).unwrap().as_deref(),
            Some(updated.as_slice())
        );
        assert_eq!(backups.read_dir().unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_security_change_before_replace_aborts_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("secret");
        let backups = root.join("store");
        fs::write(&target, b"before").unwrap();
        windows::set_dacl_protected(&target, false).unwrap();
        let initial = windows::snapshot(&File::open(&target).unwrap()).unwrap();
        assert!(!initial.protected());
        let mut config = Config::from_env();
        config.backup_dir = Some(backups.clone());
        let work = Work::for_test(&|| false);
        let plan = prepare(
            Query::Edit(Edit {
                absolute_file_path: target.clone(),
                changes: vec![Change {
                    search: "before".into(),
                    replace: "after".into(),
                }],
                expected_hash: None,
                preview: false,
            }),
            &config,
            &work,
        )
        .unwrap();
        let published = backups.join(&plan.id);
        let reached = Cell::new(false);
        let interrupt = || {
            if published.exists() && !reached.replace(true) {
                windows::set_dacl_protected(&target, true).unwrap();
            }
            false
        };
        let result = plan.commit(&config, &Work::for_test(&interrupt));
        assert!(reached.get());
        assert_eq!(result.err().as_deref(), Some(CHANGED));
        assert_eq!(fs::read(&target).unwrap(), b"before");
        let after = windows::snapshot(&File::open(&target).unwrap()).unwrap();
        assert!(after.protected());
        assert!(!initial.matches(&after).unwrap());
        assert_eq!(backups.read_dir().unwrap().count(), 0);
    }

    #[test]
    fn persist_noclobber_refuses_occupied_backup_and_monotonic_retry_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("doc.txt");
        let backups = root.join("store");
        fs::write(&target, b"current").unwrap();

        let mut config = Config::from_env();
        config.backup_dir = Some(backups.clone());
        config.max_backups = 5;
        let work = Work::for_test(&|| false);
        let make_query = || {
            Query::Edit(Edit {
                absolute_file_path: target.clone(),
                changes: vec![Change {
                    search: "current".into(),
                    replace: "updated".into(),
                }],
                expected_hash: None,
                preview: false,
            })
        };

        let first = prepare(make_query(), &config, &work).unwrap();
        fs::create_dir(&backups).unwrap();
        let occupied = backups.join(&first.id);
        fs::write(&occupied, b"other process backup").unwrap();

        let err = first.commit(&config, &work).err().unwrap();
        assert!(err.starts_with("Cannot publish backup."), "{err}");
        assert_eq!(fs::read(&target).unwrap(), b"current");
        assert_eq!(fs::read(&occupied).unwrap(), b"other process backup");
        assert_eq!(backups.read_dir().unwrap().count(), 1);
        assert_eq!(root.read_dir().unwrap().count(), 2);

        // Seed a valid future-stamped backup so Store::next must bump monotonically.
        let parts: Vec<&str> = occupied
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .split('.')
            .collect();
        let future_ts = parts[2].parse::<u64>().unwrap() + 1_000_000_000_000;
        let future_id = format!("{}.{}.{future_ts}.{}", parts[0], parts[1], parts[3]);
        fs::write(backups.join(&future_id), b"current").unwrap();

        let retry = prepare(make_query(), &config, &work).unwrap();
        let retry_id = retry.id.clone();
        assert_eq!(
            retry_id,
            format!("{}.{}.{}.{}", parts[0], parts[1], future_ts + 1, parts[3])
        );
        assert!(matches!(
            retry.commit(&config, &work),
            Ok(Committed::Complete)
        ));
        assert_eq!(fs::read(&target).unwrap(), b"updated");
        assert_eq!(fs::read(&occupied).unwrap(), b"other process backup");
        assert_eq!(fs::read(backups.join(&retry_id)).unwrap(), b"current");
    }
}
