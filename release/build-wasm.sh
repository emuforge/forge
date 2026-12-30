#!/usr/bin/env bash
# Builds an emulator's WebAssembly core for a release, from nothing, as on anybody's machine:
#
#   release/build-wasm.sh <emulator dir> [label]
#
# Where there is apps/<id>-wasm/Cargo.toml, builds it for wasm32-unknown-unknown (+simd128,
# opt-level=3, strip; fat LTO in one unit unless WASM_LTO and WASM_CODEGEN_UNITS say otherwise),
# runs wasm-opt if available, smoke-tests the resulting .wasm under
# Node (verifying zero host imports and reading emuforge_hello), writes <id>.json, and packages
# <dir>/target/release-wasm/dist/<id>-<label>-wasm32.zip with <id>.wasm, <id>.json,
# emuforge-wasm.mjs, emuforge-wasm.d.ts, COPYING and ATTRIBUTION.md.
#
# Emulators without apps/<id>-wasm (such as live or Vulkan-only cores) exit 0 without writing files.
set -euo pipefail

forge=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"

dir=$(cd "${1:?emulator dir}" && pwd)
id=${ID:-$(basename "$dir")}
[[ $id =~ ^[a-z][a-z0-9]{1,30}$ ]] || { echo "build-wasm: '$id' is not an emulator's id" >&2; exit 1; }
label=${2:-$(git -C "$dir" rev-parse --short=7 HEAD)-local}
[[ $label =~ ^[A-Za-z0-9._-]{1,40}$ ]] || { echo "build-wasm: '$label' cannot name files" >&2; exit 1; }
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "build-wasm: '$prefix' cannot name files" >&2; exit 1; }

if [[ ! -f "$dir/apps/$id-wasm/Cargo.toml" ]]; then
  echo "build-wasm: $id has no apps/$id-wasm, skipping"
  exit 0
fi

cd "$dir"
if ! rustup target list --installed 2>/dev/null | grep -qx 'wasm32-unknown-unknown'; then
  retry rustup target add wasm32-unknown-unknown
fi

# Fat link-time optimisation in one unit gives the smallest core, but a large emulator's link may
# need more memory than a runner has: WASM_LTO=thin and more WASM_CODEGEN_UNITS build it in less.
lto=${WASM_LTO:-fat}
units=${WASM_CODEGEN_UNITS:-1}
[[ $lto =~ ^(fat|thin)$ ]] || { echo "build-wasm: WASM_LTO is fat or thin, not '$lto'" >&2; exit 1; }
[[ $units =~ ^[1-9][0-9]{0,2}$ ]] || { echo "build-wasm: WASM_CODEGEN_UNITS is a number from 1, not '$units'" >&2; exit 1; }
out="$dir/target/release-wasm"
rm -rf "$out/dist" "$out/stage"
mkdir -p "$out/dist" "$out/stage"

EMUFORGE_BUILD_COMMIT="$label" \
CARGO_TARGET_DIR="$out" \
CARGO_PROFILE_RELEASE_OPT_LEVEL=3 \
CARGO_PROFILE_RELEASE_LTO=$lto \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=$units \
CARGO_PROFILE_RELEASE_PANIC=abort \
CARGO_PROFILE_RELEASE_STRIP=true \
RUSTFLAGS="-C target-feature=+simd128" \
  cargo build --release --locked --target wasm32-unknown-unknown -p "$id-wasm"

built="$out/wasm32-unknown-unknown/release/${id}_wasm.wasm"
[[ -f "$built" ]] || { echo "build-wasm: expected $built" >&2; exit 1; }

wasm="$out/stage/${id}.wasm"
if command -v wasm-opt >/dev/null 2>&1; then
  wasm-opt -O3 \
    --enable-simd \
    --enable-bulk-memory \
    --enable-sign-ext \
    --enable-mutable-globals \
    --enable-nontrapping-float-to-int \
    "$built" -o "$wasm"
else
  cp "$built" "$wasm"
