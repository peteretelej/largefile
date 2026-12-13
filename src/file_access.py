import functools
import glob
import hashlib
import io
import logging
import mmap
import os
import shutil
import tempfile
import time
from collections.abc import Callable
from datetime import datetime
from pathlib import Path
from types import ModuleType
from typing import IO, Any, TypeVar

from .config import config
from .data_models import BackupInfo
from .exceptions import FileAccessError

logger = logging.getLogger(__name__)

# UTF-7 streams begin with this BOM-like sequence; never guess utf-7 without it
_UTF7_BOM = b"+/v8"

# Encoding candidates are (encoding, errors) pairs tried in order
_EncodingCandidate = tuple[str, str]

# Detection samples at most this many leading bytes of the snapshot
_DETECT_SAMPLE_BYTES = 65536


@functools.lru_cache(maxsize=1)
def _get_chardet() -> ModuleType:
    """Import chardet lazily; it is only needed when UTF-8 decoding fails."""
    import chardet

    return chardet


def _read_bytes_sample(file_path: str, size: int = 65536) -> bytes:
    try:
        with open(file_path, "rb") as f:
            return f.read(size)
    except OSError:
        return b""


def _looks_like_utf7(sample: bytes) -> bool:
    return sample.startswith(_UTF7_BOM)


def _decoding_candidates(data: bytes) -> list[_EncodingCandidate]:
    """Build the ordered (encoding, errors) candidates for decoding bytes.

    UTF-8 first (chardet mis-classifies plain UTF-8/ASCII as utf-7 and other
    codecs), chardet's guess only when strict UTF-8 fails, then a cp1252
    retry, then utf-8 with replacement characters as a last resort.

    Candidates derive from the same byte snapshot the caller decodes, so a
    file changed between reads can never be decoded with stale detection.
    """
    sample = data[:_DETECT_SAMPLE_BYTES]
    is_utf7 = _looks_like_utf7(sample)
    utf8_primary = "utf-8-sig" if sample.startswith(b"\xef\xbb\xbf") else "utf-8"

    if not is_utf7:
        try:
            sample.decode(utf8_primary)
            # Clean sample, but the full file may still hide an invalid byte
            # late in the stream; keep the cheap fallbacks behind the fast
            # path so decoding falls through instead of failing outright
            return [
                (utf8_primary, "strict"),
                ("cp1252", "strict"),
                ("utf-8", "replace"),
            ]
        except UnicodeDecodeError:
            pass

    candidates: list[_EncodingCandidate] = [("utf-8-sig", "strict")]

    if is_utf7:
        # A UTF-7 stream starts with +/v8; decode it as utf-7 ahead of UTF-8
        candidates.insert(0, ("utf-7", "strict"))
    else:
        detected = _chardet_encoding(sample)
        if (
            detected
            and detected.lower() not in ("utf-8", "utf-8-sig", "ascii")
            and detected.lower() != "utf-7"  # only with a BOM, handled above
        ):
            candidates.append((detected, "strict"))

    candidates.append(("cp1252", "strict"))
    candidates.append(("utf-8", "replace"))
    return candidates


def _chardet_encoding(sample: bytes) -> str | None:
    if not sample:
        return None
    result = _get_chardet().detect(sample)
    encoding = result.get("encoding") if result else None
    if not isinstance(encoding, str) or not encoding:
        return None
    if result and result.get("confidence", 0) < 0.7:
        return None
    return encoding


def normalize_path(file_path: str) -> str:
    """Convert to absolute canonical path with home directory expansion.

    Relative paths are rejected loudly: they would otherwise silently
    resolve against the server process CWD, a classic agent first-call
    failure. Runs after expanduser so valid ~/... forms stay valid.
    """
    expanded = os.path.expanduser(file_path)
    if not os.path.isabs(expanded):
        raise FileAccessError(
            f"path '{file_path}' is not absolute - pass an absolute path "
            f"(find files with list_directory)"
        )
    return os.path.abspath(expanded)


# Byte Order Marks for text encodings that may contain null bytes
# Check longer BOMs first (UTF-32 before UTF-16 due to prefix overlap)
_TEXT_ENCODING_BOMS: dict[bytes, str] = {
    b"\xff\xfe\x00\x00": "utf-32-le",
    b"\x00\x00\xfe\xff": "utf-32-be",
    b"\xff\xfe": "utf-16-le",
    b"\xfe\xff": "utf-16-be",
    b"\xef\xbb\xbf": "utf-8-sig",
}

