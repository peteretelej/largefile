#!/usr/bin/env bash
set -euo pipefail

TARGET_DIR="${1:-backups}"

function make_stamp() {
    date +%Y%m%d%H%M%S
}

function rotate_backups() {
    local keep=5
    ls -1t "$TARGET_DIR" | tail -n +"$keep"
}

copy_database() {
    cp app.db "$TARGET_DIR/app-$1.db"
}

make_stamp
copy_database "$(make_stamp)"
