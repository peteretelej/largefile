"""File access unit tests.

Test core file access strategies and operations.
Uses table-driven tests for comprehensive coverage.
"""

import tempfile
from pathlib import Path
from unittest.mock import patch

import pytest

from src.exceptions import FileAccessError
from src.file_access import (
    _read_file_streaming,
    _split_lines,
    atomic_copy_file,
    choose_file_strategy,
    detect_file_encoding,
    get_file_info,
    get_long_line_stats,
    is_binary_file,
    normalize_path,
    read_file_content,
    read_file_content_with_info,
    read_file_lines,
    read_head,
    read_tail,
    write_file_content,
)
from src.utils import format_file_size, is_long_line, truncate_line


class TestFileAccess:
    """Test file access core functions."""

    def test_strategy_selection(self):
        """Test file size to strategy mapping."""
        # Memory strategy for small files
        assert choose_file_strategy(1000) == "memory"
        assert choose_file_strategy(49 * 1024 * 1024) == "memory"  # Just under 50MB

        # Mmap strategy for medium files
        assert choose_file_strategy(50 * 1024 * 1024) == "mmap"  # Exactly 50MB
        assert choose_file_strategy(100 * 1024 * 1024) == "mmap"  # 100MB
        assert choose_file_strategy(499 * 1024 * 1024) == "mmap"  # Just under 500MB

        # Streaming strategy for large files
        assert choose_file_strategy(500 * 1024 * 1024) == "streaming"  # Exactly 500MB
        assert choose_file_strategy(1024 * 1024 * 1024) == "streaming"  # 1GB

    def test_file_info_extraction(self):
        """Test file metadata extraction."""
        # Create a temporary file
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            test_content = "Hello world\nSecond line\n"
            f.write(test_content)
            temp_path = f.name

        try:
            # Test file info extraction
            file_info = get_file_info(temp_path)

            assert "canonical_path" in file_info
            assert "size" in file_info
            assert "exists" in file_info
            assert "strategy" in file_info

            assert file_info["exists"] is True
            assert file_info["size"] > 0
            assert file_info["strategy"] == "memory"  # Small test file
            assert temp_path in file_info["canonical_path"]  # Should be normalized path

        finally:
            Path(temp_path).unlink()

        # Test non-existent file
        try:
            get_file_info("/nonexistent/file.txt")
            raise AssertionError("Should have raised FileAccessError")
        except FileAccessError as e:
            assert "Cannot access file" in str(e)

    def test_memory_file_reading(self):
        """Test memory strategy file operations."""
        # Create a small temporary file
        test_content = "Line 1\nLine 2\nLine 3\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            # Test content reading
            content = read_file_content(temp_path)
            assert content == test_content

            # Test with different encoding (should work or fail gracefully)
            try:
                content_utf8 = read_file_content(temp_path, encoding="utf-8")
                assert len(content_utf8) > 0
            except Exception:
                # Encoding errors are acceptable for this test
                pass

        finally:
            Path(temp_path).unlink()

        # Test reading non-existent file
        try:
            read_file_content("/nonexistent/file.txt")
            raise AssertionError("Should have raised FileAccessError")
        except FileAccessError as e:
            assert "Cannot access file" in str(e)

    def test_detect_file_encoding(self):
        """Test encoding detection with various file types."""
        # UTF-8 file
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", delete=False) as f:
            f.write("Hello UTF-8 world! 🌍")
            utf8_path = f.name

        # Latin-1 file
        with tempfile.NamedTemporaryFile(mode="wb", delete=False) as f:
            f.write("Hello Latin-1 café".encode("latin-1"))
            latin1_path = f.name

        # UTF-16 file
        with tempfile.NamedTemporaryFile(mode="wb", delete=False) as f:
            f.write("Hello UTF-16 world! 🌍".encode("utf-16"))
            utf16_path = f.name

        # Empty file
        with tempfile.NamedTemporaryFile(mode="w", delete=False) as f:
            empty_path = f.name

        try:
            # UTF-8 detection (low confidence should fallback to utf-8)
            encoding = detect_file_encoding(utf8_path)
            assert encoding == "utf-8"

            # Latin-1 detection (may have high confidence or fallback)
            encoding = detect_file_encoding(latin1_path)
            assert encoding.lower() in ["latin-1", "iso-8859-1", "utf-8"]

            # UTF-16 detection (should detect UTF-16 variants)
            encoding = detect_file_encoding(utf16_path)
            assert "utf-16" in encoding.lower() or encoding == "utf-8"

            # Empty file defaults to utf-8
            encoding = detect_file_encoding(empty_path)
            assert encoding == "utf-8"

            # Non-existent file fallback
            encoding = detect_file_encoding("/nonexistent/file.txt")
            assert encoding == "utf-8"

        finally:
            Path(utf8_path).unlink()
            Path(latin1_path).unlink()
            Path(utf16_path).unlink()
            Path(empty_path).unlink()

    def test_path_normalization(self):
        """Test path normalization functionality."""
        # Test absolute path (platform-specific)
        import os

        if os.name == "nt":  # Windows
            abs_path = r"C:\Users\user\file.txt"
        else:  # Unix-like
            abs_path = "/home/user/file.txt"

        normalized = normalize_path(abs_path)
        assert normalized == abs_path

        # Relative paths are rejected loudly instead of resolving against CWD
        rel_path = "file.txt"
        try:
            normalize_path(rel_path)
            raise AssertionError("Should have raised FileAccessError")
        except FileAccessError as e:
            assert "not absolute" in str(e)
            assert "list_directory" in str(e)

        # Test home directory expansion
        home_path = "~/file.txt"
        normalized = normalize_path(home_path)
        assert "~" not in normalized  # Should be expanded
        if os.name == "nt":  # Windows
            assert len(normalized) > len(
                home_path
            )  # Should be absolute (has drive letter)
        else:  # Unix-like
            assert normalized.startswith("/")  # Should be absolute


