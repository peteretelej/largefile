import math
import os
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path


def _env_int(
    name: str,
    default: int,
    *,
    minimum: int | None = None,
    environ: Mapping[str, str] | None = None,
) -> int:
    env = os.environ if environ is None else environ
    raw = env.get(name)
    if not raw:
        return default
    try:
        value = int(raw)
    except ValueError:
        return default
    return max(minimum, value) if minimum is not None else value


def _env_float(
    name: str,
    default: float,
    *,
    minimum: float | None = None,
    maximum: float | None = None,
    environ: Mapping[str, str] | None = None,
) -> float:
    env = os.environ if environ is None else environ
    raw = env.get(name)
    if not raw:
        return default
    try:
        value = float(raw)
    except ValueError:
        return default
    if not math.isfinite(value):
        return default
    if minimum is not None:
        value = max(minimum, value)
    if maximum is not None:
        value = min(maximum, value)
    return value


def _resolve_max_output_tokens(environ: Mapping[str, str] | None = None) -> int:
    """Resolve the response token budget from the environment.

    LARGEFILE_MAX_OUTPUT_TOKENS wins; the deprecated byte-budget variable is
    honored only as a fallback, converted at 4 bytes per token (ceiling).
    Unparseable values fall through to the next rule; default 4000.
    """
    env = os.environ if environ is None else environ
    try:
        return max(1, int(env["LARGEFILE_MAX_OUTPUT_TOKENS"]))
    except (KeyError, ValueError):
        pass
    try:
        return max(1, (int(env["LARGEFILE_MAX_OUTPUT_BYTES"]) + 3) // 4)
    except (KeyError, ValueError):
        pass
    return 4000


def _resolve_respect_gitignore(environ: Mapping[str, str] | None = None) -> bool:
    """Resolve the gitignore filtering default from the environment.

    LARGEFILE_RESPECT_GITIGNORE=true (default) honors nested .gitignore/
    .ignore files in directory tools; any other value disables the default.
    """
    env = os.environ if environ is None else environ
    return env.get("LARGEFILE_RESPECT_GITIGNORE", "true").lower() == "true"


@dataclass
class Config:
    """Environment-based configuration with sensible defaults."""

    memory_threshold_mb: int = _env_int("LARGEFILE_MEMORY_THRESHOLD_MB", 50, minimum=0)
    mmap_threshold_mb: int = _env_int("LARGEFILE_MMAP_THRESHOLD_MB", 500, minimum=0)
    max_line_length: int = _env_int("LARGEFILE_MAX_LINE_LENGTH", 1000, minimum=1)
    truncate_length: int = _env_int("LARGEFILE_TRUNCATE_LENGTH", 500, minimum=1)

    fuzzy_threshold: float = _env_float(
        "LARGEFILE_FUZZY_THRESHOLD", 0.8, minimum=0.0, maximum=1.0
    )

    similar_match_limit: int = _env_int("LARGEFILE_SIMILAR_MATCH_LIMIT", 3, minimum=0)
    similar_match_threshold: float = _env_float(
        "LARGEFILE_SIMILAR_MATCH_THRESHOLD", 0.6, minimum=0.0, maximum=1.0
    )

    streaming_chunk_size: int = _env_int(
        "LARGEFILE_STREAMING_CHUNK_SIZE", 8192, minimum=1
    )
    backup_dir: str = os.getenv(
        "LARGEFILE_BACKUP_DIR", str(Path.home() / ".largefile" / "backups")
    )
    max_backups: int = _env_int("LARGEFILE_MAX_BACKUPS", 10, minimum=1)
    max_batch_changes: int = _env_int("LARGEFILE_MAX_BATCH_CHANGES", 50, minimum=1)

    log_level: str = os.getenv("LARGEFILE_LOG_LEVEL", "WARNING").upper()

    enable_tree_sitter: bool = (
        os.getenv("LARGEFILE_ENABLE_TREE_SITTER", "true").lower() == "true"
    )
    search_timeout: int = _env_int("LARGEFILE_SEARCH_TIMEOUT", 5, minimum=1)

    max_output_tokens: int = _resolve_max_output_tokens()

    max_dir_entries: int = _env_int("LARGEFILE_MAX_DIR_ENTRIES", 200, minimum=1)
    max_dir_search_results: int = _env_int(
        "LARGEFILE_MAX_DIR_SEARCH_RESULTS", 100, minimum=1
    )
    max_dir_search_files: int = _env_int(
        "LARGEFILE_MAX_DIR_SEARCH_FILES", 10000, minimum=1
    )
    ignored_dir_patterns: list[str] = field(
        default_factory=lambda: [
            p.strip()
            for p in os.getenv(
                "LARGEFILE_IGNORED_DIR_PATTERNS", "__pycache__,node_modules,.git"
            ).split(",")
            if p.strip()
        ]
    )
    respect_gitignore: bool = _resolve_respect_gitignore()

    @property
    def memory_threshold(self) -> int:
        """Memory threshold in bytes."""
        return self.memory_threshold_mb * 1024 * 1024

    @property
    def mmap_threshold(self) -> int:
        """Memory mapping threshold in bytes."""
        return self.mmap_threshold_mb * 1024 * 1024


config = Config()
