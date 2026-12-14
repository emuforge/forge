#!/usr/bin/env bash
# Downloads and verifies the official Khronos MoltenVK iOS dynamic framework (`MoltenVK.framework`)
# and its Apache-2.0 LICENSE file into an output directory for `build-ios.sh` (`IOS_MOLTENVK`).
#
# Usage: fetch-ios-moltenvk.sh OUT_DIR
set -euo pipefail
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"

out_dir=${1:?usage: fetch-ios-moltenvk.sh OUT_DIR}
version=${MOLTENVK_IOS_VERSION:-v1.4.2}
url="https://github.com/KhronosGroup/MoltenVK/releases/download/$version/MoltenVK-ios.tar"
expected_sha=${MOLTENVK_IOS_SHA256:-b5d947b1660e6e9fed40b9cd2387e160aaab9e80b775c0cef7e14059405178c1}

mkdir -p "$out_dir"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

tarball="$work/MoltenVK-ios.tar"
echo "fetch-ios-moltenvk: downloading MoltenVK $version ..."
retry curl -fsSL -L -o "$tarball" "$url"

if command -v shasum >/dev/null 2>&1; then
  got_sha=$(shasum -a 256 "$tarball" | awk '{print $1}')
else
  got_sha=$(sha256sum "$tarball" | awk '{print $1}')
fi
if [[ $got_sha != "$expected_sha" ]]; then
  echo "fetch-ios-moltenvk: SHA-256 mismatch (expected $expected_sha, got $got_sha)" >&2
  exit 1
fi

tar -xf "$tarball" -C "$work" MoltenVK/LICENSE MoltenVK/MoltenVK/dynamic
fw_src="$work/MoltenVK/MoltenVK/dynamic/MoltenVK.xcframework/ios-arm64/MoltenVK.framework"
lic_src="$work/MoltenVK/LICENSE"
[[ -d $fw_src && -f $fw_src/MoltenVK ]] || {
  echo "fetch-ios-moltenvk: ios-arm64 MoltenVK.framework missing in archive" >&2
  exit 1
}

rm -rf "$out_dir/MoltenVK.framework"
cp -R "$fw_src" "$out_dir/MoltenVK.framework"
cp "$lic_src" "$out_dir/LICENSE"
echo "fetch-ios-moltenvk: staged $out_dir/MoltenVK.framework ($version)"
