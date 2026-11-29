#!/usr/bin/env bash
# Makes the pictures a site serves: media.sh LIST SITE
# LIST is `forge media`'s. Each pack is fetched and must have the size and
# the SHA-256 its batch gives; only the files listed are taken from it, and
# only as bytes, so a pack cannot put a link or a path here. Each picture is
# decoded and encoded again as one small WebP, N.webp, which lists use too. Pictures are a
# bonus, so they are lossy and at most 480 wide. A smaller one keeps its size.
set -euo pipefail
list=$(realpath "$1") site=$2
mkdir -p "$site/media"
work=$(mktemp -d)
cut -f1-3 "$list" | sort -u | while IFS=$'\t' read -r sha url bytes; do
  curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 --max-filesize "$bytes" -o "$work/pack.tar" "$url"
  echo "$sha  $work/pack.tar" | sha256sum --check --quiet
  mkdir -p "$work/$sha"
  grep "^$sha" "$list" | cut -f4 > "$work/names"
  # As another, unprivileged layout: no owners, modes or links are kept.
  tar -xf "$work/pack.tar" -C "$work/$sha" --no-same-owner --no-same-permissions --files-from "$work/names"
  if [ -n "$(find "$work/$sha" ! -type d \( ! -type f -o -links +1 \) -print -quit)" ]; then
    echo "a pack holds something that is not a plain file" >&2
    exit 1
  fi
  # shellcheck disable=SC2016 # the inner shell expands these
  while read -r name; do
    out="$site/media/${name%.jpg}"
    mkdir -p "$(dirname "$out")"
    printf '%s\0%s\0' "$work/$sha/$name" "$out"
  done < "$work/names" | xargs -0 -n 2 -P "$(nproc)" bash -euo pipefail -c '
    size=$(file -b "$0" | grep -oE "[0-9]+x[0-9]+" | tail -n 1)
    resize=()
    if ((${size%x*} > 480)); then resize=(-resize 480 0); fi
    timeout 60 cwebp -quiet -metadata none -m 6 -q 50 "${resize[@]}" "$0" -o "$1.webp"'
done
echo '<!doctype html><title>emuforge pictures</title>' > "$site/index.html"
mb=$(du -sm --apparent-size "$site" | cut -f1)
echo "$(find "$site/media" -name '*.webp' | wc -l) pictures, $mb MB"
# Pages takes about 1 GB. The results are elsewhere, and do not wait for this.
if ((mb > 800)); then
  echo "these pictures are too large for Pages: show fewer, or make them smaller" >&2
  exit 1
fi
