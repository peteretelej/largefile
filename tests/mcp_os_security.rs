mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{MAIN_SEPARATOR_STR, Path, PathBuf},
};

use common::{
    McpSession, TestWorkspace, encode_utf7_with_bom, encode_utf8_with_bom, encode_utf16be,
    encode_utf16le, encode_utf32be, encode_utf32le, parse_find_files_rel_paths,
    parse_list_directory_entries, parse_list_directory_names, sha256_hex, write_legacy_1_1_backup,
};
use serde_json::json;

#[cfg(windows)]
mod win_os {
    use std::{
        ffi::c_void,
        fs::{self, File},
        io,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::{Path, PathBuf},
    };

    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const UNPROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x2000_0000;
    const SE_DACL_PROTECTED: u16 = 0x1000;
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
    const ERROR_NOT_ALL_ASSIGNED: i32 = 1300;

    #[repr(C)]
    struct Luid {
        low_part: u32,
        high_part: i32,
    }

    #[repr(C)]
    struct LuidAndAttributes {
        luid: Luid,
        attributes: u32,
    }

    #[repr(C)]
    struct TokenPrivileges {
        privilege_count: u32,
        privileges: [LuidAndAttributes; 1],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn LockFile(
            file: *mut c_void,
            offset_low: u32,
            offset_high: u32,
            bytes_low: u32,
            bytes_high: u32,
        ) -> i32;
        fn UnlockFile(
            file: *mut c_void,
            offset_low: u32,
            offset_high: u32,
            bytes_low: u32,
            bytes_high: u32,
        ) -> i32;
        fn LocalFree(ptr: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetNamedSecurityInfoW(
            object_name: *const u16,
            object_type: u32,
            security_info: u32,
            sid_owner: *mut *mut c_void,
            sid_group: *mut *mut c_void,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            security_descriptor: *mut *mut c_void,
        ) -> u32;
        fn SetNamedSecurityInfoW(
            object_name: *mut u16,
            object_type: u32,
            security_info: u32,
            sid_owner: *mut c_void,
            sid_group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_sd: *const u16,
            revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorControl(
            security_descriptor: *const c_void,
            control: *mut u16,
            revision: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            security_descriptor: *const c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut c_void,
            dacl_defaulted: *mut i32,
        ) -> i32;
        fn OpenProcessToken(
            process_handle: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
        fn LookupPrivilegeValueW(system_name: *const u16, name: *const u16, luid: *mut Luid)
        -> i32;
        fn AdjustTokenPrivileges(
            token_handle: *mut c_void,
            disable_all_privileges: i32,
            new_state: *const TokenPrivileges,
            buffer_length: u32,
            previous_state: *mut c_void,
            return_length: *mut u32,
        ) -> i32;
    }

    // MSYS2/Git Bash enables `SeBackupPrivilege` on startup for elevated tokens, and child
    // processes inherit that enabled state; `FindFirstFileExW` (`fs::read_dir`) opens
    // directories with `FILE_OPEN_FOR_BACKUP_INTENT`, bypassing deny-list DACLs unless disabled
    // before spawning `largefile-mcp`.
    pub fn disable_backup_privilege() {
        let mut token: *mut c_void = std::ptr::null_mut();
        // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle and `token` is writable.
        let opened =
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) };
        assert!(
            opened != 0,
            "OpenProcessToken failed: {}",
            io::Error::last_os_error()
        );

        let name: Vec<u16> = "SeBackupPrivilege\0".encode_utf16().collect();
        let mut luid = Luid {
            low_part: 0,
            high_part: 0,
        };
        // SAFETY: `name` is NUL-terminated UTF-16 and `luid` is a writable out-parameter.
        let looked_up =
            unsafe { LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) };
        if looked_up == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: `token` was successfully opened by `OpenProcessToken`.
            unsafe {
                CloseHandle(token);
            }
            panic!("LookupPrivilegeValueW(SeBackupPrivilege) failed: {err}");
        }

        let state = TokenPrivileges {
            privilege_count: 1,
            privileges: [LuidAndAttributes {
                luid,
                attributes: 0,
            }],
        };
        // SAFETY: `token` holds `TOKEN_ADJUST_PRIVILEGES`, `state` is a valid single-entry
        // `TOKEN_PRIVILEGES`, and `previous_state`/`return_length` are null.
        let adjusted = unsafe {
            AdjustTokenPrivileges(
                token,
                0,
                &state,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        let last_err = io::Error::last_os_error();
        // SAFETY: `token` was successfully opened by `OpenProcessToken`.
        unsafe {
            CloseHandle(token);
        }
        assert!(adjusted != 0, "AdjustTokenPrivileges failed: {last_err}");
        assert!(
            matches!(last_err.raw_os_error(), Some(0 | ERROR_NOT_ALL_ASSIGNED)),
            "AdjustTokenPrivileges(disable SeBackupPrivilege) failed: {last_err}"
        );
    }

    fn wide_nul(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn try_symlink_file(target: &Path, link: &Path) -> bool {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
                eprintln!(
                    "skipping symlink test on unprivileged Windows host (WinError 1314): {e}"
                );
                false
            }
            Err(e) => panic!(
                "failed creating file symlink {} -> {}: {e}",
                link.display(),
                target.display()
            ),
        }
    }

