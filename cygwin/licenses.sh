#!/usr/bin/env bash
# The licences of everything built into the program: licenses.sh TARGET DIR
set -euo pipefail
cd "$(dirname "$0")/.."
cp LICENSE "$2/rustunes.txt"
cp ACKNOWLEDGEMENTS.md "$2/"
: > "$2/crates.txt"
cargo tree --locked -p rustunes --target "$1" -e normal --no-dedupe --prefix none -f '{p}|{l}' | sort -u |
  while IFS='|' read -r package license; do
    read -r name version _ <<< "$package"
    for crate in "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/"$name-${version#v}"; do
      [ -d "$crate" ] || continue
      printf '\n==== %s %s (%s)\n' "$name" "$version" "$license"
      echo "Its source: https://crates.io/crates/$name/${version#v}"
      texts=$(find "$crate" -maxdepth 1 -type f \( -iname 'license*' -o -iname 'copying*' -o -iname 'notice*' \))
      if [ -n "$texts" ]; then
        find "$crate" -maxdepth 1 -type f \( -iname 'license*' -o -iname 'copying*' -o -iname 'notice*' \) -exec cat {} +
      else
        # Some are published without the text
        awk '/^authors = /{on=1} on{print} on&&/\]/{exit}' "$crate/Cargo.toml"
        echo "The text of its licence: https://spdx.org/licenses/"
      fi
    done
  done >> "$2/crates.txt"
[ -s "$2/crates.txt" ]
