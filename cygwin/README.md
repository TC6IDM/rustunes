# rustunes on Windows

Built with MSYS2's own Rust (`x86_64-pc-cygwin`), so that Cygwin's Unix layer
carries the file handling unchanged: held descriptors, inodes, private modes.
The program then needs `msys-2.0.dll` and `msys-gcc_s-seh-1.dll` beside it, in
`usr/bin`, and an `etc/fstab` with `acl`, without which every folder looks
shared and the state directory is refused.

```
pacman -S msys/rust msys/gcc msys/git diffutils patch
cargo fetch --locked
(cd ~/.cargo/registry/src/*/ring-0.17.14 && patch -p1) < cygwin/ring-0.17.14.patch
cargo build --locked
```

`ring-0.17.14.patch` gives ring its Windows assembly and Cygwin's random
source. All of ring's own tests (at 2723abb) pass with it.

It reaches the phone through Apple's service for Windows, at 127.0.0.1:27015.