# Unambiguous binary file signatures (magic bytes). Short printable-ASCII
# prefixes (BM, MZ, RIFF, BZh, ID3) are validated with header checks in
# _match_binary_signature so plain text starting with those letters is not
# misclassified as binary.
_BINARY_SIGNATURES: dict[bytes, str] = {
    # Images
    b"\x89PNG\r\n\x1a\n": "image",
    b"\xff\xd8\xff": "image",  # JPEG
    b"GIF87a": "image",
    b"GIF89a": "image",
    # Executables
    b"\x7fELF": "executable",  # Linux/Unix
    b"\xfe\xed\xfa\xce": "executable",  # Mach-O 32-bit
    b"\xfe\xed\xfa\xcf": "executable",  # Mach-O 64-bit
    b"\xcf\xfa\xed\xfe": "executable",  # Mach-O 64-bit (reversed)
    b"\xca\xfe\xba\xbe": "executable",  # Mach-O universal
    # Archives
    b"PK\x03\x04": "compressed",  # ZIP
    b"PK\x05\x06": "compressed",  # ZIP (empty)
    b"\x1f\x8b": "compressed",  # gzip
    b"\xfd7zXZ\x00": "compressed",  # xz
    b"Rar!\x1a\x07": "compressed",  # RAR
    b"7z\xbc\xaf\x27\x1c": "compressed",  # 7z
    # Documents
    b"%PDF": "document",
    b"\xd0\xcf\x11\xe0": "document",  # MS Office OLE
    # Databases
    b"SQLite format 3": "database",
    # Media
    b"\xff\xfb": "media",  # MP3 frame
    b"\xff\xfa": "media",  # MP3 frame
    b"OggS": "media",  # Ogg
    b"fLaC": "media",  # FLAC
}


def _match_binary_signature(chunk: bytes) -> str | None:
    """Return a binary format hint if chunk starts with a known binary header."""
    for sig, hint in _BINARY_SIGNATURES.items():
        if chunk.startswith(sig):
            return hint

    if (
        chunk.startswith(b"BM")
        and len(chunk) >= 14
        and chunk[6:10] == b"\x00\x00\x00\x00"
    ):
        return "image"
    if chunk.startswith(b"RIFF") and len(chunk) >= 12:
        fourcc = chunk[8:12]
        if fourcc == b"WEBP":
            return "image"
        if fourcc in (b"WAVE", b"AVI ", b"ACON", b"RMID"):
            return "media"
    if chunk.startswith(b"MZ") and b"\x00" in chunk:
        return "executable"
    if (
        chunk.startswith(b"BZh")
        and len(chunk) >= 10
        and 0x31 <= chunk[3] <= 0x39
        and chunk[4:10] in (b"1AY&SY", b"\x17rE8P\x90")
    ):
        return "compressed"
    if (
        chunk.startswith(b"ID3")
        and len(chunk) >= 10
        and chunk[3] < 0xFF
        and chunk[4] < 0xFF
        and (chunk[5] & 0x0F) == 0
        and all(b < 0x80 for b in chunk[6:10])
        and any(b < 0x09 or 0x0E <= b < 0x20 for b in chunk[:10])
    ):
        return "media"
    return None


def is_binary_file(path: str, check_bytes: int = 8192) -> tuple[bool, str | None]:
    """Check if file appears to be binary with encoding awareness.

    Detection order:
    1. Check for known binary file signatures (magic bytes)
    2. Check for text encoding BOMs (UTF-16, UTF-32, UTF-8-BOM)
    3. Use chardet for encoding detection on files with null bytes
    4. Fall back to null byte heuristic only if encoding unknown

    Args:
        path: Path to file
        check_bytes: Number of bytes to check (default 8KB)

    Returns:
        Tuple of (is_binary, binary_hint)
        - is_binary: True if file is binary
        - binary_hint: Optional hint like "image", "executable", or None
    """
    try:
        with open(path, "rb") as f:
            chunk = f.read(check_bytes)

        if not chunk:
            return False, None  # Empty file is not binary

        # Step 1: Check for known binary file signatures
        hint = _match_binary_signature(chunk)
        if hint is not None:
            return True, hint

        # Step 2: Check for text encoding BOMs (sorted by length, longest first)
        for bom in sorted(_TEXT_ENCODING_BOMS.keys(), key=len, reverse=True):
            if chunk.startswith(bom):
                return False, None  # Known text encoding

        # Step 3: No null bytes = definitely text
        if b"\x00" not in chunk:
            return False, None

        # Step 4: Has null bytes but no BOM - try chardet
        # This catches UTF-16 files without BOM
        result = _get_chardet().detect(chunk)
        detected_encoding = result.get("encoding") if result else None
        if detected_encoding:
            encoding_lower = detected_encoding.lower()

            # Known text encodings that contain null bytes
            text_encodings_with_nulls = [
                "utf-16",
                "utf-32",
                "ucs-2",
                "ucs-4",
                "utf_16",
                "utf_32",
            ]

            for enc in text_encodings_with_nulls:
                if enc in encoding_lower:
                    return False, None  # Text encoding detected

            # High confidence in any encoding suggests text
            if result and result.get("confidence", 0) >= 0.8:
                return False, None

        # Step 5: Fall back to extension-based hint
        return True, _get_binary_hint(path)

    except Exception:
        return False, None