    pub fn try_symlink_dir(target: &Path, link: &Path) -> bool {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
                eprintln!(
                    "skipping directory symlink test on unprivileged Windows host (WinError 1314): {e}"
                );
                false
            }
            Err(e) => panic!(
                "failed creating dir symlink {} -> {}: {e}",
                link.display(),
                target.display()
            ),
        }
    }

    pub struct ByteLockGuard {
        file: File,
    }

    impl ByteLockGuard {
        pub fn lock_first_byte(path: &Path) -> Self {
            let file = File::options()
                .read(true)
                .write(true)
                .open(path)
                .unwrap_or_else(|e| panic!("open {} for byte lock: {e}", path.display()));
            // SAFETY: `file` holds a live Win32 handle through the synchronous `LockFile` call.
            let ok = unsafe { LockFile(file.as_raw_handle(), 0, 0, 1, 0) };
            assert!(
                ok != 0,
                "LockFile failed on {}: {}",
                path.display(),
                io::Error::last_os_error()
            );
            Self { file }
        }
    }

    impl Drop for ByteLockGuard {
        fn drop(&mut self) {
            // SAFETY: `self.file` remains open while unlocking the exact `[0, 1)` byte range.
            unsafe {
                let _ = UnlockFile(self.file.as_raw_handle(), 0, 0, 1, 0);
            }
        }
    }

    pub fn open_exclusive_no_share(path: &Path) -> File {
        File::options()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap_or_else(|e| panic!("open {} with share_mode(0): {e}", path.display()))
    }

    pub fn open_read_without_delete_share(path: &Path) -> File {
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .unwrap_or_else(|e| panic!("open {} without FILE_SHARE_DELETE: {e}", path.display()))
    }

    pub fn read_dacl_protected(path: &Path) -> bool {
        let wide = wide_nul(path);
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16 and `sd` is a writable pointer out-parameter.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(
            rc,
            0,
            "GetNamedSecurityInfoW failed on {}: rc={rc}",
            path.display()
        );
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: `sd` is a valid security descriptor allocated by `GetNamedSecurityInfoW`.
        let ok = unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) };
        // SAFETY: `sd` was allocated with `LocalAlloc` by `GetNamedSecurityInfoW`.
        unsafe {
            LocalFree(sd);
        }
        assert!(ok != 0, "GetSecurityDescriptorControl failed");
        (control & SE_DACL_PROTECTED) != 0
    }

    pub fn set_dacl_protected(path: &Path, protect: bool) {
        let mut wide = wide_nul(path);
        let mut dacl: *mut c_void = std::ptr::null_mut();
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16; `dacl` and `sd` are writable out-pointers.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(
            rc,
            0,
            "GetNamedSecurityInfoW failed on {}: rc={rc}",
            path.display()
        );
        let flag = if protect {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        // SAFETY: `wide` is NUL-terminated UTF-16 and `dacl` aliases `sd` which stays live.
        let set_rc = unsafe {
            SetNamedSecurityInfoW(
                wide.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | flag,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: `sd` was allocated with `LocalAlloc` by `GetNamedSecurityInfoW`.
        unsafe {
            LocalFree(sd);
        }
        assert_eq!(
            set_rc,
            0,
            "SetNamedSecurityInfoW failed on {}: rc={set_rc}",
            path.display()
        );
    }

    fn apply_sddl_dacl(path: &Path, sddl: &str, protect: bool) -> Result<(), String> {
        let sddl_wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: `sddl_wide` is NUL-terminated UTF-16 and `sd` is writable.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!(
                "ConvertStringSecurityDescriptorToSecurityDescriptorW failed: {}",
                io::Error::last_os_error()
            ));
        }
        let mut present = 0i32;
        let mut dacl: *mut c_void = std::ptr::null_mut();
        let mut defaulted = 0i32;
        // SAFETY: `sd` is a valid security descriptor returned above.
        let dacl_ok =
            unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) };
        if dacl_ok == 0 || present == 0 {
            // SAFETY: `sd` was allocated with `LocalAlloc`.
            unsafe {
                LocalFree(sd);
            }
            return Err("GetSecurityDescriptorDacl failed or DACL absent".into());
        }
        let mut wide = wide_nul(path);
        let flag = if protect {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        // SAFETY: `wide` is NUL-terminated UTF-16 and `dacl` stays valid until `LocalFree(sd)`.
        let rc = unsafe {
            SetNamedSecurityInfoW(
                wide.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | flag,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: `sd` was allocated with `LocalAlloc`.
        unsafe {
            LocalFree(sd);
        }
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("SetNamedSecurityInfoW rc={rc}"))
        }
    }

    pub struct SddlDaclGuard {
        path: PathBuf,
        orig_sd: *mut c_void,
        orig_dacl: *mut c_void,
        orig_protected: bool,
    }

    impl SddlDaclGuard {
        fn capture_and_apply(path: &Path, sddl: &str, label: &str) -> Self {
            let wide = wide_nul(path);
            let mut orig_dacl: *mut c_void = std::ptr::null_mut();
            let mut orig_sd: *mut c_void = std::ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated UTF-16; `orig_dacl` and `orig_sd` are writable out-pointers.
            let rc = unsafe {
                GetNamedSecurityInfoW(
                    wide.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut orig_dacl,
                    std::ptr::null_mut(),
                    &mut orig_sd,
                )
            };
            assert_eq!(
                rc,
                0,
                "GetNamedSecurityInfoW failed on {}: rc={rc}",
                path.display()
            );
            let mut control = 0u16;
            let mut revision = 0u32;
            // SAFETY: `orig_sd` is a valid security descriptor allocated by `GetNamedSecurityInfoW`.
            let ok = unsafe { GetSecurityDescriptorControl(orig_sd, &mut control, &mut revision) };
            if ok == 0 {
                let err = io::Error::last_os_error();
                // SAFETY: `orig_sd` was allocated with `LocalAlloc`.
                unsafe {
                    LocalFree(orig_sd);
                }
                panic!(
                    "GetSecurityDescriptorControl failed on {}: {err}",
                    path.display()
                );
            }
            if let Err(err) = apply_sddl_dacl(path, sddl, true) {
                // SAFETY: `orig_sd` was allocated with `LocalAlloc`.
                unsafe {
                    LocalFree(orig_sd);
                }
                panic!("apply {label} DACL on {}: {err}", path.display());
            }
            Self {
                path: path.to_path_buf(),
                orig_sd,
                orig_dacl,
                orig_protected: (control & SE_DACL_PROTECTED) != 0,
            }
        }

        // Denies `0x0001` (`FILE_READ_DATA` on files / `FILE_LIST_DIRECTORY` on directories)
        // to `Everyone` while preserving owner attribute/DACL/delete rights.
        pub fn deny_read_or_list(path: &Path) -> Option<Self> {
            Some(Self::capture_and_apply(
                path,
                "D:P(D;;CC;;;WD)(A;;FA;;;OW)",
                "deny-read",
            ))
        }

        // Denies `0x0002` (`FILE_ADD_FILE` on directories) on this folder only (no OI/CI on the
        // deny ACE) while propagating inheritable owner access (`OICI`) to existing child files,
        // so opening `target` succeeds and temp-file creation inside `path` fails with `ERROR_ACCESS_DENIED`.
        pub fn deny_create_file_in_dir(path: &Path) -> Option<Self> {
            Some(Self::capture_and_apply(
                path,
                "D:P(D;;DC;;;WD)(A;OICI;FA;;;OW)",
                "deny-add-file",
            ))
        }
    }

    impl Drop for SddlDaclGuard {
        fn drop(&mut self) {
            let mut wide = wide_nul(&self.path);
            let flag = if self.orig_protected {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
            // SAFETY: `wide` is NUL-terminated UTF-16 and `orig_dacl` aliases `orig_sd` which stays live until `LocalFree`.
            let rc = unsafe {
                SetNamedSecurityInfoW(
                    wide.as_mut_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | flag,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    self.orig_dacl,
                    std::ptr::null_mut(),
                )
            };
            // SAFETY: `orig_sd` was allocated with `LocalAlloc` by `GetNamedSecurityInfoW`.
            unsafe {
                LocalFree(self.orig_sd);
            }
            if rc != 0 && !std::thread::panicking() {
                panic!(
                    "restore original DACL on {} failed: rc={rc}",
                    self.path.display()
                );
            }
        }
    }

    pub struct ReadonlyFileGuard {
        path: PathBuf,
    }

    impl ReadonlyFileGuard {
        pub fn set(path: &Path) -> Self {
            let mut perms = fs::metadata(path).expect("metadata").permissions();
            perms.set_readonly(true);
            fs::set_permissions(path, perms).expect("set readonly");
            Self {
                path: path.to_path_buf(),
            }
        }
    }

    impl Drop for ReadonlyFileGuard {
        fn drop(&mut self) {
            if let Ok(meta) = fs::metadata(&self.path) {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&self.path, perms);
            }
        }
    }
}

#[cfg(unix)]
mod unix_os {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
    };

    unsafe extern "C" {
        fn geteuid() -> u32;
    }

    pub fn is_root() -> bool {
        // SAFETY: `geteuid` takes no arguments and always returns the effective UID on POSIX.
        unsafe { geteuid() == 0 }
    }

    pub fn try_symlink_file(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).unwrap_or_else(|e| {
            panic!(
                "failed creating unix symlink {} -> {}: {e}",
                link.display(),
                target.display()
            )
        });
        true
    }

    pub fn try_symlink_dir(target: &Path, link: &Path) -> bool {
        try_symlink_file(target, link)
    }

    pub struct ModeGuard {
        path: PathBuf,
        restore_mode: u32,
    }

    impl ModeGuard {
        pub fn set_if_non_root(path: &Path, mode: u32) -> Option<Self> {
            if is_root() {
                eprintln!("skipping POSIX mode-denial test under root (euid == 0)");
                return None;
            }
            let restore_mode = fs::metadata(path).expect("metadata").permissions().mode() & 0o7777;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
            Some(Self {
                path: path.to_path_buf(),
                restore_mode,
            })
        }

        pub fn set_unconditional(path: &Path, mode: u32) -> Self {
            let restore_mode = fs::metadata(path).expect("metadata").permissions().mode() & 0o7777;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
            Self {
                path: path.to_path_buf(),
                restore_mode,
            }
        }
    }

    impl Drop for ModeGuard {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.restore_mode));
        }
    }

    // Reproduces Python `posixpath.abspath` (preserving leading `//` iff there are
    // exactly two initial slashes, without resolving symlinks).
    pub fn posix_1_1_abspath(input: &str) -> String {
        assert!(
            input.starts_with('/'),
            "expected absolute POSIX path: {input}"
        );
        let double_slash = input.starts_with("//") && !input.starts_with("///");
        let mut stack: Vec<&str> = Vec::new();
        for part in input.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                seg => stack.push(seg),
            }
        }
        let prefix = if double_slash { "//" } else { "/" };
        format!("{prefix}{}", stack.join("/"))
    }
}

#[cfg(unix)]
use unix_os::{try_symlink_dir, try_symlink_file};
#[cfg(windows)]
use win_os::{try_symlink_dir, try_symlink_file};

fn require_symlink_file(target: &Path, link: &Path) {
    #[cfg(unix)]
    let res = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let res = std::os::windows::fs::symlink_file(target, link);
    res.unwrap_or_else(|e| {
        panic!(
            "failed creating required file symlink {} -> {}: {e}",
            link.display(),
            target.display()
        )
    });
}

