use std::{
    ffi::{c_char, c_int, c_void},
    fs::File,
    io,
    os::fd::AsRawFd,
    ptr,
};

// Apple Darwin ABI constants (bsd/sys/fcntl.h, bsd/sys/xattr.h, bsd/sys/errno.h, sys/acl.h).
const ACL_TYPE_EXTENDED: c_int = 0x0000_0100;
const FILESEC_ACL: c_int = 5;
const ENOENT: i32 = 2;
const ERANGE: i32 = 34;
const ENOTSUP: i32 = 45;
const EOPNOTSUPP: i32 = 102;
const XATTR_SIZE_MAX: usize = 65_536;

unsafe extern "C" {
    fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
    fn acl_set_fd_np(fd: c_int, acl: *mut c_void, kind: c_int) -> c_int;
    fn acl_size(acl: *mut c_void) -> isize;
    fn acl_copy_ext_native(buf: *mut c_void, acl: *mut c_void, size: isize) -> isize;
    fn acl_copy_int_native(buf: *const c_void) -> *mut c_void;
    fn acl_free(obj: *mut c_void) -> c_int;
    fn filesec_init() -> *mut c_void;
    fn filesec_set_property(fsec: *mut c_void, property: c_int, value: *const c_void) -> c_int;
    fn filesec_free(fsec: *mut c_void);
    fn fchmodx_np(fd: c_int, fsec: *mut c_void) -> c_int;
    fn flistxattr(fd: c_int, namebuff: *mut c_char, size: usize, options: c_int) -> isize;
}

struct Acl(*mut c_void);

impl Drop for Acl {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null ACL handle allocated by libSystem
        // (`acl_get_fd_np` or `acl_copy_int_native`) and freed once on drop.
        unsafe {
            acl_free(self.0);
        }
    }
}

struct Filesec(*mut c_void);

