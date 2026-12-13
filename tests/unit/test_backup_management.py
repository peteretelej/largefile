"""Backup management unit tests.

Tests for backup naming, listing, and cleanup functionality.
"""

import os
import tempfile
from pathlib import Path
from unittest.mock import patch

import pytest

from src.file_access import (
    atomic_copy_file,
    cleanup_old_backups,
    create_backup,
    get_backup_filename,
    get_backup_pattern,
    list_backups,
    write_file_content,
)


class TestBackupNaming:
    """Test backup naming convention."""

    def test_backup_naming_unique_per_path(self):
        """Same filename in different paths get different hashes."""
        path1 = os.path.abspath("/home/user/project1/config.py")
        path2 = os.path.abspath("/home/user/project2/config.py")

        pattern1 = get_backup_pattern(path1)
        pattern2 = get_backup_pattern(path2)

        # Both should have same basename
        assert pattern1.startswith("config.py.")
        assert pattern2.startswith("config.py.")

        # But different path hashes
        assert pattern1 != pattern2

    def test_backup_filename_format(self):
        """Backup filename follows {name}.{hash}.{nanosecond timestamp} format."""
        path = os.path.abspath("/home/user/myfile.py")
        filename = get_backup_filename(path)

        parts = filename.split(".")
        assert len(parts) == 4  # myfile.py.{hash}.{timestamp}
        assert parts[0] == "myfile"
        assert parts[1] == "py"
        assert len(parts[2]) == 8  # 8-char hash
        timestamp = int(parts[3])
        assert timestamp > 1_000_000_000_000  # epoch nanoseconds, not seconds

    def test_backup_filename_unique_same_second(self):
        """Frozen clock still yields distinct, strictly increasing timestamps."""
        path = os.path.abspath("/home/user/myfile.py")
        with patch(
            "src.file_access.time.time_ns", return_value=1_700_000_000_123_456_789
        ):
            name1 = get_backup_filename(path)
            name2 = get_backup_filename(path)

        assert name1 != name2
        assert int(name1.rsplit(".", 1)[1]) < int(name2.rsplit(".", 1)[1])

    def test_backup_pattern_format(self):
        """Backup pattern follows {name}.{hash}.* format."""
        path = os.path.abspath("/home/user/myfile.py")
        pattern = get_backup_pattern(path)

        assert pattern.startswith("myfile.py.")
        assert pattern.endswith(".*")
        # Extract hash (between basename and .*)
        hash_part = pattern[len("myfile.py.") : -2]  # Remove ".*" suffix
        assert len(hash_part) == 8