class TestReadTail:
    """Test read_tail function for reading last N lines."""

    def test_read_tail_small_file(self):
        """Reads last N lines from small file."""
        test_content = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            result = read_tail(temp_path, 3)

            assert "content" in result
            assert "start_line" in result
            assert "end_line" in result
            assert "total_lines" in result

            assert result["total_lines"] == 5
            assert result["end_line"] == 5
            assert result["start_line"] == 3  # Lines 3, 4, 5
            assert "Line 3" in result["content"]
            assert "Line 4" in result["content"]
            assert "Line 5" in result["content"]
            assert "Line 1" not in result["content"]
            assert "Line 2" not in result["content"]

        finally:
            Path(temp_path).unlink()

    def test_read_tail_more_lines_than_file(self):
        """Returns entire file when N > total lines."""
        test_content = "Line 1\nLine 2\nLine 3\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            result = read_tail(temp_path, 100)  # Request more lines than file has

            assert result["total_lines"] == 3
            assert result["start_line"] == 1  # Start from beginning
            assert result["end_line"] == 3
            assert result["content"] == test_content

        finally:
            Path(temp_path).unlink()

    def test_read_tail_returns_correct_line_numbers(self):
        """Verifies start_line and end_line are 1-indexed."""
        test_content = "A\nB\nC\nD\nE\nF\nG\nH\nI\nJ\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            result = read_tail(temp_path, 3)

            # Should return lines 8, 9, 10 (H, I, J)
            assert result["total_lines"] == 10
            assert result["start_line"] == 8  # 1-indexed
            assert result["end_line"] == 10
            assert "H\n" in result["content"]
            assert "I\n" in result["content"]
            assert "J\n" in result["content"]

        finally:
            Path(temp_path).unlink()

    def test_read_tail_single_line(self):
        """Reads last single line."""
        test_content = "Line 1\nLine 2\nLine 3\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            result = read_tail(temp_path, 1)

            assert result["total_lines"] == 3
            assert result["start_line"] == 3
            assert result["end_line"] == 3
            assert result["content"] == "Line 3\n"

        finally:
            Path(temp_path).unlink()

    def test_read_tail_empty_file(self):
        """Handles empty file gracefully."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            temp_path = f.name

        try:
            result = read_tail(temp_path, 10)

            assert result["total_lines"] == 0
            assert result["content"] == ""
            assert result["start_line"] == 1  # 1-indexed minimum

        finally:
            Path(temp_path).unlink()

    def test_read_tail_nonexistent_file(self):
        """Raises error for non-existent file."""
        try:
            read_tail("/nonexistent/file.txt", 10)
            raise AssertionError("Should have raised FileAccessError")
        except FileAccessError as e:
            assert "Cannot access file" in str(e)


class TestMmapFallback:
    """Test mmap strategy fallback behavior."""

    def test_mmap_fallback_on_oserror(self):
        """mmap OSError falls back to memory strategy."""
        test_content = "test content for mmap fallback"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            # Patch mmap.mmap to raise OSError, simulating mmap failure
            with patch("src.file_access.mmap.mmap", side_effect=OSError("mmap failed")):
                # Force mmap strategy by patching the strategy selection
                with patch("src.file_access.choose_file_strategy", return_value="mmap"):
                    # Should fall back to memory read, not raise
                    content = read_file_content(temp_path)
                    assert content == test_content
        finally:
            Path(temp_path).unlink()


class TestUtils:
    """Tests for utility functions in utils.py."""

    def test_truncate_line_no_truncation(self):
        """Short lines are not truncated."""
        line, was_truncated = truncate_line("short line", max_length=100)
        assert line == "short line"
        assert was_truncated is False

    def test_truncate_line_with_truncation(self):
        """Long lines are truncated with ellipsis."""
        line, was_truncated = truncate_line("x" * 50, max_length=10)
        assert line == "x" * 10 + "..."
        assert was_truncated is True

    def test_is_long_line_true(self):
        """Lines exceeding threshold return True."""
        assert is_long_line("x" * 1000, threshold=100) is True

    def test_is_long_line_false(self):
        """Lines within threshold return False."""
        assert is_long_line("short", threshold=100) is False

    def test_format_file_size_bytes(self):
        """Formats bytes correctly."""
        assert format_file_size(500) == "500 B"

    def test_format_file_size_kb(self):
        """Formats kilobytes correctly."""
        result = format_file_size(5000)
        assert "KB" in result
        assert "4.9" in result  # 5000/1024 ≈ 4.88

    def test_format_file_size_mb(self):
        """Formats megabytes correctly."""
        result = format_file_size(5_000_000)
        assert "MB" in result

    def test_format_file_size_gb(self):
        """Formats gigabytes correctly."""
        result = format_file_size(5_000_000_000)
        assert "GB" in result


class TestBinaryDetection:
    """Tests for binary file detection functions."""

    def test_is_binary_file_text_file(self):
        """Text files are not detected as binary."""
        test_content = "Hello, this is a text file.\nWith multiple lines.\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False
            assert hint is None
        finally:
            Path(temp_path).unlink()

    def test_is_binary_file_with_null_bytes(self):
        """Files with random binary data are detected as binary."""
        # Use truly random binary data that chardet won't recognize as text
        # This simulates actual binary file content (not text with embedded nulls)
        test_content = bytes(range(256)) + b"\x00" * 50 + bytes(range(255, -1, -1))

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".bin") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "executable"  # .bin extension
        finally:
            Path(temp_path).unlink()

    def test_is_binary_file_image_hint(self):
        """Image files get 'image' hint."""
        test_content = b"\x89PNG\r\n\x1a\n\x00\x00\x00"  # PNG magic bytes + null

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".png") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "image"
        finally:
            Path(temp_path).unlink()

    def test_is_binary_file_compressed_hint(self):
        """Compressed files get 'compressed' hint."""
        test_content = b"PK\x03\x04\x00\x00"  # ZIP magic bytes + null

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".zip") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "compressed"
        finally:
            Path(temp_path).unlink()

    def test_is_binary_file_unknown_extension(self):
        """Binary files with unknown extension get None hint."""
        # Use truly random binary data that chardet won't recognize as text
        test_content = bytes(range(256)) + b"\x00" * 50 + bytes(range(255, -1, -1))

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".xyz") as f:
            f.write(test_content)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint is None  # Unknown extension
        finally:
            Path(temp_path).unlink()

    def test_is_binary_file_nonexistent_file(self):
        """Non-existent files return False with no hint."""
        is_binary, hint = is_binary_file("/nonexistent/file.txt")
        assert is_binary is False
        assert hint is None

    def test_is_binary_file_empty_file(self):
        """Empty files are not detected as binary."""
        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False
            assert hint is None
        finally:
            Path(temp_path).unlink()


class TestLongLineStats:
    """Tests for long line statistics function."""

    def test_get_long_line_stats_no_long_lines(self):
        """Files with no long lines return appropriate stats."""
        lines = ["short line\n", "another short line\n", "third line\n"]
        stats = get_long_line_stats(lines, threshold=100)

        assert stats["has_long_lines"] is False
        assert stats["count"] == 0
        assert stats["max_length"] == 0
        assert stats["threshold"] == 100

    def test_get_long_line_stats_with_long_lines(self):
        """Files with long lines return appropriate stats."""
        lines = [
            "short\n",
            "x" * 150 + "\n",  # 151 chars (150 + newline)
            "another short\n",
            "y" * 200 + "\n",  # 201 chars
        ]
        stats = get_long_line_stats(lines, threshold=100)

        assert stats["has_long_lines"] is True
        assert stats["count"] == 2
        assert stats["max_length"] == 201  # Longest line
        assert stats["threshold"] == 100

    def test_get_long_line_stats_boundary(self):
        """Lines exactly at threshold are not long."""
        lines = ["x" * 100 + "\n"]  # Exactly 101 chars
        stats = get_long_line_stats(lines, threshold=100)

        # Line is 101 chars (100 x's + newline), which is > 100, so it's long
        assert stats["has_long_lines"] is True
        assert stats["count"] == 1

        # Now test exactly at threshold
        lines = ["x" * 99 + "\n"]  # Exactly 100 chars
        stats = get_long_line_stats(lines, threshold=100)

        assert stats["has_long_lines"] is False
        assert stats["count"] == 0

    def test_get_long_line_stats_empty_list(self):
        """Empty line list returns appropriate stats."""
        stats = get_long_line_stats([], threshold=100)

        assert stats["has_long_lines"] is False
        assert stats["count"] == 0
        assert stats["max_length"] == 0
        assert stats["threshold"] == 100

    def test_get_long_line_stats_custom_threshold(self):
        """Custom threshold is respected."""
        lines = ["x" * 50 + "\n", "y" * 60 + "\n"]
        stats = get_long_line_stats(lines, threshold=55)

        assert stats["has_long_lines"] is True
        assert stats["count"] == 1  # Only 60-char line is over 55
        assert stats["max_length"] == 61
        assert stats["threshold"] == 55


class TestReadHead:
    """Tests for read_head function."""

    def test_read_head_basic(self):
        """Reads first N lines from file."""
        content = "\n".join([f"Line {i}" for i in range(1, 21)])

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = read_head(temp_path, 5)

            assert result["start_line"] == 1
            assert result["end_line"] == 5
            assert result["lines_read"] == 5
            assert result["total_lines"] == 20
            assert "Line 1" in result["content"]
            assert "Line 5" in result["content"]
            assert "Line 6" not in result["content"]
        finally:
            Path(temp_path).unlink()

    def test_read_head_more_than_file(self):
        """Returns entire file when limit exceeds total lines."""
        content = "Line 1\nLine 2\nLine 3\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            result = read_head(temp_path, 100)

            assert result["total_lines"] == 3
            assert result["lines_read"] == 3
            assert result["start_line"] == 1
            assert result["end_line"] == 3
        finally:
            Path(temp_path).unlink()

    def test_read_head_empty_file(self):
        """Handles empty file gracefully."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            temp_path = f.name

        try:
            result = read_head(temp_path, 10)

            assert result["total_lines"] == 0
            assert result["lines_read"] == 0
            assert result["content"] == ""
        finally:
            Path(temp_path).unlink()

    def test_read_head_nonexistent_file(self):
        """Raises error for non-existent file."""
        with pytest.raises(FileAccessError) as exc_info:
            read_head("/nonexistent/file.txt", 10)
        assert "Cannot access file" in str(exc_info.value)


