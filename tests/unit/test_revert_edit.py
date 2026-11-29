"""revert_edit tool unit tests.

Tests for reverting files to backup states.
"""

import tempfile
import time
from pathlib import Path
from unittest.mock import patch

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from src.exceptions import FileAccessError
from src.file_access import atomic_copy_file, create_backup, list_backups
from src.tools import revert_edit


class TestRevertToLatest:
    """Test reverting to most recent backup."""

    def test_revert_to_latest(self):
        """backup_id=None uses most recent backup."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("original content")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create initial backup
                create_backup(temp_path)

                # Modify file
                Path(temp_path).write_text("modified content")
                time.sleep(1.1)  # Ensure different timestamp

                # Revert to latest (only backup)
                with patch("src.tools.config", mock_config):
                    result = revert_edit(temp_path)

                assert result["success"] is True
                assert result["reverted_to"] is not None
                assert result["current_saved_as"] is not None
                assert Path(temp_path).read_text() == "original content"

        Path(temp_path).unlink(missing_ok=True)


class TestRevertToSpecific:
    """Test reverting to a specific backup."""

    def test_revert_to_specific_backup(self):
        """Reverts to specified backup_id."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("version 1")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create first backup (version 1)
                backup1 = create_backup(temp_path)

                # Modify and create second backup (version 2)
                time.sleep(1.1)
                Path(temp_path).write_text("version 2")
                create_backup(temp_path)

                # Modify to version 3
                time.sleep(1.1)
                Path(temp_path).write_text("version 3")

                # Revert specifically to version 1
                with patch("src.tools.config", mock_config):
                    result = revert_edit(temp_path, backup_id=backup1.id)

                assert result["success"] is True
                assert result["reverted_to"]["id"] == backup1.id
                assert Path(temp_path).read_text() == "version 1"

        Path(temp_path).unlink(missing_ok=True)


class TestRevertPreservesCurrent:
    """Test that current state is preserved before revert."""

    def test_revert_preserves_current_state(self):
        """Current state saved before revert."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("original")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create backup
                create_backup(temp_path)

                # Modify file
                Path(temp_path).write_text("modified state")
                time.sleep(1.1)

                # Revert
                with patch("src.tools.config", mock_config):
                    result = revert_edit(temp_path)

                assert result["success"] is True
                assert result["current_saved_as"] is not None

                # Verify the pre-revert state was backed up
                saved_backup_path = result["current_saved_as"]["path"]
                assert Path(saved_backup_path).read_text() == "modified state"

        Path(temp_path).unlink(missing_ok=True)


class TestRevertErrors:
    """Test error conditions for revert_edit."""

    def test_revert_no_backups(self):
        """Raises ToolError when no backups exist."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("content")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10

                with patch("src.tools.config", mock_config):
                    with pytest.raises(ToolError, match="No backups found"):
                        revert_edit(temp_path)

        Path(temp_path).unlink(missing_ok=True)

    def test_revert_invalid_backup_id(self):
        """Raises ToolError with available backups for invalid backup_id."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("content")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create a backup
                create_backup(temp_path)

                # Try to revert to non-existent backup
                with patch("src.tools.config", mock_config):
                    with pytest.raises(ToolError, match="9999999999 not found"):
                        revert_edit(temp_path, backup_id="9999999999")

        Path(temp_path).unlink(missing_ok=True)

    def test_revert_nonexistent_file(self):
        """Raises ToolError for missing file."""
        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir

                with patch("src.tools.config", mock_config):
                    with pytest.raises(ToolError, match="does not exist"):
                        revert_edit("/nonexistent/path/file.txt")


class TestRevertUpdatesBackupList:
    """Test that available_backups is updated after revert."""

    def test_available_backups_includes_new_backup(self):
        """available_backups includes the newly created backup of current state."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("original")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Create backup
                create_backup(temp_path)
                backups_before = list_backups(temp_path)

                # Modify and revert
                Path(temp_path).write_text("modified")
                time.sleep(1.1)

                with patch("src.tools.config", mock_config):
                    result = revert_edit(temp_path)

                # Should have one more backup (the pre-revert state)
                assert len(result["available_backups"]) == len(backups_before) + 1

        Path(temp_path).unlink(missing_ok=True)


class TestRevertAfterSameSecondEdits:
    """Regression: same-second backups must not collapse (B2)."""

    def test_revert_after_same_second_edits_restores_first_state(self):
        """Two edits within one second still leave two backups; revert hits the first."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("version 1")
            temp_path = f.name

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                # Two edits land in the same wall-clock second (frozen clock)
                with patch(
                    "src.file_access.time.time_ns",
                    return_value=1_700_000_000_123_456_789,
                ):
                    backup1 = create_backup(temp_path)
                    Path(temp_path).write_text("version 2")
                    create_backup(temp_path)

                # A third (bad) edit with no backup
                Path(temp_path).write_text("broken state")

                with patch("src.tools.config", mock_config):
                    result = revert_edit(temp_path, backup_id=backup1.id)

                assert result["success"] is True
                assert Path(temp_path).read_text() == "version 1"

        Path(temp_path).unlink(missing_ok=True)


class TestRevertAtomicRestore:
    """Restore is tmp+rename: a failed copy must not corrupt the live file."""

    def test_restore_failure_leaves_live_file_uncorrupted(self):
        """Injected restore failure raises ToolError and leaves the file intact."""
        with tempfile.NamedTemporaryFile(mode="w", delete=False, suffix=".txt") as f:
            f.write("original content")
            temp_path = f.name

        real_atomic_copy = atomic_copy_file
        calls = {"n": 0}

        def flaky_copy(source: str, target: str) -> None:
            calls["n"] += 1
            if calls["n"] == 1:
                raise FileAccessError("simulated mid-copy failure")
            real_atomic_copy(source, target)

        with tempfile.TemporaryDirectory() as backup_dir:
            with patch("src.file_access.config") as mock_config:
                mock_config.backup_dir = backup_dir
                mock_config.max_backups = 10
                mock_config.memory_threshold = 50 * 1024 * 1024

                create_backup(temp_path)
                original_backup_id = list_backups(temp_path)[0].id
                Path(temp_path).write_text("broken state")

                with patch("src.tools.config", mock_config):
                    with patch("src.tools.atomic_copy_file", side_effect=flaky_copy):
                        with pytest.raises(ToolError):
                            revert_edit(temp_path)

                    # Live file untouched by the failed restore
                    assert Path(temp_path).read_text() == "broken state"

                    # Retry against the original backup succeeds
                    result = revert_edit(temp_path, backup_id=original_backup_id)
                    assert result["success"] is True
                    assert Path(temp_path).read_text() == "original content"

        Path(temp_path).unlink(missing_ok=True)
