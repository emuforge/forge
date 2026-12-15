#!/usr/bin/env bash
# Installs prebuilt x86_64 Linux CI helper binaries (forge-docs, cargo-deny, cargo-ndk) from
# emuforge/forge's rolling `ci-tools` GitHub Release, verifying SHA256SUMS before extracting.
#
#   release/install-ci-tools.sh [--dir BIN_DIR] TOOL [TOOL...]
#
# Exits non-zero on unsupported hosts, when CI_TOOLS_OFFLINE=1, or if the release download or
# checksum verification fails, so callers can fall back cleanly to `cargo install --locked`.
set -euo pipefail
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"

dir=${CARGO_HOME:-$HOME/.cargo}/bin
if [[ ${1:-} == --dir ]]; then
  dir=${2:?--dir needs a path}
  shift 2
fi
(($# > 0)) || { echo "install-ci-tools: give at least one tool name" >&2; exit 2; }

if [[ ${CI_TOOLS_OFFLINE:-0} == 1 ]]; then
  exit 1
fi
if [[ $(uname -s) != Linux || $(uname -m) != x86_64 ]]; then
  exit 1
fi

base=${CI_TOOLS_URL:-https://github.com/emuforge/forge/releases/download/ci-tools}
archive=forge-ci-tools-x86_64-linux.tar.gz

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

retry curl -fsSL -o "$work/$archive" "$base/$archive"
retry curl -fsSL -o "$work/SHA256SUMS" "$base/SHA256SUMS"
(cd "$work" && sha256sum --check --strict SHA256SUMS >/dev/null)

mkdir -p "$work/bin" "$dir"
tar -xzf "$work/$archive" -C "$work/bin"

for tool in "$@"; do
  [[ $tool =~ ^[a-z0-9][a-z0-9_-]*$ ]] || { echo "install-ci-tools: bad tool name '$tool'" >&2; exit 2; }
  if [[ $tool == cargo-ndk ]]; then
    for bin in cargo-ndk cargo-ndk-env cargo-ndk-runner cargo-ndk-test; do
      if [[ -f "$work/bin/$bin" ]]; then
        install -m755 "$work/bin/$bin" "$dir/$bin"
      fi
    done
    [[ -x "$dir/cargo-ndk" ]] || { echo "install-ci-tools: cargo-ndk missing from archive" >&2; exit 1; }
  else
    [[ -f "$work/bin/$tool" ]] || { echo "install-ci-tools: $tool missing from archive" >&2; exit 1; }
    install -m755 "$work/bin/$tool" "$dir/$tool"
  fi
done
