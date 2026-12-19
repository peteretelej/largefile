use std::{
    ffi::{CStr, c_char, c_int, c_void},
    fs::File,
    io,
    os::fd::AsRawFd,
};

const ACL_ACCESS: &CStr = c"system.posix_acl_access";
// Linux asm-generic errno values (shared by glibc and musl on x86_64/aarch64;
// ENOTSUP equals EOPNOTSUPP).
const ERANGE: i32 = 34;
const ENODATA: i32 = 61;
const EOPNOTSUPP: i32 = 95;
const XATTR_SIZE_MAX: usize = 65_536;

unsafe extern "C" {
    fn fgetxattr(fd: c_int, name: *const c_char, value: *mut c_void, size: usize) -> isize;
    fn fsetxattr(
        fd: c_int,
        name: *const c_char,
        value: *const c_void,
        size: usize,
        flags: c_int,
    ) -> c_int;
    fn fremovexattr(fd: c_int, name: *const c_char) -> c_int;
    fn flistxattr(fd: c_int, list: *mut c_char, size: usize) -> isize;
}

pub(super) fn read_acl(file: &File) -> io::Result<Option<Vec<u8>>> {
    let fd = file.as_raw_fd();
    for _ in 0..4 {
        // SAFETY: `fd` belongs to the open `file`, `ACL_ACCESS` is NUL-terminated,
        // and size 0 queries the attribute length without dereferencing null.
        let len = unsafe { fgetxattr(fd, ACL_ACCESS.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(ENODATA | EOPNOTSUPP) => Ok(None),
                _ => Err(err),
            };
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
        // SAFETY: `fd` is open, `ACL_ACCESS` is NUL-terminated, and `buf` is
        // writable for `buf.len()` bytes through the synchronous call.
        let got = unsafe { fgetxattr(fd, ACL_ACCESS.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if got < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ERANGE) => continue,
                Some(ENODATA | EOPNOTSUPP) => return Ok(None),
                _ => return Err(err),
            }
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
        return Ok(Some(buf));
    }
    Err(io::Error::other("File ACL changed during read"))
}

pub(super) fn clear_acl(file: &File) -> io::Result<()> {
    // SAFETY: `file` remains open and `ACL_ACCESS` is NUL-terminated through
    // the synchronous call.
    if unsafe { fremovexattr(file.as_raw_fd(), ACL_ACCESS.as_ptr()) } < 0 {
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(ENODATA | EOPNOTSUPP)) {
            return Err(err);
        }
    }
    Ok(())
}

pub(super) fn apply_acl(file: &File, expected: Option<&[u8]>) -> io::Result<()> {
    let Some(bytes) = expected else {
        return clear_acl(file);
    };
    // SAFETY: `file` remains open, `ACL_ACCESS` is NUL-terminated, and `bytes`
    // is readable for `bytes.len()` bytes through the synchronous call.
    if unsafe {
        fsetxattr(
            file.as_raw_fd(),
            ACL_ACCESS.as_ptr(),
            bytes.as_ptr().cast(),
            bytes.len(),
            0,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn check_xattrs(file: &File) -> Result<(), String> {
    let fd = file.as_raw_fd();
    for _ in 0..4 {
        // SAFETY: `fd` belongs to the open `file`; passing null with size 0
        // queries the byte length of the NUL-delimited attribute name list.
        let len = unsafe { flistxattr(fd, std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(EOPNOTSUPP) => Ok(()),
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
        let got = unsafe { flistxattr(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if got < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ERANGE) => continue,
                Some(EOPNOTSUPP) => return Ok(()),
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
            .any(|name| name.starts_with(b"user."))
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
    use std::os::unix::fs::PermissionsExt;

    fn pack_acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + entries.len() * 8);
        out.extend_from_slice(&2u32.to_le_bytes());
        for &(tag, perm, id) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&perm.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        out
    }

    #[test]
    fn acl_round_trip_and_clear() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = temp.as_file();
        clear_acl(file).unwrap();
        assert_eq!(read_acl(file).unwrap(), None);

        let acl = pack_acl(&[
            (0x01, 6, u32::MAX), // user::rw-
            (0x02, 4, 65533),    // user:65533:r--
            (0x04, 0, u32::MAX), // group::---
            (0x10, 4, u32::MAX), // mask::r--
            (0x20, 0, u32::MAX), // other::---
        ]);
        if let Err(err) = apply_acl(file, Some(&acl)) {
            if err.raw_os_error() == Some(EOPNOTSUPP) {
                return;
            }
            panic!("apply_acl failed: {err}");
        }
        assert_eq!(read_acl(file).unwrap().as_deref(), Some(acl.as_slice()));
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o640);

        apply_acl(file, None).unwrap();
        assert_eq!(read_acl(file).unwrap(), None);
        clear_acl(file).unwrap();
    }

    #[test]
    fn user_xattr_is_rejected_while_acl_xattr_is_allowed() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let file = temp.as_file();
        check_xattrs(file).unwrap();

        let acl = pack_acl(&[
            (0x01, 6, u32::MAX),
            (0x02, 4, 65533),
            (0x04, 0, u32::MAX),
            (0x10, 4, u32::MAX),
            (0x20, 0, u32::MAX),
        ]);
        if let Err(err) = apply_acl(file, Some(&acl)) {
            if err.raw_os_error() != Some(EOPNOTSUPP) {
                panic!("apply_acl failed: {err}");
            }
        } else {
            check_xattrs(file).unwrap();
        }

        let name = c"user.annotation";
        let value = b"metadata";
        // SAFETY: `file` is open, `name` is NUL-terminated, and `value` stays
        // readable for `value.len()` bytes through the synchronous call.
        if unsafe {
            fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        } < 0
        {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(EOPNOTSUPP) {
                return;
            }
            panic!("fsetxattr failed: {err}");
        }
        let err = check_xattrs(file).unwrap_err();
        assert!(err.contains("extended attributes"), "{err}");

        // SAFETY: `file` is open and `name` is NUL-terminated through the call.
        assert_eq!(unsafe { fremovexattr(file.as_raw_fd(), name.as_ptr()) }, 0);
        check_xattrs(file).unwrap();
    }
}
