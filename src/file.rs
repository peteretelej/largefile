use std::{
    fmt::Write,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encodify::{base64::STANDARD_NO_PAD, utf7::MAIL};
use encoding_rs::{Decoder, DecoderResult, Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
use sha2::{Digest, Sha256};

use crate::server::Work;

#[cfg(not(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(
        target_os = "macos",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
)))]
compile_error!("largefile supports only x86_64/aarch64 Windows, Linux, and macOS targets");

pub const BLOCK: usize = 32 * 1024;
pub const CHANGED: &str = "File changed during read. Restart without continuation";
pub const INVALID: &str = "Invalid or incomplete encoded text. Check the file encoding";
pub const BINARY: &str = "Binary signature detected. Choose a text file";
pub const AMBIGUOUS: &str = "Binary or ambiguous NUL data. Check the text encoding";
pub const DENIED: &str = "Permission denied. Check file permissions or locks";
pub const MISSING: &str = "File not found. Check the path";

pub fn absolute(path: &Path) -> Result<PathBuf, String> {
    if let Ok(suffix) = path.strip_prefix("~") {
        return Ok(std::env::home_dir()
            .filter(|home| home.is_absolute())
            .ok_or("Cannot resolve home. Supply an absolute path")?
            .join(suffix));
    }
    if !path.is_absolute() {
        return Err("Supply an absolute path to a regular file".into());
    }
    Ok(path.to_owned())
}

#[cfg(windows)]
pub fn identity(file: &File) -> io::Result<[u64; 3]> {
    use std::{ffi::c_void, os::windows::io::AsRawHandle};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut c_void,
            class: i32,
            data: *mut c_void,
            size: u32,
        ) -> i32;
    }
    const FILE_ID_INFO: i32 = 18;
    let mut id = [0u64; 3];
    // SAFETY: The handle stays open and FILE_ID_INFO fills a volume serial
    // (u64) followed by the 128-bit file ID in this aligned buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_ID_INFO,
            id.as_mut_ptr().cast(),
            size_of_val(&id) as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(id)
    }
}

#[cfg(unix)]
pub fn identity(file: &File) -> io::Result<[u64; 3]> {
    use std::os::unix::fs::MetadataExt;
    let info = file.metadata()?;
    Ok([info.dev(), info.ino(), 0])
}

pub fn regular(path: &Path, follow: bool) -> io::Result<File> {
    open_regular(path, follow, false)
}

pub fn open_regular(path: &Path, follow: bool, writable: bool) -> io::Result<File> {
    open_with(path, follow, File::options().read(true).write(writable))
}

pub fn inspect_regular(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A data read can conflict with an exclusive handle even when metadata is available.
        open_with(path, false, File::options().access_mode(0))
    }
    #[cfg(unix)]
    regular(path, false)
}

fn open_with(path: &Path, follow: bool, options: &mut fs::OpenOptions) -> io::Result<File> {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && matches!(
            prefix.kind(),
            std::path::Prefix::DeviceNS(_) | std::path::Prefix::Verbatim(_)
        )
    {
        return Err(io::Error::other(
            "Choose a regular file on a drive or UNC share",
        ));
    }
    let metadata = if follow {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    if !metadata.is_file() {
        return Err(io::Error::other("Choose a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Do not block if a FIFO replaces the checked file before open.
        const O_NONBLOCK: i32 = if cfg!(target_os = "linux") { 0x800 } else { 4 };
        const O_NOFOLLOW: i32 = if cfg!(target_os = "macos") {
            0x100
        } else if cfg!(target_arch = "aarch64") {
            0x8000
        } else {
            0x20000
        };
        options.custom_flags(O_NONBLOCK | if follow { 0 } else { O_NOFOLLOW });
    }
    #[cfg(windows)]
    if !follow {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Choose a regular file"));
    }
    Ok(file)
}

#[test]
fn verification_rejects_a_link_back_to_the_discovered_file() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let path = base.join("entry");
    let moved = base.join("moved");
    fs::write(&path, "sample").unwrap();
    let source = Source::discovered(&path).unwrap();
    fs::rename(&path, &moved).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&moved, &path).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&moved, &path).unwrap();
    assert_eq!(source.verify(false), Err(CHANGED.into()));
    Source::open(&path, None).unwrap().verify(false).unwrap();
}

