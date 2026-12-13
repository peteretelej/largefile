"""Unit tests for raw-byte SHA-256 content_hash across read tools."""

import hashlib
from pathlib import Path
from unittest.mock import patch

from src.config import config
from src.tools import get_overview, read_content, read_enclosing


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class TestContentHash:
    def test_all_read_tools_return_matching_full_sha256(self, tmp_path: Path):
        path = tmp_path / "sample.py"
        path.write_bytes(b"def greet():\n    return 'hi'\n\n# tail\n")
        expected = _sha256(path)
        assert len(expected) == 64

        overview = get_overview(str(path))
        lines = read_content(str(path), offset=1, limit=10, mode="lines")
        semantic = read_content(str(path), offset=2, mode="semantic")
        head = read_content(str(path), limit=2, mode="head")
        tail = read_content(str(path), limit=2, mode="tail")
        enclosing = read_enclosing(str(path), line=2)
        fallback = read_enclosing(str(path), line=4)

        for response in (overview, lines, semantic, head, tail, enclosing, fallback):
            assert response["content_hash"] == expected

    def test_hash_reflects_raw_bytes_for_crlf_and_bom(self, tmp_path: Path):
        path = tmp_path / "win.md"
        raw = b"\xef\xbb\xbf# Title\r\n\r\nbody\r\n"
        path.write_bytes(raw)
        expected = hashlib.sha256(raw).hexdigest()
        # Differs from LF-normalized UTF-8 without BOM
        assert expected != hashlib.sha256(b"# Title\n\nbody\n").hexdigest()

        assert get_overview(str(path))["content_hash"] == expected
        assert read_content(str(path), mode="lines")["content_hash"] == expected
        assert read_content(str(path), mode="head", limit=2)["content_hash"] == expected
        assert read_content(str(path), mode="tail", limit=2)["content_hash"] == expected
        assert read_enclosing(str(path), line=3)["content_hash"] == expected

    def test_streaming_tail_and_head_hash_with_encoding_fallback(self, tmp_path: Path):
        path = tmp_path / "legacy.log"
        # UTF-8 fails late in the file; cp1252 retry must still hash raw bytes once
        raw = b"ok line\n" * 50 + b"caf\xe9 entry\r\n"
        path.write_bytes(raw)
        expected = hashlib.sha256(raw).hexdigest()

        # Force streaming path (>= memory_threshold) for tail/head
        with patch.object(config, "memory_threshold_mb", 0):
            tail = read_content(str(path), limit=5, mode="tail")
            head = read_content(str(path), limit=5, mode="head")

        assert tail["content_hash"] == expected
        assert head["content_hash"] == expected
        assert "encoding_warning" in tail
        assert "encoding_warning" in head

    def test_empty_file_hash(self, tmp_path: Path):
        path = tmp_path / "empty.txt"
        path.write_bytes(b"")
        expected = hashlib.sha256(b"").hexdigest()

        assert get_overview(str(path))["content_hash"] == expected
        assert read_content(str(path), mode="lines")["content_hash"] == expected
        assert read_content(str(path), mode="head")["content_hash"] == expected
        assert read_content(str(path), mode="tail")["content_hash"] == expected

    def test_hash_changes_on_single_byte_edit(self, tmp_path: Path):
        path = tmp_path / "rules.md"
        path.write_text("# Rule\n\nvalue = 1\n")
        before = get_overview(str(path))["content_hash"]

        path.write_text("# Rule\n\nvalue = 2\n")
        after = read_content(str(path), offset=1, limit=5)["content_hash"]

        assert before != after
        assert after == _sha256(path)

    def test_binary_overview_returns_null_hash_and_explains_why(self, tmp_path: Path):
        path = tmp_path / "image.png"
        path.write_bytes(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)
        result = get_overview(str(path))

        assert result["is_binary"] is True
        assert result["content_hash"] is None
        assert "Binary file" in result["warning"]
        assert "content_hash" in result["warning"]
