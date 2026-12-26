#!/usr/bin/env bash
# Builds an emulator's Windows release on Windows (Git Bash / MSYS2) and packages it:
#   release/build-windows.sh EMULATOR [LABEL]
# EMULATOR is its checkout, and the app is its package apps/<id>, as with build-linux.sh. LABEL
# names the files, and --version says it; without one, it is the commit's first 7 letters and
# "-local", so that nobody takes the build for one that CI made.
#
# ARCHS chooses what it is built for: x86_64 (the default), arm64, or "x86_64 arm64". Each
# architecture needs its MSVC Rust target (x86_64-pc-windows-msvc / aarch64-pc-windows-msvc) and
# Visual Studio Build Tools for that architecture.
#
# Binaries link the MSVC CRT statically (+crt-static) so they run on a clean Windows 10/11
# machine without installing a VC++ Redistributable, and their DLL import tables are verified
# against Windows' in-box system DLLs. <id>.exe uses /SUBSYSTEM:WINDOWS (no console window on
# double-click; forge-app re-attaches to a parent terminal when invoked from one) and embeds its
# icon from packaging/windows/<id>.ico when present or else from packaging/linux/<id>.png.
#
# The files are in EMULATOR/target/release-windows/dist:
#   <id>-<label>-<arch>-windows.zip           portable folder (<id>/<id>.exe, <id>_libretro.dll, docs)
#   <id>-<label>-<arch>-windows-libretro.zip  standalone libretro core (<id>_libretro.dll + .info)
#   SHA256SUMS
# The PDBs, which hold the debug information, are in EMULATOR/target/release-windows/debug/<arch>.
# Nothing is sent anywhere.
set -euo pipefail
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"

forge=$(cd "$(dirname "$0")/.." && pwd)
emulator=$(cd "${1:?give the checkout of an emulator}" && pwd)
id=${ID:-$(basename "$emulator")}
[[ $id =~ ^[a-z][a-z0-9]{1,30}$ ]] || { echo "build-windows: '$id' is not an emulator's id" >&2; exit 1; }
package=${PACKAGE:-$id}
[[ -n ${PACKAGE:-} || -f $emulator/apps/$id/Cargo.toml ]] || { echo "build-windows: there is no apps/$id" >&2; exit 1; }
case $(uname -s) in
  MINGW*|MSYS*|CYGWIN*) ;;
  *) echo "build-windows: this builds on Windows (Git Bash / MSYS2)" >&2; exit 1 ;;
esac

label=${2:-$(git -C "$emulator" rev-parse --short=7 HEAD)-local}
[[ $label =~ ^[A-Za-z0-9._-]{1,40}$ ]] || { echo "build-windows: '$label' cannot name files" >&2; exit 1; }
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "build-windows: '$prefix' cannot name files" >&2; exit 1; }

read -r -a archs <<<"${ARCHS:-x86_64}"
for arch in "${archs[@]}"; do
  case $arch in
    x86_64|arm64) ;;
    *) echo "build-windows: '$arch' is not x86_64 or arm64" >&2; exit 1 ;;
  esac
done

# Python: GitHub runners have python3/python; Windows machines with Python Launcher have py -3.
find_python() {
  local cand
  for cand in python3 python; do
    if command -v "$cand" >/dev/null 2>&1 && "$cand" -c 'import sys; assert sys.version_info >= (3, 8)' >/dev/null 2>&1; then
      echo "$cand"
      return 0
    fi
  done
  if command -v py >/dev/null 2>&1 && py -3 -c 'import sys; assert sys.version_info >= (3, 8)' >/dev/null 2>&1; then
    echo "py -3"
    return 0
  fi
  echo "build-windows: Python 3 is required" >&2
  return 1
}
python_cmd=$(find_python)
run_python() {
  # shellcheck disable=SC2086
  $python_cmd "$@"
}

