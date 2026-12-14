# libheif in Prostor

libheif 1.23.7 (https://github.com/strukturag/libheif/releases/tag/v1.23.7,
`libheif-1.23.7.tar.gz`, SHA-256
`f7483e818503ea6224c8863e4a56ac02c7089021a98472c811c12aa19faf2475`), LGPL-3.0 (`COPYING`), with
libde265 1.1.3 beside it in `third_party/libde265/` (its own `PROSTOR.md`).

`crates/core/build.rs` builds both into `arke-core` with their own CMake, as static libraries:
libde265 first, then libheif with libde265 as its only codec (no other decoder or encoder, no
plugin loading, no zlib for compressed headers, no programs, tests or documentation).
`crates/core/src/heif.rs` decodes HEIC and HEIF pictures with it, which Windows draws only with
the Store's HEIF extension and its paid HEVC one. The app calls it in its thumbnail host, a
process of its own.

Kept from the release: `CMakeLists.txt`, `COPYING`, `README.md`, `cmake/`, `libheif/` (the
library), `libheif.pc.in` and `gnome/` (two small files the top `CMakeLists.txt` always reads).
Left out: `examples/`, `tests/`, `fuzzing/`, `go/`, `gdk-pixbuf/`, `heifio/`, `scripts/`,
`third-party/`, `extra/` and the release's web and CI files; none is read with the switches
above. Nothing in the kept files is changed. `crates/core/tests/data/rainbow-451x461.heic` is
libheif's test picture of the same name (`tests/data/`), for `heif.rs`'s tests.

The LGPL lets the library be replaced: Prostor's whole source, this folder and the build script
included, is public, so a changed libheif builds into it the same way.
