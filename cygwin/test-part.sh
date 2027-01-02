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
if timeout -k 30 1500 cargo test -p "$crate" --tests --locked --no-fail-fast -- --exact "${mine[@]}" 2>&1 | tee part.log; then
  exit 0
fi
# Some give themselves two seconds, which a busy computer does not always have.
# Those pass on their own; one that is really wrong fails again
mapfile -t failed < <(sed -n 's/^test \(.*\) \.\.\. FAILED$/\1/p' part.log | sort -u)
if [ "${#failed[@]}" -eq 0 ] || [ "${#failed[@]}" -gt 5 ]; then exit 1; fi
echo "once more, one at a time: ${failed[*]}"
timeout -k 30 600 cargo test -p "$crate" --tests --locked --no-fail-fast -- --test-threads=1 --exact "${failed[@]}"
