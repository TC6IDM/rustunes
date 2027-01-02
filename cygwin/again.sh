#!/usr/bin/env bash
# Run cargo until it gets through: again.sh build --release …
# A fork under Cygwin needs every DLL at the address it had. On GitHub's
# computers a proc macro's own address can be taken ("address space needed by
# …"), each time again, so after a failure they are moved into the range that
# Cygwin keeps for its DLLs. What is built stays built.
base=0x300000000
for try in 1 2 3 4 5 6 7 8; do
  cargo "$@" && exit 0
  echo "attempt $try failed: moving the proc macros to $base"
  find target -name '*.dll' -not -name 'msys-*' -print0 | xargs -0 -r rebase -b "$base" -o 0x10000
  base=$(printf '0x%x' $((base + 0x10000000)))
done
exit 1