fn list_dir_files_sorted(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|res| res.expect("dir entry").path())
        .collect();
    entries.sort();
    entries
}

// Linux `/proc/version` virtual file with `st_size == 0` and unreported bytes.
#[cfg(target_os = "linux")]
#[test]
fn test_virtual_file_with_unreported_bytes() {
    let proc_version = Path::new("/proc/version");
    let meta = match fs::metadata(proc_version) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping /proc/version test: file not present");
            return;
        }
        Err(err) => panic!("metadata /proc/version failed: {err}"),
    };
    if !meta.is_file() || meta.len() != 0 {
        eprintln!("skipping /proc/version test: expected regular file with st_size == 0");
        return;
    }
    let bytes =
        fs::read(proc_version).unwrap_or_else(|err| panic!("reading /proc/version failed: {err}"));
    if bytes.is_empty() {
        eprintln!("skipping /proc/version test: procfs read returned empty bytes");
        return;
    }

    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);

    let err = session.read_error(proc_version, json!({}));
    assert!(
        err.contains("File size does not match"),
        "expected virtual-file size mismatch error, got: {err}"
    );

    let reply = session.call_tool(
        "search",
        json!({
            "paths": [proc_version.to_str().unwrap()],
            "pattern": "Linux",
            "mode": "literal",
        }),
    );
    assert_eq!(reply.field("scope"), "incomplete");
    assert_eq!(reply.field("issue"), "unreadable");
    assert!(!reply.has("total_matches"));

    session.close_and_wait();
}

// OS file lock (Windows `LockFile` + `share_mode(0)`) or POSIX `chmod(0)` read denial on a long path.
#[test]
fn test_locked_or_unreadable_file_read_content_denial() {
    let ws = TestWorkspace::new();
    let mut folder = ws.root().to_path_buf();
    for _ in 0..6 {
        folder.push("long path ".repeat(5) + "ok");
    }
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("example.txt");
    fs::write(&path, b"hello\n").unwrap();
    let mut session = McpSession::spawn(&ws);

    #[cfg(windows)]
    {
        {
            let _lock = win_os::ByteLockGuard::lock_first_byte(&path);
            let err = session.read_error(&path, json!({}));
            assert!(
                err.contains("permissions"),
                "expected permissions/locks error on byte-locked file, got: {err}"
            );
        }
        {
            let _excl = win_os::open_exclusive_no_share(&path);
            let err = session.read_error(&path, json!({}));
            assert!(
                err.contains("permissions"),
                "expected permissions/locks error on share_mode(0) file, got: {err}"
            );
        }
    }

    #[cfg(unix)]
    {
        let Some(_guard) = unix_os::ModeGuard::set_if_non_root(&path, 0o000) else {
            session.close_and_wait();
            return;
        };
        let err = session.read_error(&path, json!({}));
        assert!(
            err.to_ascii_lowercase().contains("permission"),
            "expected permission denied error on 0o000 file, got: {err}"
        );
    }

    let (_, content) = session.read_content(&path, json!({}));
    assert_eq!(content, "hello\n");
    session.close_and_wait();
}

// Windows NTFS Alternate Data Stream (`:annotation`) survives refused mutations.
#[cfg(windows)]
#[test]
fn test_named_stream_survives_edit_and_restore_attempts() {
    let ws = TestWorkspace::new();
    let path = ws.write_bytes("file", b"original");
    let path_str = path.to_str().unwrap();
    let stream = PathBuf::from(format!("{path_str}:annotation"));

    let mut session = McpSession::spawn(&ws);
    let edited = session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": path_str,
            "changes": [{"search": "original", "replace": "edited"}],
        }),
    );
    let backup_id = edited.field("backup_id").to_owned();
    fs::write(&stream, b"metadata").expect("write NTFS alternate data stream");

    for (tool, args) in [
        (
            "edit_content",
            json!({
                "absolute_file_path": path_str,
                "changes": [{"search": "edited", "replace": "new"}],
            }),
        ),
        (
            "revert_edit",
            json!({
                "absolute_file_path": path_str,
                "backup_id": backup_id,
            }),
        ),
    ] {
        let err = session.call_tool_err(tool, args);
        assert!(
            err.contains("committed=false") && err.contains("named streams"),
            "unexpected error for {tool} on ADS file: {err}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"edited");
        assert_eq!(fs::read(&stream).unwrap(), b"metadata");
        assert_eq!(
            list_dir_files_sorted(ws.backups()),
            vec![ws.backups().join(&backup_id)]
        );
    }

    session.close_and_wait();
}

// Editing and 3x `revert_edit` toggling through a file symlink while preserving BOMs and `0o750` mode.
#[test]
fn test_edit_fidelity_and_undo_via_symlink_and_mode() {
    type Encoder = fn(&str) -> Vec<u8>;
    let codecs: &[(&str, Encoder)] = &[
        ("utf-8", encode_utf8_with_bom),
        ("utf-16-le", |s| encode_utf16le(s, true)),
        ("utf-16-be", |s| encode_utf16be(s, true)),
        ("utf-32-le", |s| encode_utf32le(s, true)),
        ("utf-32-be", |s| encode_utf32be(s, true)),
        ("utf-7", encode_utf7_with_bom),
    ];

    for &(codec_name, encode) in codecs {
        let ws = TestWorkspace::new();
        let original = encode("🙂\r\nhello\rBye\n");
        let edited = encode("🙂\r\n你好\rBye\n");
        let path = ws.write_bytes("  文.txt", &original);

        #[cfg(unix)]
        let expected_mode = {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
            fs::metadata(&path).unwrap().permissions().mode()
        };
        #[cfg(windows)]
        let expected_readonly = fs::metadata(&path).unwrap().permissions().readonly();

        let link = ws.path("alias");
        require_symlink_file(&path, &link);
        let link_str = link.to_str().unwrap();

        {
            let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BACKUPS", "1")]);
            let reply = session.call_tool(
                "edit_content",
                json!({
                    "absolute_file_path": link_str,
                    "changes": [{"search": "hello", "replace": "你好"}],
                }),
            );
            assert_eq!(
                fs::read(&path).unwrap(),
                edited,
                "edited bytes mismatch for {codec_name}"
            );
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "symlink must not be replaced by regular file ({codec_name})"
            );
            let backup_file = ws.backups().join(reply.field("backup_id"));
            assert_eq!(fs::read(&backup_file).unwrap(), original);
            session.close_and_wait();
        }

        {
            let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BACKUPS", "1")]);
            for expected_bytes in [&original, &edited, &original] {
                let reply =
                    session.call_tool("revert_edit", json!({ "absolute_file_path": link_str }));
                assert_eq!(
                    &fs::read(&path).unwrap(),
                    expected_bytes,
                    "revert toggle mismatch for {codec_name}"
                );
                assert!(
                    fs::symlink_metadata(&link)
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(
                        fs::metadata(&path).unwrap().permissions().mode(),
                        expected_mode
                    );
                }
                #[cfg(windows)]
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().readonly(),
                    expected_readonly,
                    "writable attribute changed after revert for {codec_name}"
                );
                let backup_file = ws.backups().join(reply.field("backup_id"));
                assert_eq!(
                    list_dir_files_sorted(ws.backups()),
                    vec![backup_file.clone()]
                );
                assert_ne!(&fs::read(&backup_file).unwrap(), expected_bytes);
            }
            session.close_and_wait();
        }
    }
}

