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
    fn GetKernelObjectSecurity(
        handle: *mut c_void,
        info: u32,
        out: *mut c_void,
        size: u32,
        needed: *mut u32,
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

pub(super) fn permissions(temp: &NamedTempFile, original: Option<&File>) -> io::Result<()> {
    const WRITE_DAC: u32 = 0x40000;
    const GENERIC_READ: u32 = 0x80000000;
    const OPEN_REPARSE_POINT: u32 = 0x00200000;
    const DACL: u32 = 4;
    const PROTECTED_DACL: u32 = 0x80000000;
    let handle = File::options()
        .access_mode(WRITE_DAC | GENERIC_READ)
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
    if let Some(source) = original {
        let mut needed = 0;
        let mut bytes = vec![0u64; 16384];
        // SAFETY: Windows receives a valid handle, an aligned descriptor
        // buffer with its exact capacity in bytes, and a writable length.
        if unsafe {
            GetKernelObjectSecurity(
                source.as_raw_handle(),
                DACL,
                bytes.as_mut_ptr().cast(),
                (bytes.len() * 8) as u32,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        apply(DACL, bytes.as_mut_ptr().cast())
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
