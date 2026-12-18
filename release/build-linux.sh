#!/usr/bin/env bash
# Builds an emulator's Linux release (x86_64 or aarch64, glibc or musl) in the container that CI
# uses, and packages it:
#   release/build-linux.sh EMULATOR [LABEL]
#   LIBC=musl release/build-linux.sh EMULATOR [LABEL]
# EMULATOR is its checkout. The app is the package apps/<id>, with the folder's name as its id
# unless ID is set. Where there is apps/<id>-libretro, its library is built too, and is beside
# the program in both packages (`<id> --install-libretro DIR` copies it from there). It is also
# published by itself, for libretro front ends: <prefix>-<arch>-linux-libretro.zip (glibc) or
# <prefix>-<arch>-linux-musl-libretro.zip (musl) has <id>_libretro.so and its .info, as
# --install-libretro writes them, and the .info is kept in <out>/libretro-info for the Android
# core's zip (emulator-release.yml). Where there is apps/<id>-lab, the lab is built too, and is
# packaged by itself as <prefix>-<arch>-linux-lab.tar.gz (glibc) or
# <prefix>-<arch>-linux-musl-lab.tar.gz (musl). LABEL names the files, and --version says it. It is
# a commit's first 7 letters in CI. Without one, it is that and "-local", so that nobody takes the
# build for one that CI made.
#
# The files are named with <prefix>-... where prefix defaults to <id>-<label> (override via
# FILE_PREFIX, e.g. FILE_PREFIX=<id> for stable releases without a commit SHA in asset names).
# The files are in EMULATOR/target/release-linux/dist (glibc) or
# EMULATOR/target/release-linux-musl/dist (musl). Nothing is sent anywhere. What is packaged has no
# debug information (split-debug.sh): it is in <prefix>-<arch>-linux-<libc>-debug.tar.xz in the
# debug folder beside dist, which is not published.
#
# A program that is not an emulator's app, such as the front end, gives PACKAGE, its Cargo package
# (its program is still ID). SIBLINGS=1 builds it with the folder that has its checkout as /work,
# for one that is built against the checkouts beside it (the front end and its cores). CC and CXX,
# when they are set, are the container's compilers for C and C++ parts (xbemu's want clang).
# CARGO_BUILD_JOBS, when it is set, is passed on (a machine that others share).
set -euo pipefail
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"
forge=$(cd "$(dirname "$0")/.." && pwd)
emulator=$(cd "${1:?give the checkout of an emulator}" && pwd)
id=${ID:-$(basename "$emulator")}
[[ $id =~ ^[a-z][a-z0-9]{1,30}$ ]] || { echo "build-linux: '$id' is not an emulator's id" >&2; exit 1; }
package=${PACKAGE:-$id}
[[ -n ${PACKAGE:-} || -f $emulator/apps/$id/Cargo.toml ]] || { echo "build-linux: there is no apps/$id" >&2; exit 1; }
label=${2:-$(git -C "$emulator" rev-parse --short=7 HEAD)-local}
[[ $label =~ ^[A-Za-z0-9._-]{1,40}$ ]] || { echo "build-linux: '$label' cannot name files" >&2; exit 1; }
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "build-linux: '$prefix' cannot name files" >&2; exit 1; }
libc=${LIBC:-glibc}
case "$libc" in
  glibc)
    dockerfile="$forge/release/Dockerfile"
    rel_dir="target/release-linux"
    ;;
  musl)
    dockerfile="$forge/release/Dockerfile.musl"
    rel_dir="target/release-linux-musl"
    ;;
  *)
    echo "build-linux: unsupported LIBC '$libc' (use glibc or musl)" >&2
    exit 1
    ;;
esac
arch=$(uname -m)
toolchain=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$emulator/rust-toolchain.toml")
engine=${CONTAINER_ENGINE:-docker}
local_image=emuforge-build-${libc}-${arch}:${toolchain}
remote_image=${BUILD_REGISTRY:-ghcr.io/emuforge}/build-${libc}:${toolchain}
# The image only has what is fetched. Its log is shown when that fails, as it has the reason.
make_image() {
  local log code=0
  local build_args=(--build-arg "RUST_TOOLCHAIN=$toolchain")
  if [[ $libc == glibc ]]; then
    build_args+=(--build-arg "BASE_ARCH=$arch")
  fi
  log=$(mktemp)
  "$engine" build "${build_args[@]}" -f "$dockerfile" -t "$image" "$forge/release" >"$log" 2>&1 || code=$?
  if ((code != 0)); then tail -n 40 "$log" >&2; fi
  rm -f "$log"
  return "$code"
}
if [[ -z ${BUILD_IMAGE:-} ]]; then
  if "$engine" image inspect "$remote_image" >/dev/null 2>&1 || "$engine" pull -q "$remote_image" >/dev/null 2>&1; then
    image=$remote_image
  else
    image=$local_image
    retry make_image
  fi
elif [[ $BUILD_IMAGE == local ]]; then
  image=$local_image
  retry make_image
else
  image=$BUILD_IMAGE
fi
out=$emulator/$rel_dir
mkdir -p "$out/dist" "$out/cargo-home"
# Files of other builds are not this build's.
find "$out/dist" -maxdepth 1 -type f \( -name "$id-*" -o -name SHA256SUMS \) -delete
rm -rf "$out/libretro-info"
# An emulator that uses forge by its path has it at ../forge, which is /forge in there. With
# SIBLINGS, the checkout's folder is /work, and the checkout is /work/<its name>.
if [[ -n ${SIBLINGS:-} ]]; then
  mounts=(-v "$(dirname "$emulator"):/work" -v "$forge:/forge:ro")
  src=/work/$(basename "$emulator")
else
  mounts=(-v "$emulator:/src" -v "$forge:/forge:ro")
  src=/src
