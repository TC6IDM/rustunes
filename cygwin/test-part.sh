#!/usr/bin/env bash
# One part of a crate's tests: test-part.sh CRATE PART OF
# On GitHub's Windows all of them took an hour, so several computers share them.
set -euo pipefail
cd "$(dirname "$0")/.."
crate=$1 part=$2 of=$3
./cygwin/again.sh test -p "$crate" --tests --locked --no-run
all=$(cargo test -p "$crate" --tests --locked -- --list 2>/dev/null | sed -n 's/: test$//p' | sort -u)
mapfile -t mine < <(awk -v part="$part" -v of="$of" 'NR % of == part % of' <<< "$all")
echo "${#mine[@]} of $(wc -l <<< "$all") tests"
[ "${#mine[@]}" -gt 0 ]
# One that hangs is named in the log only when the step ends
timeout -k 30 1500 cargo test -p "$crate" --tests --locked --no-fail-fast -- --exact "${mine[@]}"
