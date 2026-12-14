# libarchive in Prostor

libarchive 3.8.11 (https://github.com/libarchive/libarchive/releases/tag/v3.8.11,
`libarchive-3.8.11.tar.gz`, SHA-256
`900fe9fc7237c2b04f090f3c3648de8fe597525771f5035016537ce2d667d12b`), BSD-2-Clause (`COPYING`).
`crates/core/build.rs` builds it into `arke-core` on Windows with its own CMake, without any of the
libraries it can use (no zlib, xz, zstd, OpenSSL, iconv...), as a static library:
`crates/core/src/archive/libarchive.rs` reads RAR (4 and 5) with it in-process, on Windows 10 and
11 alike, with nothing installed.

Kept from the release: `CMakeLists.txt`, `COPYING`, `build/` and the library's own files in
`libarchive/`. Left out: the tests (`libarchive/test/`, but its `CMakeLists.txt`, which the build
reads and skips) and the programs (`tar/`, `cpio/`, `cat/`, `unzip/`, but their `CMakeLists.txt`
files and their tests', the same), `contrib/`, `doc/`, `examples/`, `test_utils/`, the autotools
files. Nothing in the kept files is changed.
