import os
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path


def _resolve_max_output_tokens(environ: Mapping[str, str] | None = None) -> int:
    """Resolve the response token budget from the environment.

    LARGEFILE_MAX_OUTPUT_TOKENS wins; the deprecated byte-budget variable is
    honored only as a fallback, converted at 4 bytes per token (ceiling).
    Unparseable values fall through to the next rule; default 4000.
    """
    env = os.environ if environ is None else environ
    try:
        return int(env["LARGEFILE_MAX_OUTPUT_TOKENS"])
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

    memory_threshold_mb: int = int(os.getenv("LARGEFILE_MEMORY_THRESHOLD_MB", "50"))
    mmap_threshold_mb: int = int(os.getenv("LARGEFILE_MMAP_THRESHOLD_MB", "500"))
    max_line_length: int = int(os.getenv("LARGEFILE_MAX_LINE_LENGTH", "1000"))
    truncate_length: int = int(os.getenv("LARGEFILE_TRUNCATE_LENGTH", "500"))

    fuzzy_threshold: float = float(os.getenv("LARGEFILE_FUZZY_THRESHOLD", "0.8"))
    context_lines: int = int(os.getenv("LARGEFILE_CONTEXT_LINES", "2"))

    similar_match_limit: int = int(os.getenv("LARGEFILE_SIMILAR_MATCH_LIMIT", "3"))
    similar_match_threshold: float = float(
        os.getenv("LARGEFILE_SIMILAR_MATCH_THRESHOLD", "0.6")
    )

    streaming_chunk_size: int = int(os.getenv("LARGEFILE_STREAMING_CHUNK_SIZE", "8192"))
    backup_dir: str = os.getenv(
        "LARGEFILE_BACKUP_DIR", str(Path.home() / ".largefile" / "backups")
    )
    max_backups: int = int(os.getenv("LARGEFILE_MAX_BACKUPS", "10"))
    max_batch_changes: int = int(os.getenv("LARGEFILE_MAX_BATCH_CHANGES", "50"))

    log_level: str = os.getenv("LARGEFILE_LOG_LEVEL", "WARNING").upper()

    enable_tree_sitter: bool = (
        os.getenv("LARGEFILE_ENABLE_TREE_SITTER", "true").lower() == "true"
    )
    search_timeout: int = max(1, int(os.getenv("LARGEFILE_SEARCH_TIMEOUT", "5")))

    max_output_tokens: int = _resolve_max_output_tokens()

    max_dir_entries: int = int(os.getenv("LARGEFILE_MAX_DIR_ENTRIES", "200"))
    max_dir_search_results: int = int(
        os.getenv("LARGEFILE_MAX_DIR_SEARCH_RESULTS", "100")
    )
    max_dir_search_files: int = int(
        os.getenv("LARGEFILE_MAX_DIR_SEARCH_FILES", "10000")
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