impl Drop for Filesec {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null `filesec_t` allocated by `filesec_init`
        // and freed once on drop.
        unsafe {
            filesec_free(self.0);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Access(Option<Vec<u8>>);

pub(super) fn read_access(file: &File) -> io::Result<Access> {
    read_acl(file).map(Access)
}

pub(super) fn clear_temp(file: &File) -> io::Result<()> {
    clear_acl(file)
}

pub(super) fn apply_access(file: &File, expected: &Access) -> io::Result<()> {
    apply_acl(file, expected.0.as_deref())
}

fn read_acl(file: &File) -> io::Result<Option<Vec<u8>>> {
    // SAFETY: `file` holds a live file descriptor through the synchronous call.
    let raw = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if raw.is_null() {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(ENOENT | ENOTSUP | EOPNOTSUPP) => Ok(None),
            _ => Err(err),
        };
    }
    let acl = Acl(raw);
    // SAFETY: `acl.0` is a live `acl_t` owned by `acl`.
    let len = unsafe { acl_size(acl.0) };
    if len < 0 {
        return Err(io::Error::last_os_error());
    }
    if len == 0 {
        return Ok(None);
    }
    let Ok(size) = usize::try_from(len) else {
        return Err(io::Error::other("File ACL exceeds supported size"));
    };
    if size > XATTR_SIZE_MAX {
        return Err(io::Error::other("File ACL exceeds supported size"));
    }
    let mut buf = vec![0u8; size];
    // SAFETY: `acl.0` is a live `acl_t`, and `buf` is writable for `len` bytes.
    let got = unsafe { acl_copy_ext_native(buf.as_mut_ptr().cast(), acl.0, len) };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    let Ok(got) = usize::try_from(got) else {
        return Err(io::Error::other("Invalid file ACL length"));
    };
    if got > buf.len() {
        return Err(io::Error::other("Invalid file ACL length"));
    }
    if got == 0 {
        return Ok(None);
    }
    buf.truncate(got);
    Ok(Some(buf))
}

fn clear_acl(file: &File) -> io::Result<()> {
    // SAFETY: `filesec_init` takes no arguments and returns null on failure.
    let raw = unsafe { filesec_init() };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let fsec = Filesec(raw);
    // `_FILESEC_REMOVE_ACL` is defined in Darwin `sys/fcntl.h` as `(void *)1`.
    let remove = ptr::without_provenance::<c_void>(1);
    // SAFETY: `fsec.0` is a live `filesec_t`, and `remove` is the Darwin sentinel
    // pointer `_FILESEC_REMOVE_ACL` accepted for `FILESEC_ACL`.
    if unsafe { filesec_set_property(fsec.0, FILESEC_ACL, remove) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `file` remains open and `fsec.0` is a live `filesec_t` through the call.
    if unsafe { fchmodx_np(file.as_raw_fd(), fsec.0) } < 0 {
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(ENOTSUP | EOPNOTSUPP)) {
            return Err(err);
        }
    }
    Ok(())
}

fn apply_acl(file: &File, expected: Option<&[u8]>) -> io::Result<()> {
    let Some(bytes) = expected else {
        return clear_acl(file);
    };
    // SAFETY: `bytes` contains an external native ACL representation produced by
    // `acl_copy_ext_native` and stays alive through `acl_copy_int_native`.
    let raw = unsafe { acl_copy_int_native(bytes.as_ptr().cast()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let acl = Acl(raw);
    // SAFETY: `file` remains open and `acl.0` is a live `acl_t` through the call.
    if unsafe { acl_set_fd_np(file.as_raw_fd(), acl.0, ACL_TYPE_EXTENDED) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn reject_xattr(name: &[u8]) -> bool {
    !matches!(
        name,
        b"com.apple.system.Security"
            | b"com.apple.provenance"
            | b"com.apple.macl"
            | b"com.apple.lastuseddate#PS"
    )
}

pub(super) fn check_xattrs(file: &File) -> Result<(), String> {
    let fd = file.as_raw_fd();
    for _ in 0..4 {
        // SAFETY: `fd` belongs to the open `file`; passing null with size 0
        // queries the byte length of the NUL-delimited attribute name list.
        let len = unsafe { flistxattr(fd, ptr::null_mut(), 0, 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(ENOTSUP | EOPNOTSUPP) => Ok(()),
                _ => Err(format!("Cannot check extended attributes. {err}")),
            };
        }
        if len == 0 {
            return Ok(());
        }
        let Ok(size) = usize::try_from(len) else {
            return Err(
                "Cannot check extended attributes. Extended attribute list exceeds supported size"
                    .into(),
            );
        };
        if size > XATTR_SIZE_MAX {
            return Err(
                "Cannot check extended attributes. Extended attribute list exceeds supported size"
                    .into(),
            );
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `fd` is open and `buf` is writable for `buf.len()` bytes
        // through the synchronous call.
        let got = unsafe { flistxattr(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if got < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ERANGE) => continue,
                Some(ENOTSUP | EOPNOTSUPP) => return Ok(()),
                _ => return Err(format!("Cannot check extended attributes. {err}")),
            }
        }
        let Ok(got) = usize::try_from(got) else {
            return Err("Cannot check extended attributes. Invalid list length".into());
        };
        if got > buf.len() {
            return Err("Cannot check extended attributes. Invalid list length".into());
        }
        if buf[..got]
            .split(|&b| b == 0)
            .filter(|name| !name.is_empty())
            .any(reject_xattr)
        {
            return Err("Cannot replace a file with extended attributes".into());
        }
        return Ok(());
    }
    Err("Cannot check extended attributes. Extended attributes changed during check".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xattr_filter_protects_resource_forks_and_user_attrs() {
        assert!(reject_xattr(b"com.apple.ResourceFork"));
        assert!(reject_xattr(b"com.apple.quarantine"));
        assert!(reject_xattr(b"com.apple.FinderInfo"));
        assert!(reject_xattr(b"com.apple.metadata:kMDItemWhereFroms"));
        assert!(reject_xattr(b"user.annotation"));
        assert!(reject_xattr(b"org.example.tag"));
        assert!(!reject_xattr(b"com.apple.provenance"));
        assert!(!reject_xattr(b"com.apple.macl"));
        assert!(!reject_xattr(b"com.apple.lastuseddate#PS"));
        assert!(!reject_xattr(b"com.apple.system.Security"));
    }

    #[test]
    fn acl_clear_and_check_xattrs_on_temp_file() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = temp.as_file();
        clear_acl(file).unwrap();
        assert_eq!(read_acl(file).unwrap(), None);
        check_xattrs(file).unwrap();
    }
}