pub struct Source {
    path: PathBuf,
    follow: bool,
    pub file: File,
    pub id: [u64; 3],
    size: u64,
    modified: SystemTime,
    pub end: u64,
    pub sample: Vec<u8>,
}

pub fn access(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::PermissionDenied
        || cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
    {
        return DENIED.into();
    }
    if error.kind() == io::ErrorKind::NotFound {
        return MISSING.into();
    }
    format!("Cannot read file. Check the path and permissions. {error}")
}

impl Source {
    pub fn open(path: &Path, observed_end: Option<u64>) -> Result<Self, String> {
        Self::load(absolute(path)?, true, observed_end)
    }
    pub fn discovered(path: &Path) -> Result<Self, String> {
        if fs::canonicalize(path).map_err(access)? != path {
            return Err(CHANGED.into());
        }
        Self::load(path.to_owned(), false, None)
    }
    fn load(path: PathBuf, follow: bool, observed_end: Option<u64>) -> Result<Self, String> {
        let mut file = regular(&path, follow).map_err(access)?;
        let id = identity(&file).map_err(access)?;
        let info = file.metadata().map_err(access)?;
        let size = info.len();
        // Some virtual files report zero bytes even when reads return data.
        if size == 0 && file.read(&mut [0]).map_err(access)? != 0 {
            return Err(
                "File size does not match its contents. Choose a stable regular file".into(),
            );
        }
        let end = observed_end.unwrap_or(size);
        if end > size {
            return Err(CHANGED.into());
        }
        let mut source = Self {
            file,
            path,
            follow,
            id,
            size,
            modified: info.modified().map_err(access)?,
            end,
            sample: vec![],
        };
        let mut sample = vec![0; end.min(8192) as usize];
        source.read_at(0, &mut sample)?;
        source.sample = sample;
        Ok(source)
    }

