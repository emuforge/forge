#!/usr/bin/env bash
# Builds an emulator's (or the frontend's) iOS app on a Mac with Xcode, and packages it as an
# unsigned/ad-hoc `.ipa` for sideloading (AltStore, SideStore, Sideloadly, TrollStore, Feather)
# or local simulator/device verification:
#
#   release/build-ios.sh EMULATOR [LABEL]
#
# Environment variables:
#   ID                       Bundle/file base id (defaults to basename of EMULATOR)
#   PACKAGE                  Cargo package name (defaults to $ID)
#   APP_ID                   CFBundleIdentifier (defaults to org.emuforge.$ID)
#   APP_NAME                 Display name (defaults to $ID)
#   FILE_PREFIX              Output filename prefix (defaults to $ID-$LABEL)
#   IOS_FLOOR                Minimum iOS version (defaults to 16.0)
#   IOS_TARGET               Rust target: aarch64-apple-ios (default) or aarch64-apple-ios-sim
#   IOS_EXTRA_FRAMEWORKS_DIR Optional dir of pre-built *.framework or *.dylib cores to embed in
#                            Payload/<id>.app/Frameworks/ (used by emuforge frontend)
#   IOS_MOLTENVK             Optional path to iOS MoltenVK.framework to embed (for Vulkan cores)
#   IOS_MOLTENVK_LICENSE     Optional path to MoltenVK LICENSE file (defaults beside IOS_MOLTENVK)
#   IOS_SIGN_IDENTITY        codesign identity (defaults to "-" for ad-hoc / unsigned IPA)
#   IOS_PROVISIONING_PROFILE Optional .mobileprovision to embed as embedded.mobileprovision
#   IOS_ENTITLEMENTS         Optional entitlements plist for signed device/TestFlight builds
#   CARGO_OFFLINE            Set to 0 to allow Cargo network access (default 1: --offline after fetch)
#
# Outputs:
#   - Device (aarch64-apple-ios):
#       EMULATOR/target/release-ios/dist/<prefix>-arm64-ios.ipa
#       EMULATOR/target/release-ios/dist/<prefix>-arm64-ios-core.zip  (when -libretro or -core exists)
#       EMULATOR/target/release-ios/dist/SHA256SUMS
#   - Simulator (aarch64-apple-ios-sim):
#       EMULATOR/target/release-ios-sim/dist/<id>.app
#       EMULATOR/target/release-ios-sim/dist/<id>_core.framework     (when -libretro or -core exists)
set -euo pipefail
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"

emulator=$(cd "${1:?give the checkout of an emulator}" && pwd)
id=${ID:-$(basename "$emulator")}
[[ $id =~ ^[a-z][a-z0-9]{1,30}$ ]] || { echo "build-ios: '$id' is not an emulator's id" >&2; exit 1; }
package=${PACKAGE:-$id}
app_id=${APP_ID:-org.emuforge.$id}
app_name=${APP_NAME:-$id}
[[ -n ${PACKAGE:-} || -f $emulator/apps/$id/Cargo.toml ]] || { echo "build-ios: there is no apps/$id" >&2; exit 1; }
[[ $(uname -s) == Darwin ]] || { echo "build-ios: this builds on macOS with Xcode" >&2; exit 1; }

label=${2:-$(git -C "$emulator" rev-parse --short=7 HEAD 2>/dev/null || echo local)-local}
[[ $label =~ ^[A-Za-z0-9._-]{1,40}$ ]] || { echo "build-ios: '$label' cannot name files" >&2; exit 1; }
prefix=${FILE_PREFIX:-$id-$label}
[[ $prefix =~ ^[A-Za-z0-9._-]{1,80}$ ]] || { echo "build-ios: '$prefix' cannot name files" >&2; exit 1; }

floor=${IOS_FLOOR:-16.0}
target=${IOS_TARGET:-aarch64-apple-ios}
case "$target" in
  aarch64-apple-ios)
    sdk=iphoneos
    platform_name=iPhoneOS
    min_flag="-miphoneos-version-min=$floor"
    out_dir_name=release-ios
    is_sim=0
    ;;
  aarch64-apple-ios-sim)
    sdk=iphonesimulator
    platform_name=iPhoneSimulator
    min_flag="-mios-simulator-version-min=$floor"
    out_dir_name=release-ios-sim
    is_sim=1
    ;;
  *)
    echo "build-ios: unsupported IOS_TARGET '$target' (use aarch64-apple-ios or aarch64-apple-ios-sim)" >&2
    exit 1
    ;;
esac

sdk_path=$(xcrun --sdk "$sdk" --show-sdk-path 2>/dev/null || true)
[[ -n $sdk_path && -d $sdk_path ]] || {
  echo "build-ios: Xcode SDK '$sdk' not found (install Xcode.app and run xcode-select)" >&2
  exit 1
}
sdk_ver=$(xcrun --sdk "$sdk" --show-sdk-version)