// POSIX `//` root preservation in Python 1.1 legacy backup paths.
#[cfg(unix)]
#[test]
fn test_edit_legacy_double_slash() {
    for explicit in [false, true] {
        let ws = TestWorkspace::new();
        let path = ws.write_bytes("file", b"current");
        let sub = ws.path("sub");
        fs::create_dir_all(&sub).unwrap();
        let supplied = format!("/{}/../file", sub.display());

        let single_abs = unix_os::posix_1_1_abspath(path.to_str().unwrap());
        let double_abs = unix_os::posix_1_1_abspath(&supplied);
        assert!(
            double_abs.starts_with("//") && !double_abs.starts_with("///"),
            "expected POSIX // path, got: {double_abs}"
        );
        assert_ne!(single_abs, double_abs);

        let (_, older) = write_legacy_1_1_backup(ws.backups(), &single_abs, b"older", "1630000000");
        let (_, _newer) =
            write_legacy_1_1_backup(ws.backups(), &double_abs, b"newer", "1730000000");

        let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BACKUPS", "1")]);
        for candidate in [
            path.to_str().unwrap().to_owned(),
            format!("//{}", path.display()),
        ] {
            session.call_tool_err(
                "revert_edit",
                json!({
                    "absolute_file_path": candidate,
                    "backup_id": "1730000000",
                }),
            );
        }

        let mut revert_args = json!({ "absolute_file_path": supplied });
        if explicit {
            revert_args["backup_id"] = json!("1730000000");
        }

        let tied_name = common::python_1_1_backup_filename(&single_abs, "1730000000");
        let tied = ws.backups().join(tied_name);
        fs::rename(&older, &tied).unwrap();
        let err = session.call_tool_err("revert_edit", revert_args.clone());
        assert!(
            err.contains("Ambiguous"),
            "expected Ambiguous error, got: {err}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"current");

        fs::rename(&tied, &older).unwrap();
        let reply = session.call_tool("revert_edit", revert_args);
        assert_eq!(fs::read(&path).unwrap(), b"newer");
        let undo = ws.backups().join(reply.field("backup_id"));
        assert_eq!(list_dir_files_sorted(ws.backups()), vec![undo.clone()]);
        assert_eq!(fs::read(&undo).unwrap(), b"current");

        session.close_and_wait();
    }
}

// Unix directory symlink followed before `..` never cross-contaminates lexical parent's 1.1 backups.
#[cfg(unix)]
#[test]
fn test_edit_legacy_parent_after_symlink() {
    let ws = TestWorkspace::new();
    let other = ws.write_bytes("file", b"other");
    let target = ws.write_bytes("actual/file", b"current");
    let sub = ws.path("actual/sub");
    fs::create_dir_all(&sub).unwrap();
    let link = ws.path("link");
    assert!(try_symlink_dir(&sub, &link));

    let supplied = format!("{}/../file", link.display());
    let (_, legacy) = write_legacy_1_1_backup(
        ws.backups(),
        other.to_str().unwrap(),
        b"other history",
        "1630000000",
    );

    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BACKUPS", "1")]);
    session.call_tool_err(
        "revert_edit",
        json!({
            "absolute_file_path": supplied,
            "backup_id": "1630000000",
        }),
    );
    session.call_tool_err("revert_edit", json!({ "absolute_file_path": supplied }));
    assert_eq!(fs::read(&target).unwrap(), b"current");

    session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": supplied,
            "changes": [{"search": "current", "replace": "new"}],
        }),
    );
    assert_eq!(fs::read(&target).unwrap(), b"new");
    assert_eq!(fs::read(&other).unwrap(), b"other");
    assert_eq!(fs::read(&legacy).unwrap(), b"other history");

    session.close_and_wait();
}

// Unreadable latest backup fails closed instead of silently falling back to an older backup.
#[test]
fn test_edit_unreadable_latest_backup() {
    let ws = TestWorkspace::new();
    let path = ws.write_bytes("file", b"first");
    let path_str = path.to_str().unwrap();
    let mut session = McpSession::spawn(&ws);

    let mut history = BTreeMap::new();
    let mut latest = PathBuf::new();
    for (before, after) in [("first", "second"), ("second", "third")] {
        let reply = session.call_tool(
            "edit_content",
            json!({
                "absolute_file_path": path_str,
                "changes": [{"search": before, "replace": after}],
            }),
        );
        latest = ws.backups().join(reply.field("backup_id"));
        history.insert(latest.clone(), before.as_bytes().to_vec());
    }

    #[cfg(windows)]
    let error = {
        let _lock = win_os::ByteLockGuard::lock_first_byte(&latest);
        session.call_tool_err("revert_edit", json!({ "absolute_file_path": path_str }))
    };

    #[cfg(unix)]
    let error = {
        let Some(_guard) = unix_os::ModeGuard::set_if_non_root(&latest, 0o000) else {
            session.close_and_wait();
            return;
        };
        session.call_tool_err("revert_edit", json!({ "absolute_file_path": path_str }))
    };

    assert!(
        error.contains("committed=false"),
        "expected committed=false when latest backup is unreadable, got: {error}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"third");
    let current_backups: BTreeMap<PathBuf, Vec<u8>> = list_dir_files_sorted(ws.backups())
        .into_iter()
        .map(|p| {
            let bytes = fs::read(&p).unwrap();
            (p, bytes)
        })
        .collect();
    assert_eq!(current_backups, history);

    session.call_tool("revert_edit", json!({ "absolute_file_path": path_str }));
    assert_eq!(fs::read(&path).unwrap(), b"second");

    session.close_and_wait();
}

// Legacy 1.1 `[id].txt` backups, hardlink/symlink backup refusal, path traversal IDs, and hash tampering.
#[test]
fn test_edit_legacy_and_hostile_ids() {
    let ws = TestWorkspace::new();
    let path = ws.write_bytes("[id].txt", b"current");
    let path_str = path.to_str().unwrap();

    let second = "1630000000";
    let nano = "1730000000000000000";
    write_legacy_1_1_backup(ws.backups(), path_str, b"first", second);
    let (_, nano_file) = write_legacy_1_1_backup(ws.backups(), path_str, b"second", nano);
    let nano_name = nano_file.file_name().unwrap().to_str().unwrap().to_owned();
    let prefix = nano_name.strip_suffix(nano).expect("prefix.");

    let foreign = ws.write_bytes("different", b"danger");
    let hardlink_backup = ws.backups().join(format!("{prefix}1840000001"));
    fs::hard_link(&foreign, &hardlink_backup).expect("create hardlinked backup");

    let symlink_backup = ws.backups().join(format!("{prefix}1840000000"));
    require_symlink_file(&foreign, &symlink_backup);

    let mut session = McpSession::spawn(&ws);
    let hostile_ids = vec![
        "1840000000".to_owned(),
        "1840000001".to_owned(),
        "../different".to_owned(),
        foreign.to_str().unwrap().to_owned(),
        String::new(),
        "123.tmp".to_owned(),
        nano_name,
    ];

    for hostile in hostile_ids {
        session.call_tool_err(
            "revert_edit",
            json!({
                "absolute_file_path": path_str,
                "backup_id": hostile,
            }),
        );
        assert_eq!(fs::read(&path).unwrap(), b"current");
    }

    let reverted = session.call_tool("revert_edit", json!({ "absolute_file_path": path_str }));
    assert_eq!(fs::read(&path).unwrap(), b"second");
    let undo_id = reverted.field("backup_id").to_owned();

    session.call_tool(
        "revert_edit",
        json!({
            "absolute_file_path": path_str,
            "backup_id": second,
        }),
    );
    assert_eq!(fs::read(&path).unwrap(), b"first");

    let undo_path = ws.backups().join(&undo_id);
    fs::write(&undo_path, b"altered").unwrap();
    session.call_tool_err(
        "revert_edit",
        json!({
            "absolute_file_path": path_str,
            "backup_id": undo_id,
        }),
    );
    assert_eq!(fs::read(&path).unwrap(), b"first");

    fs::remove_file(&undo_path).unwrap();
    require_symlink_file(&foreign, &undo_path);
    session.call_tool_err(
        "revert_edit",
        json!({
            "absolute_file_path": path_str,
            "backup_id": undo_id,
        }),
    );
    assert_eq!(fs::read(&path).unwrap(), b"first");

    session.close_and_wait();
}

// Pipelined concurrent mutations across a path and its symlink serialize on the mutation lock.
#[test]
fn test_edit_concurrent_preconditions() {
    let ws = TestWorkspace::new();
    let path = ws.write_bytes("file", b"before");
    let alias = ws.path("link");
    require_symlink_file(&path, &alias);
    let digest = sha256_hex(b"before");

    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_BACKUPS", "1")]);
    let mut pipelined = Vec::new();
    for (i, target) in [(1_i64, &path), (2_i64, &alias)] {
        pipelined.extend_from_slice(&McpSession::encode_tool_call(
            json!(i),
            "edit_content",
            json!({
                "absolute_file_path": target.to_str().unwrap(),
                "expected_hash": digest,
                "changes": [{"search": "before", "replace": format!("before{i}")}],
            }),
        ));
    }
    session.write_raw(&pipelined);

    let r1 = session.recv_frame().json["result"].clone();
    let r2 = session.recv_frame().json["result"].clone();
    let err_count = [&r1, &r2]
        .iter()
        .filter(|r| r.get("isError").and_then(|v| v.as_bool()).unwrap_or(false))
        .count();
    assert_eq!(
        err_count, 1,
        "expected exactly 1 stale-hash error across concurrent edits: r1={r1}, r2={r2}"
    );

    let disk = fs::read(&path).unwrap();
    assert!(
        disk == b"before1" || disk == b"before2",
        "unexpected disk bytes: {disk:?}"
    );
    let backups = list_dir_files_sorted(ws.backups());
    assert_eq!(backups.len(), 1);
    let previous = &backups[0];
    assert_eq!(fs::read(previous).unwrap(), b"before");

    #[cfg(windows)]
    {
        let _held = win_os::open_read_without_delete_share(previous);
        let warning = session.call_tool_err(
            "revert_edit",
            json!({ "absolute_file_path": path.to_str().unwrap() }),
        );
        assert!(
            warning.contains("committed=true") && warning.contains("retention=incomplete"),
            "expected committed=true retention=incomplete warning, got: {warning}"
        );
        let saved = warning
            .split("backup_id=")
            .nth(1)
            .and_then(|s| s.split_ascii_whitespace().next())
            .expect("extract backup_id from warning");
        let saved_bytes = fs::read(ws.backups().join(saved)).unwrap();
        assert!(saved_bytes == b"before1" || saved_bytes == b"before2");
        assert_eq!(fs::read(&path).unwrap(), b"before");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(previous).unwrap().permissions().mode() & 0o077,
            0
        );
    }

    session.close_and_wait();
}

