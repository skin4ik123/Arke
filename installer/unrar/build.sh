#!/bin/bash
# Builds unrar.exe (x64, static) from RARLAB's UnRAR source with mingw-w64, for the installer
# (README.md). Usage: build.sh OUT_DIR. Needs curl and x86_64-w64-mingw32-g++-posix.
set -euo pipefail
VERSION=7.3.3
SHA256=d4221a218c58be33154e0aba4249b6f5eb022e9f72fa7ba3d61906f63be8c970
OUT=$(realpath "${1:?OUT_DIR}")
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"
curl -fsSL "https://www.rarlab.com/rar/unrarsrc-$VERSION.tar.gz" -o src.tar.gz
echo "$SHA256  src.tar.gz" | sha256sum -c -
tar -xzf src.tar.gz
# Headers named in mixed case (Visual Studio's), which mingw spells in lower case.
mkdir shim obj
for h in PowrProf.h Sddl.h Wbemidl.h; do
    echo "#include <$(echo "$h" | tr 'A-Z' 'a-z')>" > "shim/$h"
done
# The sources of UnRAR.vcxproj, as Visual Studio builds the program.
SOURCES=$(grep -o 'ClCompile Include="[^"]*"' unrar/UnRAR.vcxproj | sed 's/.*="//;s/"$//' | grep -v rarpch.cpp)
for f in $SOURCES; do
    x86_64-w64-mingw32-g++-posix -c -O2 -std=c++17 -DUNRAR -DUNICODE -D_UNICODE \
        -D_WIN32_WINNT=0x0601 -I shim -w "unrar/$f" -o "obj/${f%.cpp}.o"
done
x86_64-w64-mingw32-g++-posix -O2 -static -static-libgcc -static-libstdc++ obj/*.o \
    -o "$OUT/unrar.exe" -lpowrprof -lole32 -loleaut32 -luuid -lwbemuuid -lshell32 \
    -ladvapi32 -lcrypt32 -lshlwapi -lbcrypt
x86_64-w64-mingw32-strip "$OUT/unrar.exe"
echo "built $OUT/unrar.exe (UnRAR $VERSION)"
