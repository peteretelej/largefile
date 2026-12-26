use std::{
    fmt::Write,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encodify::{base64::STANDARD_NO_PAD, utf7::MAIL};
use encoding_rs::{
    Decoder, DecoderResult, Encoding, ISO_2022_JP, SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE,
    WINDOWS_874, WINDOWS_1252, WINDOWS_1254, X_USER_DEFINED,
};
use serde::{Deserialize, Serialize, Serializer};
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
pub const BOM_CONFLICT_PREFIX: &str = "Byte order mark conflicts with declared encoding";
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
        Ok(self
            .resolve_codecs(None)?
            .into_iter()
            .map(|resolved| resolved.codec)
            .collect())
    }

    pub fn resolve_codecs(
        &self,
        declared: Option<DeclaredEncoding>,
    ) -> Result<Vec<ResolvedCodec>, String> {
        Self::resolve_bytes(&self.sample, self.end, declared)
    }

    pub fn detect(bytes: &[u8], end: u64) -> Result<Vec<Codec>, String> {
        Ok(Self::resolve_bytes(bytes, end, None)?
            .into_iter()
            .map(|resolved| resolved.codec)
            .collect())
    }

    fn resolve_bytes(
        bytes: &[u8],
        end: u64,
        declared: Option<DeclaredEncoding>,
    ) -> Result<Vec<ResolvedCodec>, String> {
        if binary(bytes) {
            return Err(BINARY.into());
        }
        if let Some(declared) = declared {
            return match bom_signature(bytes) {
                Some((bom_enc, bom_codec)) if bom_enc == declared => Ok(vec![ResolvedCodec {
                    codec: bom_codec,
                    source: EncodingSource::Declared,
                }]),
                Some((bom_enc, _)) => Err(format!(
                    "{BOM_CONFLICT_PREFIX}: file has {} BOM, declared {}",
                    bom_enc.name(),
                    declared.name()
                )),
                None => Ok(vec![ResolvedCodec {
                    codec: declared.without_bom(),
                    source: EncodingSource::Declared,
                }]),
            };
        }
        if let Some((_, codec)) = bom_signature(bytes) {
            return Ok(vec![ResolvedCodec {
                codec,
                source: EncodingSource::Bom,
            }]);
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
                return Ok(vec![ResolvedCodec {
                    codec: Codec::Text(if side == 1 { UTF_16LE } else { UTF_16BE }, 0),
                    source: EncodingSource::Detected,
                }]);
            }
            return Err(AMBIGUOUS.into());
        }
        let mut choices = vec![ResolvedCodec {
            codec: Codec::Text(UTF_8, 0),
            source: EncodingSource::Detected,
        }];
        if bytes.iter().filter(|b| !b.is_ascii()).count() >= 8
            && std::str::from_utf8(bytes).is_err_and(|e| e.error_len().is_some())
        {
            let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
            detector.feed(bytes, bytes.len() as u64 == end);
            let encoding = detector.guess(None, Utf8Detection::Deny);
            if encoding != WINDOWS_1252 {
                choices.push(ResolvedCodec {
                    codec: Codec::Text(encoding, 0),
                    source: EncodingSource::Detected,
                });
            }
        }
        choices.push(ResolvedCodec {
            codec: Codec::Text(WINDOWS_1252, 0),
            source: EncodingSource::Inferred,
        });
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
            Codec::Utf32Le(_) | Codec::Utf32Be(_) | Codec::Utf7 => None,
        };
        let mut utf7 = Utf7 {
            started: start != 0,
            ..Utf7::default()
        };
        let mut pos = start;
        let mut raw = vec![0; BLOCK];
        let mut text = String::new();
        let mut pending_cr = false;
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
            if pending_cr {
                text.push('\r');
            }
            if let Some(decoder) = &mut decoder {
                decode(decoder, bytes, last, &mut text)?;
            } else if matches!(codec, Codec::Utf7) {
                utf7.feed(bytes, last, &mut text)?;
            } else {
                for word in bytes.chunks(4) {
                    let unit = word.try_into().map_err(|_| INVALID)?;
                    let cp = if matches!(codec, Codec::Utf32Le(_)) {
                        u32::from_le_bytes(unit)
                    } else {
                        u32::from_be_bytes(unit)
                    };
                    text.push(char::from_u32(cp).ok_or(INVALID)?);
                }
            }
            // Keep CRLF in one fragment without changing the raw edit view.
            pending_cr = !last && text.ends_with('\r');
            if pending_cr {
                text.pop();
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncodingSource {
    Declared,
    Bom,
    Detected,
    Inferred,
}

impl EncodingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Bom => "bom",
            Self::Detected => "detected",
            Self::Inferred => "inferred",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredEncoding {
    Text(&'static Encoding),
    Utf32Le,
    Utf32Be,
    Utf7,
}

impl Serialize for DeclaredEncoding {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl DeclaredEncoding {
    pub fn deserialize_option<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Self>, D::Error> {
        let label = String::deserialize(deserializer)?;
        Self::parse(&label)
            .map(Some)
            .map_err(serde::de::Error::custom)
    }

    pub fn parse(label: &str) -> Result<Self, String> {
        let invalid = || format!("Unsupported or invalid encoding {label:?}");
        if label.is_empty()
            || label
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(invalid());
        }
        let lower = label.to_ascii_lowercase();
        match lower.as_str() {
            "utf-32le" => return Ok(Self::Utf32Le),
            "utf-32be" => return Ok(Self::Utf32Be),
            "utf-7" => return Ok(Self::Utf7),
            "cp932" => return Ok(Self::Text(SHIFT_JIS)),
            _ => {}
        }
        let enc = Encoding::for_label_no_replacement(lower.as_bytes()).ok_or_else(invalid)?;
        if enc == X_USER_DEFINED {
            return Err(invalid());
        }
        let allowed = if enc == WINDOWS_1252 {
            matches!(lower.as_str(), "windows-1252" | "cp1252" | "x-cp1252")
        } else if enc == WINDOWS_1254 {
            matches!(lower.as_str(), "windows-1254" | "cp1254" | "x-cp1254")
        } else if enc == WINDOWS_874 {
            matches!(lower.as_str(), "windows-874" | "dos-874")
        } else if enc == UTF_16LE {
            lower == "utf-16le"
        } else if enc == UTF_16BE {
            lower == "utf-16be"
        } else {
            true
        };
        if !allowed {
            return Err(invalid());
        }
        Ok(Self::Text(enc))
    }

    pub fn is_iso_2022_jp(self) -> bool {
        matches!(self, Self::Text(enc) if enc == ISO_2022_JP)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Text(enc) => enc.name(),
            Self::Utf32Le => "UTF-32LE",
            Self::Utf32Be => "UTF-32BE",
            Self::Utf7 => "UTF-7",
        }
    }

    fn without_bom(self) -> Codec {
        match self {
            Self::Text(enc) => Codec::Text(enc, 0),
            Self::Utf32Le => Codec::Utf32Le(0),
            Self::Utf32Be => Codec::Utf32Be(0),
            Self::Utf7 => Codec::Utf7,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedCodec {
    pub codec: Codec,
    pub source: EncodingSource,
}

impl ResolvedCodec {
    pub fn append_provenance(self, status: &mut String) {
        if let Some(warning) = self.warning() {
            status.push_str(&format!(" encoding_warning={warning}"));
        }
        if self.source == EncodingSource::Declared {
            status.push_str(" encoding_source=declared");
        }
    }

    pub fn warning(self) -> Option<&'static str> {
        (self.source != EncodingSource::Declared && self.codec.ambiguous())
            .then_some("inferred-read-only")
    }
}

pub fn is_canonical_encoding(name: &str) -> bool {
    DeclaredEncoding::parse(name).is_ok_and(|encoding| encoding.name() == name)
}

pub fn valid_provenance(encoding: &str, source: EncodingSource, warning: Option<&str>) -> bool {
    if !is_canonical_encoding(encoding) {
        return false;
    }
    match source {
        EncodingSource::Declared => warning.is_none(),
        EncodingSource::Bom => {
            warning.is_none()
                && matches!(
                    encoding,
                    "UTF-8" | "UTF-16LE" | "UTF-16BE" | "UTF-32LE" | "UTF-32BE" | "UTF-7"
                )
        }
        EncodingSource::Detected => {
            if encoding == "UTF-8" {
                warning.is_none()
            } else {
                warning == Some("inferred-read-only")
                    && !matches!(
                        encoding,
                        "windows-1252" | "UTF-32LE" | "UTF-32BE" | "UTF-7" | "ISO-2022-JP"
                    )
            }
        }
        EncodingSource::Inferred => {
            encoding == "windows-1252" && warning == Some("inferred-read-only")
        }
    }
}

fn bom_signature(bytes: &[u8]) -> Option<(DeclaredEncoding, Codec)> {
    match bytes {
        [0xff, 0xfe, 0, 0, ..] => Some((DeclaredEncoding::Utf32Le, Codec::Utf32Le(4))),
        [0, 0, 0xfe, 0xff, ..] => Some((DeclaredEncoding::Utf32Be, Codec::Utf32Be(4))),
        [0xfe, 0xff, ..] => Some((DeclaredEncoding::Text(UTF_16BE), Codec::Text(UTF_16BE, 2))),
        [0xff, 0xfe, ..] => Some((DeclaredEncoding::Text(UTF_16LE), Codec::Text(UTF_16LE, 2))),
        [0xef, 0xbb, 0xbf, ..] => Some((DeclaredEncoding::Text(UTF_8), Codec::Text(UTF_8, 3))),
        [b'+', b'/', b'v', b'8' | b'9' | b'+' | b'/', ..] => {
            Some((DeclaredEncoding::Utf7, Codec::Utf7))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Text(&'static Encoding, usize),
    Utf32Le(usize),
    Utf32Be(usize),
    Utf7,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Self::Text(enc, _) => enc.name(),
            Self::Utf32Le(_) => "UTF-32LE",
            Self::Utf32Be(_) => "UTF-32BE",
            Self::Utf7 => "UTF-7",
        }
    }

    pub fn ambiguous(self) -> bool {
        matches!(self, Self::Text(enc, 0) if enc != UTF_8)
    }

    pub fn bom(self) -> usize {
        match self {
            Self::Text(_, bytes) => bytes,
            Self::Utf32Le(bytes) | Self::Utf32Be(bytes) => bytes,
            Self::Utf7 => 0,
        }
    }

    pub fn newline(self, ch: u8) -> Vec<u8> {
        match self {
            Self::Text(enc, _) if enc == UTF_16LE => vec![ch, 0],
            Self::Text(enc, _) if enc == UTF_16BE => vec![0, ch],
            Self::Text(_, _) | Self::Utf7 => vec![ch],
            Self::Utf32Le(_) => vec![ch, 0, 0, 0],
            Self::Utf32Be(_) => vec![0, 0, 0, ch],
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

    #[test]
    fn strict_label_parser_matrix() {
        let accepted = [
            ("utf-8", "UTF-8"),
            ("utf8", "UTF-8"),
            ("UTF-8", "UTF-8"),
            ("windows-1252", "windows-1252"),
            ("Windows-1252", "windows-1252"),
            ("cp1252", "windows-1252"),
            ("x-cp1252", "windows-1252"),
            ("shift_jis", "Shift_JIS"),
            ("Shift_JIS", "Shift_JIS"),
            ("shift-jis", "Shift_JIS"),
            ("sjis", "Shift_JIS"),
            ("cp932", "Shift_JIS"),
            ("CP932", "Shift_JIS"),
            ("ms932", "Shift_JIS"),
            ("windows-31j", "Shift_JIS"),
            ("x-sjis", "Shift_JIS"),
            ("ms_kanji", "Shift_JIS"),
            ("csshiftjis", "Shift_JIS"),
            ("utf-16le", "UTF-16LE"),
            ("UTF-16LE", "UTF-16LE"),
            ("utf-16be", "UTF-16BE"),
            ("UTF-16BE", "UTF-16BE"),
            ("utf-32le", "UTF-32LE"),
            ("UTF-32LE", "UTF-32LE"),
            ("utf-32be", "UTF-32BE"),
            ("UTF-32BE", "UTF-32BE"),
            ("utf-7", "UTF-7"),
            ("UTF-7", "UTF-7"),
            ("iso-8859-2", "ISO-8859-2"),
            ("euc-jp", "EUC-JP"),
            ("iso-2022-jp", "ISO-2022-JP"),
            ("windows-1254", "windows-1254"),
            ("cp1254", "windows-1254"),
            ("x-cp1254", "windows-1254"),
            ("windows-874", "windows-874"),
            ("dos-874", "windows-874"),
        ];
        for (label, expected) in accepted {
            let parsed = DeclaredEncoding::parse(label).unwrap_or_else(|e| {
                panic!("expected {label:?} to parse as {expected}, got error: {e}")
            });
            assert_eq!(parsed.name(), expected, "{label:?}");
            assert_eq!(
                serde_json::to_string(&parsed).unwrap(),
                serde_json::to_string(expected).unwrap(),
                "canonical serialization for {label:?}"
            );
        }
        assert_eq!(
            DeclaredEncoding::parse("cp932").unwrap(),
            DeclaredEncoding::parse("shift_jis").unwrap()
        );

        let rejected = [
            // Unknown, empty, whitespace, and control characters
            "",
            "not-an-encoding",
            "utf-32",
            " utf-8",
            "utf-8 ",
            "shift_jis\n",
            "\tutf-8",
            "utf-8\r",
            "utf-8\x00",
            "utf\x0b-8",
            // Deceptive WHATWG aliases remapped to windows-1252
            "ascii",
            "us-ascii",
            "ansi_x3.4-1968",
            "latin1",
            "l1",
            "iso-8859-1",
            "iso_8859-1",
            "iso88591",
            "iso8859-1",
            "cp819",
            "ibm819",
            "iso-ir-100",
            "csisolatin1",
            "iso_8859-1:1987",
            // Deceptive WHATWG aliases remapped to windows-1254
            "iso-8859-9",
            "latin5",
            "l5",
            "iso_8859-9",
            "iso88599",
            "iso8859-9",
            "csisolatin5",
            "iso-ir-148",
            "iso_8859-9:1989",
            // Deceptive WHATWG aliases remapped to windows-874
            "iso-8859-11",
            "iso885911",
            "iso8859-11",
            "tis-620",
            // Deceptive WHATWG aliases remapped to UTF-16LE / UTF-16BE
            "utf-16",
            "unicode",
            "ucs-2",
            "csunicode",
            "iso-10646-ucs-2",
            "unicodefeff",
            "unicodefffe",
            // Dummy replacement and private-use encodings
            "replacement",
            "hz-gb-2312",
            "iso-2022-cn",
            "iso-2022-cn-ext",
            "iso-2022-kr",
            "csiso2022kr",
            "x-user-defined",
        ];
        for label in rejected {
            let err = DeclaredEncoding::parse(label).unwrap_err();
            assert!(
                err.contains(&format!("{label:?}")),
                "rejection error for {label:?} should name the label: {err}"
            );
        }
    }

    #[test]
    fn declared_bom_binary_precedence_bomless_and_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let work = Work::for_test(&|| false);

        let stream_file = |path: &Path, codec: Codec| -> Result<String, String> {
            let mut source = Source::open(path, None)?;
            let mut out = String::new();
            source.stream(&work, codec, 0, |chunk| {
                out.push_str(chunk);
                Ok(true)
            })?;
            Ok(out)
        };

        let utf16 = |text: &str, le: bool, with_bom: bool| -> Vec<u8> {
            let mut bytes = Vec::new();
            if with_bom {
                bytes.extend_from_slice(if le { &[0xff, 0xfe] } else { &[0xfe, 0xff] });
            }
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&if le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            bytes
        };

        let utf32 = |text: &str, le: bool, with_bom: bool| -> Vec<u8> {
            let mut bytes = Vec::new();
            if with_bom {
                bytes.extend_from_slice(if le {
                    &[0xff, 0xfe, 0, 0]
                } else {
                    &[0, 0, 0xfe, 0xff]
                });
            }
            for ch in text.chars() {
                bytes.extend_from_slice(&if le {
                    (ch as u32).to_le_bytes()
                } else {
                    (ch as u32).to_be_bytes()
                });
            }
            bytes
        };

        // 1. Matching BOMs strip only the BOM under both Declared and Bom provenance.
        let bom_cases: &[(&str, &str, Vec<u8>, &str)] = &[
            (
                "utf8-bom.txt",
                "utf-8",
                [b"\xef\xbb\xbf".as_slice(), "hello 日\n".as_bytes()].concat(),
                "hello 日\n",
            ),
            (
                "utf16le-bom.txt",
                "utf-16le",
                utf16("hello 日\n", true, true),
                "hello 日\n",
            ),
            (
                "utf16be-bom.txt",
                "utf-16be",
                utf16("hello 日\n", false, true),
                "hello 日\n",
            ),
            (
                "utf32le-bom.txt",
                "utf-32le",
                utf32("hello 日\n", true, true),
                "hello 日\n",
            ),
            (
                "utf32be-bom.txt",
                "utf-32be",
                utf32("hello 日\n", false, true),
                "hello 日\n",
            ),
            (
                "utf7-bom.txt",
                "utf-7",
                b"+/v8-hello +ZeVnLIqe-\n".to_vec(),
                "hello 日本語\n",
            ),
        ];
        for (name, label, raw, expected_text) in bom_cases {
            let path = dir.path().join(name);
            fs::write(&path, raw).unwrap();
            let declared = DeclaredEncoding::parse(label).unwrap();
            let source = Source::open(&path, None).unwrap();

            let resolved_declared = source.resolve_codecs(Some(declared)).unwrap();
            assert_eq!(resolved_declared.len(), 1, "{name}");
            assert_eq!(resolved_declared[0].source, EncodingSource::Declared);
            assert_eq!(resolved_declared[0].warning(), None);
            assert_eq!(resolved_declared[0].codec.name(), declared.name());
            assert_eq!(
                stream_file(&path, resolved_declared[0].codec).unwrap(),
                *expected_text,
                "declared BOM decode for {name}"
            );

            let resolved_auto = source.resolve_codecs(None).unwrap();
            assert_eq!(resolved_auto.len(), 1, "{name}");
            assert_eq!(resolved_auto[0].source, EncodingSource::Bom);
            assert_eq!(resolved_auto[0].warning(), None);
            assert_eq!(resolved_auto[0].codec, resolved_declared[0].codec);
        }

        // 2. Conflicting BOMs fail with BOM_CONFLICT_PREFIX (including UTF-32LE vs UTF-16LE).
        let conflict_cases: &[(&[u8], &str, &str)] = &[
            (&utf32("A\n", true, true), "utf-16le", "UTF-32LE"),
            (b"\xef\xbb\xbfhello\n", "shift_jis", "UTF-8"),
            (&utf16("A\n", false, true), "utf-16le", "UTF-16BE"),
            (&utf32("A\n", false, true), "utf-32le", "UTF-32BE"),
            (b"+/v8-hello\n", "utf-8", "UTF-7"),
        ];
        for (raw, label, expected_bom) in conflict_cases {
            let declared = DeclaredEncoding::parse(label).unwrap();
            let err = Source::resolve_bytes(raw, raw.len() as u64, Some(declared)).unwrap_err();
            assert!(err.starts_with(BOM_CONFLICT_PREFIX), "{err}");
            assert!(err.contains(expected_bom), "{err}");
            assert!(err.contains(declared.name()), "{err}");
        }

        // 3. Binary magic signatures still fail with BINARY even when encoding is declared.
        let declared_cp1252 = DeclaredEncoding::parse("windows-1252").unwrap();
        let declared_utf8 = DeclaredEncoding::parse("utf-8").unwrap();
        for raw in [
            b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".as_slice(),
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".as_slice(),
        ] {
            assert_eq!(
                Source::resolve_bytes(raw, raw.len() as u64, Some(declared_cp1252))
                    .err()
                    .as_deref(),
                Some(BINARY)
            );
            assert_eq!(
                Source::resolve_bytes(raw, raw.len() as u64, Some(declared_utf8))
                    .err()
                    .as_deref(),
                Some(BINARY)
            );
        }

        // 4. BOM-less UTF-32LE / UTF-32BE preserve the first character (bom() == 0).
        for (name, label, le, text) in [
            ("utf32le-nobom.txt", "utf-32le", true, "A日\n"),
            ("utf32be-nobom.txt", "utf-32be", false, "B日\n"),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, utf32(text, le, false)).unwrap();
            let declared = DeclaredEncoding::parse(label).unwrap();
            let source = Source::open(&path, None).unwrap();
            let resolved = source.resolve_codecs(Some(declared)).unwrap();
            assert_eq!(resolved.len(), 1);
            assert_eq!(resolved[0].codec.bom(), 0);
            assert_eq!(resolved[0].source, EncodingSource::Declared);
            assert_eq!(resolved[0].warning(), None);
            assert_eq!(stream_file(&path, resolved[0].codec).unwrap(), text);
        }

        // 5. BOM-less UTF-16LE / UTF-16BE do not trigger AMBIGUOUS under declared mode.
        for (name, label, le) in [
            ("utf16le-nobom.txt", "utf-16le", true),
            ("utf16be-nobom.txt", "utf-16be", false),
        ] {
            let text = "日本語αβ\n";
            let raw = utf16(text, le, false);
            assert_eq!(
                Source::resolve_bytes(&raw, raw.len() as u64, None)
                    .err()
                    .as_deref(),
                Some(AMBIGUOUS),
                "precondition: non-ASCII UTF-16 without BOM hits AMBIGUOUS automatically"
            );
            let path = dir.path().join(name);
            fs::write(&path, &raw).unwrap();
            let declared = DeclaredEncoding::parse(label).unwrap();
            let source = Source::open(&path, None).unwrap();
            let resolved = source.resolve_codecs(Some(declared)).unwrap();
            assert_eq!(resolved.len(), 1);
            assert_eq!(resolved[0].codec.bom(), 0);
            assert_eq!(resolved[0].source, EncodingSource::Declared);
            assert_eq!(resolved[0].warning(), None);
            assert_eq!(stream_file(&path, resolved[0].codec).unwrap(), text);
        }

        // 6. BOM-less UTF-7 decodes cleanly without stripping non-BOM content.
        let utf7_path = dir.path().join("utf7-nobom.txt");
        fs::write(&utf7_path, b"hello +ZeVnLIqe-\n").unwrap();
        let utf7_declared = DeclaredEncoding::parse("utf-7").unwrap();
        let utf7_source = Source::open(&utf7_path, None).unwrap();
        let utf7_resolved = utf7_source.resolve_codecs(Some(utf7_declared)).unwrap();
        assert_eq!(utf7_resolved.len(), 1);
        assert_eq!(utf7_resolved[0].codec, Codec::Utf7);
        assert_eq!(utf7_resolved[0].source, EncodingSource::Declared);
        assert_eq!(utf7_resolved[0].warning(), None);
        assert_eq!(
            stream_file(&utf7_path, utf7_resolved[0].codec).unwrap(),
            "hello 日本語\n"
        );

        // 7. Strict non-fallback decoding rejects invalid bytes with INVALID (no U+FFFD).
        let invalid_cases: &[(&str, &str, &[u8])] = &[
            ("bad-sjis.txt", "shift_jis", b"\x81\x20\n"),
            ("bad-utf8.txt", "utf-8", b"\x93\xfa\x96\x7b\x8c\xea\n"),
            ("trunc-utf32le.txt", "utf-32le", &[b'A', 0, 0, 0, b'B']),
            ("surrogate-utf32be.txt", "utf-32be", &[0, 0, 0xd8, 0]),
        ];
        for (name, label, raw) in invalid_cases {
            let path = dir.path().join(name);
            fs::write(&path, raw).unwrap();
            let declared = DeclaredEncoding::parse(label).unwrap();
            let source = Source::open(&path, None).unwrap();
            let resolved = source.resolve_codecs(Some(declared)).unwrap();
            assert_eq!(resolved.len(), 1, "declared mode must not fall back");
            assert_eq!(
                stream_file(&path, resolved[0].codec).err().as_deref(),
                Some(INVALID),
                "{name}"
            );
        }

        // 8. Automatic resolution provenance and warning classification.
        let utf8_auto = Source::resolve_bytes(b"plain utf-8\n", 12, None).unwrap();
        assert_eq!(
            utf8_auto[0],
            ResolvedCodec {
                codec: Codec::Text(UTF_8, 0),
                source: EncodingSource::Detected,
            }
        );
        assert_eq!(utf8_auto[0].warning(), None);

        // chardetng non-windows-1252 guess (>= 8 non-ASCII Shift-JIS bytes)
        let sjis_long = b"\x93\xfa\x96\x7b\x8c\xea\x82\xcc\x83\x65\x83\x58\x83\x67\n";
        let sjis_auto = Source::resolve_bytes(sjis_long, sjis_long.len() as u64, None).unwrap();
        assert_eq!(sjis_auto.len(), 3);
        assert_eq!(sjis_auto[0].codec, Codec::Text(UTF_8, 0));
        assert_eq!(sjis_auto[0].source, EncodingSource::Detected);
        assert_eq!(sjis_auto[0].warning(), None);
        assert_eq!(sjis_auto[1].codec, Codec::Text(SHIFT_JIS, 0));
        assert_eq!(sjis_auto[1].source, EncodingSource::Detected);
        assert_eq!(sjis_auto[1].warning(), Some("inferred-read-only"));
        assert_eq!(sjis_auto[2].codec, Codec::Text(WINDOWS_1252, 0));
        assert_eq!(sjis_auto[2].source, EncodingSource::Inferred);
        assert_eq!(sjis_auto[2].warning(), Some("inferred-read-only"));

        // BOM-less UTF-16LE / UTF-16BE NUL cadence
        for (le, enc) in [(true, UTF_16LE), (false, UTF_16BE)] {
            let raw = utf16("hello world\n", le, false);
            let auto = Source::resolve_bytes(&raw, raw.len() as u64, None).unwrap();
            assert_eq!(
                auto,
                vec![ResolvedCodec {
                    codec: Codec::Text(enc, 0),
                    source: EncodingSource::Detected,
                }]
            );
            assert_eq!(auto[0].warning(), Some("inferred-read-only"));
        }

        // Short 7-byte Shift-JIS skips chardetng (< 8 non-ASCII bytes) and falls back to Inferred windows-1252
        let sjis_short = b"\x93\xfa\x96\x7b\x8c\xea\n";
        let short_auto = Source::resolve_bytes(sjis_short, sjis_short.len() as u64, None).unwrap();
        assert_eq!(
            short_auto,
            vec![
                ResolvedCodec {
                    codec: Codec::Text(UTF_8, 0),
                    source: EncodingSource::Detected,
                },
                ResolvedCodec {
                    codec: Codec::Text(WINDOWS_1252, 0),
                    source: EncodingSource::Inferred,
                },
            ]
        );
        assert_eq!(short_auto[1].warning(), Some("inferred-read-only"));

        // EncodingSource string and serde representation
        for (source, expected) in [
            (EncodingSource::Declared, "declared"),
            (EncodingSource::Bom, "bom"),
            (EncodingSource::Detected, "detected"),
            (EncodingSource::Inferred, "inferred"),
        ] {
            assert_eq!(source.as_str(), expected);
            let encoded = serde_json::to_string(&source).unwrap();
            assert_eq!(encoded, format!("{expected:?}"));
            let decoded: EncodingSource = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, source);
        }
    }
}
