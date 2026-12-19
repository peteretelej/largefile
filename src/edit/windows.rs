use crate::file::identity;
use std::{
    ffi::c_void,
    fs::File,
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};
use tempfile::NamedTempFile;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(
        handle: *mut c_void,
        class: i32,
        buffer: *mut c_void,
        size: u32,
    ) -> i32;
    fn LocalFree(ptr: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16,
        revision: u32,
        out: *mut *mut c_void,
        len: *mut u32,
    ) -> i32;
    fn EqualSid(sid1: *const c_void, sid2: *const c_void) -> i32;
    fn GetKernelObjectSecurity(
        handle: *mut c_void,
        info: u32,
        out: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn GetSecurityDescriptorControl(
        sd: *const c_void,
        control: *mut u16,
        revision: *mut u32,
    ) -> i32;
    fn GetSecurityDescriptorOwner(
        sd: *const c_void,
        owner: *mut *mut c_void,
        defaulted: *mut i32,
    ) -> i32;
    fn SetKernelObjectSecurity(handle: *mut c_void, info: u32, data: *mut c_void) -> i32;
}

pub(super) fn single_link(file: &File) -> io::Result<bool> {
    let mut data = [0u64; 3];
    // SAFETY: FileStandardInfo writes two 64-bit lengths followed by a
    // DWORD link count and two bytes in this aligned 24-byte buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), 1, data.as_mut_ptr().cast(), 24)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(data[2] as u32 == 1)
}

pub(super) fn check_streams(file: &File) -> Result<(), String> {
    const FILE_STREAM_INFO: i32 = 7;
    const UNNAMED: &str = "::$DATA";
    #[repr(C, align(8))]
    struct StreamInfo {
        next: u32,
        name_bytes: u32,
        size: i64,
        allocated: i64,
        name: [u16; 512],
    }
    let mut info = StreamInfo {
        next: 0,
        name_bytes: 0,
        size: 0,
        allocated: 0,
        name: [0; 512],
    };
    // SAFETY: The live handle and aligned buffer cover the entire synchronous
    // query. Only the first record matters since backups store one stream.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STREAM_INFO,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<StreamInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(format!(
            "Cannot check file streams. {}",
            io::Error::last_os_error()
        ));
    }
    if info.next != 0
        || info.name_bytes as usize != UNNAMED.len() * size_of::<u16>()
        || !info.name[..UNNAMED.len()]
            .iter()
            .copied()
            .eq(UNNAMED.encode_utf16())
    {
        return Err("Cannot replace a file with named streams".into());
    }
    Ok(())
}

const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const OWNER: u32 = 0x0000_0001;
const DACL: u32 = 0x0000_0004;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const SE_DACL_PROTECTED: u16 = 0x1000;
const PROTECTED_DACL: u32 = 0x8000_0000;
const UNPROTECTED_DACL: u32 = 0x2000_0000;

fn read_security(file: &File, info: u32) -> io::Result<(Vec<u64>, usize)> {
    let mut bytes = vec![0u64; 256];
    for _ in 0..4 {
        let mut needed = 0u32;
        let cap = u32::try_from(bytes.len() * size_of::<u64>())
            .map_err(|_| io::Error::other("Security descriptor exceeds supported size"))?;
        // SAFETY: `file` holds a live handle, `bytes` is 8-byte aligned with exact byte
        // capacity `cap`, and `needed` is a writable `u32`.
        let ok = unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                info,
                bytes.as_mut_ptr().cast(),
                cap,
                &mut needed,
            )
        };
        if ok != 0 {
            let len = needed as usize;
            if len == 0 || len > cap as usize {
                return Err(io::Error::other("Invalid security descriptor length"));
            }
            return Ok((bytes, len));
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER) && needed > cap {
            let words = (needed as usize).div_ceil(size_of::<u64>());
            bytes.resize(words, 0);
            continue;
        }
        return Err(err);
    }
    Err(io::Error::other("Security descriptor changed during read"))
}

