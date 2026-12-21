"""An in-use Windows launcher from 1.x still imports src.main after a uv upgrade."""

import subprocess
import sys
from pathlib import Path


def cli_main() -> int:
    native = Path(sys.executable).with_name("largefile-mcp.exe")
    if not native.is_file() or Path(sys.argv[0]).with_suffix(".exe").samefile(native):
        sys.exit("Close Largefile clients and run 'uv tool install --force largefile'.")
    return subprocess.run([native, *sys.argv[1:]], check=False).returncode
