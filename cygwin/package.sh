#!/usr/bin/env bash
# The program as it is shipped on Windows: package.sh DIR (a new directory).
# Cygwin takes the folder two above its DLL for the root, hence usr/bin.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:?a new directory}
mkdir -p "$out"/{usr/bin,etc,tmp,licenses}
out=$(cd "$out" && pwd)
./cygwin/again.sh build --release --locked -p rustunes
cp target/release/rustunes.exe "$out/usr/bin/"
strip "$out/usr/bin/rustunes.exe"
cp /usr/bin/msys-2.0.dll /usr/bin/msys-gcc_s-seh-1.dll "$out/usr/bin/"
# Without "acl" every folder looks open to everybody, and the private state
# directory is refused.
echo 'none / cygdrive binary,posix=0,acl,user 0 0' > "$out/etc/fstab"
if ldd "$out/usr/bin/rustunes.exe" | grep -i 'msys-' | grep -viE 'msys-(2\.0|gcc_s-seh-1)\.dll'; then
  echo "it needs a DLL that is not shipped" >&2
  exit 1
fi
./cygwin/licenses.sh x86_64-pc-cygwin "$out/licenses"
cp -r /usr/share/licenses/gcc-libs "$out/licenses/"
cp cygwin/LGPL-3.0.txt "$out/licenses/"
cat > "$out/licenses/msys-2.0.dll.txt" <<END
msys-2.0.dll is the Cygwin library as MSYS2 builds it, unchanged:
$(pacman -Q msys2-runtime) (https://github.com/msys2/msys2-runtime, its source
package is at https://repo.msys2.org/msys/sources/). It is under the GNU Lesser
General Public License, version 3 or later (LGPL-3.0.txt, which adds to
gcc-libs/COPYING3), with Cygwin's linking exception:
https://cygwin.com/licensing.html. It may be replaced with another build of it.
msys-gcc_s-seh-1.dll is $(pacman -Q gcc-libs), under the GPL with the GCC
Runtime Library Exception.
END
