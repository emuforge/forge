#!/usr/bin/env bash
# Installs an emuforge libretro core (.so + .info) from the folder beside this script
# into RetroArch on Linux.
#
# Usage:
#   ./install-retroarch.sh            # auto-detects native, Flatpak, Snap and Steam RetroArch
#   ./install-retroarch.sh CORES_DIR  # installs into CORES_DIR (and sibling info/ if present)
set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)

shopt -s nullglob
cores=("$script_dir"/*_libretro.so)
infos=("$script_dir"/*_libretro.info)
shopt -u nullglob

if ((${#cores[@]} == 0)); then
  echo "install-retroarch: no *_libretro.so found beside this script ($script_dir)" >&2
  exit 1
fi
core=${cores[0]}
core_name=$(basename "$core")
info=${infos[0]:-}
info_name=${info:+$(basename "$info")}

# Resolve a path from retroarch.cfg: expands leading ~ and leading :\ or :/ (relative to base).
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

can_write_dir() {
  local probe=$1
  while [[ ! -e $probe && $probe != "/" ]]; do
    probe=$(dirname "$probe")
  done
  [[ -d $probe && -w $probe ]]
}

install_pair() {
  local cores_dir=$1 info_dir=$2 label=$3
  if ! can_write_dir "$cores_dir"; then
    echo "Skipping $label: $cores_dir is not writable (set Cores directory in RetroArch to a writable folder, or pass a folder to this script)." >&2
    return 1
  fi
  mkdir -p "$cores_dir"
  cp -f "$core" "$cores_dir/$core_name"
  if [[ -n $info ]]; then
    if can_write_dir "$info_dir"; then
      mkdir -p "$info_dir"
      cp -f "$info" "$info_dir/$info_name"
    else
      cp -f "$info" "$cores_dir/$info_name"
      info_dir=$cores_dir
    fi
    echo "Installed $core_name -> $cores_dir ($label)"
    echo "Installed $info_name -> $info_dir"
  else
    echo "Installed $core_name -> $cores_dir ($label)"
  fi
  return 0
}

# Explicit target directory via argument or RETROARCH_CORES.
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

# Candidate RetroArch config directories on Linux.
xdg_cfg=${XDG_CONFIG_HOME:-$HOME/.config}
candidates=(
  "$xdg_cfg/retroarch|Linux"
  "$HOME/.var/app/org.libretro.RetroArch/config/retroarch|Flatpak"
  "$HOME/snap/retroarch/current/.config/retroarch|Snap"
  "$HOME/.local/share/Steam/steamapps/common/RetroArch|Steam"
  "$HOME/.steam/steam/steamapps/common/RetroArch|Steam"
)

installed=0
seen=()
for entry in "${candidates[@]}"; do
  base=${entry%%|*}
  label=${entry#*|}
  [[ -d $base ]] || continue
  real_base=$(cd "$base" && pwd -P)
  dup=0
  for s in "${seen[@]}"; do
    [[ $s == "$real_base" ]] && dup=1
  done
  ((dup)) && continue
  seen+=("$real_base")

  cfg=$real_base/retroarch.cfg
  cores_dir=$real_base/cores
  info_dir=$real_base/info
  if raw=$(read_cfg_key "$cfg" libretro_directory) && resolved=$(resolve_cfg_path "$raw" "$real_base"); then
    if can_write_dir "$resolved"; then
      cores_dir=$resolved
    fi
  fi
  if raw=$(read_cfg_key "$cfg" libretro_info_path) && resolved=$(resolve_cfg_path "$raw" "$real_base"); then
    if can_write_dir "$resolved"; then
      info_dir=$resolved
    fi
  fi

  if install_pair "$cores_dir" "$info_dir" "$label"; then
    installed=$((installed + 1))
  fi
done

if ((installed == 0)); then
  default_base=$xdg_cfg/retroarch
  install_pair "$default_base/cores" "$default_base/info" "default RetroArch path"
  echo "Note: no existing RetroArch config was found; created $default_base/cores and info."
  echo "If your RetroArch uses a different folder, run: $0 /path/to/retroarch/cores"
fi
