#!/usr/bin/env bash
# Run cargo until it gets through: again.sh build --release …
# A fork under Cygwin needs every DLL at the address it had, and a proc macro's
# can be in the way ("address space needed by …"). What is built stays built.
for try in 1 2 3 4 5; do
  cargo "$@" && exit 0
done
exit 1
