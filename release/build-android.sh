#!/bin/bash
# Builds an emulator's Android app for a release, from nothing, as on anybody's machine:
#
#   release/build-android.sh <emulator dir> <label> [<package> <app id> <name>]
#
# The package, the app id and its name are the emulator's own (`nesemu`, `org.emuforge.nesemu`,
# `nesemu`) unless they are given. The APK is <dir>/target/release-android/dist/
# <id>-<label>-arm64-android.apk, with the id from the folder's name ($ID if set). Where there is
# apps/<id>-libretro, its library is built for Android too, as libretro front ends there name a
# core (<id>_libretro_android.so), into <dir>/target/release-android/libretro: the release puts
# it in a zip with the .info that the Linux build wrote (emulator-release.yml).
#
# What it needs, it installs, at the versions named here: the Android SDK's NDK, platform and
# build-tools (the SDK is ANDROID_HOME's, as GitHub's runners have it), the Rust target and
# cargo-ndk. The key is EMUFORGE_KEYSTORE_BASE64 and EMUFORGE_KEYSTORE_PASSWORD when they are
# set (a pre-release), or else what tools/android-apk.sh says.
set -euo pipefail

dir=$(cd "${1:?emulator dir}" && pwd)
label=${2:?label}
id=${ID:-$(basename "$dir")}
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "build-android: '$prefix' cannot name files" >&2; exit 1; }
package=${3:-$id}
app_id=${4:-org.emuforge.$id}
name=${5:-$id}
forge=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"

ndk_version=30.0.16248370
platform=android-36
build_tools=36.1.0
cargo_ndk=4.1.2

sdk=${ANDROID_HOME:?ANDROID_HOME, the Android SDK}
sdkmanager=$(find "$sdk/cmdline-tools" -path '*/bin/sdkmanager' | sort -V | tail -1)
want=()
[ -d "$sdk/ndk/$ndk_version" ] || want+=("ndk;$ndk_version")
[ -d "$sdk/platforms/$platform" ] || want+=("platforms;$platform")
[ -d "$sdk/build-tools/$build_tools" ] || want+=("build-tools;$build_tools")
if [ ${#want[@]} -gt 0 ]; then
    # `yes` ends when sdkmanager stops reading: its failure there is not one.
    (yes || true) | "$sdkmanager" --licenses > /dev/null || true
    retry "$sdkmanager" --install "${want[@]}" > /dev/null
fi
export ANDROID_NDK_HOME=$sdk/ndk/$ndk_version
export ANDROID_NDK_ROOT=$ANDROID_NDK_HOME

cd "$dir"
rustup target add aarch64-linux-android
if ! cargo ndk --version 2>/dev/null | grep -q "$cargo_ndk"; then
    "$forge/release/install-ci-tools.sh" cargo-ndk || true
fi
if ! cargo ndk --version 2>/dev/null | grep -q "$cargo_ndk"; then
    retry cargo install cargo-ndk --version "$cargo_ndk" --locked
fi

if [ -n "${EMUFORGE_KEYSTORE_BASE64:-}" ]; then
    keys=$(mktemp -d)
    trap 'rm -rf "$keys"' EXIT
    base64 --decode <<< "$EMUFORGE_KEYSTORE_BASE64" > "$keys/emuforge.keystore"
    export EMUFORGE_KEYSTORE=$keys/emuforge.keystore
fi

out=target/release-android/dist/$prefix-arm64-android.apk
rm -rf target/release-android/dist target/release-android/libretro
EMUFORGE_BUILD_COMMIT=$label "$forge/tools/android-apk.sh" "$package" "$app_id" "$name" "$out"
ls -l "$out"

# The libretro/forge-c dual-export core, or pure forge-c core, for Android: same API level as app.
if [ -f "apps/$id-libretro/Cargo.toml" ]; then
    min_api=$(sed -n 's/^min_api=//p' "$forge/tools/android-apk.sh")
    EMUFORGE_BUILD_COMMIT=$label cargo ndk -t arm64-v8a -P "$min_api" build --release -p "$id-libretro"
    llvm=$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -maxdepth 2 -name bin -type d | head -1)
    mkdir -p target/release-android/libretro
    "$llvm/llvm-strip" --strip-unneeded \
        -o "target/release-android/libretro/${id}_libretro_android.so" \
        "target/aarch64-linux-android/release/lib${id}_libretro.so"
    if "$llvm/llvm-nm" -D --undefined-only "target/release-android/libretro/${id}_libretro_android.so" | grep -qE '[[:space:]]android_main$'; then
        echo "build-android: ${id}_libretro_android.so has an unresolved android_main symbol (dlopen would fail on Android)" >&2
        exit 1
    fi
    ls -l target/release-android/libretro
elif [ -f "apps/$id-core/Cargo.toml" ]; then
    min_api=$(sed -n 's/^min_api=//p' "$forge/tools/android-apk.sh")
    EMUFORGE_BUILD_COMMIT=$label cargo ndk -t arm64-v8a -P "$min_api" build --release -p "$id-core"
    llvm=$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -maxdepth 2 -name bin -type d | head -1)
    mkdir -p target/release-android/core
    "$llvm/llvm-strip" --strip-unneeded \
        -o "target/release-android/core/lib${id}_core.so" \
        "target/aarch64-linux-android/release/lib${id}_core.so"
    if "$llvm/llvm-nm" -D --undefined-only "target/release-android/core/lib${id}_core.so" | grep -qE '[[:space:]]android_main$'; then
        echo "build-android: lib${id}_core.so has an unresolved android_main symbol (dlopen would fail on Android)" >&2
        exit 1
    fi
    (cd target/release-android/core && python3 -m zipfile -c "../dist/$prefix-arm64-android-core.zip" "lib${id}_core.so")
    ls -l target/release-android/dist
fi
