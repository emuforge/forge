#!/usr/bin/env bash
# Installs an emuforge libretro core (.dylib + .info) from the folder beside this script
# into RetroArch on macOS. Double-click in Finder or run from Terminal.
#
# Usage:
#   ./install-retroarch.command            # auto-detects macOS and Steam RetroArch
#   ./install-retroarch.command CORES_DIR  # installs into CORES_DIR
set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)

shopt -s nullglob
cores=("$script_dir"/*_libretro.dylib)
infos=("$script_dir"/*_libretro.info)
shopt -u nullglob

if ((${#cores[@]} == 0)); then
  echo "install-retroarch: no *_libretro.dylib found beside this script ($script_dir)" >&2
  exit 1
fi
core=${cores[0]}
core_name=$(basename "$core")
info=${infos[0]:-}
info_name=${info:+$(basename "$info")}

resolve_cfg_path() {
  local raw=$1 base=$2
  raw=${raw%$'\r'}
  raw=${raw#\"}
  raw=${raw%\"}
  if [[ -z $raw || $raw == default ]]; then
    return 1
  fi
  case $raw in
    \~)
      printf '%s\n' "$HOME"
      ;;
    \~/*)
      printf '%s/%s\n' "$HOME" "${raw#\~/}"
      ;;
    ":/"*|":\\"*)
      local rel=${raw#:}
      rel=${rel//\\//}
      printf '%s/%s\n' "$base" "${rel#/}"
      ;;
    *)
      printf '%s\n' "$raw"
      ;;
  esac
}

read_cfg_key() {
  local cfg=$1 key=$2 val
  [[ -f $cfg ]] || return 1
  val=$(awk -F'=' -v k="$key" '
    $0 ~ "^[[:space:]]*" k "[[:space:]]*=" {
      sub(/^[^=]*=[[:space:]]*/, "", $0)
      sub(/[[:space:]]*$/, "", $0)
      print $0
      exit
    }
  ' "$cfg")
  [[ -n $val ]] || return 1
  printf '%s\n' "$val"
}

install_pair() {
  local cores_dir=$1 info_dir=$2 label=$3
  mkdir -p "$cores_dir"
  cp -f "$core" "$cores_dir/$core_name"
  if command -v xattr >/dev/null 2>&1; then
    xattr -d com.apple.quarantine "$cores_dir/$core_name" 2>/dev/null || true
  fi
  if [[ -n $info ]]; then
    mkdir -p "$info_dir"
    cp -f "$info" "$info_dir/$info_name"
    echo "Installed $core_name -> $cores_dir ($label)"
    echo "Installed $info_name -> $info_dir"
  else
    echo "Installed $core_name -> $cores_dir ($label)"
  fi
}

target=${1:-${RETROARCH_CORES:-}}
if [[ -n $target ]]; then
  info_target=$target
  parent=$(dirname "$target")
  if [[ $(basename "$target") == cores && -d $parent/info ]]; then
    info_target=$parent/info
  fi
  install_pair "$target" "$info_target" "specified folder"
  exit 0
fi

# Standard macOS RetroArch and Steam RetroArch locations.
app_support="$HOME/Library/Application Support/RetroArch"
steam_dir="$HOME/Library/Application Support/Steam/steamapps/common/RetroArch"
candidates=(
  "$app_support|$app_support/config/retroarch.cfg|macOS"
  "$steam_dir|$steam_dir/retroarch.cfg|Steam"
)

installed=0
for entry in "${candidates[@]}"; do
  base=${entry%%|*}
  rest=${entry#*|}
  cfg=${rest%%|*}
  label=${rest#*|}
  [[ -d $base ]] || continue

  cores_dir=$base/cores
  info_dir=$base/info
  if raw=$(read_cfg_key "$cfg" libretro_directory) && resolved=$(resolve_cfg_path "$raw" "$base"); then
    cores_dir=$resolved
  fi
  if raw=$(read_cfg_key "$cfg" libretro_info_path) && resolved=$(resolve_cfg_path "$raw" "$base"); then
    info_dir=$resolved
  fi

  install_pair "$cores_dir" "$info_dir" "$label"
  installed=$((installed + 1))
done

if ((installed == 0)); then
  install_pair "$app_support/cores" "$app_support/info" "default macOS path"
  echo "Note: no existing RetroArch folder was found; created $app_support/cores and info."
  echo "If your RetroArch uses a different folder, run: $0 /path/to/retroarch/cores"
fi
