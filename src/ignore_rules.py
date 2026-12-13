"""Nested .gitignore/.ignore filtering for directory walks.

Gitignore semantics are per-directory: a pattern with a leading or embedded
slash anchors to the directory containing its ignore file, so a single
root-concatenated spec would mis-evaluate nested files. Specs are therefore
compiled per directory and each file's patterns match paths relative to that
file's own directory.

Ancestor ignore files above the walk root apply too (they would for git;
without git-metadata consultation there is no repo-root boundary, and
consulting the git index is a non-goal).
"""

import os

from pathspec import GitIgnoreSpec

IGNORE_FILE_NAMES = (".gitignore", ".ignore")


class GitignoreFilter:
    """Per-walk ignore evaluator with per-directory spec caching.

    For each directory the governing pattern chain is its ancestors' ignore
    files plus its own, ordered shallow-to-deep, .gitignore before .ignore
    (last match wins, so .ignore overrides .gitignore and deeper files
    override shallower ones).
    """

    def __init__(self) -> None:
        self._chains: dict[str, list[tuple[GitIgnoreSpec, str]]] = {}

    def is_ignored(self, abs_dir: str, name: str, is_dir: bool) -> bool:
        """Return whether abs_dir/name is ignored by the governing ignore files.

        Directories are matched with a trailing slash so dir-only patterns
        (e.g. ``build/``) apply during pruning.
        """
        chain = self._chain(abs_dir)
        if not chain:
            return False
        ignored = False
        candidate = os.path.join(abs_dir, name)
        for spec, base in chain:
            rel_posix = os.path.relpath(candidate, base).replace(os.sep, "/")
            if is_dir:
                rel_posix += "/"
            decision = spec.check_file(rel_posix).include
            if decision is not None:
                ignored = decision
        return ignored

    def _chain(self, abs_dir: str) -> list[tuple[GitIgnoreSpec, str]]:
        cached = self._chains.get(abs_dir)
        if cached is None:
            parent = os.path.dirname(abs_dir)
            parent_chain = self._chain(parent) if parent != abs_dir else []
            cached = parent_chain + self._own_specs(abs_dir)
            self._chains[abs_dir] = cached
        return cached

    def _own_specs(self, abs_dir: str) -> list[tuple[GitIgnoreSpec, str]]:
        specs: list[tuple[GitIgnoreSpec, str]] = []
        for name in IGNORE_FILE_NAMES:
            path = os.path.join(abs_dir, name)
            try:
                with open(path, encoding="utf-8-sig", errors="replace") as fh:
                    spec = GitIgnoreSpec.from_lines(fh)
            except (OSError, ValueError):
                continue  # missing or unreadable ignore file contributes nothing
            specs.append((spec, abs_dir))
        return specs