fi
compilers=()
[[ -z ${CC:-} ]] || compilers+=(-e "CC=$CC")
[[ -z ${CXX:-} ]] || compilers+=(-e "CXX=$CXX")
[[ -z ${CARGO_BUILD_JOBS:-} ]] || compilers+=(-e "CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS")
# shellcheck disable=SC2016 # the container's shell expands these
"$engine" run --rm -u "$(id -u):$(id -g)" \
  "${mounts[@]}" -w "$src" "${compilers[@]}" \
  -e HOME=/tmp -e CARGO_HOME="$src/$rel_dir/cargo-home" \
  -e CARGO_TARGET_DIR="$src/$rel_dir" \
  -e CARGO_NET_RETRY=10 \
  -e EMUFORGE_BUILD_COMMIT="$label" -e ID="$id" -e PACKAGE="$package" \
  -e LABEL="$label" -e FILE_PREFIX="$prefix" -e LIBC="$libc" -e REL_DIR="$rel_dir" \
  "$image" bash -euo pipefail -c '
    arch=$(uname -m)
    # The core as a libretro core (dual-exporting emuforge_* and retro_*), or a pure forge-c core.
    library= packages=(-p "$PACKAGE")
    if [[ -f apps/$ID-libretro/Cargo.toml ]]; then
      packages+=(-p "$ID-libretro")
      library="$REL_DIR/release/lib${ID}_libretro.so"
    elif [[ -f apps/$ID-core/Cargo.toml ]]; then
      packages+=(-p "$ID-core")
    fi
    # The lab, which a person plays a game with for a report, from the same commit as the app.
    if [[ $PACKAGE == "$ID" && -f apps/$ID-lab/Cargo.toml ]]; then
      packages+=(-p "$ID-lab")
      export LAB="$REL_DIR/release/$ID-lab"
    fi
    cargo build --release --locked "${packages[@]}"
    # What is packaged has no debug information; split-debug.sh keeps it in files of their own.
    built=("$REL_DIR/release/$ID")
    for file in "$library" "${LAB:-}" "$REL_DIR/release/lib${ID}_core.so"; do
      [[ -z $file || ! -f $file ]] || built+=("$file")
    done
    bin=$REL_DIR/stripped
    /forge/release/split-debug.sh "$bin" "${built[@]}"
    library=${library:+$bin/lib${ID}_libretro.so}
    [[ -z ${LAB:-} ]] || export LAB="$bin/$ID-lab"
    /forge/release/package-linux.sh "$ID" "$bin/$ID" \
      "$REL_DIR/dist" "$LABEL" $library

    core_libc=""
    [[ $LIBC == musl ]] && core_libc="-musl"

    # The libretro core by itself: what --install-libretro puts in a front end'\''s folder of cores.
    # Run inside the container so musl binaries execute natively even on a glibc host.
    if [[ -f $bin/lib${ID}_libretro.so ]]; then
      cores=$(mktemp -d)
      "$bin/$ID" --install-libretro "$cores" >/dev/null
      install -m755 /forge/release/install-retroarch.sh "$cores/install-retroarch.sh"
      out_abs=$(readlink -f "$REL_DIR/dist")
      (cd "$cores" && python3 -m zipfile -c "$out_abs/$FILE_PREFIX-$arch-linux$core_libc-libretro.zip" \
        "${ID}_libretro.so" "${ID}_libretro.info" "install-retroarch.sh")
      mkdir -p "$REL_DIR/libretro-info"
      cp "$cores/${ID}_libretro.info" "$REL_DIR/libretro-info/"
      rm -rf "$cores"
    fi

    # Pure forge-c core zip (for live/GPU cores such as xbemu that have apps/<id>-core).
    if [[ -f $bin/lib${ID}_core.so ]]; then
      core_so="$bin/lib${ID}_core.so"
      if [[ $LIBC == glibc ]]; then
        floor=2.28
        need=$(objdump -T "$core_so" | grep -o "GLIBC_[0-9.]*" | sed "s/GLIBC_//" | sort -Vu | tail -1)
        if [[ $(printf "%s\n%s\n" "$need" "$floor" | sort -V | tail -1) != "$floor" ]]; then
          echo "build-linux: $core_so needs glibc $need, and not only $floor" >&2
          exit 1
        fi
      else
        needed=$(readelf -d "$core_so" | grep "(NEEDED)" || true)
        if grep -qE "\[(libc\.so\.6|libm\.so\.6|libpthread\.so\.0|libdl\.so\.2|librt\.so\.1|ld-linux-)" <<<"$needed"; then
          echo "build-linux: $core_so links glibc libraries in a musl build" >&2
          exit 1
        fi
      fi
      cores=$(mktemp -d)
      out_abs=$(readlink -f "$REL_DIR/dist")
      install -m755 "$core_so" "$cores/lib${ID}_core.so"
      (cd "$cores" && python3 -m zipfile -c "$out_abs/$FILE_PREFIX-$arch-linux$core_libc-core.zip" \
        "lib${ID}_core.so")
      rm -rf "$cores"
    fi
  '
(cd "$out/dist" && sha256sum -- "$prefix"-* >SHA256SUMS)
# The debug information, for reading a crash report, is not in dist: it is not published with the
# packages. Unpacked beside the program, its folder joins the package's, and a debugger finds it.
rm -rf "$out/debug"
mkdir -p "$out/debug"
debug=$prefix-$arch-linux-$libc
XZ_OPT=${XZ_OPT:--T0} tar -C "$out/stripped" --owner=0 --group=0 --transform "s,^debug,$debug," \
  -cJf "$out/debug/$debug-debug.tar.xz" debug
echo "build-linux ($arch, $libc): $out/dist, and its debug information in $out/debug"
