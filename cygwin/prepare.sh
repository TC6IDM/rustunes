#!/usr/bin/env bash
# Get the crates and put the Windows assembly into ring. Can be run again.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fetch --locked
for ring in "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/ring-0.17.14; do
  grep -q CYGWIN "$ring/build.rs" && continue
  patch -d "$ring" -p1 --forward < cygwin/ring-0.17.14.patch
done
