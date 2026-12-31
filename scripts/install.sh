#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: bash scripts/install.sh [all|cli|float] (default: all)"
}

target=${1-all}
if (( $# > 1 )); then
    usage >&2
    exit 2
fi
case "$target" in
    all|cli|float) ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac

# Keep paths relative so native Windows tools also work under Git Bash.
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

require_tool() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Missing required tool: $1. Install it and make sure it is on PATH." >&2
        exit 1
    fi
}

require_tool cargo
if [[ "$target" != cli ]]; then
    require_tool node
    pnpm=pnpm
    if ! command -v pnpm >/dev/null 2>&1 && command -v pnpm.cmd >/dev/null 2>&1; then
        pnpm=pnpm.cmd
    fi
    require_tool "$pnpm"
fi

if [[ "$target" != float ]]; then
    cargo install --path crates/cnx-cli --locked --force
fi

if [[ "$target" != cli ]]; then
    (
        cd apps/cnx-float
        "$pnpm" install --frozen-lockfile
        "$pnpm" run build
    )
    cargo install --path apps/cnx-float/src-tauri --locked --force
fi