def _get_binary_hint(path: str) -> str | None:
    """Get a hint about binary file type based on extension."""
    ext = Path(path).suffix.lower()

    image_exts = {
        ".png",
        ".jpg",
        ".jpeg",
        ".gif",
        ".bmp",
        ".ico",
        ".webp",
        ".svg",
        ".tiff",
        ".tif",
    }
    executable_exts = {
        ".exe",
        ".dll",
        ".so",
        ".dylib",
        ".bin",
        ".o",
        ".pyc",
        ".pyd",
        ".wasm",
    }
    compressed_exts = {
        ".zip",
        ".tar",
        ".gz",
        ".bz2",
        ".7z",
        ".rar",
        ".xz",
        ".zst",
        ".lz4",
    }
    media_exts = {
        ".mp3",
        ".mp4",
        ".wav",
        ".flac",
        ".ogg",
        ".avi",
        ".mkv",
        ".webm",
        ".m4a",
        ".aac",
    }
    document_exts = {".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx"}
    database_exts = {".db", ".sqlite", ".sqlite3"}

    if ext in image_exts:
        return "image"
    elif ext in executable_exts:
        return "executable"
    elif ext in compressed_exts:
        return "compressed"
    elif ext in media_exts:
        return "media"
    elif ext in document_exts:
        return "document"
    elif ext in database_exts:
        return "database"

    return None


def get_long_line_stats(lines: list[str], threshold: int = 1000) -> dict:
    """Get statistics about long lines in file.

    Args:
        lines: List of file lines
        threshold: Character count to consider "long"

    Returns:
        Dict with has_long_lines, count, max_length, threshold
    """
    long_line_lengths = [len(line) for line in lines if len(line) > threshold]

    return {
        "has_long_lines": len(long_line_lengths) > 0,
        "count": len(long_line_lengths),
        "max_length": max(long_line_lengths) if long_line_lengths else 0,
        "threshold": threshold,
    }


def choose_file_strategy(file_size: int) -> str:
    """Determine the best file access strategy based on size."""
    if file_size < config.memory_threshold:
        return "memory"
    elif file_size < config.mmap_threshold:
        return "mmap"
    else:
        return "streaming"


def detect_file_encoding(file_path: str) -> str:
    """Detect file encoding; UTF-8-first with BOM sniffing.

    chardet is intentionally not used here: it mis-classifies plain
    UTF-8/ASCII files (commonly as utf-7), which caused decode crashes.
    The actual fallback chain lives in _decoding_candidates.
    """
    sample = _read_bytes_sample(file_path)
    if not sample:
        return "utf-8"

    for bom, encoding in sorted(
        _TEXT_ENCODING_BOMS.items(), key=lambda item: len(item[0]), reverse=True
    ):
        if sample.startswith(bom):
            return "utf-8" if encoding == "utf-8-sig" else encoding

    try:
        sample.decode("utf-8")
    except UnicodeDecodeError:
        # Non-UTF-8 bytes exist; the read path resolves the real encoding
        return "utf-8"
    return "utf-8"


def get_file_info(file_path: str) -> dict:
    """Get basic file information."""
    try:
        canonical_path = normalize_path(file_path)
        stat = os.stat(canonical_path)

        return {
            "canonical_path": canonical_path,
            "size": stat.st_size,
            "exists": True,
            "strategy": choose_file_strategy(stat.st_size),
        }
    except (FileNotFoundError, PermissionError, OSError) as e:
        raise FileAccessError(
            f"Cannot access file {file_path}: {e} - verify the path "
            f"(list_directory) or use get_overview"
        ) from e


def _normalize_newlines(text: str) -> str:
    """Fold \r\n and lone \r to \n, matching text-mode universal newlines."""
    return text.replace("\r\n", "\n").replace("\r", "\n")


