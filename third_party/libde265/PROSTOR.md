# libde265 in Prostor

libde265 1.1.3 (https://github.com/strukturag/libde265/releases/tag/v1.1.3,
`libde265-1.1.3.tar.gz`, SHA-256
`554228bd17788c99a7e63b37ab5634722190e6e2bf60c1dcb01cef328e133905`), LGPL-3.0 (`COPYING`): the
HEVC decoder libheif decodes HEIC pictures with (`third_party/libheif/PROSTOR.md`).

`crates/core/build.rs` builds it as a static library with its own CMake: the decoding library
alone (no programs, no SDL); its SSE kernels and AVX2 ones are chosen at run time by what the
processor has, the AVX-512 ones are left out.

Kept from the release: `CMakeLists.txt`, `COPYING`, `AUTHORS`, `README.md`, `cmake/`,
`libde265/` (the library), `extra/` (its Windows condition variables) and `libde265.pc.in`.
Left out: `dec265/`, `sherlock265/`, `fuzzing/` and the release's other files, none of them read
with the switches above. Nothing in the kept files is changed.