    pub fn verify(&self, growing: bool) -> Result<(), String> {
        let mut current = regular(&self.path, self.follow).map_err(|_| CHANGED)?;
        if identity(&current).map_err(access)? != self.id {
            return Err(CHANGED.into());
        }
        let info = current.metadata().map_err(access)?;
        let mut sample = vec![0; self.sample.len()];
        current.read_exact(&mut sample).map_err(|_| CHANGED)?;
        if sample != self.sample
            || !(growing && info.len() > self.size
                || info.len() == self.size && info.modified().map_err(access)? == self.modified)
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    pub fn read_at(&mut self, start: u64, buf: &mut [u8]) -> Result<(), String> {
        if buf.len() as u64 > self.end.saturating_sub(start) {
            return Err(CHANGED.into());
        }
        self.file.seek(SeekFrom::Start(start)).map_err(access)?;
        self.file.read_exact(buf).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                CHANGED.into()
            } else {
                access(e)
            }
        })
    }

    pub fn codecs(&self) -> Result<Vec<Codec>, String> {
        Self::detect(&self.sample, self.end)
    }

    pub fn detect(bytes: &[u8], end: u64) -> Result<Vec<Codec>, String> {
        if binary(bytes) {
            return Err(BINARY.into());
        }
        let signature = match bytes {
            [0xff, 0xfe, 0, 0, ..] => Some(Codec::Utf32Le),
            [0, 0, 0xfe, 0xff, ..] => Some(Codec::Utf32Be),
            [0xfe, 0xff, ..] => Some(Codec::Text(UTF_16BE, 2)),
            [0xff, 0xfe, ..] => Some(Codec::Text(UTF_16LE, 2)),
            [0xef, 0xbb, 0xbf, ..] => Some(Codec::Text(UTF_8, 3)),
            [b'+', b'/', b'v', b'8' | b'9' | b'+' | b'/', ..] => Some(Codec::Utf7),
            _ => None,
        };
        if let Some(codec) = signature {
            return Ok(vec![codec]);
        }
        if bytes.contains(&0) {
            let mut zeros = [0, 0];
            for pair in bytes.as_chunks::<2>().0 {
                for side in 0..=1 {
                    let ch = pair[1 - side];
                    if pair[side] == 0 && (ch.is_ascii_graphic() || ch.is_ascii_whitespace()) {
                        zeros[side] += 1;
                    }
                }
            }
            let side = usize::from(zeros[1] > zeros[0]);
            if zeros[side] > zeros[1 - side] * 2 && zeros[side] * 8 >= bytes.len() {
                return Ok(vec![Codec::Text(
                    if side == 1 { UTF_16LE } else { UTF_16BE },
                    0,
                )]);
            }
            return Err(AMBIGUOUS.into());
        }
        let mut choices = vec![Codec::Text(UTF_8, 0)];
        if bytes.iter().filter(|b| !b.is_ascii()).count() >= 8
            && std::str::from_utf8(bytes).is_err_and(|e| e.error_len().is_some())
        {
            let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
            detector.feed(bytes, bytes.len() as u64 == end);
            let encoding = detector.guess(None, Utf8Detection::Deny);
            if encoding != WINDOWS_1252 {
                choices.push(Codec::Text(encoding, 0));
            }
        }
        choices.push(Codec::Text(WINDOWS_1252, 0));
        Ok(choices)
    }

    pub fn fingerprint(&mut self, work: &Work<'_>, start: u64, until: u64) -> Result<Scan, String> {
        if until < start || until > self.end {
            return Err(CHANGED.into());
        }
        let mut pos = start;
        let mut hash = Sha256::new();
        let mut raw = vec![0; BLOCK];
        while pos < until {
            work.check()?;
            let buf = &mut raw[..(until - pos).min(BLOCK as u64) as usize];
            self.read_at(pos, buf)?;
            hash.update(&*buf);
            pos += buf.len() as u64;
        }
        Ok(Scan::new(hash, until))
    }

    // Feed decoded chunks without folding newlines. Discard the consumer's
    // partial state on a codec failure before retrying a different decoder.
    pub fn stream(
        &mut self,
        work: &Work<'_>,
        codec: Codec,
        start: u64,
        mut visit: impl FnMut(&str) -> Result<bool, String>,
    ) -> Result<Scan, String> {
        let mut decoder = match codec {
            Codec::Text(encoding, _) => Some(encoding.new_decoder_without_bom_handling()),
            _ => None,
        };
        let mut utf7 = Utf7 {
            started: start != 0,
            ..Utf7::default()
        };
        let mut pos = start;
        let mut raw = vec![0; BLOCK];
        let mut text = String::new();
        let mut hash = Sha256::new();
        while pos < self.end {
            work.check()?;
            let buf = &mut raw[..(self.end - pos).min(BLOCK as u64) as usize];
            self.read_at(pos, buf)?;
            if pos == 0 && !buf.starts_with(&self.sample) {
                return Err(CHANGED.into());
            }
            hash.update(&*buf);
            let skip = if pos == 0 { codec.bom() } else { 0 };
            let bytes = &buf[skip..];
            pos += buf.len() as u64;
            let last = pos == self.end;
            text.clear();
            if let Some(decoder) = &mut decoder {
                decode(decoder, bytes, last, &mut text)?;
            } else if matches!(codec, Codec::Utf7) {
                utf7.feed(bytes, last, &mut text)?;
            } else {
                for word in bytes.chunks(4) {
                    let unit = word.try_into().map_err(|_| INVALID)?;
                    let cp = if matches!(codec, Codec::Utf32Le) {
                        u32::from_le_bytes(unit)
                    } else {
                        u32::from_be_bytes(unit)
                    };
                    text.push(char::from_u32(cp).ok_or(INVALID)?);
                }
            }
            if !visit(&text)? {
                break;
            }
        }
        Ok(Scan::new(hash, pos))
    }
}

impl Scan {
    fn new(hash: Sha256, until: u64) -> Self {
        let mut digest = String::with_capacity(64);
        for b in hash.finalize() {
            let _ = write!(digest, "{b:02x}");
        }
        Scan {
            hash: digest,
            until,
        }
    }
}

#[derive(PartialEq)]
pub struct Scan {
    pub hash: String,
    pub until: u64,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Codec {
    Text(&'static Encoding, usize),
    Utf32Le,
    Utf32Be,
    Utf7,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Self::Text(enc, _) => enc.name(),
            Self::Utf32Le => "UTF-32LE",
            Self::Utf32Be => "UTF-32BE",
            Self::Utf7 => "UTF-7",
        }
    }

    pub fn ambiguous(self) -> bool {
        matches!(self, Self::Text(enc, 0) if enc != UTF_8)
    }

    pub fn bom(self) -> usize {
        match self {
            Self::Text(_, bytes) => bytes,
            Self::Utf32Le | Self::Utf32Be => 4,
            Self::Utf7 => 0,
        }
    }

