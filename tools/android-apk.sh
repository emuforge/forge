#!/bin/bash
# Builds an emulator's Android app: its standalone mode (forge-app) as a NativeActivity, in one
# APK (arm64-v8a by default; set ANDROID_ABI=x86_64 for local Android Emulator dev builds, and
# ANDROID_DEBUG=1 for faster unstripped debug-profile rebuilds). Run it in the emulator's repository:
#
#   tools/android-apk.sh <package> <app id> <label> [out.apk]
#
#   <package>  the Cargo package of the app (xbemu), whose lib defines `android_main`
#   <app id>   the Android application id (org.emuforge.xbemu)
#   <label>    the name under its icon (xbemu)
#
# Needs the Android SDK (ANDROID_HOME, or ~/Android/Sdk) with a platform, build-tools and the
# NDK, the aarch64-linux-android Rust target and cargo-ndk.
#
# **Its key:** emuforge's own for apps that are installed by hand, with no store
# (EMUFORGE_KEYSTORE and EMUFORGE_KEYSTORE_PASSWORD, or ~/.android/emuforge.keystore with its
# password in ~/.android/emuforge.keystore.password), so that a build from a pre-release and one
# made here update each other. Without it, the debug key (~/.android/debug.keystore, made if
# missing): a build to try, which a pre-release's cannot update.
#
# The libraries in the APK have no debug information and are DEFLATE-compressed with
# `android:extractNativeLibs="true"` so downloads stay small while Android unpacks them once on
# install (set ANDROID_COMPRESS_LIBS=0 to store them uncompressed for direct mmap from the APK).
# target/aarch64-linux-android/release (in CARGO_TARGET_DIR, when that is set) keeps it whole, for
# reading a crash's addresses.
#
# Its icon is packaging/android/icon.png on packaging/android/background's colour, which
# tools/android-icon.sh makes from the logo; without them, Android's default.
#
# The activity is forge's (tools/android/ForgeActivity.java): NativeActivity, with the system's
# file picker, which forge-app opens when it is started without a game, and the system's keyboard
# for a front end's text fields (Keyboard.java).
#
# **The network:** ANDROID_INTERNET=1 lets the app use it (a front end's lookups of games). An
# emulator's own app sends nothing, and has no need of it.
#
# **For profiling:** ANDROID_PROFILEABLE=1 lets the shell profile the app (simpleperf's
# `--app`), as a debuggable build would, without its slower code. Builds to publish leave it out.
#
# Install and start it, with a game or without (the run's arguments, as the command line has them):
#   adb install -r out.apk
#   adb shell am start -n <app id>/org.emuforge.app.ForgeActivity --esa args '<game>,--log,debug'
# Its data folder and log.txt are in /sdcard/Android/data/<app id>/files.
set -euo pipefail

package=${1:?package}
app_id=${2:?app id}
label=${3:?label}
out=${4:-target/android/$package.apk}

sdk=${ANDROID_HOME:-$HOME/Android/Sdk}
# The newest of what is in a folder of the SDK.
newest() { find "$1" -mindepth 1 -maxdepth 1 -name "$2" | sort -V | tail -1; }
ndk=${ANDROID_NDK_HOME:-$(newest "$sdk/ndk" '*')}
tools=$(newest "$sdk/build-tools" '*')
platform=$(newest "$sdk/platforms" 'android-*')
min_api=30
internet=
if [ "${ANDROID_INTERNET:-0}" = 1 ]; then
    internet='
  <uses-permission android:name="android.permission.INTERNET" />'
fi
# **The camera:** ANDROID_SCAN=1 has the screen that reads a QR code (tools/android/ScanActivity.java),
# for an app whose forge-app has the feature `scan`. ANDROID_ROOM=1 has the camera and the microphone
# for a room with other people (tools/android/RoomCamera.java, forge-app's `standalone::room_camera`
# and `mic`). The system asks the player for each when it is first used.
permissions=
scan=
java=$(cd "$(dirname "$0")" && pwd)/android
sources=("$java/"{ForgeActivity,Keyboard}.java)
if [ "${ANDROID_SCAN:-0}" = 1 ] || [ "${ANDROID_ROOM:-0}" = 1 ]; then
    permissions='
  <uses-permission android:name="android.permission.CAMERA" />
  <uses-feature android:name="android.hardware.camera.any" android:required="false" />'
