import hashlib
import logging
import mmap
import os
import shutil
import tempfile
import time
from datetime import datetime
from pathlib import Path

import chardet

from .config import config
from .data_models import BackupInfo
from .exceptions import FileAccessError

logger = logging.getLogger(__name__)


def normalize_path(file_path: str) -> str:
    """Convert to absolute canonical path with home directory expansion."""
    expanded = os.path.expanduser(file_path)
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

# Known binary file signatures (magic bytes)
_BINARY_SIGNATURES: dict[bytes, str] = {
    # Images
    b"\x89PNG\r\n\x1a\n": "image",
    b"\xff\xd8\xff": "image",  # JPEG
    b"GIF87a": "image",
    b"GIF89a": "image",
    b"RIFF": "image",  # WebP (also other formats)
    b"BM": "image",  # BMP
    # Executables
    b"\x7fELF": "executable",  # Linux/Unix
    b"MZ": "executable",  # Windows PE
    b"\xfe\xed\xfa\xce": "executable",  # Mach-O 32-bit
    b"\xfe\xed\xfa\xcf": "executable",  # Mach-O 64-bit
    b"\xcf\xfa\xed\xfe": "executable",  # Mach-O 64-bit (reversed)
    b"\xca\xfe\xba\xbe": "executable",  # Mach-O universal
    # Archives
    b"PK\x03\x04": "compressed",  # ZIP
    b"PK\x05\x06": "compressed",  # ZIP (empty)
    b"\x1f\x8b": "compressed",  # gzip
    b"BZh": "compressed",  # bzip2
    b"\xfd7zXZ\x00": "compressed",  # xz
    b"Rar!\x1a\x07": "compressed",  # RAR
    b"7z\xbc\xaf\x27\x1c": "compressed",  # 7z
    # Documents
    b"%PDF": "document",
    b"\xd0\xcf\x11\xe0": "document",  # MS Office OLE
    # Databases
    b"SQLite format 3": "database",
    # Media
    b"ID3": "media",  # MP3 with ID3v2
    b"\xff\xfb": "media",  # MP3 frame
    b"\xff\xfa": "media",  # MP3 frame
    b"OggS": "media",  # Ogg
    b"fLaC": "media",  # FLAC
}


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
        for sig, hint in _BINARY_SIGNATURES.items():
            if chunk.startswith(sig):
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
        result = chardet.detect(chunk)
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
    """Detect file encoding using chardet with utf-8 fallback."""
    try:
        with open(file_path, "rb") as f:
            sample = f.read(65536)  # 64KB sample

        if not sample:
            return "utf-8"

        result = chardet.detect(sample)

        # If chardet detects ASCII, try UTF-8 first since ASCII is subset of UTF-8
        # and UTF-8 is more robust for files that might have non-ASCII later
        encoding = result.get("encoding") if result else None
        if encoding and encoding.lower() == "ascii":
            return "utf-8"

        # Use detection only if confidence is reasonable (>= 0.7)
        if result and result.get("confidence", 0) >= 0.7:
            return result["encoding"] or "utf-8"
        else:
            return "utf-8"

    except Exception:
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
        raise FileAccessError(f"Cannot access file {file_path}: {e}") from e


def read_file_content(file_path: str) -> str:
    """Read file content using auto-detected encoding and optimal strategy."""
    canonical_path = normalize_path(file_path)
    file_info = get_file_info(canonical_path)
    strategy = file_info["strategy"]
    encoding = detect_file_encoding(canonical_path)

    if strategy == "memory":
        return _read_file_memory(canonical_path, encoding)
    elif strategy == "mmap":
        return _read_file_mmap(canonical_path, encoding)
    else:  # streaming
        return _read_file_streaming(canonical_path, encoding)


def _read_file_memory(file_path: str, encoding: str = "utf-8") -> str:
    """Read file content into memory (for small files)."""
    try:
        # newline="" keeps the file's original line endings untranslated so
        # edit round-trips do not rewrite them
        with open(file_path, encoding=encoding, newline="") as f:
            return f.read()
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e


