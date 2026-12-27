#!/bin/sh
# Runs cargo for the GPUI workspace with the project's pinned toolchain (scripts/env.py)
# and a target directory separate from the Qt build's.
ROOT=$(cd "$(dirname "$0")/.." && pwd)
command=$1; shift
exec python3 "$ROOT/scripts/env.py" env CARGO_TARGET_DIR="$ROOT/build/gpui/target" \
    cargo "$command" --manifest-path "$ROOT/gpui/Cargo.toml" "$@"