    pub fn newline(self, ch: u8) -> Vec<u8> {
        match self {
            Self::Text(enc, _) if enc == UTF_16LE => vec![ch, 0],
            Self::Text(enc, _) if enc == UTF_16BE => vec![0, ch],
            Self::Utf32Le => vec![ch, 0, 0, 0],
            Self::Utf32Be => vec![0, 0, 0, ch],
            _ => vec![ch],
        }
    }
}

fn decode(
    decoder: &mut Decoder,
    bytes: &[u8],
    last: bool,
    text: &mut String,
) -> Result<(), String> {
    text.reserve(
        decoder
            .max_utf8_buffer_length_without_replacement(bytes.len())
            .ok_or(INVALID)?,
    );
    match decoder.decode_to_string_without_replacement(bytes, text, last) {
        (DecoderResult::InputEmpty, _) => Ok(()),
        _ => Err(INVALID.into()),
    }
}

#[derive(Default)]
struct Utf7 {
    carry: Vec<u8>,
    shifted: Option<Decoder>,
    started: bool,
}

fn symbol(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')
}

impl Utf7 {
    fn feed(&mut self, bytes: &[u8], last: bool, text: &mut String) -> Result<(), String> {
        self.carry.extend_from_slice(bytes);
        let mut input = self.carry.as_slice();
        if let Some(decoder) = &mut self.shifted {
            let end = input.iter().position(|b| !symbol(b));
            let done = last || end.is_some();
            let count = end.unwrap_or(if done {
                input.len()
            } else {
                input.len() / 8 * 8
            });
            let units = STANDARD_NO_PAD
                .decode(&input[..count])
                .map_err(|_| INVALID)?;
            decode(decoder, &units, done, text)?;
            input = &input[count..];
            if done {
                self.shifted = None;
                input = input.strip_prefix(b"-").unwrap_or(input);
            }
        }
        if self.shifted.is_none() {
            // MAIL accepts complete input. Keep only a possible unfinished
            // shift after the last separator, including its leading '+'.
            let split = if last {
                input.len()
            } else {
                let base = input.iter().rposition(|b| !symbol(b)).map_or(0, |i| i + 1);
                input[base..]
                    .iter()
                    .position(|b| *b == b'+')
                    .map_or(input.len(), |i| base + i)
            };
            MAIL.decode_append(&input[..split], text)
                .map_err(|_| INVALID)?;
            input = &input[split..];
            if input.len() > 8 {
                // Eight symbols carry three UTF-16 units. A surrogate pair
                // may cross every such boundary, so keep the decoder alive.
                let count = (input.len() - 1) / 8 * 8;
                let units = STANDARD_NO_PAD
                    .decode(&input[1..=count])
                    .map_err(|_| INVALID)?;
                let mut decoder = UTF_16BE.new_decoder_without_bom_handling();
                decode(&mut decoder, &units, false, text)?;
                self.shifted = Some(decoder);
                input = &input[count + 1..];
            }
        }
        self.carry.drain(..self.carry.len() - input.len());
        if !self.started && !text.is_empty() {
            if text.starts_with('\u{feff}') {
                text.remove(0);
            }
            self.started = true;
        }
        Ok(())
    }
}

