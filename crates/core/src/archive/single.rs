//! A file compressed on its own (`report.txt.gz`, `.xz`, `.bz2`, `.zst`): an archive of one item,
//! the file without the compressor's extension, so it opens as a folder, copies out and extracts
//! as the other archives do (`docs/fork/ARCHIVES.md`). Decoded in this process by the
//! compressors' own decoders; a file of several members or frames (`cat a.gz b.gz`, a parallel
//! compressor's) reads as one, as the command-line tools read it.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use super::{
    ArchiveError, ArchiveItem, ArchiveKind, ArchiveListing, ExtractOptions, ExtractProgress,
    ExtractSummary, cancelled, write_new_file,
};

/// Up to this size a compressed file is decoded through to tell its item's size (the formats but
/// gzip keep it nowhere sure); bigger ones show the size gzip keeps, or none.
const SIZE_DECODE_MAX: u64 = 8 * 1024 * 1024;

/// The most decoded to tell a size: a small file that decodes to more (a decompression bomb, or
/// just very repetitive data) shows no size rather than keep the listing waiting.
const SIZE_DECODED_MAX: u64 = 64 * 1024 * 1024;

/// The decoded content of `raw`, the bytes of a file compressed as `kind` (`packed` of them).
pub(super) fn decoder<R: Read + 'static>(
    kind: ArchiveKind,
    raw: R,
    packed: u64,
) -> io::Result<Box<dyn Read>> {
    let raw = BufReader::new(raw);
    Ok(match kind {
        ArchiveKind::Gz => Box::new(flate2::read::MultiGzDecoder::new(raw)),
        ArchiveKind::Xz => Box::new(lzma_rust2::XzReader::new(raw, true)),
        ArchiveKind::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(raw)),
        ArchiveKind::Zst => Box::new(super::zstd::ZstdEntry::whole(raw, packed)?),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a file compressed on its own",
            ));
        }
    })
}

/// The file at `path` decoded.
fn open_decoded(kind: ArchiveKind, path: &Path) -> Result<Box<dyn Read>, ArchiveError> {
    let file = File::open(path).map_err(|source| ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    })?;
    let packed = file.metadata().map_or(0, |m| m.len());
    decoder(kind, file, packed).map_err(|source| ArchiveError::Read {
        path: path.to_path_buf(),
        source,
    })
}

/// The one item's name: the file's without the compressor's extension (`a.txt.gz` → `a.txt`).
pub(super) fn item_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    super::folder_name_for(&name)
}

/// The one item's size: decoded through for a small file (up to [`SIZE_DECODED_MAX`]), gzip's own
/// note of it (its last member's size below 4 GiB) for a bigger one; 0 when it can't be told
/// without decoding everything.
pub(super) fn item_size(kind: ArchiveKind, path: &Path) -> u64 {
    let packed = fs::metadata(path).map_or(0, |m| m.len());
    if packed <= SIZE_DECODE_MAX {
        return open_decoded(kind, path)
            .ok()
            .and_then(|decoded| {
                io::copy(&mut decoded.take(SIZE_DECODED_MAX + 1), &mut io::sink()).ok()
            })
            .filter(|&size| size <= SIZE_DECODED_MAX)
            .unwrap_or(0);
    }
    if kind != ArchiveKind::Gz {
        return 0;
    }
    // gzip ends with the size modulo 4 GiB, little-endian.
    let read_tail = || -> io::Result<u64> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::End(-4))?;
        let mut tail = [0u8; 4];
        file.read_exact(&mut tail)?;
        Ok(u64::from(u32::from_le_bytes(tail)))
    };
    read_tail().unwrap_or(0)
}

/// When the item was last changed: the compressed file's own time.
pub(super) fn item_modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The listing of the file at `path`: its one item.
pub(super) fn list(kind: ArchiveKind, path: &Path) -> Result<ArchiveListing, ArchiveError> {
    fs::metadata(path).map_err(|source| ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    })?;
    let size = item_size(kind, path);
    Ok(ArchiveListing {
        items: vec![ArchiveItem {
            path: item_name(path),
            size,
            is_dir: false,
        }],
        files: 1,
        dirs: 0,
        size,
        complete: true,
        encrypted: false,
    })
}

/// Extracts the file at `archive` into `dest` under its item's name, never over a file there.
/// Progress counts the compressed bytes read.
pub(super) fn extract(
    kind: ArchiveKind,
    archive: &Path,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let file = File::open(archive).map_err(|source| ArchiveError::Open {
        path: archive.to_path_buf(),
        source,
    })?;
    let total = file.metadata().map_or(0, |m| m.len());
    let counting = super::CountingReader::new(file);
    let read = counting.read_counter();
    let decoded = decoder(kind, counting, total).map_err(|source| ArchiveError::Read {
        path: archive.to_path_buf(),
        source,
    })?;
    let mut summary = ExtractSummary::default();
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    (opts.progress)(progress);
    let mut on_bytes = |_: u64| {
        progress.done = read.load(std::sync::atomic::Ordering::Relaxed);
        (opts.progress)(progress);
    };
    let target = dest.join(item_name(archive));
    write_new_file(&target, decoded, None, None, &mut on_bytes, opts)?.count(&mut summary);
    summary.cancelled = cancelled(opts);
    Ok(summary)
}

/// The file at `path` decoded: its item, streamed out ([`super::browse::stream`]).
pub(super) fn open_item(kind: ArchiveKind, path: &Path) -> Result<Box<dyn Read>, ArchiveError> {
    open_decoded(kind, path)
}