def _split_lines(text: str) -> list[str]:
    """Split on \n keeping line ends, like text-mode readlines()."""
    if not text:
        return []
    parts = text.split("\n")
    last = parts.pop()
    lines = [part + "\n" for part in parts]
    if last:
        lines.append(last)
    return lines


def _bom_decoded(data: bytes, fold_newlines: bool) -> tuple[str, str] | None:
    """Decode BOM'd UTF-16/32 data in its own byte order.

    The generic "utf-16"/"utf-32" codecs decode (and would re-encode) in
    platform byte order, silently rewriting a BE file as LE on write-back.
    Decoding with the BOM's explicit-endian codec keeps the byte order, and
    the BOM itself is snipped from the text so it can be restored on
    write-back as a single BOM character. Returns None when the data has no
    UTF-16/32 BOM or does not decode cleanly under it.
    """
    for bom, encoding in sorted(
        _TEXT_ENCODING_BOMS.items(), key=lambda item: len(item[0]), reverse=True
    ):
        if not data.startswith(bom) or not encoding.startswith(("utf-16", "utf-32")):
            continue
        try:
            text = data.decode(encoding)
        except UnicodeDecodeError:
            continue
        if text.startswith("\ufeff"):
            text = text[1:]
        return _normalize_newlines(text) if fold_newlines else text, encoding
    return None


def _decode_bytes(
    data: bytes, candidates: list[_EncodingCandidate], fold_newlines: bool = True
) -> tuple[str, str, str | None]:
    """Decode bytes trying candidates in order.

    Returns (text, encoding_used, warning). The warning is set when a
    non-primary encoding or replacement characters were used. With
    fold_newlines=False the text keeps the file's original line endings.
    A UTF-16/32 BOM short-circuits the chain: the data decodes in its own
    byte order (see _bom_decoded).
    """
    bom_result = _bom_decoded(data, fold_newlines)
    if bom_result is not None:
        text, encoding = bom_result
        return text, encoding, None
    first_failure: str | None = None
    last_error: UnicodeDecodeError | None = None
    for index, (encoding, errors) in enumerate(candidates):
        try:
            text = data.decode(encoding, errors)
        except UnicodeDecodeError as e:
            last_error = e
            if first_failure is None:
                first_failure = encoding
            continue
        display = "utf-8" if encoding == "utf-8-sig" else encoding
        text_out = _normalize_newlines(text) if fold_newlines else text
        if index == 0:
            return text_out, display, None
        if errors == "replace":
            warning = (
                "Could not decode file with any supported encoding; "
                "showing replacement characters"
            )
        else:
            warning = (
                f"Could not decode file as {first_failure}; decoded using {display}"
            )
        return text_out, display, warning
    raise FileAccessError(
        f"Could not decode file with any supported encoding: {last_error}"
    ) from last_error


def _warning_if_fallback(
    candidates: list[_EncodingCandidate], success_index: int, first_failure: str | None
) -> str | None:
    """Build the fallback warning for a successful candidate at success_index."""
    if success_index == 0:
        return None
    encoding, errors = candidates[success_index]
    display = "utf-8" if encoding == "utf-8-sig" else encoding
    if errors == "replace":
        return (
            "Could not decode file with any supported encoding; "
            "showing replacement characters"
        )
    return f"Could not decode file as {first_failure}; decoded using {display}"


_T = TypeVar("_T")


class _HashingStream(io.RawIOBase):
    """Raw binary stream wrapper that computes SHA-256 as bytes are read."""

    def __init__(self, raw: io.RawIOBase) -> None:
        self._raw = raw
        self.hasher = hashlib.sha256()

    def readable(self) -> bool:
        return True

    def readinto(self, b: Any) -> int | None:
        n = self._raw.readinto(b)
        if n:
            self.hasher.update(memoryview(b)[:n])
        return n

    def close(self) -> None:
        self._raw.close()
        super().close()