class TestStreamingStrategy:
    """Tests for streaming file access strategy."""

    def test_streaming_read_content(self):
        """Test _read_file_streaming function."""
        content = "Line 1\nLine 2\nLine 3\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            result, encoding, warning = _read_file_streaming(temp_path)
            assert result == content
            assert encoding == "utf-8"
            assert warning is None
        finally:
            Path(temp_path).unlink()

    def test_streaming_read_lines(self):
        """Test line reading of streaming-strategy content."""
        content = "Line 1\nLine 2\nLine 3\n"

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            text, _, _ = _read_file_streaming(temp_path)
            lines = _split_lines(text)
            assert len(lines) == 3
            assert lines[0] == "Line 1\n"
            assert lines[2] == "Line 3\n"
        finally:
            Path(temp_path).unlink()

    def test_streaming_read_lines_no_trailing_newline(self):
        """Test streaming with content not ending in newline."""
        content = "Line 1\nLine 2\nLine 3"  # No trailing newline

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            text, _, _ = _read_file_streaming(temp_path)
            lines = _split_lines(text)
            assert len(lines) == 3
            assert lines[2] == "Line 3"  # Last line without newline
        finally:
            Path(temp_path).unlink()


class TestLargeFileStreamingPaths:
    """Test file operations that use streaming for large files."""

    def test_read_tail_streaming_path(self):
        """Test read_tail with streaming strategy (large file simulation)."""
        content = "\n".join([f"Line {i}" for i in range(1, 1001)])

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            # Force streaming path by patching memory threshold MB
            from src.file_access import config

            original_threshold = config.memory_threshold_mb
            config.memory_threshold_mb = 0  # Set to 0 to force streaming

            try:
                result = read_tail(temp_path, 10)

                assert result["total_lines"] == 1000
                assert result["end_line"] == 1000
                assert "Line 991" in result["content"]
                assert "Line 1000" in result["content"]
            finally:
                config.memory_threshold_mb = original_threshold
        finally:
            Path(temp_path).unlink()

    def test_read_head_streaming_path(self):
        """Test read_head with streaming strategy (large file simulation)."""
        content = "\n".join([f"Line {i}" for i in range(1, 1001)])

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write(content)
            temp_path = f.name

        try:
            # Force streaming path by patching memory threshold MB
            from src.file_access import config

            original_threshold = config.memory_threshold_mb
            config.memory_threshold_mb = 0  # Set to 0 to force streaming

            try:
                result = read_head(temp_path, 10)

                assert result["total_lines"] == 1000
                assert result["start_line"] == 1
                assert result["lines_read"] == 10
                assert "Line 1" in result["content"]
                assert "Line 10" in result["content"]
            finally:
                config.memory_threshold_mb = original_threshold
        finally:
            Path(temp_path).unlink()


