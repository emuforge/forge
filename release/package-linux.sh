#!/usr/bin/env bash
# Packages a Linux binary as a tarball and an AppImage. Nothing is compiled. It runs in the
# release container, in the emulator's checkout:
#   package-linux.sh ID BINARY OUT LABEL [LIBRARY]
# LIBRARY is the core's libretro library, which is put beside the program as lib<ID>_libretro.so.
# LIBC is glibc (default) or musl.
# LAB, when it is set, is the emulator's lab, packaged by itself as <prefix>-<arch>-linux-lab.tar.gz
# (glibc) or <prefix>-<arch>-linux-musl-lab.tar.gz (musl).
# The checkout has packaging/linux/ID.desktop and ID.png, COPYING, ATTRIBUTION.md and README.md,
# and it can have licenses/.
set -euo pipefail
id=${1:?an id} bin=$(readlink -f "${2:?a binary}") label=${4:?a label}
library=${5:+$(readlink -f "$5")}
lab=${LAB:+$(readlink -f "$LAB")}
out=$(mkdir -p "${3:?a folder}" && readlink -f "$3")
arch=$(uname -m)
libc=${LIBC:-glibc}
case "$libc" in
  glibc|musl) ;;
  *) echo "package-linux: unsupported LIBC '$libc' (use glibc or musl)" >&2; exit 1 ;;
esac
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "package-linux: '$prefix' cannot name files" >&2; exit 1; }
name=$prefix-$arch-linux-$libc
runtime=${APPIMAGE_RUNTIME:-/opt/appimage-runtime-$arch}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ $libc == glibc ]]; then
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
else
  # A musl build must link musl rather than glibc. Inspect NEEDED and INTERP instead of symbol
  # version strings because Alpine aarch64 libgcc_s.so.1 carries a legacy GLIBC_2.0 tag.
  for file in "$bin" ${library:+"$library"} ${lab:+"$lab"}; do
    needed=$(readelf -d "$file" | grep '(NEEDED)' || true)
    if grep -qE '\[(libc\.so\.6|libm\.so\.6|libpthread\.so\.0|libdl\.so\.2|librt\.so\.1|ld-linux-)' <<<"$needed"; then
      echo "package-linux: $file links glibc libraries in a musl build:" >&2
      echo "$needed" >&2
      exit 1
    fi
    if ! grep -q "libc\.musl-${arch}\.so\.1" <<<"$needed"; then
      echo "package-linux: $file does not link libc.musl-${arch}.so.1" >&2
      echo "$needed" >&2
      exit 1
    fi
    if [[ $file != "${library:-}" ]]; then
      interp=$(readelf -l "$file" | grep -o "/lib/ld-musl-${arch}\.so\.1" || true)
      if [[ -z $interp ]]; then
        echo "package-linux: $file does not use /lib/ld-musl-${arch}.so.1 interpreter" >&2
        exit 1
      fi
    fi
    echo "package-linux: $(basename "$file") links musl ($arch)"
  done
fi

texts=(COPYING ATTRIBUTION.md)
[[ ! -d licenses ]] || texts+=(licenses)

mkdir "$work/$name"
install -m755 "$bin" "$work/$name/$id"
[[ -z $library ]] || install -m755 "$library" "$work/$name/lib${id}_libretro.so"
cp -R "${texts[@]}" README.md "$work/$name/"
tar -C "$work" --owner=0 --group=0 -czf "$out/$name.tar.gz" "$name"

if [[ -n $lab ]]; then
  if [[ $libc == glibc ]]; then
    labs=$prefix-$arch-linux-lab
  else
    labs=$prefix-$arch-linux-musl-lab
  fi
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
# zstd in 1 MiB blocks: smaller than gzip and quicker for the runtime to read (which reads only zlib
# and zstd). gensquashfs (squashfs-tools-ng) writes it; mksquashfs 4.3 in the glibc image cannot,
# and is used, with gzip, only in an image without gensquashfs.
if command -v gensquashfs >/dev/null; then
  gensquashfs -q -f --all-root -c zstd -X level=19 -b 1048576 -D "$app" "$work/payload"
else
  mksquashfs "$app" "$work/payload" -root-owned -noappend -comp gzip >/dev/null
fi
cat "$runtime" "$work/payload" >"$out/$name.AppImage"
chmod 755 "$out/$name.AppImage"
ls -l "$out/$name".*