def _read_text_with_fallback(
    canonical_path: str,
    read_with: Callable[[IO[str]], _T],
    display_path: str,
) -> tuple[_T, str | None, str]:
    """Run a streaming text read under the encoding fallback chain.

    ``read_with`` may fail partway through with UnicodeDecodeError; the file
    is reopened with the next candidate until one succeeds. This keeps
    memory-bounded reads (tail/head) out of whole-file decoding while hashing
    raw file bytes in the same single pass.
    """
    sample = _read_bytes_sample(canonical_path)
    candidates = _decoding_candidates(sample)
    for bom in sorted(_TEXT_ENCODING_BOMS, key=len, reverse=True):
        if sample.startswith(bom):
            bom_enc = _TEXT_ENCODING_BOMS[bom]
            if bom_enc.startswith(("utf-16", "utf-32")):
                stream_codec = "utf-16" if bom_enc.startswith("utf-16") else "utf-32"
                candidates = [(stream_codec, "strict"), *candidates]
            break
    first_failure: str | None = None
    last_error: UnicodeDecodeError | None = None
    for index, (encoding, errors) in enumerate(candidates):
        try:
            with open(canonical_path, "rb", buffering=0) as raw:
                hashing_stream = _HashingStream(raw)
                with io.TextIOWrapper(
                    io.BufferedReader(hashing_stream),
                    encoding=encoding,
                    errors=errors,
                ) as f:
                    result = read_with(f)
                content_hash = hashing_stream.hasher.hexdigest()
            return (
                result,
                _warning_if_fallback(candidates, index, first_failure),
                content_hash,
            )
        except UnicodeDecodeError as e:
            last_error = e
            if first_failure is None:
                first_failure = encoding
    raise FileAccessError(
        f"Could not decode {display_path} with any supported encoding: {last_error}"
    ) from last_error


def _read_bytes_memory(file_path: str) -> bytes:
    """Read raw file bytes into memory (for small files)."""
    try:
        with open(file_path, "rb") as f:
            return f.read()
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(
            f"Cannot read file {file_path}: {e} - verify the path "
            f"(list_directory) or use get_overview"
        ) from e


def _read_bytes_mmap(file_path: str) -> bytes:
    """Read raw file bytes using memory mapping (for medium files)."""
    try:
        with open(file_path, "rb") as f:
            with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
                return mm.read()
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(
            f"Cannot read file {file_path}: {e} - verify the path "
            f"(list_directory) or use get_overview"
        ) from e
    except (OSError, ValueError):
        # Fall back to regular reading if mmap fails (e.g. empty/truncated file)
        return _read_bytes_memory(file_path)


def _read_bytes_streaming(file_path: str) -> bytes:
    """Read raw file bytes in chunks (for very large files)."""
    try:
        chunks = []
        with open(file_path, "rb") as f:
            while True:
                chunk = f.read(config.streaming_chunk_size)
                if not chunk:
                    break
                chunks.append(chunk)
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(
            f"Cannot read file {file_path}: {e} - verify the path "
            f"(list_directory) or use get_overview"
        ) from e
    return b"".join(chunks)


def _read_file_bytes(file_path: str) -> bytes:
    """Read raw file bytes using the size-appropriate strategy."""
    canonical_path = normalize_path(file_path)
    strategy = get_file_info(canonical_path)["strategy"]
    if strategy == "memory":
        return _read_bytes_memory(canonical_path)
    if strategy == "mmap":
        return _read_bytes_mmap(canonical_path)
    return _read_bytes_streaming(canonical_path)


def read_file_content_with_hash(
    file_path: str, *, raw: bool = False
) -> tuple[str, str, str | None, str]:
    """Read file content returning (content, encoding_used, encoding_warning, content_hash).

    ``content_hash`` is the full 64-character lowercase SHA-256 hex digest of
    the exact raw bytes snapshot read from disk before decoding.
    """
    data = _read_file_bytes(file_path)
    content, encoding, warning = _decode_bytes(
        data, _decoding_candidates(data), not raw
    )
    return content, encoding, warning, hashlib.sha256(data).hexdigest()


def read_file_content_with_info(
    file_path: str, *, raw: bool = False
) -> tuple[str, str, str | None]:
    """Read file content returning (content, encoding_used, encoding_warning).

    With raw=True the content keeps the file's original line endings
    (no universal-newline folding); the edit round-trip relies on this
    so an edit never rewrites a file's CRLF/LF style.
    """
    data = _read_file_bytes(file_path)
    return _decode_bytes(data, _decoding_candidates(data), not raw)


def read_file_content(file_path: str, *, raw: bool = False) -> str:
    """Read file content using auto-detected encoding and optimal strategy."""
    content, _, _ = read_file_content_with_info(file_path, raw=raw)
    return content


def _read_file_streaming(
    file_path: str, fold_newlines: bool = True
) -> tuple[str, str, str | None]:
    """Read file content in chunks (for very large files)."""
    data = _read_bytes_streaming(file_path)
    return _decode_bytes(data, _decoding_candidates(data), fold_newlines)


def read_file_lines_with_hash(
    file_path: str,
) -> tuple[list[str], str, str | None, str]:
    """Read file lines returning (lines, encoding_used, encoding_warning, content_hash)."""
    content, encoding, warning, content_hash = read_file_content_with_hash(file_path)
    return _split_lines(content), encoding, warning, content_hash


