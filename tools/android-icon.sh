#!/bin/bash
# Makes an emulator's Android icon from its logo, for tools/android-apk.sh: an adaptive icon's
# foreground, packaging/android/icon.png, and its background colour, packaging/android/background,
# which is the colour of the logo's plate (its first <rect>). Run it in the emulator's repository
# when the logo changes; the result is committed, as packaging/linux/<name>.png is.
#
#   tools/android-icon.sh assets/logo/<name>-icon.svg
#
# An adaptive icon is 108 dp, and a launcher shows the middle 72 dp or less, in its own shape. The
# logo is drawn at 80 dp, so that the plate's edge is outside what is shown and the mark is well
# inside it: launchers cut the corners, and the plate's colour behind fills the rest.
# Needs inkscape or rsvg-convert, and ImageMagick.
set -euo pipefail
svg=${1:?the logo, an SVG}
out=packaging/android
canvas=432  # 108 dp at xxxhdpi (4 px per dp)
art=320     # 80 dp
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if command -v rsvg-convert >/dev/null; then
    rsvg-convert --width "$art" --height "$art" --format png --output "$work/art.png" "$svg"
else
    inkscape --export-type=png --export-width="$art" --export-height="$art" \
        --export-filename="$work/art.png" "$svg" >/dev/null 2>&1
fi
magick -size "${canvas}x${canvas}" xc:none "$work/art.png" -gravity center -composite \
    -strip "$out/icon.png"
plate=$(grep -o '<rect[^>]*>' "$svg" | head -1 | grep -o 'fill="#[0-9A-Fa-f]\{6\}"' | cut -d'"' -f2)
echo "${plate:?the logo has no plate (a <rect> with a fill)}" > "$out/background"
echo "$out/icon.png, background $plate"
