#!/usr/bin/env bash
# The licences of everything built into the program: licenses.sh TARGET DIR
set -euo pipefail
cd "$(dirname "$0")/.."
cp LICENSE "$2/rustunes.txt"
cp ACKNOWLEDGEMENTS.md "$2/"
: > "$2/crates.txt"
cargo tree --locked -p rustunes --target "$1" -e normal --prefix none -f '{p}|{l}' | sort -u |
  while IFS='|' read -r package license; do
    read -r name version _ <<< "$package"
    for crate in "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/"$name-${version#v}"; do
      [ -d "$crate" ] || continue
      printf '\n==== %s %s (%s)\n' "$name" "$version" "$license"
      find "$crate" -maxdepth 1 -type f \( -iname 'license*' -o -iname 'copying*' -o -iname 'notice*' \) -exec cat {} +
    done
  done >> "$2/crates.txt"
[ -s "$2/crates.txt" ]