fi
if [ "${ANDROID_ROOM:-0}" = 1 ]; then
    permissions+='
  <uses-permission android:name="android.permission.RECORD_AUDIO" />
  <uses-feature android:name="android.hardware.microphone" android:required="false" />'
    sources+=("$java/RoomCamera.java")
fi
if [ "${ANDROID_SCAN:-0}" = 1 ]; then
    scan='
    <activity android:name="org.emuforge.app.ScanActivity" android:exported="false"
        android:theme="@android:style/Theme.DeviceDefault.NoActionBar"
        android:configChanges="orientation|screenSize|screenLayout|keyboard|keyboardHidden|navigation|uiMode|density|smallestScreenSize" />'
    sources+=("$java/ScanActivity.java")
fi
profileable=
if [ "${ANDROID_PROFILEABLE:-0}" = 1 ]; then
    profileable='
    <profileable android:shell="true" />'
fi
abi=${ANDROID_ABI:-arm64-v8a}
case "$abi" in
    arm64-v8a)
        rust_target=aarch64-linux-android
        ndk_triple=aarch64-linux-android
        ;;
    x86_64)
        rust_target=x86_64-linux-android
        ndk_triple=x86_64-linux-android
        ;;
    *)
        echo "error: unsupported ANDROID_ABI '$abi' (expected arm64-v8a or x86_64)" >&2
        exit 2
        ;;
esac
export ANDROID_NDK_HOME=$ndk ANDROID_NDK_ROOT=$ndk CMAKE_GENERATOR=${CMAKE_GENERATOR:-Ninja}