def read_file_lines_with_info(file_path: str) -> tuple[list[str], str, str | None]:
    """Read file lines returning (lines, encoding_used, encoding_warning)."""
    content, encoding, warning = read_file_content_with_info(file_path)
    return _split_lines(content), encoding, warning


def read_file_lines(file_path: str) -> list[str]:
    """Read file content as list of lines using auto-detected encoding and optimal strategy."""
    lines, _, _ = read_file_lines_with_info(file_path)
    return lines


def read_tail(file_path: str, num_lines: int) -> dict:
    """Read last N lines efficiently using deque for large files.

    Args:
        file_path: Path to the file to read.
        num_lines: Number of lines to read from the end.

    Returns:
        Dictionary with content, start_line, end_line, and total_lines.
        Includes encoding_warning when a decode fallback was used.
    """
    from collections import deque

    canonical_path = normalize_path(file_path)
    file_info = get_file_info(canonical_path)
    file_size = file_info["size"]

    def read_with(f: IO[str]) -> dict:
        if file_size < config.memory_threshold:
            # Small file: read all lines into memory
            lines = f.readlines()
            total = len(lines)
            start = max(0, total - num_lines)
            content = "".join(lines[start:])
            return {
                "content": content,
                "start_line": start + 1,  # 1-indexed
                "end_line": total,
                "total_lines": total,
            }

        # Large file: stream with deque to limit memory
        tail: deque[str] = deque(maxlen=num_lines)
        total = 0
        for line in f:
            tail.append(line)
            total += 1

        content = "".join(tail)
        start = total - len(tail) + 1  # 1-indexed

        return {
            "content": content,
            "start_line": start,
            "end_line": total,
            "total_lines": total,
        }

    try:
        result, warning, content_hash = _read_text_with_fallback(
            canonical_path, read_with, file_path
        )
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(
            f"Cannot read file {file_path}: {e} - verify the path "
            f"(list_directory) or use get_overview"
        ) from e

    result["content_hash"] = content_hash
    result.update(_encoding_warning_field(warning))
    return result


def _encoding_warning_field(warning: str | None) -> dict:
    return {"encoding_warning": warning} if warning else {}


def read_head(file_path: str, num_lines: int) -> dict:
    """Read first N lines efficiently.

    Args:
        file_path: Path to the file to read.
        num_lines: Number of lines to read from the start.

    Returns:
        Dictionary with content, start_line, end_line, lines_read, and total_lines.
        Includes encoding_warning when a decode fallback was used.
    """
    canonical_path = normalize_path(file_path)
    file_info = get_file_info(canonical_path)
    file_size = file_info["size"]

    def read_with(f: IO[str]) -> dict:
        if file_size < config.memory_threshold:
            # Small file: read all lines into memory
            lines = f.readlines()
            total = len(lines)
            content = "".join(lines[:num_lines])
            lines_read = min(num_lines, total)
            return {
                "content": content,
                "start_line": 1,
                "end_line": lines_read,
                "lines_read": lines_read,
                "total_lines": total,
            }

        # Large file: read line by line up to limit, count total
        head_lines: list[str] = []
        total = 0
        for line in f:
            total += 1
            if len(head_lines) < num_lines:
                head_lines.append(line)

        content = "".join(head_lines)
        lines_read = len(head_lines)

        return {
            "content": content,
            "start_line": 1,
            "end_line": lines_read,
            "lines_read": lines_read,
            "total_lines": total,
        }

    try:
        result, warning, content_hash = _read_text_with_fallback(
            canonical_path, read_with, file_path
        )
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(
            f"Cannot read file {file_path}: {e} - verify the path "
            f"(list_directory) or use get_overview"
        ) from e

    result["content_hash"] = content_hash
    result.update(_encoding_warning_field(warning))
    return result


def bom_write_encoding(file_path: str) -> str | None:
    """Return an explicit-endian codec matching the file's leading BOM.

    The encoding reported by the read path would silently drop the BOM on
    write-back (a utf-8-sig file reads back as plain "utf-8", BOM'd
    UTF-16/32 reads back BOM-less), so callers re-emit the BOM explicitly.
    The UTF-16/32 codecs are byte-order-explicit: platform-order codecs
    ("utf-16") would silently rewrite a BE file as LE.
    """
    sample = _read_bytes_sample(file_path, 4)
    if sample.startswith(b"\xef\xbb\xbf"):
        return "utf-8-sig"
    if sample.startswith(b"\xff\xfe\x00\x00"):
        return "utf-32-le"
    if sample.startswith(b"\x00\x00\xfe\xff"):
        return "utf-32-be"
    if sample.startswith(b"\xff\xfe"):
        return "utf-16-le"
    if sample.startswith(b"\xfe\xff"):
        return "utf-16-be"
    return None