pub(super) struct Security {
    owner: Vec<u64>,
    dacl: Vec<u64>,
    dacl_len: usize,
    protected: bool,
}

impl Security {
    #[cfg(test)]
    pub(super) fn protected(&self) -> bool {
        self.protected
    }

    pub(super) fn matches(&self, other: &Self) -> io::Result<bool> {
        if self.protected != other.protected || self.dacl_len != other.dacl_len {
            return Ok(false);
        }
        let same_dacl = self
            .dacl
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .take(self.dacl_len)
            .eq(other
                .dacl
                .iter()
                .flat_map(|word| word.to_ne_bytes())
                .take(other.dacl_len));
        if !same_dacl {
            return Ok(false);
        }
        same_owner(&self.owner, &other.owner)
    }
}

pub(super) fn snapshot(file: &File) -> io::Result<Security> {
    let (owner, _) = read_security(file, OWNER)?;
    let (dacl, dacl_len) = read_security(file, DACL)?;
    let protected = dacl_protected(&dacl)?;
    Ok(Security {
        owner,
        dacl,
        dacl_len,
        protected,
    })
}

#[cfg(test)]
pub(super) fn set_dacl_protected(path: &std::path::Path, protect: bool) -> io::Result<()> {
    let handle = File::options()
        .access_mode(WRITE_DAC | GENERIC_READ)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    let sddl = if protect {
        "D:P(A;;FA;;;OW)\0"
    } else {
        "D:(A;;FA;;;OW)\0"
    };
    let wide: Vec<_> = sddl.encode_utf16().collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16, `descriptor` is writable, and
    // the optional length out-pointer may be null.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let flag = if protect {
        PROTECTED_DACL
    } else {
        UNPROTECTED_DACL
    };
    // SAFETY: `descriptor` is a live Windows security descriptor allocated above
    // and `handle` remains open through the synchronous call.
    let ok = unsafe { SetKernelObjectSecurity(handle.as_raw_handle(), DACL | flag, descriptor) };
    let err = (ok == 0).then(io::Error::last_os_error);
    // SAFETY: `descriptor` was allocated by Windows with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    if let Some(err) = err {
        return Err(err);
    }
    Ok(())
}