# The app as a shared library: the package's lib, made a cdylib for this build only.
lib_name=${package//-/_}
if [ "${ANDROID_DEBUG:-0}" = 1 ]; then
    cargo ndk -t "$abi" -P "$min_api" rustc -p "$package" --lib --crate-type cdylib
    lib=${CARGO_TARGET_DIR:-target}/$rust_target/debug/lib$lib_name.so
else
    cargo ndk -t "$abi" -P "$min_api" rustc --release -p "$package" --lib --crate-type cdylib
    lib=${CARGO_TARGET_DIR:-target}/$rust_target/release/lib$lib_name.so
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/lib/$abi" "$work/classes" "$(dirname "$out")"
llvm="$ndk"/toolchains/llvm/prebuilt/linux-x86_64/bin
"$llvm/llvm-strip" --strip-unneeded -o "$work/lib/$abi/lib$lib_name.so" "$lib"
# Optional pre-built core shared libraries to bundle into the APK (used by emuforge frontend so
# mobile packages ship every core in nativeLibraryDir without compiling all emulators from source).
need_cpp=0
if "$llvm/llvm-readelf" -d "$lib" | grep -q 'libc++_shared.so'; then
    need_cpp=1
fi
if [ -n "${ANDROID_EXTRA_LIBS_DIR:-}" ] && [ -d "$ANDROID_EXTRA_LIBS_DIR" ]; then
    for extra in "$ANDROID_EXTRA_LIBS_DIR"/*.so; do
        [ -f "$extra" ] || continue
        base=$(basename "$extra")
        case "$base" in
            lib*) dest="$base" ;;
            *) dest="lib$base" ;;
        esac
        cp "$extra" "$work/lib/$abi/$dest"
        if "$llvm/llvm-readelf" -d "$extra" | grep -q 'libc++_shared.so'; then
            need_cpp=1
        fi
    done
fi
# The C++ runtime, when any bundled library needs it.
if [ "$need_cpp" = 1 ]; then
    cp "$ndk"/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/"$ndk_triple"/libc++_shared.so \
        "$work/lib/$abi/"
fi

# The activity, in Java: NativeActivity and the file picker.
javac -nowarn -Xlint:-options --release 11 -classpath "$platform/android.jar" -d "$work/classes" \
    "${sources[@]}"
find "$work/classes" -name '*.class' -print0 |
    xargs -0 "$tools/d8" --release --min-api "$min_api" --lib "$platform/android.jar" --output "$work"

# The icon: an adaptive one, the logo on its plate's colour.
icon_attr=
res_args=()
if [ -f packaging/android/icon.png ] && [ -f packaging/android/background ]; then
    mkdir -p "$work/res/mipmap-xxxhdpi" "$work/res/mipmap-anydpi-v26" "$work/res/values" "$work/compiled"
    cp packaging/android/icon.png "$work/res/mipmap-xxxhdpi/icon_foreground.png"
    cat > "$work/res/values/colors.xml" <<COLORS
<?xml version="1.0" encoding="utf-8"?>
<resources><color name="icon_background">$(cat packaging/android/background)</color></resources>
COLORS
    cat > "$work/res/mipmap-anydpi-v26/icon.xml" <<ICON
<?xml version="1.0" encoding="utf-8"?>
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
  <background android:drawable="@color/icon_background" />
  <foreground android:drawable="@mipmap/icon_foreground" />
</adaptive-icon>
ICON
    "$tools/aapt2" compile --dir "$work/res" -o "$work/compiled/res.zip"
    res_args=("$work/compiled/res.zip")
    icon_attr=' android:icon="@mipmap/icon" android:roundIcon="@mipmap/icon"'
fi

extract_libs=true
if [ "${ANDROID_COMPRESS_LIBS:-1}" = 0 ]; then
    extract_libs=false
fi
cat > "$work/AndroidManifest.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="$app_id" android:versionCode="1" android:versionName="0.1.0">
  <uses-sdk android:minSdkVersion="$min_api" android:targetSdkVersion="${platform##*-}" />
  <uses-feature android:glEsVersion="0x00030000" android:required="true" />
  <!-- The gamepads' motors. -->
  <uses-permission android:name="android.permission.VIBRATE" />$internet$permissions
  <uses-feature android:name="android.hardware.gamepad" android:required="false" />
  <uses-feature android:name="android.hardware.touchscreen" android:required="false" />
  <application android:label="$label" android:hasCode="true" android:isGame="true"$icon_attr
      android:appCategory="game" android:extractNativeLibs="$extract_libs"
      android:enableOnBackInvokedCallback="false"
      android:theme="@android:style/Theme.NoTitleBar.Fullscreen">$profileable
    <activity android:name="org.emuforge.app.ForgeActivity" android:exported="true"
        android:screenOrientation="fullUser" android:launchMode="singleTask"
        android:configChanges="orientation|screenSize|screenLayout|keyboard|keyboardHidden|navigation|uiMode|density|smallestScreenSize">
      <meta-data android:name="android.app.lib_name" android:value="$lib_name" />
      <intent-filter>
        <action android:name="android.intent.action.MAIN" />
        <category android:name="android.intent.category.LAUNCHER" />
      </intent-filter>
    </activity>$scan
  </application>
</manifest>
EOF

"$tools/aapt2" link -o "$work/base.apk" --manifest "$work/AndroidManifest.xml" -I "$platform/android.jar" \
    "${res_args[@]}"
if [ "$extract_libs" = true ]; then
    # Compress native libraries in the APK so downloads stay small; Android extracts them once on install.
    (cd "$work" && zip -qr base.apk lib classes.dex)
else
    # Store native libraries uncompressed so Android maps them straight from the APK.
    (cd "$work" && zip -qr0 base.apk lib && zip -qr base.apk classes.dex)
fi
"$tools/zipalign" -f -P 16 4 "$work/base.apk" "$work/aligned.apk"
keystore=${EMUFORGE_KEYSTORE:-}
password=${EMUFORGE_KEYSTORE_PASSWORD:-}
if [ -z "$keystore" ] && [ -f "$HOME/.android/emuforge.keystore" ]; then
    keystore=$HOME/.android/emuforge.keystore
    password=$(cat "$HOME/.android/emuforge.keystore.password")
fi
# A password that was stored from a file can end with its newline, which is not part of it.
password=${password%$'\n'}
password=${password%$'\r'}
if [ -n "$keystore" ]; then
    EMUFORGE_PASSWORD=$password "$tools/apksigner" sign --ks "$keystore" --ks-key-alias emuforge \
        --ks-pass env:EMUFORGE_PASSWORD --key-pass env:EMUFORGE_PASSWORD \
        --out "$out" "$work/aligned.apk"
else
    keystore=${ANDROID_DEBUG_KEYSTORE:-$HOME/.android/debug.keystore}
    if [ ! -f "$keystore" ]; then
        mkdir -p "$(dirname "$keystore")"
        keytool -genkeypair -keystore "$keystore" -storepass android -keypass android -alias androiddebugkey \
            -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US"
    fi
    "$tools/apksigner" sign --ks "$keystore" --ks-pass pass:android --key-pass pass:android \
        --out "$out" "$work/aligned.apk"
fi
echo "$out"