def _read_file_mmap(file_path: str, encoding: str = "utf-8") -> str:
    """Read file content using memory mapping (for medium files)."""
    try:
        with open(file_path, "rb") as f:
            with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
                return mm.read().decode(encoding)
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e
    except OSError:
        # Fall back to regular reading if mmap fails
        return _read_file_memory(file_path, encoding)


def _read_file_streaming(file_path: str, encoding: str = "utf-8") -> str:
    """Read file content in chunks (for very large files)."""
    try:
        chunks = []
        # newline="" keeps original line endings, matching the other strategies
        with open(file_path, encoding=encoding, newline="") as f:
            while True:
                chunk = f.read(config.streaming_chunk_size)
                if not chunk:
                    break
                chunks.append(chunk)
        return "".join(chunks)
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e


def read_file_lines(file_path: str) -> list[str]:
    """Read file content as list of lines using auto-detected encoding and optimal strategy."""
    canonical_path = normalize_path(file_path)
    file_info = get_file_info(canonical_path)
    strategy = file_info["strategy"]
    encoding = detect_file_encoding(canonical_path)

    if strategy == "memory":
        return _read_file_lines_memory(canonical_path, encoding)
    elif strategy == "mmap":
        return _read_file_lines_mmap(canonical_path, encoding)
    else:  # streaming
        return _read_file_lines_streaming(canonical_path, encoding)


def _read_file_lines_memory(file_path: str, encoding: str = "utf-8") -> list[str]:
    """Read file lines into memory (for small files)."""
    try:
        with open(file_path, encoding=encoding) as f:
            return f.readlines()
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e


def _read_file_lines_mmap(file_path: str, encoding: str = "utf-8") -> list[str]:
    """Read file lines using memory mapping (for medium files)."""
    try:
        with open(file_path, "rb") as f:
            with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
                content = mm.read().decode(encoding)
                return content.splitlines(keepends=True)
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e
    except OSError:
        # Fall back to regular reading if mmap fails
        return _read_file_lines_memory(file_path, encoding)


def _read_file_lines_streaming(file_path: str, encoding: str = "utf-8") -> list[str]:
    """Read file lines in chunks (for very large files)."""
    try:
        lines = []
        buffer = ""

        with open(file_path, encoding=encoding) as f:
            while True:
                chunk = f.read(config.streaming_chunk_size)
                if not chunk:
                    # Handle remaining buffer
                    if buffer:
                        lines.append(buffer)
                    break

                buffer += chunk
                # Split on newlines but keep the last incomplete line
                chunk_lines = buffer.split("\n")
                buffer = chunk_lines[-1]  # Keep incomplete line

                # Add complete lines (with newlines restored)
                for line in chunk_lines[:-1]:
                    lines.append(line + "\n")

        return lines
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e


def read_tail(file_path: str, num_lines: int) -> dict:
    """Read last N lines efficiently using deque for large files.

    Args:
        file_path: Path to the file to read.
        num_lines: Number of lines to read from the end.

    Returns:
        Dictionary with content, start_line, end_line, and total_lines.
    """
    from collections import deque

    canonical_path = normalize_path(file_path)
    file_info = get_file_info(canonical_path)
    encoding = detect_file_encoding(canonical_path)
    file_size = file_info["size"]

    try:
        with open(canonical_path, encoding=encoding) as f:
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
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e


def read_head(file_path: str, num_lines: int) -> dict:
    """Read first N lines efficiently.

    Args:
        file_path: Path to the file to read.
        num_lines: Number of lines to read from the start.

    Returns:
        Dictionary with content, start_line, end_line, lines_read, and total_lines.
    """
    canonical_path = normalize_path(file_path)
    file_info = get_file_info(canonical_path)
    encoding = detect_file_encoding(canonical_path)
    file_size = file_info["size"]

    try:
        with open(canonical_path, encoding=encoding) as f:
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
    except (FileNotFoundError, PermissionError, IsADirectoryError) as e:
        raise FileAccessError(f"Cannot read file {file_path}: {e}") from e
    except UnicodeDecodeError as e:
        raise FileAccessError(
            f"Cannot decode file {file_path} with encoding {encoding}: {e}"
        ) from e