def write_file_content(
    file_path: str, content: str, encoding: str | None = None
) -> None:
    """Write content to file atomically using temp file + rename.

    With encoding=None the encoding is auto-detected from the existing file
    (utf-8 for new files). Pass encoding explicitly to control the encode
    step; the edit path threads the read's encoding through here so a file
    is written back in its own encoding.
    """
    canonical_path = normalize_path(file_path)
    # Resolve symlinks so os.replace updates the target file instead of
    # replacing the symlink entry itself with a detached regular file.
    resolved_path = os.path.realpath(canonical_path)
    parent_dir = os.path.dirname(resolved_path) or "."

    if encoding is None:
        # Detect encoding from existing file, or default to utf-8 for new files
        if os.path.exists(resolved_path):
            encoding = detect_file_encoding(resolved_path)
        else:
            encoding = "utf-8"

    temp_path: str | None = None
    try:
        # Unique temp name so concurrent writers cannot clobber each other's
        # temp file mid-write
        fd, temp_path = tempfile.mkstemp(
            dir=parent_dir,
            prefix=f"{os.path.basename(resolved_path)}.",
            suffix=".tmp",
        )
        # newline="" writes the content's line endings untranslated
        with os.fdopen(fd, "w", encoding=encoding, newline="") as f:
            f.write(content)

        # mkstemp creates the temp file 0600; keep the target's existing mode
        if os.path.exists(resolved_path):
            os.chmod(temp_path, os.stat(resolved_path).st_mode & 0o777)

        # os.replace is atomic and replaces an existing target on all platforms
        os.replace(temp_path, resolved_path)
        temp_path = None
    except PermissionError as e:
        raise FileAccessError(
            f"Permission denied (file may be read-only): {file_path}"
        ) from e
    except Exception as e:
        raise FileAccessError(f"Failed to write {file_path}: {e}") from e
    finally:
        if temp_path is not None and os.path.exists(temp_path):
            try:
                os.chmod(temp_path, 0o600)
                os.unlink(temp_path)
            except OSError:
                pass


def atomic_copy_file(source_path: str, target_path: str) -> None:
    """Copy source file bytes to target atomically (temp file + rename).

    Byte-exact: no decode/encode round trip, so restores reproduce the
    backed-up content exactly as stored.
    """
    canonical_target = normalize_path(target_path)
    resolved_target = os.path.realpath(canonical_target)
    parent_dir = os.path.dirname(resolved_target) or "."

    temp_path: str | None = None
    try:
        fd, temp_path = tempfile.mkstemp(
            dir=parent_dir,
            prefix=f"{os.path.basename(resolved_target)}.",
            suffix=".tmp",
        )
        with os.fdopen(fd, "wb") as dst, open(source_path, "rb") as src:
            shutil.copyfileobj(src, dst)

        if os.path.exists(resolved_target):
            os.chmod(temp_path, os.stat(resolved_target).st_mode & 0o777)

        os.replace(temp_path, resolved_target)
        temp_path = None
    except Exception as e:
        raise FileAccessError(
            f"Failed to copy {source_path} to {target_path}: {e}"
        ) from e
    finally:
        if temp_path is not None and os.path.exists(temp_path):
            try:
                os.chmod(temp_path, 0o600)
                os.unlink(temp_path)
            except OSError:
                pass


def _backup_path_hash(canonical_path: str) -> str:
    return hashlib.md5(os.path.normcase(canonical_path).encode()).hexdigest()[:8]


def get_backup_pattern(file_path: str) -> str:
    """Generate backup filename pattern for globbing.

    Pattern format: {basename}.{path_hash}.*
    The path_hash ensures files with the same name in different directories
    don't collide in the backup directory.
    """
    canonical_path = normalize_path(file_path)
    path_hash = _backup_path_hash(canonical_path)
    basename = Path(canonical_path).name
    return f"{glob.escape(basename)}.{path_hash}.*"


_last_backup_timestamp_ns = 0


def _next_backup_timestamp() -> int:
    """Strictly increasing epoch-nanosecond timestamp, unique within the process.

    time.time_ns() can repeat on coarse clocks, so the value is bumped past
    the last issued one; this keeps backup names collision-free when several
    backups of the same file are created within the same wall-clock second.
    """
    global _last_backup_timestamp_ns
    ts = time.time_ns()
    if ts <= _last_backup_timestamp_ns:
        ts = _last_backup_timestamp_ns + 1
    _last_backup_timestamp_ns = ts
    return ts