fn binary(bytes: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"GIF87a",
        b"GIF89a",
        b"\x7fELF",
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"PK\x03\x04",
        b"PK\x05\x06",
        b"\x1f\x8b",
        b"\xfd7zXZ\0",
        b"Rar!\x1a\x07",
        b"7z\xbc\xaf\x27\x1c",
        b"%PDF",
        b"\xd0\xcf\x11\xe0",
        b"SQLite format 3",
        b"\xff\xfb",
        b"\xff\xfa",
        b"OggS",
        b"fLaC",
    ];
    MAGIC.iter().any(|sig| bytes.starts_with(sig))
        || bytes.starts_with(b"BM") && bytes.len() >= 14 && bytes[6..10] == [0; 4]
        || bytes.starts_with(b"MZ") && bytes.contains(&0)
        || bytes.starts_with(b"RIFF")
            && matches!(
                bytes.get(8..12),
                Some(b"WEBP" | b"WAVE" | b"AVI " | b"ACON" | b"RMID")
            )
        || matches!(bytes, [b'B', b'Z', b'h', b'1'..=b'9', ..])
            && matches!(bytes.get(4..10), Some(b"1AY&SY" | b"\x17rE8P\x90"))
        || bytes.starts_with(b"ID3")
            && bytes.len() >= 10
            && bytes[3] < 255
            && bytes[4] < 255
            && bytes[5] & 15 == 0
            && bytes[6..10].is_ascii()
            && bytes[..10].iter().any(|&b| b < 9 || (14..32).contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        navigation::{self, Output},
    };
    use serde_json::json;

    #[test]
    fn absolute_path_tilde_resolution_and_binary_signature_detection() {
        let dir = tempfile::tempdir().unwrap();
        let exact = dir.path().join("sample.txt");
        assert_eq!(absolute(&exact).unwrap(), exact);

        for rel in ["file.txt", "./file.txt", "sub/file.txt", "~other/file.txt"] {
            assert_eq!(
                absolute(Path::new(rel)),
                Err("Supply an absolute path to a regular file".into()),
                "{rel}"
            );
        }

        if let Some(home) = std::env::home_dir().filter(|h| h.is_absolute()) {
            assert_eq!(
                absolute(Path::new("~/notes/todo.txt")).unwrap(),
                home.join("notes/todo.txt")
            );
            assert_eq!(absolute(Path::new("~")).unwrap(), home);
        } else {
            assert_eq!(
                absolute(Path::new("~/notes/todo.txt")),
                Err("Cannot resolve home. Supply an absolute path".into())
            );
        }

        let signatures: &[(&str, &[u8])] = &[
            ("png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"),
            ("zip", b"PK\x03\x04\x14\x00\x00\x00"),
            ("zip_empty", b"PK\x05\x06\x00\x00"),
            ("pdf", b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n"),
            ("elf", b"\x7fELF\x02\x01\x01\x00"),
            ("sqlite", b"SQLite format 3\x00"),
            ("bmp", b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00"),
            ("pe", b"MZ\x90\x00\x03\x00\x00\x00"),
            ("webp", b"RIFF\x24\x00\x00\x00WEBP\x00\x00\x00\x00"),
            ("wave", b"RIFF\x24\x00\x00\x00WAVE\x00\x00\x00\x00"),
            ("bzip2", b"BZh91AY&SY\x01\x02\x03\x04"),
            ("bzip2_empty", b"BZh9\x17rE8P\x90\x00\x00\x00\x00"),
            ("id3", b"ID3\x04\x00\x00\x00\x00\x00\x10\x00\x00"),
        ];
        for &(name, raw) in signatures {
            assert_eq!(
                Source::detect(raw, raw.len() as u64).err().as_deref(),
                Some(BINARY),
                "{name}"
            );
        }

        for text in [
            "BM25 scoring notes\n",
            "BM_long_ascii_line_without_reserved_zeroes\n",
            "MZ_HEADER = 1\n",
            "ID3,name,value\n",
            "RIFF_NOTES = 'guitar'\n",
            "BZh_header = True\n",
            "BZh9_notes = True\n",
        ] {
            let codecs = Source::detect(text.as_bytes(), text.len() as u64).unwrap();
            assert!(codecs[0] == Codec::Text(UTF_8, 0), "{text:?}");
        }

        let nul_blob = b"\x01\x02\x00\x00\x03\x04\xfe\x00\x10\x20";
        assert_eq!(
            Source::detect(nul_blob, nul_blob.len() as u64)
                .err()
                .as_deref(),
            Some(AMBIGUOUS)
        );

        let config = Config::from_env();
        let work = Work::for_test(&|| false);
        for (filename, payload, expected_hint) in [
            ("blob.xyz", nul_blob.as_slice(), "binary_hint=ambiguous_nul"),
            (
                "doc.pdf",
                b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".as_slice(),
                "binary_hint=signature",
            ),
        ] {
            let path = dir.path().join(filename);
            fs::write(&path, payload).unwrap();
            let overview = serde_json::from_value(json!({
                "absolute_file_path": path,
            }))
            .unwrap();
            let out =
                navigation::run(&navigation::Query::Overview(overview), &work, &config).unwrap();
            let Output::Binary(status) = out else {
                panic!("expected binary overview for {filename}");
            };
            assert!(status.contains("is_binary=true"), "{status}");
            assert!(status.contains(expected_hint), "{status}");
        }
    }
}
