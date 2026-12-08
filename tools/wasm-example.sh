#!/usr/bin/env bash
# Builds the test core for WebAssembly (wasm32-unknown-unknown) and runs the JS conformance test
# (crates/forge-wasm/js/test.mjs) under Node: what CI does to show that forge-wasm and its JS
# client work end-to-end with zero Wasm host imports.
set -euo pipefail
cd "$(dirname "$0")/.."
CARGO_PROFILE_RELEASE_LTO=fat \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
CARGO_PROFILE_RELEASE_PANIC=abort \
CARGO_PROFILE_RELEASE_STRIP=true \
RUSTFLAGS="-C target-feature=+simd128" \
  cargo build -p forge-testcore --lib --target wasm32-unknown-unknown --release --locked
target=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
node crates/forge-wasm/js/test.mjs "$target/wasm32-unknown-unknown/release/forge_testcore.wasm"