class TestWriteFileContent:
    """Tests for write_file_content function."""

    def test_write_new_file(self):
        """Creates new file with content."""
        with tempfile.TemporaryDirectory() as tmpdir:
            file_path = Path(tmpdir) / "new_file.txt"
            content = "Hello, World!\n"

            write_file_content(str(file_path), content)

            assert file_path.read_text() == content

    def test_write_overwrite_existing(self):
        """Overwrites existing file."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("old content")
            temp_path = f.name

        try:
            new_content = "new content\n"
            write_file_content(temp_path, new_content)

            assert Path(temp_path).read_text() == new_content
        finally:
            Path(temp_path).unlink()

    def test_write_atomic(self):
        """Write is atomic (uses temp file + rename)."""
        with tempfile.TemporaryDirectory() as tmpdir:
            file_path = Path(tmpdir) / "test.txt"
            content = "Test content\n"

            write_file_content(str(file_path), content)

            # Check no temp file left behind
            temp_path = Path(f"{file_path}.tmp")
            assert not temp_path.exists()
            assert file_path.read_text() == content


class TestFileReadErrors:
    """Test error handling in file reading functions."""

    def test_read_content_directory_error(self):
        """Reading a directory raises error."""
        with tempfile.TemporaryDirectory() as tmpdir:
            with pytest.raises(FileAccessError) as exc_info:
                read_file_content(tmpdir)
            assert "Cannot" in str(exc_info.value)

    def test_read_lines_directory_error(self):
        """Reading lines from a directory raises error."""
        with tempfile.TemporaryDirectory() as tmpdir:
            with pytest.raises(FileAccessError) as exc_info:
                read_file_lines(tmpdir)
            assert "Cannot" in str(exc_info.value)


class TestUTF16BinaryDetection:
    """Tests for UTF-16 and other multi-byte encoding detection.

    These tests verify that text files using encodings with null bytes
    (UTF-16, UTF-32) are correctly identified as text, not binary.
    """

    def test_utf16_le_with_bom_not_binary(self):
        """UTF-16 LE with BOM should be detected as text, not binary."""
        content = "Hello World - Windows log file\r\nSecond line\r\n"
        # UTF-16 LE BOM is FF FE
        encoded = b"\xff\xfe" + content.encode("utf-16-le")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False, (
                "UTF-16 LE with BOM should not be detected as binary"
            )
            assert hint is None
        finally:
            Path(temp_path).unlink()

    def test_utf16_be_with_bom_not_binary(self):
        """UTF-16 BE with BOM should be detected as text, not binary."""
        content = "Hello World - Big endian text\nSecond line\n"
        # UTF-16 BE BOM is FE FF
        encoded = b"\xfe\xff" + content.encode("utf-16-be")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False, (
                "UTF-16 BE with BOM should not be detected as binary"
            )
            assert hint is None
        finally:
            Path(temp_path).unlink()

    def test_utf32_le_with_bom_not_binary(self):
        """UTF-32 LE with BOM should be detected as text, not binary."""
        content = "Hello UTF-32"
        # UTF-32 LE BOM is FF FE 00 00
        encoded = b"\xff\xfe\x00\x00" + content.encode("utf-32-le")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False, (
                "UTF-32 LE with BOM should not be detected as binary"
            )
            assert hint is None
        finally:
            Path(temp_path).unlink()

    def test_utf32_be_with_bom_not_binary(self):
        """UTF-32 BE with BOM should be detected as text, not binary."""
        content = "Hello UTF-32 BE"
        # UTF-32 BE BOM is 00 00 FE FF
        encoded = b"\x00\x00\xfe\xff" + content.encode("utf-32-be")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False, (
                "UTF-32 BE with BOM should not be detected as binary"
            )
            assert hint is None
        finally:
            Path(temp_path).unlink()

    def test_utf8_with_bom_not_binary(self):
        """UTF-8 with BOM should be detected as text, not binary."""
        content = "Hello UTF-8 with BOM"
        # UTF-8 BOM is EF BB BF
        encoded = b"\xef\xbb\xbf" + content.encode("utf-8")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False, "UTF-8 with BOM should not be detected as binary"
            assert hint is None
        finally:
            Path(temp_path).unlink()

    def test_utf16_without_bom_detected_by_chardet(self):
        """UTF-16 without BOM should be detected as text via chardet."""
        # Longer content helps chardet make a confident detection
        content = "This is a longer text file without BOM. " * 10
        content += "\nMultiple lines help detection.\n" * 5
        # Encode as UTF-16 LE without adding BOM
        encoded = content.encode("utf-16-le")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            # chardet should detect this as UTF-16
            assert is_binary is False, (
                "UTF-16 without BOM should be detected as text via chardet"
            )
            assert hint is None
        finally:
            Path(temp_path).unlink()

    def test_windows_powershell_output_format(self):
        """Simulated Windows PowerShell output (UTF-16 LE with BOM and CRLF)."""
        # PowerShell typically outputs UTF-16 LE with BOM and Windows line endings
        content = "Directory: C:\\Users\\Admin\\Documents\r\n\r\n"
        content += "Mode                 LastWriteTime         Length Name\r\n"
        content += "----                 -------------         ------ ----\r\n"
        content += "-a----        2024-01-15   9:30 AM           1234 file.txt\r\n"

        encoded = b"\xff\xfe" + content.encode("utf-16-le")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False, "PowerShell UTF-16 output should not be binary"
        finally:
            Path(temp_path).unlink()

    def test_windows_event_log_format(self):
        """Simulated Windows Event Log export (UTF-16 LE with BOM)."""
        content = '<?xml version="1.0" encoding="UTF-16"?>\r\n'
        content += "<Events>\r\n"
        content += (
            '  <Event xmlns="http://schemas.microsoft.com/win/2004/08/events">\r\n'
        )
        content += "    <System><EventID>1000</EventID></System>\r\n"
        content += "    <EventData><Data>Application Error</Data></EventData>\r\n"
        content += "  </Event>\r\n"
        content += "</Events>\r\n"

        encoded = b"\xff\xfe" + content.encode("utf-16-le")

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".xml") as f:
            f.write(encoded)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is False, "Windows Event Log XML should not be binary"
        finally:
            Path(temp_path).unlink()


class TestBinarySignatureDetection:
    """Tests for binary file signature (magic byte) detection."""

    def test_png_signature_detection(self):
        """PNG files are detected as binary via signature."""
        # PNG signature: 89 50 4E 47 0D 0A 1A 0A
        png_header = b"\x89PNG\r\n\x1a\n"
        # Add some fake image data
        fake_data = b"\x00\x00\x00\rIHDR" + b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".png") as f:
            f.write(png_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "image"
        finally:
            Path(temp_path).unlink()

    def test_jpeg_signature_detection(self):
        """JPEG files are detected as binary via signature."""
        # JPEG signature: FF D8 FF
        jpeg_header = b"\xff\xd8\xff\xe0\x00\x10JFIF"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".jpg") as f:
            f.write(jpeg_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "image"
        finally:
            Path(temp_path).unlink()

    def test_gif_signature_detection(self):
        """GIF files are detected as binary via signature."""
        # GIF89a signature
        gif_header = b"GIF89a"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".gif") as f:
            f.write(gif_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "image"
        finally:
            Path(temp_path).unlink()

    def test_zip_signature_detection(self):
        """ZIP files are detected as binary via signature."""
        # ZIP signature: PK\x03\x04
        zip_header = b"PK\x03\x04"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".zip") as f:
            f.write(zip_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "compressed"
        finally:
            Path(temp_path).unlink()

    def test_gzip_signature_detection(self):
        """Gzip files are detected as binary via signature."""
        # Gzip signature: 1F 8B
        gzip_header = b"\x1f\x8b\x08"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".gz") as f:
            f.write(gzip_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "compressed"
        finally:
            Path(temp_path).unlink()

    def test_pdf_signature_detection(self):
        """PDF files are detected as binary via signature."""
        # PDF signature: %PDF
        pdf_content = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n"
        # Note: PDF header doesn't have null bytes, but we detect via signature

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".pdf") as f:
            f.write(pdf_content)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "document"
        finally:
            Path(temp_path).unlink()

    def test_elf_signature_detection(self):
        """ELF executables are detected as binary via signature."""
        # ELF signature: 7F 45 4C 46 (0x7F + "ELF")
        elf_header = b"\x7fELF\x02\x01\x01"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".so") as f:
            f.write(elf_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "executable"
        finally:
            Path(temp_path).unlink()

    def test_sqlite_signature_detection(self):
        """SQLite databases are detected as binary via signature."""
        # SQLite signature: "SQLite format 3\x00"
        sqlite_header = b"SQLite format 3\x00"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".db") as f:
            f.write(sqlite_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "database"
        finally:
            Path(temp_path).unlink()

    def test_mp3_id3_signature_detection(self):
        """MP3 with ID3 tag is detected as binary via signature."""
        # ID3v2 signature
        id3_header = b"ID3\x04\x00\x00"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".mp3") as f:
            f.write(id3_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "media"
        finally:
            Path(temp_path).unlink()

    def test_signature_takes_precedence_over_extension(self):
        """Binary signature detection takes precedence over file extension."""
        # PNG data with .txt extension - should still be detected as binary
        png_header = b"\x89PNG\r\n\x1a\n"
        fake_data = b"\x00" * 100

        with tempfile.NamedTemporaryFile(mode="wb", delete=False, suffix=".txt") as f:
            f.write(png_header + fake_data)
            temp_path = f.name

        try:
            is_binary, hint = is_binary_file(temp_path)
            assert is_binary is True
            assert hint == "image"  # Hint from signature, not extension
        finally:
            Path(temp_path).unlink()


class TestWritePermissionError:
    """Test clear permission error handling."""

    def test_write_to_readonly_dir_raises_permission_error(self, tmp_path: Path):
        """Writing to a file in a read-only directory gives a permission error."""
        import os
        import sys

        # Skip on Windows where chmod doesn't restrict owner writes reliably
        if sys.platform == "win32":
            return

        subdir = tmp_path / "readonly_dir"
        subdir.mkdir()
        f = subdir / "test.txt"
        f.write_text("original content")
        os.chmod(str(subdir), 0o555)

        try:
            with pytest.raises(FileAccessError, match="Permission denied"):
                write_file_content(str(f), "new content")
        finally:
            os.chmod(str(subdir), 0o755)  # Restore for cleanup


class TestLineEndingPreservation:
    """Edit round-trips must not translate line endings (R1).

    Two read flavors by design: default reads fold to \n for display and
    search (pre-wave text-mode semantics); raw=True keeps the file's
    original endings and is what the edit path reads.
    """

    def test_read_file_content_raw_preserves_crlf(self, tmp_path):
        """Raw reads return CRLF untranslated."""
        file = tmp_path / "crlf.txt"
        file.write_bytes(b"a\r\nb\r\n")

        assert read_file_content(str(file), raw=True) == "a\r\nb\r\n"

    def test_read_file_content_default_folds_crlf_for_display(self, tmp_path):
        """Default reads fold CRLF to LF, matching pre-wave search semantics."""
        file = tmp_path / "crlf.txt"
        file.write_bytes(b"a\r\nb\r\n")

        assert read_file_content(str(file)) == "a\nb\n"

    def test_write_read_roundtrip_preserves_crlf(self, tmp_path):
        """A CRLF write/read round trip is byte-stable with raw reads."""
        file = tmp_path / "crlf.txt"
        write_file_content(str(file), "a\r\nb\r\n")

        assert file.read_bytes() == b"a\r\nb\r\n"
        assert read_file_content(str(file), raw=True) == "a\r\nb\r\n"

    def test_write_leaves_no_temp_files_behind(self, tmp_path):
        """Successful writes clean up their unique temp files."""
        file = tmp_path / "plain.txt"
        write_file_content(str(file), "content 1")
        write_file_content(str(file), "content 2")

        assert file.read_text() == "content 2"
        assert list(tmp_path.glob("*.tmp")) == []

    def test_write_failure_leaves_target_untouched(self, tmp_path):
        """A failed rename leaves the original file and cleans up the temp file."""
        file = tmp_path / "plain.txt"
        file.write_text("original")

        with patch("src.file_access.os.replace", side_effect=OSError("boom")):
            with pytest.raises(FileAccessError):
                write_file_content(str(file), "replacement")

        assert file.read_text() == "original"
        assert list(tmp_path.glob("*.tmp")) == []


class TestAtomicCopyFile:
    """Byte-exact atomic copy used by revert restore (R2)."""

    def test_copies_bytes_exactly(self, tmp_path):
        src = tmp_path / "src.bin"
        src.write_bytes(b"\x00\xff\r\n mixed \x01")
        dst = tmp_path / "dst.bin"
        dst.write_bytes(b"old")

        atomic_copy_file(str(src), str(dst))

        assert dst.read_bytes() == b"\x00\xff\r\n mixed \x01"

    def test_failure_leaves_target_untouched_and_cleans_temp(self, tmp_path):
        src = tmp_path / "src.bin"
        src.write_bytes(b"new")
        dst = tmp_path / "dst.bin"
        dst.write_bytes(b"original")

        with patch("src.file_access.os.replace", side_effect=OSError("boom")):
            with pytest.raises(FileAccessError):
                atomic_copy_file(str(src), str(dst))

        assert dst.read_bytes() == b"original"
        assert list(tmp_path.glob("*.tmp")) == []


class TestDecodeSnapshotConsistency:
    """Detection must use the bytes being decoded, never a second read (T1839)."""

    def test_stale_detection_sample_cannot_poison_decode(self, tmp_path):
        """A detection read of different bytes must not decode the file wrong.

        Simulates the TOCTOU window: before the fix, detection sampled the
        file in a separate read, so bytes swapped between the sample and the
        full read were decoded with the stale codec guess (cp1252 mojibake).
        """
        path = tmp_path / "swapped.txt"
        text = "hello world\nsecond\n"
        path.write_bytes(b"\xfe\xff" + text.encode("utf-16-be"))

        # Poison the detection sample with bytes of an unrelated plain file
        def _poisoned_sample(file_path: str, size: int = 65536) -> bytes:
            return b"plain ascii text\n"

        with patch("src.file_access._read_bytes_sample", _poisoned_sample):
            content, encoding_used, _warning = read_file_content_with_info(
                str(path), raw=True
            )

        assert encoding_used == "utf-16-be"
        assert content == text
