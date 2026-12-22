#!/usr/bin/env bash
# Builds an emulator's macOS release on a Mac, and packages it as an app:
#   release/build-macos.sh EMULATOR [LABEL]
# EMULATOR is its checkout, and the app is its package apps/<id>, as with build-linux.sh. LABEL
# names the files, and --version says it; without one, it is the commit's first 7 letters and
# "-local", so that nobody takes the build for one that CI made.
#
# It runs on macOS 12 and later: every build sets MACOSX_DEPLOYMENT_TARGET to $MACOS_FLOOR, so it
# also runs there and uses nothing newer. ARCHS chooses what it is built for: arm64 (Apple
# silicon), the default, or "arm64 x86_64" for one universal program for Apple silicon and Intel
# Macs, which lipo joins. It needs Rust's targets for them (rustup target add aarch64-apple-darwin
# x86_64-apple-darwin) and Apple's command line tools, and no Xcode.
#
# <id>.app has the program in Contents/MacOS, with the core's libretro library beside it where
# there is apps/<id>-libretro (lib<id>_libretro.dylib, which `<id> --install-libretro DIR`
# copies), an optional MoltenVK library in Contents/Frameworks when MOLTENVK is set (a path to
# libMoltenVK.dylib, or "brew" for Homebrew's molten-vk), the icon from packaging/macos/<id>.icns
# when present or else from packaging/linux/<id>.png, and COPYING, ATTRIBUTION.md, README.md and
# licenses/ in Contents/Resources. It says that it is a game (LSSupportsGameMode): macOS gives it
# Game Mode, and lets it have a gamepad's home button for its menu (forge-app's home_button.rs),
# which it does not let a bare program have. It is signed for this machine only (ad hoc), which is what
# Apple silicon needs to run it; it is not signed with a Developer ID or notarized, so a Mac that
# downloads it asks the player to allow it in System Settings, Privacy & Security.
#
# The files are in EMULATOR/target/release-macos/dist: <id>-<label>-<arch>-macos.zip, where arch
# is arm64 or universal, and SHA256SUMS. Nothing is sent anywhere.
set -euo pipefail
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"
forge=$(cd "$(dirname "$0")/.." && pwd)
emulator=$(cd "${1:?give the checkout of an emulator}" && pwd)
id=${ID:-$(basename "$emulator")}
[[ $id =~ ^[a-z][a-z0-9]{1,30}$ ]] || { echo "build-macos: '$id' is not an emulator's id" >&2; exit 1; }
package=${PACKAGE:-$id}
[[ -n ${PACKAGE:-} || -f $emulator/apps/$id/Cargo.toml ]] || { echo "build-macos: there is no apps/$id" >&2; exit 1; }
[[ $(uname -s) == Darwin ]] || { echo "build-macos: this builds on macOS" >&2; exit 1; }
label=${2:-$(git -C "$emulator" rev-parse --short=7 HEAD)-local}
[[ $label =~ ^[A-Za-z0-9._-]{1,40}$ ]] || { echo "build-macos: '$label' cannot name files" >&2; exit 1; }
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "build-macos: '$prefix' cannot name files" >&2; exit 1; }
floor=${MACOS_FLOOR:-12.0}
read -r -a archs <<<"${ARCHS:-arm64}"
targets=()
for arch in "${archs[@]}"; do
  case $arch in
    arm64) targets+=(aarch64-apple-darwin) ;;
    x86_64) targets+=(x86_64-apple-darwin) ;;
    *) echo "build-macos: '$arch' is not arm64 or x86_64" >&2; exit 1 ;;
  esac
