#!/usr/bin/env bash
# Builds an emulator's WebAssembly package (if not already staged) and serves a local validation
# webpage (`demo.html`) with WebGPU / WebGL2 / CPU switching, render scaling (1x..4x / native DPR),
# live telemetry, and browser-native overlay loading.
#
# Usage:
#   ./repos/forge/tools/wasm-gpu-demo.sh <emulator-dir> [port]
set -euo pipefail

forge=$(cd "$(dirname "$0")/.." && pwd)
dir=$(cd "${1:?usage: wasm-gpu-demo.sh <emulator-dir> [port]}" && pwd)
port=${2:-8088}
id=${ID:-$(basename "$dir")}
stage="$dir/target/release-wasm/stage"

if [[ ! -f "$stage/${id}.wasm" ]]; then
  "$forge/release/build-wasm.sh" "$dir"
fi

cp "$forge/crates/forge-wasm/js/emuforge-wasm.mjs" "$stage/"
cp "$forge/crates/forge-wasm/js/emuforge-gpu.mjs" "$stage/"
[[ -f "$dir/apps/$id-wasm/${id}-gpu.mjs" ]] && cp "$dir/apps/$id-wasm/${id}-gpu.mjs" "$stage/"
sed "s/name=\"emuforge-default-core\" content=\"[^\"]*\"/name=\"emuforge-default-core\" content=\"${id}\"/" \
  "$forge/crates/forge-wasm/js/demo.html" > "$stage/index.html"

echo "Serving $id WASM GPU validator at: http://127.0.0.1:${port}/?core=${id}"
echo "Stage directory: $stage"
exec python3 -m http.server "$port" --bind 127.0.0.1 --directory "$stage"