class TestListBackups:
    """Test backup listing functionality."""

    def test_list_backups_newest_first(self):
        """Backups sorted by timestamp descending."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("test content")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create multiple backups; strictly increasing nanosecond
                # IDs (B2 fix) guarantee distinct, orderable timestamps
                create_backup(temp_path)
                create_backup(temp_path)
                create_backup(temp_path)

                backups = list_backups(temp_path)

                assert len(backups) >= 3
                # Should be newest first
                assert int(backups[0].id) > int(backups[1].id)
                assert int(backups[1].id) > int(backups[2].id)

        Path(temp_path).unlink()

    def test_list_backups_empty_when_no_backups(self):
        """Returns empty list when no backups exist."""
        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir

                backups = list_backups(os.path.abspath("/nonexistent/file.txt"))
                assert backups == []

    def test_list_backups_returns_backup_info(self):
        """Backup list contains BackupInfo objects with correct fields."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("test content for backup")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                create_backup(temp_path)
                backups = list_backups(temp_path)

                assert len(backups) == 1
                backup = backups[0]

                assert backup.id.isdigit()  # Unix timestamp string
                assert "T" in backup.timestamp  # ISO 8601 format
                assert backup.size > 0
                assert Path(backup.path).exists()

        Path(temp_path).unlink()

    def test_same_second_backups_are_distinct_and_restorable(self):
        """Two create_backup calls in one simulated second produce two backups (B2)."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("version 1")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                with patch(
                    "src.file_access.time.time_ns",
                    return_value=1_700_000_000_123_456_789,
                ):
                    backup1 = create_backup(temp_path)
                    Path(temp_path).write_text("version 2")
                    backup2 = create_backup(temp_path)

                assert backup1.id != backup2.id
                assert int(backup2.id) > int(backup1.id)

                # Both backups hold their own content and are restorable
                assert Path(backup1.path).read_text() == "version 1"
                assert Path(backup2.path).read_text() == "version 2"

                backups = list_backups(temp_path)
                assert {b.id for b in backups} == {backup1.id, backup2.id}

        Path(temp_path).unlink()


class TestCleanupBackups:
    """Test backup cleanup functionality."""

    def test_cleanup_old_backups(self):
        """Deletes oldest when exceeding max_backups."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("test content")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 100  # High limit for creation
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create 5 backups
                for _ in range(5):
                    create_backup(temp_path)

                backups_before = list_backups(temp_path)
                assert len(backups_before) == 5

                # Cleanup to max 2
                deleted = cleanup_old_backups(temp_path, max_backups=2)

                assert deleted == 3
                backups_after = list_backups(temp_path)
                assert len(backups_after) == 2

                # Should keep the 2 newest
                assert backups_after[0].id == backups_before[0].id
                assert backups_after[1].id == backups_before[1].id

        Path(temp_path).unlink()

    def test_cleanup_no_action_when_under_limit(self):
        """No deletion when backups count is within limit."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("test content")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create 2 backups
                create_backup(temp_path)
                create_backup(temp_path)

                # Cleanup with max 5
                deleted = cleanup_old_backups(temp_path, max_backups=5)

                assert deleted == 0
                backups = list_backups(temp_path)
                assert len(backups) == 2

        Path(temp_path).unlink()


class TestCreateBackupWithCleanup:
    """Test that create_backup triggers automatic cleanup."""

    def test_create_backup_triggers_cleanup(self):
        """Cleanup runs automatically on create when over limit."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("test content")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 3
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create more backups than limit
                for _ in range(5):
                    create_backup(temp_path)

                backups = list_backups(temp_path)
                # Should have been cleaned up to max_backups
                assert len(backups) == 3

        Path(temp_path).unlink()

    def test_create_backup_returns_backup_info(self):
        """create_backup returns BackupInfo object."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("test content for backup")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                backup_info = create_backup(temp_path)

                assert backup_info.id.isdigit()
                assert "T" in backup_info.timestamp
                assert backup_info.size > 0
                assert Path(backup_info.path).exists()

                # Verify backup content matches original
                assert Path(backup_info.path).read_text() == "test content for backup"

        Path(temp_path).unlink()


class TestBackupEdgeCases:
    """Test backup edge cases and error handling."""

    def test_list_backups_skips_malformed_files(self):
        """list_backups gracefully skips malformed backup filenames."""
        with tempfile.TemporaryDirectory() as backup_dir:
            # Create malformed backup files that don't match expected format
            Path(backup_dir, "file.txt.abcd1234").touch()  # Missing timestamp
            Path(
                backup_dir, "file.txt.abcd1234.notanumber"
            ).touch()  # Invalid timestamp
            Path(backup_dir, "randomfile.txt").touch()  # No hash at all

            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir

                # Should return empty list, not crash
                backups = list_backups(os.path.abspath("/some/path/file.txt"))
                assert backups == []

    def test_list_backups_filters_by_file_path(self):
        """list_backups only returns backups for the specific file."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("test content")
            temp_path = f.name

        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".py") as f2:
            f2.write("other content")
            other_path = f2.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create backups for both files
                create_backup(temp_path)
                create_backup(other_path)

                # List backups for first file only
                backups = list_backups(temp_path)

                # Should only have backup for temp_path
                assert len(backups) == 1

        Path(temp_path).unlink()
        Path(other_path).unlink()


class TestSpecialFilenameAndSymlinkSafety:
    """Regressions for glob-metacharacter filenames, Windows case hashing, and symlinks."""

    def test_bracket_filename_backups_list_and_cleanup(self, tmp_path):
        """Files named like Next.js dynamic routes ([id].tsx) list and prune backups."""
        target = tmp_path / "[id].tsx"
        backup_dir = tmp_path / "backups"
        target.write_text("export default 1\n", encoding="utf-8")

        with patch("src.file_access.config") as mock_config:
            mock_config.backup_dir = str(backup_dir)
            mock_config.max_backups = 2
            mock_config.memory_threshold = 50 * 1024 * 1024

            create_backup(str(target))
            target.write_text("export default 2\n", encoding="utf-8")
            create_backup(str(target))
            target.write_text("export default 3\n", encoding="utf-8")
            create_backup(str(target))

            backups = list_backups(str(target))
            assert len(backups) == 2

    def test_backup_hash_uses_normcase_on_case_insensitive_paths(self):
        """Paths differing only by case hash identically when os.path.normcase folds case."""
        if os.path.normcase("A") == "A":
            pytest.skip("Platform filesystem paths are case-sensitive")

        p_lower = r"d:\project\file.py"
        p_upper = r"D:\Project\FILE.PY"
        assert (
            get_backup_pattern(p_lower).split(".")[-2]
            == get_backup_pattern(p_upper).split(".")[-2]
        )
        assert (
            get_backup_filename(p_lower).split(".")[-2]
            == get_backup_filename(p_upper).split(".")[-2]
        )

    def test_write_and_atomic_copy_preserve_symlink(self, tmp_path):
        """Atomic write and atomic copy update the symlink target without replacing the link."""
        real_target = tmp_path / "real.txt"
        real_target.write_text("original\n", encoding="utf-8")
        link = tmp_path / "link.txt"
        try:
            link.symlink_to(real_target)
        except OSError:
            pytest.skip("Symlink creation requires elevated privileges on this host")

        write_file_content(str(link), "updated\n", encoding="utf-8")
        assert link.is_symlink()
        assert real_target.read_text(encoding="utf-8") == "updated\n"

        src_copy = tmp_path / "backup.txt"
        src_copy.write_text("restored\n", encoding="utf-8")
        atomic_copy_file(str(src_copy), str(link))
        assert link.is_symlink()
        assert real_target.read_text(encoding="utf-8") == "restored\n"