done
((${#archs[@]} == 1)) && kind=${archs[0]} || kind=universal

moltenvk=
moltenvk_license=
if [[ -n ${MOLTENVK:-} ]]; then
  if [[ $MOLTENVK == brew ]]; then
    brew_prefix=$(brew --prefix 2>/dev/null || echo /opt/homebrew)
    moltenvk=$brew_prefix/opt/molten-vk/lib/libMoltenVK.dylib
  else
    moltenvk=$MOLTENVK
  fi
  [[ -f $moltenvk ]] || { echo "build-macos: no MoltenVK at $moltenvk" >&2; exit 1; }
  moltenvk_license=$(dirname "$(dirname "$moltenvk")")/LICENSE
  [[ -f $moltenvk_license ]] || { echo "build-macos: no MoltenVK license beside $moltenvk" >&2; exit 1; }
  # MoltenVK has to need nothing but the system's, and carry every architecture we package.
  moltenvk_deps=$(otool -L "$moltenvk" | tail -n +3)
  if grep -vqE '^[[:space:]]+(/System/Library/|/usr/lib/)' <<<"$moltenvk_deps"; then
    echo "build-macos: $moltenvk links libraries outside the system:" >&2
    otool -L "$moltenvk" >&2
    exit 1
  fi
  moltenvk_archs=" $(lipo -archs "$moltenvk") "
  for arch in "${archs[@]}"; do
    if [[ $moltenvk_archs != *" $arch "* ]]; then
      echo "build-macos: $moltenvk has ($moltenvk_archs) and lacks $arch" >&2
      exit 1
    fi
  done
fi

out=$emulator/target/release-macos
cargo_target=${CARGO_TARGET_DIR:-$out}
mkdir -p "$out/dist"
# Files of other builds are not this build's.
find "$out/dist" -maxdepth 1 -type f \( -name "$id-*" -o -name SHA256SUMS \) -delete
packages=(-p "$package")
library=
core_lib=
if [[ -f $emulator/apps/$id-libretro/Cargo.toml ]]; then
  packages+=(-p "$id-libretro")
  library=lib${id}_libretro.dylib
elif [[ -f $emulator/apps/$id-core/Cargo.toml ]]; then
  packages+=(-p "$id-core")
  core_lib=lib${id}_core.dylib
fi

cd "$emulator"
for target in "${targets[@]}"; do
  retry cargo fetch --locked --target "$target" --target host-tuple
  MACOSX_DEPLOYMENT_TARGET=$floor EMUFORGE_BUILD_COMMIT=$label CARGO_TARGET_DIR=$cargo_target \
    cargo build --release --locked --offline --target "$target" "${packages[@]}"
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# One program (and library) for all the architectures.
join() {
  local file=$1 into=$2 parts=()
  for target in "${targets[@]}"; do parts+=("$cargo_target/$target/release/$file"); done
  lipo -create "${parts[@]}" -output "$into"
}
app=$work/$id.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
join "$id" "$app/Contents/MacOS/$id"
[[ -z $library ]] || join "$library" "$app/Contents/MacOS/$library"

# A program that would not start on the floor was built wrongly, and is not packaged.
minos_of() {
  otool -arch "$1" -l "$2" | awk '/LC_BUILD_VERSION/ { found = 1 } found && $1 == "minos" { print $2; exit }'
}
for file in "$app/Contents/MacOS/"*; do
  for arch in "${archs[@]}"; do
    minos=$(minos_of "$arch" "$file")
    if [[ $minos != "$floor" ]]; then
      echo "build-macos: $(basename "$file") ($arch) is for macOS $minos, and not $floor" >&2
      exit 1
    fi
  done
done

minimum=$floor
if [[ -n $moltenvk ]]; then
  mkdir -p "$app/Contents/Frameworks"
  install -m644 "$moltenvk" "$app/Contents/Frameworks/libMoltenVK.dylib"
  for arch in "${archs[@]}"; do
    m=$(minos_of "$arch" "$moltenvk")
    if [[ -n $m ]]; then
      minimum=$(printf '%s\n%s\n' "$minimum" "$m" | sort -V | tail -1)
    fi
  done
fi

version=$("$app/Contents/MacOS/$id" --version | awk '{ print $2 }')
# Keys of the app's own, such as what it asks the player's permission for.
more_keys=
[[ ! -f packaging/apple/Info-keys.plist ]] || more_keys=$(<packaging/apple/Info-keys.plist)
cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>$id</string>
  <key>CFBundleIconFile</key><string>$id</string>
  <key>CFBundleIdentifier</key><string>org.emuforge.$id</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$id</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$label</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.games</string>
  <key>LSMinimumSystemVersion</key><string>$minimum</string>
  <key>LSSupportsGameMode</key><true/>
  <key>NSHighResolutionCapable</key><true/>
$more_keys
</dict>
</plist>
EOF
plutil -lint "$app/Contents/Info.plist" >/dev/null

# The icon: a pre-rendered macOS icon when the emulator has one, else made from Linux's PNG.
if [[ -f packaging/macos/$id.icns ]]; then
  install -m644 "packaging/macos/$id.icns" "$app/Contents/Resources/$id.icns"
else
  icons=$work/$id.iconset
  mkdir "$icons"
  for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "packaging/linux/$id.png" --out "$icons/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "packaging/linux/$id.png" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$icons" -o "$app/Contents/Resources/$id.icns"
fi

texts=(COPYING ATTRIBUTION.md README.md)
[[ ! -d licenses ]] || texts+=(licenses)
cp -R "${texts[@]}" "$app/Contents/Resources/"
if [[ -n $moltenvk ]]; then
  mkdir -p "$app/Contents/Resources/licenses"
  install -m644 "$moltenvk_license" "$app/Contents/Resources/licenses/MoltenVK-LICENSE"
fi

# Sign nested libraries before the main bundle executable, or codesign rejects the bundle when
# the executable's name sorts before lib<id>_libretro.dylib.
[[ -z $moltenvk ]] || codesign --force --sign - --timestamp=none "$app/Contents/Frameworks/libMoltenVK.dylib"
[[ -z $library ]] || codesign --force --sign - --timestamp=none "$app/Contents/MacOS/$library"
codesign --force --sign - --timestamp=none "$app/Contents/MacOS/$id"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict "$app"

name=$prefix-$kind-macos
ditto -c -k --keepParent "$app" "$out/dist/$name.zip"
if [[ -n $library ]]; then
  lr_cores=$work/libretro
  "$app/Contents/MacOS/$id" --install-libretro "$lr_cores" >/dev/null
  install -m755 "$forge/release/install-retroarch.command" "$lr_cores/install-retroarch.command"
  (cd "$lr_cores" && python3 -m zipfile -c "$out/dist/$name-libretro.zip" \
    "${id}_libretro.dylib" "${id}_libretro.info" "install-retroarch.command")
elif [[ -n $core_lib ]]; then
  core_stage=$work/core
  mkdir -p "$core_stage"
  join "$core_lib" "$core_stage/$core_lib"
  codesign --force --sign - --timestamp=none "$core_stage/$core_lib"
  (cd "$core_stage" && python3 -m zipfile -c "$out/dist/$name-core.zip" "$core_lib")
fi
(cd "$out/dist" && shasum -a 256 -- "$prefix"-* >SHA256SUMS)
echo "build-macos: $out/dist/$name.zip (macOS $minimum and later, ${archs[*]})"
