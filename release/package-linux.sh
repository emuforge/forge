#!/usr/bin/env bash
# Packages a Linux binary as a tarball and an AppImage. Nothing is compiled. It runs in the
# release container, in the emulator's checkout:
#   package-linux.sh ID BINARY OUT LABEL [LIBRARY]
# LIBRARY is the core's libretro library, which is put beside the program as lib<ID>_libretro.so.
# LAB, when it is set, is the emulator's lab, packaged by itself as <ID>-<LABEL>-<arch>-linux-lab.tar.gz.
# The checkout has packaging/linux/ID.desktop and ID.png, COPYING, ATTRIBUTION.md and README.md,
# and it can have licenses/.
set -euo pipefail
id=${1:?an id} bin=$(readlink -f "${2:?a binary}") label=${4:?a label}
library=${5:+$(readlink -f "$5")}
lab=${LAB:+$(readlink -f "$LAB")}
out=$(mkdir -p "${3:?a folder}" && readlink -f "$3")
arch=$(uname -m)
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "package-linux: '$prefix' cannot name files" >&2; exit 1; }
name=$prefix-$arch-linux-glibc
runtime=${APPIMAGE_RUNTIME:-/opt/appimage-runtime-$arch}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# A binary that needs a newer glibc was linked on the wrong system, and is not published.
floor=2.28
for file in "$bin" ${library:+"$library"} ${lab:+"$lab"}; do
  need=$(objdump -T "$file" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -Vu | tail -1)
  if [[ $(printf '%s\n%s\n' "$need" "$floor" | sort -V | tail -1) != "$floor" ]]; then
    echo "package-linux: $file needs glibc $need, and not only $floor" >&2
    exit 1
  fi
  echo "package-linux: $(basename "$file") needs glibc $need (at most $floor)"
done

texts=(COPYING ATTRIBUTION.md)
[[ ! -d licenses ]] || texts+=(licenses)

mkdir "$work/$name"
install -m755 "$bin" "$work/$name/$id"
[[ -z $library ]] || install -m755 "$library" "$work/$name/lib${id}_libretro.so"
cp -R "${texts[@]}" README.md "$work/$name/"
tar -C "$work" --owner=0 --group=0 -czf "$out/$name.tar.gz" "$name"

if [[ -n $lab ]]; then
  labs=$prefix-$arch-linux-lab
  mkdir "$work/$labs"
  install -m755 "$lab" "$work/$labs/$id-lab"
  cp -R "${texts[@]}" README.md "$work/$labs/"
  tar -C "$work" --owner=0 --group=0 -czf "$out/$labs.tar.gz" "$labs"
fi

app=$work/AppDir
mkdir -p "$app/usr/bin" "$app/usr/share/licenses/$id"
install -m755 "$bin" "$app/usr/bin/$id"
[[ -z $library ]] || install -m755 "$library" "$app/usr/bin/lib${id}_libretro.so"
cp -R "${texts[@]}" "$app/usr/share/licenses/$id/"
install -m644 "packaging/linux/$id.desktop" "packaging/linux/$id.png" "$app/"
ln -s "$id.png" "$app/.DirIcon"
ln -s "usr/bin/$id" "$app/AppRun"
mksquashfs "$app" "$work/payload" -root-owned -noappend -comp gzip >/dev/null
cat "$runtime" "$work/payload" >"$out/$name.AppImage"
chmod 755 "$out/$name.AppImage"
ls -l "$out/$name".*