// Directory symlink roots (`alias`, `alias/`, `alias/./`) report `issue=directory_link`
// and refuse `LARGEFILE_BACKUP_DIR` pointing at a symlinked directory.
#[test]
fn test_directory_link_roots() {
    let ws = TestWorkspace::new();
    let directory = ws.path("private");
    fs::create_dir_all(&directory).unwrap();
    let sample = ws.write_bytes("private/sample.txt", b"before");
    let link = ws.path("alias");
    if !try_symlink_dir(&directory, &link) {
        return;
    }

    let sep = MAIN_SEPARATOR_STR;
    let dot_sep = format!("{sep}.{sep}");
    for suffix in ["", sep, dot_sep.as_str()] {
        let root = format!("{}{suffix}", link.display());
        let mut session =
            McpSession::spawn_with_env(&ws, &[("LARGEFILE_BACKUP_DIR", root.as_str())]);

        for (tool, args) in [
            (
                "search",
                json!({
                    "paths": [root],
                    "pattern": "before",
                    "mode": "literal",
                }),
            ),
            (
                "find_files",
                json!({
                    "absolute_dir_path": root,
                    "pattern": "*",
                }),
            ),
            (
                "list_directory",
                json!({
                    "absolute_dir_path": root,
                }),
            ),
        ] {
            let reply = session.call_tool(tool, args);
            assert_eq!(reply.field("issue"), "directory_link");
            assert!(
                reply.body.is_empty(),
                "expected empty body for directory_link on {tool}, got: {:?}",
                reply.body
            );
        }

        let err = session.call_tool_err(
            "edit_content",
            json!({
                "absolute_file_path": sample.to_str().unwrap(),
                "changes": [{"search": "before", "replace": "after"}],
            }),
        );
        assert!(
            err.contains("Backup directory unavailable or linked"),
            "unexpected backup-dir link error: {err}"
        );
        assert_eq!(fs::read(&sample).unwrap(), b"before");
        assert_eq!(list_dir_files_sorted(&directory), vec![sample.clone()]);

        session.close_and_wait();
    }
}

// Walked trees skip symlinked `.ignore`, escape symlinks, and directory cycles,
// while direct file-symlink search follows the link intentionally.
#[test]
fn test_search_links() {
    let ws = TestWorkspace::new();
    let base = ws.path("scope");
    fs::create_dir_all(&base).unwrap();
    let outside = ws.write_bytes("outside", b"visible.txt\nexternal sentinel");
    ws.write_bytes("scope/visible.txt", b"local sentinel");

    if !try_symlink_file(&outside, &base.join(".ignore"))
        || !try_symlink_file(&outside, &base.join("escape"))
        || !try_symlink_dir(&base, &base.join("cycle"))
    {
        return;
    }

    let mut session = McpSession::spawn(&ws);
    let search_reply = session.call_tool(
        "search",
        json!({
            "paths": [base.to_str().unwrap()],
            "pattern": "sentinel",
            "mode": "literal",
            "include_hidden": true,
        }),
    );
    assert_eq!(search_reply.field("total_matches"), "1");
    assert!(search_reply.usize_field("skipped_links") >= 3);
    assert!(search_reply.body.contains("local sentinel"));
    assert!(!search_reply.body.contains("external"));

    let list_reply = session.call_tool(
        "list_directory",
        json!({
            "absolute_dir_path": base.to_str().unwrap(),
            "include_hidden": true,
            "max_depth": 3,
        }),
    );
    assert_eq!(list_reply.body.matches("type=link").count(), 3);
    assert!(!list_reply.body.contains("cycle/"));
    let entries = parse_list_directory_entries(&list_reply.body);
    assert_eq!(
        entries.iter().filter(|(_, kind, _)| kind == "link").count(),
        3
    );

    let find_reply = session.call_tool(
        "find_files",
        json!({
            "absolute_dir_path": base.to_str().unwrap(),
            "pattern": "*",
            "include_hidden": true,
        }),
    );
    assert_eq!(
        parse_find_files_rel_paths(&base, &find_reply.body),
        vec!["visible.txt".to_owned()]
    );

    let direct_link = session.call_tool(
        "search",
        json!({
            "paths": [base.join("escape").to_str().unwrap()],
            "pattern": "sentinel",
            "mode": "literal",
            "include_hidden": true,
        }),
    );
    assert!(direct_link.body.contains("external sentinel"));

    session.close_and_wait();
}

// Locked / unreadable file inside a searched directory sets `scope=incomplete` and `denied=1`.
#[test]
fn test_search_denied() {
    let ws = TestWorkspace::new();
    let locked = ws.write_bytes("locked", b"sentinel");
    let mut session = McpSession::spawn(&ws);
    let args = json!({
        "paths": [ws.root().to_str().unwrap()],
        "pattern": "sentinel",
        "mode": "literal",
    });

    #[cfg(windows)]
    let reply = {
        let _lock = win_os::ByteLockGuard::lock_first_byte(&locked);
        session.call_tool("search", args)
    };

    #[cfg(unix)]
    let reply = {
        let Some(_guard) = unix_os::ModeGuard::set_if_non_root(&locked, 0o000) else {
            session.close_and_wait();
            return;
        };
        session.call_tool("search", args)
    };

    assert_eq!(reply.field("scope"), "incomplete");
    assert_eq!(reply.field("denied"), "1");
    assert!(!reply.has("total_matches"));

    session.close_and_wait();
}

// Pure-Rust Win32 `LCMapStringEx` Turkish-`İ` legacy 1.1 golden vectors + live restore.
#[cfg(windows)]
#[test]
fn test_edit_legacy_windows_normcase() {
    assert_eq!(
        common::python_1_1_backup_filename(r"C:\Temp\İ.txt", "1730000000"),
        "İ.txt.644bcdf0.1730000000"
    );
    assert_eq!(
        common::python_1_1_backup_filename(r"C:\Temp\İ\File.TXT", "1730000000"),
        "File.TXT.08216c4d.1730000000"
    );

    // Guard against accidental replacement of `LCMapStringEx` with Unicode `.to_lowercase()`,
    // which decomposes `U+0130` (`İ`) into `i\u{307}` and hashes to `964ef28c` instead of `644bcdf0`.
    assert_eq!(
        common::python_1_1_normcase(r"C:/Temp/İ.txt"),
        "c:\\temp\\\u{130}.txt"
    );

    for (rel, stamp) in [
        ("İ.txt", "1730000000"),
        ("İ/file.txt", "1730000000000000000"),
        ("İ/File.TXT", "1730000001"),
    ] {
        let ws = TestWorkspace::new();
        let path = ws.write_bytes(rel, b"old");
        let path_str = path.to_str().unwrap();
        let (backup_id, _) = write_legacy_1_1_backup(ws.backups(), path_str, b"old", stamp);
        fs::write(&path, b"new").unwrap();

        let mut session = McpSession::spawn(&ws);
        let reply = session.call_tool(
            "revert_edit",
            json!({
                "absolute_file_path": path_str,
                "backup_id": backup_id,
            }),
        );
        assert_eq!(reply.field("committed"), "true");
        assert_eq!(fs::read(&path).unwrap(), b"old");
        session.close_and_wait();
    }
}

