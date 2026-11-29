#!/usr/bin/env bash
# Starts both packages on systems that have nothing but what they need, one of them the oldest
# that is supported, and looks for the label in --version:
#   release/check-linux.sh ID DIST LABEL
set -euo pipefail
id=${1:?an id} dist=$(cd "${2:?the folder of packages}" && pwd) label=${3:?a label}
name=$id-$label-x86_64-linux-glibc
engine=${CONTAINER_ENGINE:-docker}
(cd "$dist" && sha256sum --check --strict SHA256SUMS)
for host in almalinux:8 debian:stable-slim; do
  case $host in
    almalinux:*) deps='dnf install -y -q alsa-lib systemd-libs' ;;
    *) deps='apt-get update -qq && apt-get install -y -qq libasound2 libudev1' ;;
  esac
  said=$("$engine" run --rm -v "$dist:/dist:ro" -e ID="$id" -e NAME="$name" "$host" sh -euc "
    { $deps; } >/dev/null 2>&1
    tar -xzf \"/dist/\$NAME.tar.gz\" -C /tmp
    \"/tmp/\$NAME/\$ID\" --version
    cd /tmp
    \"/dist/\$NAME.AppImage\" --appimage-extract-and-run --version
  ")
  echo "check-linux: $host: ${said//$'\n'/, }"
  if [[ $(grep -cF "($label)" <<<"$said") != 2 ]]; then
    echo "check-linux: on $host, both do not say ($label)" >&2
    exit 1
  fi
done
echo 'check-linux: all passed'
