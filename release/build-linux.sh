#!/usr/bin/env bash
# Builds an emulator's Linux x86-64 release in the container that CI uses, and packages it:
#   release/build-linux.sh EMULATOR [LABEL]
# EMULATOR is its checkout. The app is the package apps/<id>, with the folder's name as its id
# unless ID is set. Where there is apps/<id>-libretro, its library is built too, and is beside
# the program in both packages (`<id> --install-libretro DIR` copies it from there). It is also
# published by itself, for libretro front ends: <id>-<label>-x86_64-linux-libretro.zip has
# <id>_libretro.so and its .info, as --install-libretro writes them, and the .info is kept in
# target/release-linux/libretro-info for the Android core's zip (emulator-release.yml). Where there
# is apps/<id>-lab, the lab is built too, and is packaged by itself as <id>-<label>-x86_64-linux-lab.tar.gz:
# what the harness takes with the app to play a game for a report (`<id>-lab play`). LABEL names
# the files, and --version says it. It is a commit's first 7 letters in CI. Without one, it is
# that and "-local", so that nobody takes the build for one that CI made.
#
# The files are named with <prefix>-... where prefix defaults to <id>-<label> (override via
# FILE_PREFIX, e.g. FILE_PREFIX=<id> for stable releases without a commit SHA in asset names).
# The files are in EMULATOR/target/release-linux/dist. Nothing is sent anywhere.
#
# A program that is not an emulator's app, such as the front end, gives PACKAGE, its Cargo package
# (its program is still ID). SIBLINGS=1 builds it with the folder that has its checkout as /work,
# for one that is built against the checkouts beside it (the front end and its cores). CC and CXX,
# when they are set, are the container's compilers for C and C++ parts (xbemu's want clang).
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
toolchain=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$emulator/rust-toolchain.toml")
engine=${CONTAINER_ENGINE:-docker}
image=${BUILD_IMAGE:-emuforge-build:$toolchain}
# The image only has what is fetched. Its log is shown when that fails, as it has the reason.
make_image() {
  local log code=0
  log=$(mktemp)
  "$engine" build --build-arg "RUST_TOOLCHAIN=$toolchain" -t "$image" "$forge/release" >"$log" 2>&1 || code=$?
  if ((code != 0)); then tail -n 40 "$log" >&2; fi
  rm -f "$log"
  return "$code"
}
if [[ -z ${BUILD_IMAGE:-} ]]; then
  retry make_image
fi
out=$emulator/target/release-linux
mkdir -p "$out/dist" "$out/cargo-home"
# Files of other builds are not this build's.
find "$out/dist" -maxdepth 1 -type f \( -name "$id-*" -o -name SHA256SUMS \) -delete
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
# shellcheck disable=SC2016 # the container's shell expands these
"$engine" run --rm -u "$(id -u):$(id -g)" \
  "${mounts[@]}" -w "$src" "${compilers[@]}" \
  -e HOME=/tmp -e CARGO_HOME="$src/target/release-linux/cargo-home" \
  -e CARGO_TARGET_DIR="$src/target/release-linux" \
  -e CARGO_NET_RETRY=10 \
  -e EMUFORGE_BUILD_COMMIT="$label" -e ID="$id" -e PACKAGE="$package" -e LABEL="$label" -e FILE_PREFIX="$prefix" \
  "$image" bash -euo pipefail -c '
    # The core as a libretro core (dual-exporting emuforge_* and retro_*), or a pure forge-c core.
    library= packages=(-p "$PACKAGE")
    if [[ -f apps/$ID-libretro/Cargo.toml ]]; then
      packages+=(-p "$ID-libretro")
      library=target/release-linux/release/lib"$ID"_libretro.so
    elif [[ -f apps/$ID-core/Cargo.toml ]]; then
      packages+=(-p "$ID-core")
    fi
    # The lab, which a person plays a game with for a report, from the same commit as the app.
    if [[ $PACKAGE == "$ID" && -f apps/$ID-lab/Cargo.toml ]]; then
      packages+=(-p "$ID-lab")
      export LAB=target/release-linux/release/$ID-lab
    fi
    cargo build --release --locked "${packages[@]}"
    /forge/release/package-linux.sh "$ID" target/release-linux/release/"$ID" \
      target/release-linux/dist "$LABEL" $library
  '
# The libretro core by itself: what --install-libretro puts in a front end's folder of cores.
rm -rf "$out/libretro-info"
if [[ -f $out/release/lib${id}_libretro.so ]]; then
  cores=$(mktemp -d)
  "$out/release/$id" --install-libretro "$cores" >/dev/null
  install -m755 "$forge/release/install-retroarch.sh" "$cores/install-retroarch.sh"
  (cd "$cores" && python3 -m zipfile -c "$out/dist/$prefix-x86_64-linux-libretro.zip" \
    "${id}_libretro.so" "${id}_libretro.info" "install-retroarch.sh")
  mkdir -p "$out/libretro-info"
  cp "$cores/${id}_libretro.info" "$out/libretro-info/"
  rm -rf "$cores"
fi
# Pure forge-c core zip (for live/GPU cores such as xbemu that have apps/<id>-core).
if [[ -f $out/release/lib${id}_core.so ]]; then
  cores=$(mktemp -d)
  install -m755 "$out/release/lib${id}_core.so" "$cores/lib${id}_core.so"
  (cd "$cores" && python3 -m zipfile -c "$out/dist/$prefix-x86_64-linux-core.zip" \
    "lib${id}_core.so")
  rm -rf "$cores"
fi
(cd "$out/dist" && sha256sum -- "$prefix"-* >SHA256SUMS)
echo "build-linux: $out/dist"