# Resource compiler: prefer llvm-rc (no vcvars needed), fall back to Windows SDK rc.exe.
find_rc() {
  local cand
  for cand in llvm-rc "/c/Program Files/LLVM/bin/llvm-rc.exe" rc; do
    if command -v "$cand" >/dev/null 2>&1 || [[ -x $cand ]]; then
      echo "$cand"
      return 0
    fi
  done
  cand=$(find "/c/Program Files (x86)/Windows Kits/10/bin" -maxdepth 3 -path '*/x64/rc.exe' 2>/dev/null | sort -V | tail -1 || true)
  if [[ -n $cand && -x $cand ]]; then
    echo "$cand"
    return 0
  fi
  echo "build-windows: no resource compiler found (llvm-rc or Windows SDK rc.exe)" >&2
  return 1
}

# PE inspector for DLL import and export verification.
find_objdump() {
  local cand
  for cand in llvm-objdump "/c/Program Files/LLVM/bin/llvm-objdump.exe"; do
    if command -v "$cand" >/dev/null 2>&1 || [[ -x $cand ]]; then
      echo "$cand"
      return 0
    fi
  done
  echo "build-windows: llvm-objdump is required to verify DLL imports and exports" >&2
  return 1
}

rc_bin=$(find_rc)
objdump_bin=$(find_objdump)

win_path() {
  cygpath -w "$1"
}