out=$emulator/target/$out_dir_name
cargo_target=${CARGO_TARGET_DIR:-$out}
mkdir -p "$out/dist"
find "$out/dist" -maxdepth 1 \( -name "$id-*" -o -name "$prefix-*" -o -name "$id.app" -o -name "${id}_core.framework" -o -name SHA256SUMS \) -exec rm -rf {} +

packages=(-p "$package")
core_pkg=
core_dylib=
if [[ -f $emulator/apps/$id-libretro/Cargo.toml ]]; then
  core_pkg=$id-libretro
  core_dylib=lib${id}_libretro.dylib
  packages+=(-p "$core_pkg")
elif [[ -f $emulator/apps/$id-core/Cargo.toml ]]; then
  core_pkg=$id-core
  core_dylib=lib${id}_core.dylib
  packages+=(-p "$core_pkg")
fi

# Extract package version from Cargo.toml without executing the cross-compiled binary.
manifest_path=$emulator/Cargo.toml
if [[ -f $emulator/apps/$id/Cargo.toml ]]; then
  manifest_path=$emulator/apps/$id/Cargo.toml
fi
version=$(awk -F'"' '
  /^\[package\]/ { in_pkg = 1; next }
  /^\[/ { in_pkg = 0 }
  in_pkg && /^version[[:space:]]*=/ { print $2; exit }
' "$manifest_path")
if [[ -z $version ]]; then
  version=$(awk -F'"' '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && /^version[[:space:]]*=/ { print $2; exit }
  ' "$emulator/Cargo.toml")
fi
version=${version:-0.1.0}

cd "$emulator"
locked_flag=()
if [[ ${CARGO_LOCKED:-1} == 1 ]]; then
  locked_flag=(--locked)
fi
offline_flag=()
if [[ ${CARGO_OFFLINE:-1} == 1 ]]; then
  # Cross-compiling still needs host-target crates cached for --offline builds.
  retry cargo fetch ${locked_flag[@]+"${locked_flag[@]}"} --target "$target" --target host-tuple
  offline_flag=(--offline)
fi

cc_bin=$(xcrun --sdk "$sdk" -f clang)
ar_bin=$(xcrun --sdk "$sdk" -f ar)
target_env=${target//-/_}
target_env_upper=$(printf '%s' "$target_env" | tr '[:lower:]' '[:upper:]')

# Build with explicit iOS SDK sysroot and deployment target so bundled C crates (rusqlite, etc.)
# compile cleanly against iPhoneOS/iPhoneSimulator.
env \
  IPHONEOS_DEPLOYMENT_TARGET="$floor" \
  SDKROOT="$sdk_path" \
  "CC_${target_env}=$cc_bin" \
  "AR_${target_env}=$ar_bin" \
  "CFLAGS_${target_env}=-isysroot $sdk_path $min_flag" \
  "CARGO_TARGET_${target_env_upper}_LINKER=$cc_bin" \
  EMUFORGE_BUILD_COMMIT="$label" \
  CARGO_TARGET_DIR="$cargo_target" \
  cargo build --release ${locked_flag[@]+"${locked_flag[@]}"} ${offline_flag[@]+"${offline_flag[@]}"} --target "$target" "${packages[@]}"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

app=$work/Payload/$id.app
mkdir -p "$app/Frameworks"

bin_src=$cargo_target/$target/release/$id
[[ -f $bin_src ]] || { echo "build-ios: expected binary $bin_src not found" >&2; exit 1; }
install -m755 "$bin_src" "$app/$id"
# Ensure @rpath resolves bundled Frameworks (cores, MoltenVK, etc.).
if ! otool -l "$app/$id" | grep -q '@executable_path/Frameworks'; then
  install_name_tool -add_rpath "@executable_path/Frameworks" "$app/$id"
fi

# Helper: wrap a dynamic library into a valid Apple `.framework` bundle.
make_framework() {
  local src_dylib=$1
  local fw_name=$2
  local dest_dir=$3
  local fw_bundle_id=$4
  local fw=$dest_dir/$fw_name.framework
  rm -rf "$fw"
  mkdir -p "$fw"
  install -m755 "$src_dylib" "$fw/$fw_name"
  install_name_tool -id "@rpath/$fw_name.framework/$fw_name" "$fw/$fw_name"
  cat >"$fw/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>$fw_name</string>
  <key>CFBundleIdentifier</key><string>$fw_bundle_id</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$fw_name</string>
  <key>CFBundlePackageType</key><string>FMWK</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$label</string>
  <key>CFBundleSupportedPlatforms</key><array><string>$platform_name</string></array>
  <key>MinimumOSVersion</key><string>$floor</string>
</dict>
</plist>
EOF
  plutil -lint "$fw/Info.plist" >/dev/null
}

# Embed optional pre-built core frameworks/dylibs (used by emuforge frontend).
if [[ -n ${IOS_EXTRA_FRAMEWORKS_DIR:-} && -d $IOS_EXTRA_FRAMEWORKS_DIR ]]; then
  for item in "$IOS_EXTRA_FRAMEWORKS_DIR"/*; do
    [[ -e $item ]] || continue
    base=$(basename "$item")
    if [[ -d $item && $base == *.framework ]]; then
      cp -R "$item" "$app/Frameworks/$base"
    elif [[ -f $item && $base == *.dylib ]]; then
      stem=${base%.dylib}
      stem=${stem#lib}
      make_framework "$item" "$stem" "$app/Frameworks" "org.emuforge.core.$stem"
    fi
  done
fi

# Embed optional iOS MoltenVK.framework (for Vulkan cores such as n64emu).
if [[ -n ${IOS_MOLTENVK:-} ]]; then
  [[ -d $IOS_MOLTENVK && -f $IOS_MOLTENVK/MoltenVK ]] || {
    echo "build-ios: no MoltenVK.framework at $IOS_MOLTENVK" >&2
    exit 1
  }
  rm -rf "$app/Frameworks/MoltenVK.framework"
  cp -R "$IOS_MOLTENVK" "$app/Frameworks/MoltenVK.framework"
  mvk_lic=${IOS_MOLTENVK_LICENSE:-}
  if [[ -z $mvk_lic ]]; then
    for cand in \
      "$(dirname "$IOS_MOLTENVK")/LICENSE" \
      "$(dirname "$(dirname "$(dirname "$(dirname "$IOS_MOLTENVK")")")")/LICENSE"; do
      if [[ -f $cand ]]; then
        mvk_lic=$cand
        break
      fi
    done
  fi
  if [[ -n $mvk_lic && -f $mvk_lic ]]; then
    mkdir -p "$app/licenses"
    cp "$mvk_lic" "$app/licenses/MoltenVK-LICENSE"
  fi
fi

# Generate iOS app icons from packaging/linux/<id>.png (standard icon set).
icon_plist=""
icon_src=""
if [[ -f packaging/linux/$id.png ]]; then
  icon_src=packaging/linux/$id.png
elif [[ -f packaging/android/icon.png ]]; then
  icon_src=packaging/android/icon.png
fi
if [[ -n $icon_src ]]; then
  sips -z 120 120 "$icon_src" --out "$app/AppIcon60x60@2x.png" >/dev/null
  sips -z 180 180 "$icon_src" --out "$app/AppIcon60x60@3x.png" >/dev/null
  sips -z 152 152 "$icon_src" --out "$app/AppIcon76x76@2x~ipad.png" >/dev/null
  sips -z 167 167 "$icon_src" --out "$app/AppIcon83.5x83.5@2x~ipad.png" >/dev/null
  icon_plist=$(cat <<'ICONEOF'
  <key>CFBundleIcons</key>
  <dict>
    <key>CFBundlePrimaryIcon</key>
    <dict>
      <key>CFBundleIconFiles</key>
      <array>
        <string>AppIcon60x60</string>
      </array>
    </dict>
  </dict>
  <key>CFBundleIcons~ipad</key>
  <dict>
    <key>CFBundlePrimaryIcon</key>
    <dict>
      <key>CFBundleIconFiles</key>
      <array>
        <string>AppIcon60x60</string>
        <string>AppIcon76x76</string>
        <string>AppIcon83.5x83.5</string>
      </array>
    </dict>
  </dict>
ICONEOF
)
fi

# Keys of the app's own, such as what it asks the player's permission for.
more_keys=
[[ ! -f packaging/apple/Info-keys.plist ]] || more_keys=$(<packaging/apple/Info-keys.plist)
cat >"$app/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>$app_name</string>
  <key>CFBundleExecutable</key><string>$id</string>
  <key>CFBundleIdentifier</key><string>$app_id</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$app_name</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$label</string>
  <key>CFBundleSupportedPlatforms</key>
  <array>
    <string>$platform_name</string>
  </array>
  <key>DTPlatformName</key><string>$sdk</string>
  <key>DTSDKName</key><string>$sdk$sdk_ver</string>
  <key>LSRequiresIPhoneOS</key><true/>
  <key>MinimumOSVersion</key><string>$floor</string>
  <key>UIDeviceFamily</key>
  <array>
    <integer>1</integer>
    <integer>2</integer>
  </array>
  <key>UIRequiredDeviceCapabilities</key>
  <array>
    <string>arm64</string>
    <string>metal</string>
  </array>
  <key>UILaunchScreen</key>
  <dict/>
  <key>UIApplicationSceneManifest</key>
  <dict>
    <key>UIApplicationSupportsMultipleScenes</key><false/>
    <key>UISceneConfigurations</key>
    <dict>
      <key>UIWindowSceneSessionRoleApplication</key>
      <array>
        <dict>
          <key>UISceneConfigurationName</key><string>Default Configuration</string>
          <key>UISceneDelegateClassName</key><string>ForgeSceneDelegate</string>
        </dict>
      </array>
    </dict>
  </dict>
  <key>UIRequiresFullScreen</key><false/>
  <key>UIStatusBarHidden</key><true/>
  <key>UIViewControllerBasedStatusBarAppearance</key><false/>
  <key>UIFileSharingEnabled</key><true/>
  <key>LSSupportsOpeningDocumentsInPlace</key><true/>
  <key>LSSupportsGameMode</key><true/>
  <key>GCSupportsControllerUserInteraction</key><true/>
  <key>GCSupportedGameControllers</key>
  <array>
    <dict>
      <key>ProfileName</key><string>ExtendedGamepad</string>
    </dict>
  </array>
  <key>UISupportedInterfaceOrientations</key>
  <array>
    <string>UIInterfaceOrientationPortrait</string>
    <string>UIInterfaceOrientationLandscapeLeft</string>
    <string>UIInterfaceOrientationLandscapeRight</string>
  </array>
  <key>UISupportedInterfaceOrientations~ipad</key>
  <array>
    <string>UIInterfaceOrientationPortrait</string>
    <string>UIInterfaceOrientationPortraitUpsideDown</string>
    <string>UIInterfaceOrientationLandscapeLeft</string>
    <string>UIInterfaceOrientationLandscapeRight</string>
  </array>
$icon_plist
$more_keys
</dict>
</plist>
EOF
plutil -lint "$app/Info.plist" >/dev/null

# Bundle licenses and docs.
for doc in COPYING ATTRIBUTION.md README.md; do
  [[ -f $doc ]] && cp "$doc" "$app/"
done
[[ -d licenses ]] && cp -R licenses "$app/"

if [[ -n ${IOS_PROVISIONING_PROFILE:-} && -f $IOS_PROVISIONING_PROFILE ]]; then
  cp "$IOS_PROVISIONING_PROFILE" "$app/embedded.mobileprovision"
fi

# Remove empty Frameworks folder if nothing was embedded.
rmdir "$app/Frameworks" 2>/dev/null || true

# Code-sign nested frameworks before the app bundle. Default "-" is ad-hoc / unsigned for
# sideloading (AltStore, SideStore, Sideloadly, TrollStore, Feather re-sign automatically).
sign_id=${IOS_SIGN_IDENTITY:--}
entitlements_args=()
if [[ -n ${IOS_ENTITLEMENTS:-} && -f $IOS_ENTITLEMENTS ]]; then
  entitlements_args=(--entitlements "$IOS_ENTITLEMENTS" --generate-entitlement-der)
fi
if [[ -d $app/Frameworks ]]; then
  for fw in "$app/Frameworks/"*; do
    [[ -e $fw ]] || continue
    codesign --force --sign "$sign_id" --timestamp=none "$fw"
  done
fi
codesign --force --sign "$sign_id" --timestamp=none "$app/$id"
codesign --force --sign "$sign_id" --timestamp=none ${entitlements_args[@]+"${entitlements_args[@]}"} "$app"

if [[ $is_sim == 1 ]]; then
  cp -R "$app" "$out/dist/$id.app"
  if [[ -n $core_dylib && -f $cargo_target/$target/release/$core_dylib ]]; then
    make_framework "$cargo_target/$target/release/$core_dylib" "${id}_core" "$out/dist" "org.emuforge.core.$id"
    codesign --force --sign "$sign_id" --timestamp=none "$out/dist/${id}_core.framework"
  fi
  echo "build-ios: $out/dist/$id.app (iOS Simulator $floor+)"
else
  ipa=$out/dist/$prefix-arm64-ios.ipa
  (cd "$work" && ditto -c -k --keepParent --norsrc Payload "$ipa")
  if [[ -n $core_dylib && -f $cargo_target/$target/release/$core_dylib ]]; then
    core_stage=$work/core
    mkdir -p "$core_stage"
    make_framework "$cargo_target/$target/release/$core_dylib" "${id}_core" "$core_stage" "org.emuforge.core.$id"
    codesign --force --sign "$sign_id" --timestamp=none "$core_stage/${id}_core.framework"
    (cd "$core_stage" && ditto -c -k --keepParent --norsrc "${id}_core.framework" "$out/dist/$prefix-arm64-ios-core.zip")
  fi
  (cd "$out/dist" && shasum -a 256 -- "$prefix"-* >SHA256SUMS)
  echo "build-ios: $ipa (iOS $floor+, arm64)"
fi
