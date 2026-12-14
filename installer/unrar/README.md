# UnRAR beside Prostor

Prostor opens RAR archives with nothing installed first: its installer puts `unrar.exe`, RARLAB's
free UnRAR command-line program, beside `prostor.exe`, with its license (`unrar-license.txt`).
Prostor runs it as a program of its own (`crates/core/src/archive/external.rs`), as File
Explorer runs an archiver from its menu; an installed 7-Zip is used first, WinRAR's UnRAR last.

UnRAR is not part of Prostor's code: its license (`license.txt`, RARLAB's) can't join an AGPL
program, and nothing of its source is in this repository. That license lets any package carry the
program: "The UnRAR utility may be freely distributed. It is allowed to distribute UnRAR inside of
other software packages."

`build.sh OUT_DIR` builds it from RARLAB's source (the version and its SHA-256 are pinned there)
with mingw-w64; the installer takes it with `/DUnrarExe=<path>` and leaves it out without.

Prostor runs only the very UnRAR it was built with: the build gets that file's SHA-256 as
`PROSTOR_UNRAR_SHA256`, and a `unrar.exe` beside `prostor.exe` with another is never run (a build
without the hash runs none). A password goes to UnRAR on its input when it is plain ASCII (UnRAR
reads it there in the ANSI code page), off the command line; another only as an argument.