fn dacl_protected(sd: &[u64]) -> io::Result<bool> {
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: `sd` holds a complete security descriptor returned by Windows, and
    // `control` and `revision` are writable out-parameters.
    if unsafe { GetSecurityDescriptorControl(sd.as_ptr().cast(), &mut control, &mut revision) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(control & SE_DACL_PROTECTED != 0)
}

fn owner_sid(sd: &[u64]) -> io::Result<*mut c_void> {
    let mut sid = std::ptr::null_mut();
    let mut defaulted = 0i32;
    // SAFETY: `sd` holds a complete security descriptor returned by Windows; the
    // returned SID pointer aliases `sd` and stays valid while `sd` is alive.
    if unsafe { GetSecurityDescriptorOwner(sd.as_ptr().cast(), &mut sid, &mut defaulted) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if sid.is_null() {
        return Err(io::Error::other("Missing file owner SID"));
    }
    Ok(sid)
}

fn same_owner(a: &[u64], b: &[u64]) -> io::Result<bool> {
    let sid_a = owner_sid(a)?;
    let sid_b = owner_sid(b)?;
    // SAFETY: Both pointers are non-null SIDs extracted from live security descriptors
    // `a` and `b` that stay alive through the synchronous call.
    Ok(unsafe { EqualSid(sid_a, sid_b) } != 0)
}

pub(super) fn permissions(temp: &NamedTempFile, original: Option<&File>) -> io::Result<()> {
    let owner_copy = if let Some(source) = original {
        let (source_owner, _) = read_security(source, OWNER)?;
        let (temp_owner, _) = read_security(temp.as_file(), OWNER)?;
        (!same_owner(&source_owner, &temp_owner)?).then_some(source_owner)
    } else {
        None
    };
    let access = WRITE_DAC | GENERIC_READ | if owner_copy.is_some() { WRITE_OWNER } else { 0 };
    let handle = File::options()
        .access_mode(access)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(temp.path())?;
    if identity(&handle)? != identity(temp.as_file())? {
        return Err(io::Error::other("Temporary file was replaced"));
    }
    let apply = |flags, descriptor| {
        // SAFETY: Both callers supply a live Windows security descriptor
        // and the verified handle remains open through the synchronous call.
        if unsafe { SetKernelObjectSecurity(handle.as_raw_handle(), flags, descriptor) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    if let Some(mut owner_sd) = owner_copy {
        apply(OWNER, owner_sd.as_mut_ptr().cast())?;
        let (after_owner, _) = read_security(&handle, OWNER)?;
        if !same_owner(&owner_sd, &after_owner)? {
            return Err(io::Error::other("Cannot preserve file owner"));
        }
    }
    if let Some(source) = original {
        let (mut dacl, _) = read_security(source, DACL)?;
        let protected = dacl_protected(&dacl)?;
        let flag = if protected {
            PROTECTED_DACL
        } else {
            UNPROTECTED_DACL
        };
        apply(DACL | flag, dacl.as_mut_ptr().cast())?;
        let (after_dacl, _) = read_security(&handle, DACL)?;
        if dacl_protected(&after_dacl)? != protected {
            return Err(io::Error::other("Cannot preserve file DACL protection"));
        }
        Ok(())
    } else {
        let owner: Vec<_> = "D:P(A;;FA;;;OW)\0".encode_utf16().collect();
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: The input is NUL-terminated UTF-16, the out pointer is
        // writable, and the optional length pointer may be null.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                owner.as_ptr(),
                1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let result = apply(DACL | PROTECTED_DACL, descriptor);
        // SAFETY: The conversion allocated this descriptor with LocalAlloc.
        unsafe { LocalFree(descriptor) };
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_protected_and_unprotected_dacl_and_checks_owner() {
        let dir = tempfile::tempdir().unwrap();
        let protected_src = NamedTempFile::new_in(dir.path()).unwrap();
        // Apply a protected owner-only DACL via the backup path (`original == None`).
        permissions(&protected_src, None).unwrap();
        assert!(dacl_protected(&read_security(protected_src.as_file(), DACL).unwrap().0).unwrap());

        let protected_dst = NamedTempFile::new_in(dir.path()).unwrap();
        permissions(&protected_dst, Some(protected_src.as_file())).unwrap();
        assert!(dacl_protected(&read_security(protected_dst.as_file(), DACL).unwrap().0).unwrap());
        assert!(
            same_owner(
                &read_security(protected_src.as_file(), OWNER).unwrap().0,
                &read_security(protected_dst.as_file(), OWNER).unwrap().0,
            )
            .unwrap()
        );

        let unprotected_src = NamedTempFile::new_in(dir.path()).unwrap();
        let unprotected_dst = NamedTempFile::new_in(dir.path()).unwrap();
        // Pre-protect destination so preserving an unprotected source proves the flag is cleared.
        permissions(&unprotected_dst, None).unwrap();
        assert!(
            dacl_protected(&read_security(unprotected_dst.as_file(), DACL).unwrap().0).unwrap()
        );
        let src_protected =
            dacl_protected(&read_security(unprotected_src.as_file(), DACL).unwrap().0).unwrap();
        permissions(&unprotected_dst, Some(unprotected_src.as_file())).unwrap();
        assert_eq!(
            dacl_protected(&read_security(unprotected_dst.as_file(), DACL).unwrap().0).unwrap(),
            src_protected
        );

        let snap_before = snapshot(unprotected_src.as_file()).unwrap();
        assert!(
            snap_before
                .matches(&snapshot(unprotected_src.as_file()).unwrap())
                .unwrap()
        );
        set_dacl_protected(unprotected_src.path(), !src_protected).unwrap();
        let snap_after = snapshot(unprotected_src.as_file()).unwrap();
        assert_eq!(snap_after.protected, !src_protected);
        assert!(!snap_before.matches(&snap_after).unwrap());
    }
}
