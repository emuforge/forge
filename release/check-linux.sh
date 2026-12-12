#!/usr/bin/env bash
# Starts both packages on systems that have nothing but what they need, one of them the oldest
# that is supported, and looks for the label in --version. A package with the core's libretro
# library installs it with --install-libretro, and the lab, when there is one, says its help:
#   release/check-linux.sh ID DIST LABEL
set -euo pipefail
# shellcheck source=release/retry.sh
. "$(dirname "$0")/retry.sh"
id=${1:?an id} dist=$(cd "${2:?the folder of packages}" && pwd) label=${3:?a label}
prefix=${FILE_PREFIX:-$id-$label}
name=$prefix-x86_64-linux-glibc
engine=${CONTAINER_ENGINE:-docker}
(cd "$dist" && sha256sum --check --strict SHA256SUMS)
for host in almalinux:8 debian:stable-slim; do
  case $host in
    almalinux:*) deps='dnf install -y -q alsa-lib systemd-libs' ;;
    *) deps='apt-get update -qq && apt-get install -y -qq libasound2 libudev1' ;;
  esac
  # Only what is fetched is tried again: the system, and what the packages need. They are started once.
  "$engine" image inspect "$host" >/dev/null 2>&1 || retry "$engine" pull -q "$host" >/dev/null
  said=$("$engine" run --rm -v "$dist:/dist:ro" -e ID="$id" -e NAME="$name" -e LABS="$prefix-x86_64-linux-lab" "$host" sh -euc "
    n=1
    until { $deps; } >/tmp/deps.log 2>&1; do
      if [ \$n = 5 ]; then tail -n 20 /tmp/deps.log >&2; exit 1; fi
      sleep \$((n * 10))
      n=\$((n + 1))
    done
    tar -xzf \"/dist/\$NAME.tar.gz\" -C /tmp
    \"/tmp/\$NAME/\$ID\" --version
    if [ -f \"/tmp/\$NAME/lib\${ID}_libretro.so\" ]; then
      \"/tmp/\$NAME/\$ID\" --install-libretro /tmp/cores >/dev/null
      grep -q \"corename = \" \"/tmp/cores/\${ID}_libretro.info\"
      cmp \"/tmp/\$NAME/lib\${ID}_libretro.so\" \"/tmp/cores/\${ID}_libretro.so\"
    fi
    if [ -f \"/dist/\$LABS.tar.gz\" ]; then
      tar -xzf \"/dist/\$LABS.tar.gz\" -C /tmp
      \"/tmp/\$LABS/\$ID-lab\" help >/dev/null
    fi
    cd /tmp
    \"/dist/\$NAME.AppImage\" --appimage-extract-and-run --version
  ")
  echo "check-linux: $host: ${said//$'\n'/, }"
  # Each package says it at least once (a front end says it for each core too).
  if (($(grep -cF "($label)" <<<"$said") < 2)); then
    echo "check-linux: on $host, both do not say ($label)" >&2
    exit 1
  fi
done
echo 'check-linux: all passed'
