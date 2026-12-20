"""Run the full local contract against one installed Largefile executable."""

import argparse
import hashlib
import os
import shutil
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parent
SMOKEPOD_VERSION = "1.4.0"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", choices=["v1", "v2"])
    parser.add_argument(
        "target", type=Path, help="path to largefile-mcp or largefile-mcp.exe"
    )
    parser.add_argument(
        "--smokepod", default="smokepod", help=f"path to Smokepod {SMOKEPOD_VERSION}"
    )
    args = parser.parse_args()
    target = args.target
    if not target.is_file() or target.is_symlink():
        parser.error(f"expected a regular executable at {target}")
    if os.name == "nt" and target.suffix.lower() != ".exe":
        parser.error("supply the .exe path on Windows")
    try:
        version = subprocess.check_output(
            [args.smokepod, "--version"], text=True, encoding="utf-8", timeout=10
        )
    except (OSError, subprocess.SubprocessError) as exc:
        parser.error(f"cannot run Smokepod. Supply --smokepod PATH ({exc})")
    if version.split()[:3] != ["smokepod", "version", SMOKEPOD_VERSION]:
        parser.error(f"expected Smokepod {SMOKEPOD_VERSION}, got {version.strip()!r}")
    print(version.strip(), flush=True)
    with TemporaryDirectory() as staging:
        # Cargo links release binaries to deps. Smokepod requires a single link.
        if target.stat().st_nlink > 1:
            target = Path(shutil.copy(target, staging))
        return check(args.smokepod, args.profile, target)


def check(smokepod: str, profile: str, target: Path) -> int:
    with target.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").digest()
    result = subprocess.run(
        [
            smokepod,
            "check",
            "--suite",
            ROOT / profile,
            "--target",
            os.path.join(".", target),
        ],
        timeout=150,
    )
    if result.returncode not in (0, 1):
        return result.returncode
    with target.open("rb") as stream:
        if digest != hashlib.file_digest(stream, "sha256").digest():
            raise SystemExit("server executable changed between checks")
    directories = subprocess.run(
        [sys.executable, "-I", ROOT / "directories.py", profile, target],
        timeout=65,
    )
    return result.returncode or directories.returncode


if __name__ == "__main__":
    sys.exit(main())