fi

# Smoke-test the exact published .wasm (zero host imports, interface 0.1) and write <id>.json.
license=$(python3 - "$id" <<'PY'
import pathlib, sys, tomllib
emu_id = sys.argv[1]
for p in [pathlib.Path(f"apps/{emu_id}-wasm/Cargo.toml"), pathlib.Path("Cargo.toml")]:
    if not p.exists():
        continue
    d = tomllib.loads(p.read_text())
    lic = d.get("package", {}).get("license")
    if isinstance(lic, str):
        print(lic); raise SystemExit
    lic = d.get("workspace", {}).get("package", {}).get("license")
    if isinstance(lic, str):
        print(lic); raise SystemExit
print("unknown")
PY
)

node - "$wasm" "$out/stage/${id}.json" "$license" "$label" <<'EOF'
const crypto = require("node:crypto");
const fs = require("node:fs");
const [wasmPath, jsonPath, license, commit] = process.argv.slice(2);
const bytes = fs.readFileSync(wasmPath);
const mod = new WebAssembly.Module(bytes);
const imports = WebAssembly.Module.imports(mod);
if (imports.length !== 0) {
  console.error("build-wasm: expected zero Wasm host imports, got:", imports);
  process.exit(1);
}
const inst = new WebAssembly.Instance(mod, {});
const w = inst.exports;
const iface = w.emuforge_interface();
if (iface !== 1) {
  console.error("build-wasm: unexpected interface version:", iface);
  process.exit(1);
}
const ptr = w.emuforge_hello_ptr();
const len = w.emuforge_hello_len();
const hello = JSON.parse(new TextDecoder().decode(new Uint8Array(w.memory.buffer, ptr, len)));
const sha256 = crypto.createHash("sha256").update(bytes).digest("hex");
const manifest = {
  ...hello,
  wasm: {
    file: `${hello.emulator.name}.wasm`,
    bytes: bytes.length,
    sha256,
    requires: ["simd128"],
    commit,
    license,
  },
};
fs.writeFileSync(jsonPath, JSON.stringify(manifest, null, 2) + "\n");
console.log(
  `build-wasm: ${hello.emulator.name}.wasm (${(bytes.length / 1024).toFixed(1)} KiB, 0 imports, ${hello.settings.length} settings, ${hello.buttons.length} buttons)`
);
EOF

cp "$forge/crates/forge-wasm/js/emuforge-wasm.mjs" "$out/stage/"
cp "$forge/crates/forge-wasm/js/emuforge-wasm.d.ts" "$out/stage/"
cp "$forge/crates/forge-wasm/js/emuforge-gpu.mjs" "$out/stage/"
cp "$forge/crates/forge-wasm/js/emuforge-gpu.d.ts" "$out/stage/"
cp "$forge/crates/forge-wasm/js/emuforge-worker.mjs" "$out/stage/"
[[ -f "$dir/apps/$id-wasm/${id}-gpu.mjs" ]] && cp "$dir/apps/$id-wasm/${id}-gpu.mjs" "$out/stage/"
[[ -f "$dir/COPYING" ]] && cp "$dir/COPYING" "$out/stage/"
[[ -f "$dir/ATTRIBUTION.md" ]] && cp "$dir/ATTRIBUTION.md" "$out/stage/"

zip_path="$out/dist/$prefix-wasm32.zip"
(
  cd "$out/stage"
  files=("${id}.wasm" "${id}.json" "emuforge-wasm.mjs" "emuforge-wasm.d.ts" "emuforge-gpu.mjs" "emuforge-gpu.d.ts" "emuforge-worker.mjs")
  [[ -f "${id}-gpu.mjs" ]] && files+=("${id}-gpu.mjs")
  [[ -f COPYING ]] && files+=("COPYING")
  [[ -f ATTRIBUTION.md ]] && files+=("ATTRIBUTION.md")
  python3 -m zipfile -c "$zip_path" "${files[@]}"
)
ls -lh "$zip_path"