// Windows `share_mode(0)` exclusive backup lock on older vs latest backup.
#[cfg(windows)]
#[test]
fn test_edit_exclusive_backup_lock() {
    use std::collections::BTreeSet;
    for lock_latest in [false, true] {
        let ws = TestWorkspace::new();
        let path = ws.write_bytes("file", b"first");
        let path_str = path.to_str().unwrap();
        let mut session = McpSession::spawn(&ws);

        let mut ids = Vec::new();
        for (old, new) in [("first", "second"), ("second", "third")] {
            let reply = session.call_tool(
                "edit_content",
                json!({
                    "absolute_file_path": path_str,
                    "changes": [{"search": old, "replace": new}],
                }),
            );
            ids.push(reply.field("backup_id").to_owned());
        }
        let older = &ids[0];
        let latest = &ids[1];
        let locked = if lock_latest { latest } else { older };

        let _exclusive = win_os::open_exclusive_no_share(&ws.backups().join(locked));

        let err = session.call_tool_err(
            "revert_edit",
            json!({
                "absolute_file_path": path_str,
                "backup_id": locked,
            }),
        );
        assert!(err.contains("committed=false"), "{err}");

        if lock_latest {
            let implicit_err =
                session.call_tool_err("revert_edit", json!({ "absolute_file_path": path_str }));
            assert!(implicit_err.contains("committed=false"), "{implicit_err}");
        }

        assert_eq!(fs::read(&path).unwrap(), b"third");
        let names: BTreeSet<String> = list_dir_files_sorted(ws.backups())
            .into_iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        let expected_names: BTreeSet<String> = ids.iter().cloned().collect();
        assert_eq!(names, expected_names);

        if !lock_latest {
            session.call_tool("revert_edit", json!({ "absolute_file_path": path_str }));
            assert_eq!(fs::read(&path).unwrap(), b"second");
        }

        let current = if lock_latest { "third" } else { "second" };
        session.call_tool(
            "edit_content",
            json!({
                "absolute_file_path": path_str,
                "changes": [{"search": current, "replace": "fourth"}],
            }),
        );
        assert_eq!(fs::read(&path).unwrap(), b"fourth");

        let unlocked_id = if lock_latest { older } else { latest };
        session.call_tool(
            "revert_edit",
            json!({
                "absolute_file_path": path_str,
                "backup_id": unlocked_id,
            }),
        );
        let expected_final: &[u8] = if lock_latest { b"first" } else { b"second" };
        assert_eq!(fs::read(&path).unwrap(), expected_final);

        session.close_and_wait();
    }
}

#[cfg(target_os = "linux")]
mod linux_xattr {
    use std::{
        ffi::{CStr, CString, c_char, c_int, c_void},
        io,
        os::unix::ffi::OsStrExt,
        path::Path,
    };

    pub const ENODATA: i32 = 61;
    pub const EOPNOTSUPP: i32 = 95;

    unsafe extern "C" {
        fn getxattr(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            size: usize,
        ) -> isize;
        fn setxattr(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: usize,
            flags: c_int,
        ) -> c_int;
        fn removexattr(path: *const c_char, name: *const c_char) -> c_int;
    }

    fn c_path(path: &Path) -> CString {
        CString::new(path.as_os_str().as_bytes()).expect("path without interior NUL")
    }

    pub fn set(path: &Path, attr: &CStr, value: &[u8]) -> io::Result<()> {
        let p = c_path(path);
        // SAFETY: `p` and `attr` are NUL-terminated C strings, and `value` is readable for `value.len()` bytes.
        let rc = unsafe {
            setxattr(
                p.as_ptr(),
                attr.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn get(path: &Path, attr: &CStr) -> io::Result<Vec<u8>> {
        let p = c_path(path);
        // SAFETY: `p` and `attr` are NUL-terminated C strings; null/0 queries the xattr byte size.
        let len = unsafe { getxattr(p.as_ptr(), attr.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            return Err(io::Error::last_os_error());
        }
        let size = usize::try_from(len).expect("non-negative xattr size");
        let mut buf = vec![0u8; size];
        // SAFETY: `p` and `attr` remain live and `buf` is writable for `buf.len()` bytes.
        let got = unsafe {
            getxattr(
                p.as_ptr(),
                attr.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if got < 0 {
            return Err(io::Error::last_os_error());
        }
        buf.truncate(usize::try_from(got).expect("non-negative xattr length"));
        Ok(buf)
    }

    pub fn clear(path: &Path, attr: &CStr) {
        let p = c_path(path);
        // SAFETY: `p` and `attr` are NUL-terminated C strings.
        let rc = unsafe { removexattr(p.as_ptr(), attr.as_ptr()) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if !matches!(err.raw_os_error(), Some(ENODATA | EOPNOTSUPP)) {
                panic!("removexattr failed on {}: {err}", path.display());
            }
        }
    }

    pub fn assert_no_access_acl(path: &Path) {
        let err = get(path, c"system.posix_acl_access")
            .expect_err("expected ENODATA on system.posix_acl_access");
        assert_eq!(
            err.raw_os_error(),
            Some(ENODATA),
            "expected ENODATA on {}, got: {err}",
            path.display()
        );
    }

    pub fn pack_acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + entries.len() * 8);
        out.extend_from_slice(&2u32.to_le_bytes());
        for &(tag, perm, id) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&perm.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        out
    }
}

// Linux POSIX access ACL preservation and default-ACL stripping on target and backup files.
#[cfg(target_os = "linux")]
#[test]
fn test_linux_posix_acl_preservation() {
    use std::os::unix::fs::PermissionsExt;

    let file_acl = linux_xattr::pack_acl(&[
        (0x01, 6, u32::MAX), // user::rw-
        (0x02, 4, 65533),    // user:65533:r--
        (0x04, 0, u32::MAX), // group::---
        (0x10, 4, u32::MAX), // mask::r--
        (0x20, 0, u32::MAX), // other::---
    ]);
    let default_acl = linux_xattr::pack_acl(&[
        (0x01, 7, u32::MAX), // user::rwx
        (0x02, 5, 65533),    // user:65533:r-x
        (0x04, 5, u32::MAX), // group::r-x
        (0x10, 5, u32::MAX), // mask::r-x
        (0x20, 0, u32::MAX), // other::---
    ]);

    let ws = TestWorkspace::new();
    let acl_dir = ws.path("acl_file");
    fs::create_dir_all(&acl_dir).unwrap();
    fs::set_permissions(&acl_dir, fs::Permissions::from_mode(0o700)).unwrap();
    linux_xattr::clear(&acl_dir, c"system.posix_acl_default");

    let secret = ws.write_bytes("acl_file/secret.txt", b"original line\n");
    if let Err(err) = linux_xattr::set(&secret, c"system.posix_acl_access", &file_acl) {
        if err.raw_os_error() == Some(linux_xattr::EOPNOTSUPP) {
            eprintln!("skipping Linux POSIX ACL test: filesystem lacks POSIX ACL support");
            return;
        }
        panic!("setxattr system.posix_acl_access failed: {err}");
    }
    assert_eq!(
        fs::metadata(&secret).unwrap().permissions().mode() & 0o7777,
        0o640
    );
    assert_eq!(
        linux_xattr::get(&secret, c"system.posix_acl_access").unwrap(),
        file_acl
    );

    let default_dir = ws.path("acl_default");
    fs::create_dir_all(&default_dir).unwrap();
    fs::set_permissions(&default_dir, fs::Permissions::from_mode(0o700)).unwrap();
    if let Err(err) = linux_xattr::set(&default_dir, c"system.posix_acl_default", &default_acl) {
        if err.raw_os_error() == Some(linux_xattr::EOPNOTSUPP) {
            eprintln!("skipping Linux POSIX default ACL test: EOPNOTSUPP");
            return;
        }
        panic!("setxattr system.posix_acl_default failed: {err}");
    }

    let private = ws.write_bytes("acl_default/private.txt", b"private original\n");
    linux_xattr::clear(&private, c"system.posix_acl_access");
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        fs::metadata(&private).unwrap().permissions().mode() & 0o777,
        0o600
    );
    linux_xattr::assert_no_access_acl(&private);

    let private_group = ws.write_bytes("acl_default/private_group.txt", b"group original\n");
    linux_xattr::clear(&private_group, c"system.posix_acl_access");
    fs::set_permissions(&private_group, fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(
        fs::metadata(&private_group).unwrap().permissions().mode() & 0o777,
        0o640
    );
    linux_xattr::assert_no_access_acl(&private_group);

    fs::create_dir_all(ws.backups()).unwrap();
    fs::set_permissions(ws.backups(), fs::Permissions::from_mode(0o700)).unwrap();
    linux_xattr::set(ws.backups(), c"system.posix_acl_default", &default_acl).unwrap();

    let mut session = McpSession::spawn(&ws);
    let edited = session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": secret.to_str().unwrap(),
            "changes": [{"search": "original", "replace": "edited"}],
        }),
    );
    assert_eq!(fs::read(&secret).unwrap(), b"edited line\n");
    assert_eq!(
        fs::metadata(&secret).unwrap().permissions().mode() & 0o7777,
        0o640
    );
    assert_eq!(
        linux_xattr::get(&secret, c"system.posix_acl_access").unwrap(),
        file_acl
    );

    session.call_tool(
        "revert_edit",
        json!({
            "absolute_file_path": secret.to_str().unwrap(),
            "backup_id": edited.field("backup_id"),
        }),
    );
    assert_eq!(fs::read(&secret).unwrap(), b"original line\n");
    assert_eq!(
        fs::metadata(&secret).unwrap().permissions().mode() & 0o7777,
        0o640
    );
    assert_eq!(
        linux_xattr::get(&secret, c"system.posix_acl_access").unwrap(),
        file_acl
    );

    session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": private.to_str().unwrap(),
            "changes": [{"search": "private original", "replace": "private edited"}],
        }),
    );
    assert_eq!(fs::read(&private).unwrap(), b"private edited\n");
    assert_eq!(
        fs::metadata(&private).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    linux_xattr::assert_no_access_acl(&private);

    session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": private_group.to_str().unwrap(),
            "changes": [{"search": "group original", "replace": "group edited"}],
        }),
    );
    assert_eq!(fs::read(&private_group).unwrap(), b"group edited\n");
    assert_eq!(
        fs::metadata(&private_group).unwrap().permissions().mode() & 0o7777,
        0o640
    );
    linux_xattr::assert_no_access_acl(&private_group);

    let backup_files = list_dir_files_sorted(ws.backups());
    assert_eq!(backup_files.len(), 4);
    for bf in &backup_files {
        assert_eq!(
            fs::metadata(bf).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        linux_xattr::assert_no_access_acl(bf);
    }

    session.close_and_wait();
}

