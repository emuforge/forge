#!/usr/bin/env bash
# Writes stripped copies of built ELF programs and libraries, and their debug information beside
# them in files of their own:
#   split-debug.sh OUT FILE...
# OUT/<name> is FILE without its DWARF (the code, the dynamic symbols and the symbol table stay,
# so a backtrace still names functions), with a .gnu_debuglink to <name>.debug. OUT/debug/<name>.debug
# has the DWARF and the symbols (objcopy --only-keep-debug), and OUT/debug/<name>.dwp is FILE's split
# DWARF package when the build wrote one (split-debuginfo = "packed"). A debugger finds both when
# they are beside the program or in its debug folder. The files that were built are not changed, so
# running it again gives the same files.
set -euo pipefail
out=$(mkdir -p "${1:?a folder for the stripped files}" && readlink -f "$1")
shift
(($#)) || { echo "split-debug: give the files to strip" >&2; exit 1; }
objcopy=${OBJCOPY:-objcopy}
rm -rf "$out"
mkdir -p "$out/debug"
for file in "$@"; do
  file=$(readlink -f "$file") name=$(basename "$file")
  "$objcopy" --only-keep-debug "$file" "$out/debug/$name.debug"
  chmod 644 "$out/debug/$name.debug"
  # The link is made in the debug folder, as objcopy reads the debug file by the name it is given.
  (cd "$out/debug" && "$objcopy" --strip-unneeded --add-gnu-debuglink="$name.debug" "$file" "../$name")
  [[ ! -f $file.dwp ]] || cp "$file.dwp" "$out/debug/$name.dwp"
  echo "split-debug: $name $(stat -c %s "$file") -> $(stat -c %s "$out/$name") bytes"
done
