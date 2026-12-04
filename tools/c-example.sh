#!/usr/bin/env bash
# Builds the test core's library and the C example (crates/forge-c/examples/step.c) against
# emuforge.h, and runs it: what CI does to show that the C API works from C. It needs a C
# compiler (cc).
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -p forge-testcore --locked
target=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cc -std=c99 -Wall -Wextra -Werror crates/forge-c/examples/step.c -I crates/forge-c/include \
    -L "$target/debug" -lforge_testcore -o "$work/step"
LD_LIBRARY_PATH="$target/debug" "$work/step" "$work"