check_imports() {
  local file=$1
  local imports bad=()
  imports=$("$objdump_bin" -p "$(win_path "$file")" | tr -d '\r' | awk '/DLL Name:/ { print tolower($3) }' | sort -u)
  if [[ -z $imports ]]; then
    echo "build-windows: could not read DLL imports from $file" >&2
    exit 1
  fi
  local dll
  while IFS= read -r dll; do
    [[ -n $dll ]] || continue
    case $dll in
      advapi32.dll|avrt.dll|bcrypt.dll|bcryptprimitives.dll|cfgmgr32.dll|combase.dll|\
      comctl32.dll|comdlg32.dll|crypt32.dll|d3d*.dll|dbghelp.dll|dinput8.dll|dwmapi.dll|\
      dxgi.dll|gdi32.dll|hid.dll|imm32.dll|kernel32.dll|mmdevapi.dll|ntdll.dll|ole32.dll|\
      oleaut32.dll|opengl32.dll|powrprof.dll|propsys.dll|rpcrt4.dll|runtimeobject.dll|\
      secur32.dll|setupapi.dll|shcore.dll|shell32.dll|shlwapi.dll|ucrtbase.dll|user32.dll|\
      userenv.dll|uxtheme.dll|version.dll|vulkan-1.dll|winmm.dll|ws2_32.dll|xinput*.dll|\
      api-ms-win-*.dll|ext-ms-win-*.dll|windows.*.dll)
        ;;
      *)
        bad+=("$dll")
        ;;
    esac
  done <<<"$imports"
  if ((${#bad[@]} > 0)); then
    echo "build-windows: $(basename "$file") imports non-system DLL(s): ${bad[*]}" >&2
    exit 1
  fi
}

check_libretro_exports() {
  local file=$1
  local exports
  exports=$("$objdump_bin" -p "$(win_path "$file")" | tr -d '\r' | awk '
    /^Export Table:/ { in_exp = 1; next }
    in_exp && /^\[/ { in_exp = 0 }
    in_exp && /^[[:space:]]*[0-9]+[[:space:]]+0x[0-9a-fA-F]+[[:space:]]+/ { print $3 }
  ')
  for sym in retro_init retro_run retro_load_game retro_unload_game; do
    if ! grep -qx "$sym" <<<"$exports"; then
      echo "build-windows: $(basename "$file") is missing $sym export" >&2
      exit 1
    fi
  done
  # On Windows MSVC, rustc adds every #[no_mangle] symbol from dependency crates (including
  # internal C/C++/asm FFI symbols in cores with vendored libraries such as opus or rav1d) to the
  # cdylib export table. Windows DLL lookup is per-module (GetProcAddress), so those internal
  # symbols cannot collide across loaded cores.
}

check_core_exports() {
  local file=$1
  local exports
  exports=$("$objdump_bin" -p "$(win_path "$file")" | tr -d '\r' | awk '
    /^Export Table:/ { in_exp = 1; next }
    in_exp && /^\[/ { in_exp = 0 }
    in_exp && /^[[:space:]]*[0-9]+[[:space:]]+0x[0-9a-fA-F]+[[:space:]]+/ { print $3 }
  ')
  for sym in emuforge_interface emuforge_hello emuforge_open emuforge_close; do
    if ! grep -qx "$sym" <<<"$exports"; then
      echo "build-windows: $(basename "$file") is missing $sym export" >&2
      exit 1
    fi
  done
  # On Windows MSVC, rustc adds every #[no_mangle] symbol from dependency crates (including
  # internal C/C++ FFI callbacks in cores with vendored C libraries) to the cdylib export table.
  # Windows DLL lookup is per-module (GetProcAddress), so those internal symbols cannot collide
  # across loaded cores.
}

out=$emulator/target/release-windows
rm -rf "$out/debug"
mkdir -p "$out/dist"
find "$out/dist" -maxdepth 1 -type f \( -name "$id-*" -o -name SHA256SUMS \) -delete

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Build the Windows icon resource (.res) from packaging/windows/<id>.ico or packaging/linux/<id>.png.
res_args=()
ico=$work/$id.ico
if [[ -f $emulator/packaging/windows/$id.ico ]]; then
  cp "$emulator/packaging/windows/$id.ico" "$ico"
elif [[ -f $emulator/packaging/linux/$id.png ]]; then
  run_python - "$(win_path "$emulator/packaging/linux/$id.png")" "$(win_path "$ico")" <<'PY'
import struct, sys
png = open(sys.argv[1], "rb").read()
if png[:8] != b"\x89PNG\r\n\x1a\n":
    sys.exit("icon is not a PNG")
w, h = struct.unpack(">II", png[16:24])
bw = 0 if w >= 256 else w
bh = 0 if h >= 256 else h
# Single PNG-compressed ICO entry (natively supported by Windows Vista and later).
header = struct.pack("<HHH", 0, 1, 1)
entry = struct.pack("<BBBBHHII", bw, bh, 0, 0, 1, 32, len(png), 6 + 16)
open(sys.argv[2], "wb").write(header + entry + png)
PY
fi

if [[ -f $ico ]]; then
  cat >"$work/$id.rc" <<EOF
1 ICON "$id.ico"
EOF
  (cd "$work" && MSYS_NO_PATHCONV=1 "$rc_bin" /fo "$(win_path "$work/$id.res")" "$(win_path "$work/$id.rc")" >/dev/null)
  res_args=(-C "link-arg=$(win_path "$work/$id.res")")
fi

has_libretro=0
[[ ! -f $emulator/apps/$id-libretro/Cargo.toml ]] || has_libretro=1
has_core=0
[[ $has_libretro -eq 1 || ! -f $emulator/apps/$id-core/Cargo.toml ]] || has_core=1

cd "$emulator"
info_file=${LIBRETRO_INFO:-}
host_arch=$(uname -m)

for arch in "${archs[@]}"; do
  case $arch in
    x86_64) target=x86_64-pc-windows-msvc; flag_var=CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS ;;
    arm64)  target=aarch64-pc-windows-msvc; flag_var=CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_RUSTFLAGS ;;
  esac

  retry cargo fetch --locked --target "$target" --target host-tuple

  # Both the app and libretro library share +crt-static so Cargo compiles dependencies once.
  # Only the app binary gets /SUBSYSTEM:WINDOWS and the icon resource via `cargo rustc`.
  env \
    MSYS_NO_PATHCONV=1 \
    EMUFORGE_BUILD_COMMIT="$label" \
    CARGO_TARGET_DIR="$(win_path "$out")" \
    "$flag_var=-C target-feature=+crt-static" \
    cargo rustc --release --locked --offline --target "$target" -p "$package" --bin "$id" -- \
      -C link-arg=/SUBSYSTEM:WINDOWS -C link-arg=/ENTRY:mainCRTStartup "${res_args[@]}"

  exe=$out/$target/release/$id.exe
  check_imports "$exe"

  dll=
  core_dll=
  if ((has_libretro)); then
    env \
      EMUFORGE_BUILD_COMMIT="$label" \
      CARGO_TARGET_DIR="$(win_path "$out")" \
      "$flag_var=-C target-feature=+crt-static" \
      cargo build --release --locked --offline --target "$target" -p "$id-libretro"
    dll=$out/$target/release/${id}_libretro.dll
    check_imports "$dll"
    check_libretro_exports "$dll"
  elif ((has_core)); then
    env \
      EMUFORGE_BUILD_COMMIT="$label" \
      CARGO_TARGET_DIR="$(win_path "$out")" \
      "$flag_var=-C target-feature=+crt-static" \
      cargo build --release --locked --offline --target "$target" -p "$id-core"
    core_dll=$out/$target/release/${id}_core.dll
    check_imports "$core_dll"
    check_core_exports "$core_dll"
  fi

  # The .exe and .dll carry no debug information: it is in their PDBs, which are kept in debug/
  # for reading crash reports, and not packaged.
  mkdir -p "$out/debug/$arch"
  for pdb in "$id" "${id}_libretro" "${id}_core"; do
    pdb=$out/$target/release/$pdb.pdb
    [[ ! -f $pdb ]] || cp "$pdb" "$out/debug/$arch/"
  done

  stage=$work/stage-$arch
  pkg=$stage/$id
  mkdir -p "$pkg"
  cp "$exe" "$pkg/$id.exe"
  [[ -z $dll ]] || cp "$dll" "$pkg/${id}_libretro.dll"
  texts=(COPYING ATTRIBUTION.md README.md)
  [[ ! -d licenses ]] || texts+=(licenses)
  cp -R "${texts[@]}" "$pkg/"

  zip_path=$out/dist/$prefix-$arch-windows.zip
  run_python - "$(win_path "$stage")" "$(win_path "$zip_path")" <<'PY'
import os, sys, zipfile
root, dest = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as zf:
    for base, dirs, files in os.walk(root):
        dirs.sort()
        for name in sorted(files):
            full = os.path.join(base, name)
            rel = os.path.relpath(full, root).replace("\\", "/")
            zf.write(full, rel)
PY

  if ((has_libretro)); then
    # Generate .info on the native host architecture; cross-built arches reuse it.
    if [[ -z $info_file && ($arch == "$host_arch" || ($arch == x86_64 && $host_arch == x86_64)) ]]; then
      cores=$work/cores-$arch
      "$pkg/$id.exe" --install-libretro "$(win_path "$cores")" >/dev/null
      cmp "$pkg/${id}_libretro.dll" "$cores/${id}_libretro.dll"
      info_file=$cores/${id}_libretro.info
    fi
    if [[ -n $info_file && -f $info_file ]]; then
      lr_stage=$work/libretro-$arch
      mkdir -p "$lr_stage"
      cp "$dll" "$lr_stage/${id}_libretro.dll"
      cp "$info_file" "$lr_stage/${id}_libretro.info"
      cp "$forge/release/install-retroarch.bat" "$lr_stage/install-retroarch.bat"
      lr_zip=$out/dist/$prefix-$arch-windows-libretro.zip
      run_python - "$(win_path "$lr_stage")" "$(win_path "$lr_zip")" <<'PY'
import os, sys, zipfile
root, dest = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as zf:
    for name in sorted(os.listdir(root)):
        zf.write(os.path.join(root, name), name)
PY
    else
      mkdir -p "$out/libretro"
      cp "$dll" "$out/libretro/${id}_libretro_${arch}.dll"
      cp "$forge/release/install-retroarch.bat" "$out/libretro/install-retroarch.bat"
    fi
  elif ((has_core)); then
    core_stage=$work/core-$arch
    mkdir -p "$core_stage"
    cp "$core_dll" "$core_stage/${id}_core.dll"
    core_zip=$out/dist/$prefix-$arch-windows-core.zip
    run_python - "$(win_path "$core_stage")" "$(win_path "$core_zip")" <<'PY'
import os, sys, zipfile
root, dest = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as zf:
    for name in sorted(os.listdir(root)):
        zf.write(os.path.join(root, name), name)
PY
  fi
done

(cd "$out/dist" && sha256sum -- "$prefix"-* >SHA256SUMS)
echo "build-windows: $out/dist (${archs[*]})"
