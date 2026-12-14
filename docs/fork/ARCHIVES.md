# Archives in Prostor's explorer

Goal: archives work as Windows 11 builds them into File Explorer, but complete: an archive opens
as a folder, every common format is read, zip, 7z and the tar family are also written and
changed in place, with every compression method and level the format has, and password-protected
archives are read and written.

## What Arke had

- `arke-core::archive`: extract zip, 7z, tar (.gz, .xz, .bz2, .zst) and RAR (RAR and the
  xz/bzip2/zstd tars through the libarchive Windows 11 ships), split sets; passwords for zip
  (ZipCrypto, AES) and 7z; compress to zip only, no settings; list the first entries for the
  preview pane.
- No RAR decoder may be linked (the UnRAR license is not AGPL-compatible). UnRAR rides along as
  a program of its own instead (`installer/unrar/`), which its license allows.

## How an archive becomes a folder

An archive is a remote location of its own scheme, as SFTP servers and phones are
(`crates/remote`, `remote_shell.rs`): `RemoteUrl { scheme: Archive, host: <the archive's path>,
path: "/inner/path" }`. That brings, without new UI code, everything the explorer does on a
server:

| Explorer | Remote layer | Archive backend |
|---|---|---|
| list a folder, sort, views, search in the folder | `Remotes::list`, `stat` | the archive's index (read once, kept while the file's size and time stay) |
| preview pane, text previews | `read`, `read_head`, `fetch` | one entry extracted to memory or the cache |
| open a file | `fetch` to the cache, open the copy | as above; pictures open in Prostor's viewer |
| copy or drag out, paste elsewhere | `download_file`, `download_to` | selected entries extracted |
| paste or drop in | `upload_file`, `mkdir` | entries added (the archive rewritten) |
| rename, move inside, new folder, delete | `rename`, `mkdir`, `create_empty`, `delete` | the archive rewritten |
| a password | `NeedsLogin` / `LoginFailed`, `sign_in` (session only) | Prostor's password dialog; never saved |

The path the user sees stays Windows': `C:\Users\me\photos.zip\2024\a.jpg`. A path is an archive
path when one of its folders (never the last name alone) ends in an archive extension **and is a
file** (a folder named `x.zip` stays a folder); that is looked at once and remembered.

Writes never leave a broken archive: the new archive is written next to it (`.partial`) and
replaces it only when complete. RAR stays read-only (no RAR writer exists outside WinRAR).

## Creating

"Compress to zip", "Compress to 7z", and "Compress…": format (zip, 7z, tar, tar.gz, tar.xz,
tar.bz2, tar.zst), level (store … ultra), method (zip: Deflate, BZip2, XZ, PPMd — the zip
crate writes no LZMA, and zstd only through its C library; 7z: LZMA2, LZMA, BZip2, PPMd,
Deflate), password (AES-256 for both; 7z can hide the names too), split into volumes (zip, 7z:
`name.001`, `name.002`… as 7-Zip splits). tar.zst has zstd's fastest level only (ruzstd).

## Phases

1. Browse, open, copy and drag out, extract all / selected, passwords for reading (0.1.32).
2. Create with options: `archive/create.rs`, "Compress…" (`compress_dialog.rs`), "Compress to
   7z" (0.1.33).
3. Change in place: add (paste, drop), delete, rename and move inside, new folder and file;
   zip, 7z, tar and tar.gz (`archive/edit.rs`); several items in one writing of the archive
   (0.1.33). RAR and the xz/bz2/zst tars stay read-only.
4. RAR in-process by the libarchive built into Prostor (0.1.46, `third_party/libarchive/`,
   `crates/core/build.rs`), on Windows 10 and 11 alike. An encrypted RAR, which libarchive can't
   decrypt, through a command-line program: the UnRAR the installer puts beside `prostor.exe`
   (0.1.44, `installer/unrar/build.sh`; run only when its SHA-256 is the one built with Prostor),
   then an installed 7-Zip (an old one knows no RAR 5), then WinRAR's; one that can't read the
   archive hands it to the next. A password outside plain ASCII goes to 7-Zip's input when
   there is one. Nothing has to be installed first (Artur 14.12: «все работало без
   предустановленных программ»).
5. A file compressed on its own (`a.txt.gz`, `.xz`, `.bz2`, `.zst`; `archive/single.rs`) is an
   archive of that one file: it opens as a folder, copies out, and "Extract here" puts the file
   beside it (never in a folder of one file). Several gzip members or zstd frames read as one.
   Read-only. A plain `.gz` keeps its own preview (the text inside). 0.1.35.
6. Prostor's desktop menu has the files' archive rows (extract to a folder, extract here,
   compress to zip and 7z, "Compress…"): the desktop asks the resident Prostor
   (`Request::Archive`), which opens a window on the items' folder with them selected and runs
   the row there once it is listed, so the progress, a password and the result show as from the
   explorer's own menu (Windows' "Extract all" shows the files the same way). 0.1.35.

## Still to do

- RAR through 7-Zip is tested with fort's 7-Zip (Linux, no RAR codec) only; the bundled UnRAR in
  the shared test VM with libarchive's RAR test files.