// Linux `user.annotation` xattr allows `preview=true` while refusing committed mutations.
#[cfg(target_os = "linux")]
#[test]
fn test_linux_user_xattr_survives_edit_and_restore_attempts() {
    let ws = TestWorkspace::new();
    let path = ws.write_bytes("file", b"original");
    let path_str = path.to_str().unwrap();

    let mut session = McpSession::spawn(&ws);
    let result = session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": path_str,
            "changes": [{"search": "original", "replace": "edited"}],
        }),
    );
    let backup_id = result.field("backup_id").to_owned();

    if let Err(err) = linux_xattr::set(&path, c"user.annotation", b"metadata") {
        if err.raw_os_error() == Some(linux_xattr::EOPNOTSUPP) {
            eprintln!("skipping Linux user xattr test: EOPNOTSUPP");
            session.close_and_wait();
            return;
        }
        panic!("setxattr user.annotation failed: {err}");
    }

    let preview = session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": path_str,
            "preview": true,
            "changes": [{"search": "edited", "replace": "new"}],
        }),
    );
    assert_eq!(preview.field("committed"), "false");
    assert_eq!(preview.field("preview"), "true");

    for (tool, args) in [
        (
            "edit_content",
            json!({
                "absolute_file_path": path_str,
                "changes": [{"search": "edited", "replace": "new"}],
            }),
        ),
        (
            "revert_edit",
            json!({
                "absolute_file_path": path_str,
                "backup_id": backup_id,
            }),
        ),
    ] {
        let err = session.call_tool_err(tool, args);
        assert!(
            err.contains("committed=false") && err.contains("extended attributes"),
            "unexpected error for {tool} on user xattr file: {err}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"edited");
        assert_eq!(
            linux_xattr::get(&path, c"user.annotation").unwrap(),
            b"metadata"
        );
        assert_eq!(
            list_dir_files_sorted(ws.backups()),
            vec![ws.backups().join(&backup_id)]
        );
    }

    session.close_and_wait();
}

// Windows `SE_DACL_PROTECTED` state (`true` vs `false`) survives `edit_content` and `revert_edit`.
#[cfg(windows)]
#[test]
fn test_windows_protected_dacl_preserved() {
    let ws = TestWorkspace::new();
    let protected_path = ws.write_bytes("protected.txt", b"original\n");
    win_os::set_dacl_protected(&protected_path, true);
    assert!(win_os::read_dacl_protected(&protected_path));

    let unprotected_path = ws.write_bytes("unprotected.txt", b"original\n");
    win_os::set_dacl_protected(&unprotected_path, false);
    assert!(!win_os::read_dacl_protected(&unprotected_path));

    let mut session = McpSession::spawn(&ws);
    for (target, expected) in [(&protected_path, true), (&unprotected_path, false)] {
        let target_str = target.to_str().unwrap();
        let edited = session.call_tool(
            "edit_content",
            json!({
                "absolute_file_path": target_str,
                "changes": [{"search": "original", "replace": "edited"}],
            }),
        );
        assert_eq!(fs::read(target).unwrap(), b"edited\n");
        assert_eq!(win_os::read_dacl_protected(target), expected);

        session.call_tool(
            "revert_edit",
            json!({
                "absolute_file_path": target_str,
                "backup_id": edited.field("backup_id"),
            }),
        );
        assert_eq!(fs::read(target).unwrap(), b"original\n");
        assert_eq!(win_os::read_dacl_protected(target), expected);
    }

    session.close_and_wait();
}

// Read-only target file and read-only parent directory refuse mutations
// without leaking `.tmp*` replacement or backup files.
#[test]
fn read_only_target_and_parent_dir_refuse_mutation_without_temp_leak() {
    let ws = TestWorkspace::new();
    let target = ws.write_bytes("sub/target.txt", b"first\n");
    let parent = target.parent().unwrap().to_path_buf();
    let target_str = target.to_str().unwrap();

    let mut session = McpSession::spawn(&ws);
    let initial = session.call_tool(
        "edit_content",
        json!({
            "absolute_file_path": target_str,
            "changes": [{"search": "first", "replace": "second"}],
        }),
    );
    let saved_id = initial.field("backup_id").to_owned();
    let saved_backup = ws.backups().join(&saved_id);

    // Phase 1: Read-only target file allows `preview=true` and rejects committed edit/revert.
    {
        #[cfg(windows)]
        let _ro = win_os::ReadonlyFileGuard::set(&target);
        #[cfg(unix)]
        let _ro = unix_os::ModeGuard::set_unconditional(&target, 0o444);

        let preview = session.call_tool(
            "edit_content",
            json!({
                "absolute_file_path": target_str,
                "preview": true,
                "changes": [{"search": "second", "replace": "third"}],
            }),
        );
        assert_eq!(preview.field("committed"), "false");
        assert_eq!(preview.field("preview"), "true");

        #[cfg(unix)]
        let enforce_file_ro = !unix_os::is_root();
        #[cfg(windows)]
        let enforce_file_ro = true;

        if enforce_file_ro {
            for (tool, args) in [
                (
                    "edit_content",
                    json!({
                        "absolute_file_path": target_str,
                        "changes": [{"search": "second", "replace": "third"}],
                    }),
                ),
                (
                    "revert_edit",
                    json!({
                        "absolute_file_path": target_str,
                        "backup_id": saved_id,
                    }),
                ),
            ] {
                let err = session.call_tool_err(tool, args);
                assert!(
                    err.contains("committed=false") && err.contains("Permission denied"),
                    "expected Permission denied from {tool} on read-only target, got: {err}"
                );
                assert_eq!(fs::read(&target).unwrap(), b"second\n");
                assert_eq!(list_dir_files_sorted(&parent), vec![target.clone()]);
                assert_eq!(
                    list_dir_files_sorted(ws.backups()),
                    vec![saved_backup.clone()]
                );
                assert_eq!(fs::read(&saved_backup).unwrap(), b"first\n");
            }
        }
    }

    // Phase 2: Read-only parent directory around a writable target fails cleanly at temp-file
    // creation with zero temp files leaked in `parent` or `backups/`.
    {
        #[cfg(windows)]
        let parent_guard = win_os::SddlDaclGuard::deny_create_file_in_dir(&parent);
        #[cfg(unix)]
        let parent_guard = unix_os::ModeGuard::set_if_non_root(&parent, 0o555);

        if let Some(_guard) = parent_guard {
            for (tool, args) in [
                (
                    "edit_content",
                    json!({
                        "absolute_file_path": target_str,
                        "changes": [{"search": "second", "replace": "third"}],
                    }),
                ),
                (
                    "revert_edit",
                    json!({
                        "absolute_file_path": target_str,
                        "backup_id": saved_id,
                    }),
                ),
            ] {
                let err = session.call_tool_err(tool, args);
                assert!(
                    err.contains("committed=false"),
                    "expected committed=false when parent dir refuses temp creation ({tool}): {err}"
                );
                assert_eq!(fs::read(&target).unwrap(), b"second\n");
                assert_eq!(list_dir_files_sorted(&parent), vec![target.clone()]);
                assert_eq!(
                    list_dir_files_sorted(ws.backups()),
                    vec![saved_backup.clone()]
                );
            }
        }
    }

    // Confirm target is cleanly restorable once permissions are restored.
    let restored = session.call_tool(
        "revert_edit",
        json!({
            "absolute_file_path": target_str,
            "backup_id": saved_id,
        }),
    );
    assert_eq!(restored.field("committed"), "true");
    assert_eq!(fs::read(&target).unwrap(), b"first\n");

    session.close_and_wait();
}