def write_file_content(file_path: str, content: str) -> None:
    """Write content to file atomically using temp file + rename with auto-detected encoding."""
    canonical_path = normalize_path(file_path)
    parent_dir = os.path.dirname(canonical_path) or "."

    # Detect encoding from existing file, or default to utf-8 for new files
    if os.path.exists(canonical_path):
        encoding = detect_file_encoding(canonical_path)
    else:
        encoding = "utf-8"

    temp_path: str | None = None
    try:
        # Unique temp name so concurrent writers cannot clobber each other's
        # temp file mid-write
        fd, temp_path = tempfile.mkstemp(
            dir=parent_dir,
            prefix=f"{os.path.basename(canonical_path)}.",
            suffix=".tmp",
        )
        # newline="" writes the content's line endings untranslated
        with os.fdopen(fd, "w", encoding=encoding, newline="") as f:
            f.write(content)

        # mkstemp creates the temp file 0600; keep the target's existing mode
        if os.path.exists(canonical_path):
            os.chmod(temp_path, os.stat(canonical_path).st_mode & 0o777)

        # os.replace is atomic and replaces an existing target on all platforms
        os.replace(temp_path, canonical_path)
        temp_path = None
    except PermissionError as e:
        raise FileAccessError(
            f"Permission denied (file may be read-only): {file_path}"
        ) from e
    except Exception as e:
        raise FileAccessError(f"Failed to write {file_path}: {e}") from e
    finally:
        if temp_path is not None and os.path.exists(temp_path):
            os.unlink(temp_path)


def atomic_copy_file(source_path: str, target_path: str) -> None:
    """Copy source file bytes to target atomically (temp file + rename).

    Byte-exact: no decode/encode round trip, so restores reproduce the
    backed-up content exactly as stored.
    """
    canonical_target = normalize_path(target_path)
    parent_dir = os.path.dirname(canonical_target) or "."

    temp_path: str | None = None
    try:
        fd, temp_path = tempfile.mkstemp(
            dir=parent_dir,
            prefix=f"{os.path.basename(canonical_target)}.",
            suffix=".tmp",
        )
        with os.fdopen(fd, "wb") as dst, open(source_path, "rb") as src:
            shutil.copyfileobj(src, dst)

        if os.path.exists(canonical_target):
            os.chmod(temp_path, os.stat(canonical_target).st_mode & 0o777)

        os.replace(temp_path, canonical_target)
        temp_path = None
    except Exception as e:
        raise FileAccessError(
            f"Failed to copy {source_path} to {target_path}: {e}"
        ) from e
    finally:
        if temp_path is not None and os.path.exists(temp_path):
            os.unlink(temp_path)


def get_backup_pattern(file_path: str) -> str:
    """Generate backup filename pattern for globbing.

    Pattern format: {basename}.{path_hash}.*
    The path_hash ensures files with the same name in different directories
    don't collide in the backup directory.
    """
    canonical_path = normalize_path(file_path)
    path_hash = hashlib.md5(canonical_path.encode()).hexdigest()[:8]
    basename = Path(canonical_path).name
    return f"{basename}.{path_hash}.*"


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
    path_hash = hashlib.md5(canonical_path.encode()).hexdigest()[:8]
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


def create_backup(file_path: str) -> BackupInfo:
    """Create backup with new naming convention and auto-cleanup.

    Backup naming: {basename}.{path_hash}.{timestamp}
    - path_hash: first 8 chars of MD5(absolute_path) - prevents collisions
    - timestamp: Unix epoch nanoseconds, strictly increasing per process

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

    try:
        content = read_file_content(canonical_path)
        write_file_content(str(backup_path), content)

        # Cleanup old backups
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