def _backup_id_to_iso(timestamp_id: int) -> str:
    """Convert a backup timestamp ID to ISO 8601.

    IDs written before subsecond resolution are epoch seconds; current IDs
    are epoch nanoseconds. Values above 1e12 can only be nanoseconds.
    """
    if timestamp_id > 1_000_000_000_000:
        timestamp_id = int(timestamp_id / 1_000_000_000)
    return datetime.fromtimestamp(timestamp_id).isoformat()


def get_backup_filename(file_path: str) -> str:
    """Generate backup filename with timestamp.

    Format: {basename}.{path_hash}.{timestamp}
    timestamp is epoch nanoseconds for subsecond uniqueness.
    """
    canonical_path = normalize_path(file_path)
    path_hash = _backup_path_hash(canonical_path)
    basename = Path(canonical_path).name
    timestamp = _next_backup_timestamp()
    return f"{basename}.{path_hash}.{timestamp}"


def list_backups(file_path: str) -> list[BackupInfo]:
    """List available backups for a file, newest first.

    Args:
        file_path: Path to the original file.

    Returns:
        List of BackupInfo objects sorted by timestamp (newest first).
    """
    canonical_path = normalize_path(file_path)
    pattern = get_backup_pattern(canonical_path)
    backups: list[BackupInfo] = []

    backup_dir = Path(config.backup_dir)
    if not backup_dir.exists():
        return []

    for backup_file in backup_dir.glob(pattern):
        # Extract timestamp from filename (last part after final dot)
        parts = backup_file.name.rsplit(".", 1)
        if len(parts) != 2:
            continue

        try:
            timestamp_int = int(parts[1])
            backups.append(
                BackupInfo(
                    id=parts[1],
                    timestamp=_backup_id_to_iso(timestamp_int),
                    size=backup_file.stat().st_size,
                    path=str(backup_file),
                )
            )
        except (ValueError, OSError):
            continue

    # Numeric sort: IDs may mix old epoch-second and new epoch-nanosecond formats
    return sorted(backups, key=lambda b: int(b.id), reverse=True)


def cleanup_old_backups(file_path: str, max_backups: int | None = None) -> int:
    """Remove old backups exceeding max_backups.

    Args:
        file_path: Path to the original file.
        max_backups: Maximum number of backups to retain. Uses config default if None.

    Returns:
        Number of backups deleted.
    """
    if max_backups is None:
        max_backups = config.max_backups

    backups = list_backups(file_path)

    if len(backups) <= max_backups:
        return 0

    to_delete = backups[max_backups:]
    deleted = 0

    for backup in to_delete:
        try:
            Path(backup.path).unlink()
            deleted += 1
        except OSError:
            pass

    return deleted


def create_backup(file_path: str, *, cleanup: bool = True) -> BackupInfo:
    """Create backup with new naming convention and auto-cleanup.

    Backup naming: {basename}.{path_hash}.{timestamp}
    - path_hash: first 8 chars of MD5(absolute_path) - prevents collisions
    - timestamp: Unix epoch nanoseconds, strictly increasing per process

    The backup is a byte-exact copy (temp+rename, no decode/re-encode), so
    reverting reproduces the file's exact bytes including line endings and
    original encoding.

    Args:
        file_path: Path to the file to backup.

    Returns:
        BackupInfo with backup metadata.
    """
    canonical_path = normalize_path(file_path)

    backup_dir = Path(config.backup_dir)
    backup_dir.mkdir(parents=True, exist_ok=True)

    backup_name = get_backup_filename(canonical_path)
    backup_path = backup_dir / backup_name
    # The ns timestamp is only unique within this process; if another
    # process already wrote a backup at this name, bump until unused so
    # os.replace cannot silently overwrite it
    while backup_path.exists():
        backup_name = get_backup_filename(canonical_path)
        backup_path = backup_dir / backup_name

    try:
        atomic_copy_file(canonical_path, str(backup_path))

        if cleanup:
            cleanup_old_backups(canonical_path)

        timestamp_str = backup_name.rsplit(".", 1)[1]
        return BackupInfo(
            id=timestamp_str,
            timestamp=datetime.now().isoformat(),
            size=backup_path.stat().st_size,
            path=str(backup_path),
        )
    except Exception as e:
        raise FileAccessError(f"Failed to create backup: {e}") from e