// Unreadable root directory, nested subdirectory (`child_count=unknown`),
// and unreadable `.gitignore` report `scope=incomplete`, `denied >= 1`, `issue=denied`.
#[test]
fn unreadable_directory_and_gitignore_report_incomplete_denied_scope() {
    #[cfg(windows)]
    win_os::disable_backup_privilege();

    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);

    // 1. Unreadable root directory
    let locked_root = ws.path("locked_root");
    ws.write_text("locked_root/inside.txt", "needle\n");
    {
        #[cfg(windows)]
        let guard = win_os::SddlDaclGuard::deny_read_or_list(&locked_root);
        #[cfg(unix)]
        let guard = unix_os::ModeGuard::set_if_non_root(&locked_root, 0o000);

        let Some(_guard) = guard else {
            session.close_and_wait();
            return;
        };

        let root_str = locked_root.to_str().unwrap();
        for (tool, args) in [
            ("list_directory", json!({ "absolute_dir_path": root_str })),
            (
                "find_files",
                json!({ "absolute_dir_path": root_str, "pattern": "*" }),
            ),
            (
                "search",
                json!({ "paths": [root_str], "pattern": "needle", "mode": "literal" }),
            ),
        ] {
            let reply = session.call_tool(tool, args);
            assert_eq!(
                reply.field("scope"),
                "incomplete",
                "{tool}: {}",
                reply.header
            );
            assert_eq!(reply.field("issue"), "denied", "{tool}: {}", reply.header);
            assert!(reply.usize_field("denied") >= 1, "{tool}: {}", reply.header);
            assert!(!reply.has("total_matches"), "{tool}: {}", reply.header);
            assert!(reply.body.is_empty(), "{tool} body: {:?}", reply.body);
        }
    }

    // 2. Unreadable nested subdirectory (`type=dir child_count=unknown`)
    let tree = ws.path("tree");
    ws.write_text("tree/ok.txt", "needle\n");
    let secret_dir = ws.path("tree/secret_dir");
    ws.write_text("tree/secret_dir/hidden.txt", "needle\n");
    {
        #[cfg(windows)]
        let _guard = win_os::SddlDaclGuard::deny_read_or_list(&secret_dir).unwrap();
        #[cfg(unix)]
        let _guard = unix_os::ModeGuard::set_if_non_root(&secret_dir, 0o000).unwrap();

        let tree_str = tree.to_str().unwrap();
        let list_reply =
            session.call_tool("list_directory", json!({ "absolute_dir_path": tree_str }));
        assert_eq!(list_reply.field("scope"), "incomplete");
        assert_eq!(list_reply.field("issue"), "denied");
        assert!(list_reply.usize_field("denied") >= 1);
        assert!(
            list_reply
                .body
                .contains("\"secret_dir\" type=dir child_count=unknown"),
            "expected child_count=unknown row, got:\n{}",
            list_reply.body
        );
        let entries = parse_list_directory_entries(&list_reply.body);
        assert_eq!(
            entries,
            vec![
                ("secret_dir".to_owned(), "dir".to_owned(), None),
                ("ok.txt".to_owned(), "file".to_owned(), Some(7)),
            ]
        );

        let find_reply = session.call_tool(
            "find_files",
            json!({ "absolute_dir_path": tree_str, "pattern": "*" }),
        );
        assert_eq!(find_reply.field("scope"), "incomplete");
        assert_eq!(find_reply.field("issue"), "denied");
        assert!(find_reply.usize_field("denied") >= 1);
        assert!(!find_reply.has("total_matches"));
        assert_eq!(find_reply.field("observed_matches"), "1");
        assert_eq!(
            parse_find_files_rel_paths(&tree, &find_reply.body),
            vec!["ok.txt".to_owned()]
        );

        let search_reply = session.call_tool(
            "search",
            json!({ "paths": [tree_str], "pattern": "needle", "mode": "literal" }),
        );
        assert_eq!(search_reply.field("scope"), "incomplete");
        assert_eq!(search_reply.field("issue"), "denied");
        assert!(search_reply.usize_field("denied") >= 1);
        assert!(!search_reply.has("total_matches"));
        assert_eq!(search_reply.field("observed_matches"), "1");
    }

    // 3. Unreadable `.gitignore` contributes zero ignore rules while marking `denied=1 issue=denied`
    let ig_tree = ws.path("ig_tree");
    let gitignore = ws.write_text("ig_tree/.gitignore", "*.log\n");
    ws.write_text("ig_tree/app.log", "needle\n");
    ws.write_text("ig_tree/keep.txt", "needle\n");
    {
        #[cfg(windows)]
        let _guard = win_os::SddlDaclGuard::deny_read_or_list(&gitignore).unwrap();
        #[cfg(unix)]
        let _guard = unix_os::ModeGuard::set_if_non_root(&gitignore, 0o000).unwrap();

        let ig_str = ig_tree.to_str().unwrap();
        let list_reply =
            session.call_tool("list_directory", json!({ "absolute_dir_path": ig_str }));
        assert_eq!(list_reply.field("scope"), "incomplete");
        assert_eq!(list_reply.field("denied"), "1");
        assert_eq!(list_reply.field("issue"), "denied");
        assert_eq!(
            parse_list_directory_names(&list_reply.body),
            vec!["app.log".to_owned(), "keep.txt".to_owned()]
        );

        let find_reply = session.call_tool(
            "find_files",
            json!({ "absolute_dir_path": ig_str, "pattern": "*" }),
        );
        assert_eq!(find_reply.field("scope"), "incomplete");
        assert_eq!(find_reply.field("denied"), "1");
        assert_eq!(find_reply.field("issue"), "denied");
        assert!(!find_reply.has("total_matches"));
        assert_eq!(find_reply.field("observed_matches"), "2");
        let mut found = parse_find_files_rel_paths(&ig_tree, &find_reply.body);
        found.sort();
        assert_eq!(found, vec!["app.log".to_owned(), "keep.txt".to_owned()]);

        let search_reply = session.call_tool(
            "search",
            json!({ "paths": [ig_str], "pattern": "needle", "mode": "literal" }),
        );
        assert_eq!(search_reply.field("scope"), "incomplete");
        assert_eq!(search_reply.field("denied"), "1");
        assert_eq!(search_reply.field("issue"), "denied");
        assert!(!search_reply.has("total_matches"));
        assert_eq!(search_reply.field("observed_matches"), "2");
    }

    session.close_and_wait();
}
