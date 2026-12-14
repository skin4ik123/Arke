//! Making archives with every setting (`docs/fork/ARCHIVES.md`): zip (Deflate, BZip2, XZ,
//! PPMd; AES-256 password), 7z (LZMA2, LZMA, BZip2, PPMd, Deflate; AES-256 password, names hidden
//! too if wanted), and tar, plain or compressed (gz, xz, bz2, zst); a level for each; zip and 7z
//! split into volumes (`a.7z.001`, `a.7z.002`…, as 7-Zip splits, which Arke reads back).
//!
//! Every encoder is pure Rust. As [`super::compress`]: links are never followed, nothing is
//! written over, and a cancelled or failed archive leaves nothing behind (it is written beside
//! its name and moved there only when whole).

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use super::{ArchiveError, CompressOptions, CompressSummary, Entry, ExtractProgress, collect};

/// What kind of archive to make.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// `.zip`: opens everywhere.
    Zip,
    /// `.7z`: the smallest.
    SevenZip,
    /// `.tar`: not compressed.
    Tar,
    /// `.tar.gz`.
    TarGz,
    /// `.tar.xz`.
    TarXz,
    /// `.tar.bz2`.
    TarBz2,
    /// `.tar.zst`.
    TarZst,
}

impl Format {
    /// Every format, in the order they are offered.
    pub const ALL: [Self; 7] = [
        Self::Zip,
        Self::SevenZip,
        Self::Tar,
        Self::TarGz,
        Self::TarXz,
        Self::TarBz2,
        Self::TarZst,
    ];

    /// The file name's ending, with its dot.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::SevenZip => ".7z",
            Self::Tar => ".tar",
            Self::TarGz => ".tar.gz",
            Self::TarXz => ".tar.xz",
            Self::TarBz2 => ".tar.bz2",
            Self::TarZst => ".tar.zst",
        }
    }

    /// Its name as shown.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::SevenZip => "7z",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarXz => "TAR.XZ",
            Self::TarBz2 => "TAR.BZ2",
            Self::TarZst => "TAR.ZST",
        }
    }

    /// The methods it can compress with, the usual first; none to choose from for tar.
    pub const fn methods(self) -> &'static [Method] {
        match self {
            Self::Zip => &[Method::Deflate, Method::Bzip2, Method::Xz, Method::Ppmd],
            Self::SevenZip => &[
                Method::Lzma2,
                Method::Lzma,
                Method::Bzip2,
                Method::Ppmd,
                Method::Deflate,
            ],
            _ => &[],
        }
    }

    /// Whether it can be protected with a password (zip and 7z).
    pub const fn takes_password(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZip)
    }

    /// Whether the names can be hidden behind the password too (7z).
    pub const fn hides_names(self) -> bool {
        matches!(self, Self::SevenZip)
    }

    /// Whether it can be split into volumes Arke reads back (zip and 7z).
    pub const fn splits(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZip)
    }

    /// Whether its level can be chosen (zstd here has its fastest level only).
    pub const fn has_levels(self) -> bool {
        !matches!(self, Self::Tar | Self::TarZst)
    }
}

/// How hard to compress.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Level {
    /// Stored as they are.
    Store,
    /// The fastest.
    Fastest,
    /// Fast.
    Fast,
    /// The usual balance.
    #[default]
    Normal,
    /// Smaller, slower.
    Maximum,
    /// The smallest, the slowest.
    Ultra,
}

impl Level {
    /// Every level, in the order they are offered.
    pub const ALL: [Self; 6] = [
        Self::Store,
        Self::Fastest,
        Self::Fast,
        Self::Normal,
        Self::Maximum,
        Self::Ultra,
    ];

    /// The 0-9 scale most encoders take.
    const fn number(self) -> u32 {
        match self {
            Self::Store => 0,
            Self::Fastest => 1,
            Self::Fast => 3,
            Self::Normal => 6,
            Self::Maximum => 8,
            Self::Ultra => 9,
        }
    }
}

/// A compression method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    /// Deflate: what every zip tool reads.
    Deflate,
    /// BZip2.
    Bzip2,
    /// XZ (LZMA2 in a zip).
    Xz,
    /// PPMd: best for text.
    Ppmd,
    /// LZMA2: 7z's own.
    Lzma2,
    /// LZMA.
    Lzma,
}

impl Method {
    /// Its name as shown.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Deflate => "Deflate",
            Self::Bzip2 => "BZip2",
            Self::Xz => "XZ",
            Self::Ppmd => "PPMd",
            Self::Lzma2 => "LZMA2",
            Self::Lzma => "LZMA",
        }
    }
}

/// Everything about the archive to make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Its format.
    pub format: Format,
    /// How hard to compress.
    pub level: Level,
    /// The method; `None`: the format's usual one.
    pub method: Option<Method>,
    /// Protects it (zip and 7z).
    pub password: Option<String>,
    /// Hides the names behind the password too (7z).
    pub hide_names: bool,
    /// Splits it into volumes of this many bytes (zip and 7z).
    pub volume: Option<u64>,
}

impl Settings {
    /// The usual archive of `format`: the usual method at the usual level, no password, one file.
    pub const fn plain(format: Format) -> Self {
        Self {
            format,
            level: Level::Normal,
            method: None,
            password: None,
            hide_names: false,
            volume: None,
        }
    }

    fn method(&self) -> Option<Method> {
        self.method
            .filter(|m| self.format.methods().contains(m))
            .or_else(|| self.format.methods().first().copied())
    }

    fn password(&self) -> Option<&str> {
        self.password
            .as_deref()
            .filter(|p| !p.is_empty() && self.format.takes_password())
    }

    fn volume(&self) -> Option<u64> {
        self.volume
            .filter(|&v| v >= MIN_VOLUME && self.format.splits())
    }
}

/// The most volumes looked for ([`made_files`]): `.999` is the last three-digit name.
const MAX_VOLUMES: usize = 999;

/// The smallest volume: smaller would make thousands of files.
pub const MIN_VOLUME: u64 = 64 * 1024;

/// Files of a 7z compressed together (solid) until they hold this much: smaller archives in one
/// block, big ones in blocks a file inside can be read out of without decoding everything before
/// it.
const SOLID_BLOCK: u64 = 64 * 1024 * 1024;

/// The files a split archive is written to: `dest.001`, `dest.002`…
pub fn volume_path(dest: &Path, number: usize) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(format!(".{number:03}"));
    PathBuf::from(name)
}

/// The files an archive made by [`create`] is: `first` alone, or every volume of a split one
/// (`first` is its `.001`).
pub fn made_files(first: &Path) -> Vec<PathBuf> {
    let shown = first.as_os_str().to_string_lossy();
    let Some(base) = shown.strip_suffix(".001") else {
        return vec![first.to_path_buf()];
    };
    let base = PathBuf::from(base);
    (1..=MAX_VOLUMES)
        .map(|n| volume_path(&base, n))
        .take_while(|p| p.exists())
        .collect()
}

/// Makes the archive `dest` of `sources` (files and folders of one folder). A split archive is
/// written as `dest.001`, `dest.002`… ([`volume_path`]).
pub fn create(
    sources: &[PathBuf],
    dest: &Path,
    settings: &Settings,
    opts: &CompressOptions<'_>,
) -> Result<CompressSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("create archive", dest);
    let mut summary = CompressSummary::default();
    let mut entries = Vec::new();
    for source in sources {
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        collect(source, &name, &mut entries, &mut summary, opts.cancel);
    }
    if opts.cancel.load(Ordering::Relaxed) {
        summary.cancelled = true;
        return Ok(summary);
    }
    let total = entries
        .iter()
        .map(|e| match e {
            Entry::File { size, .. } => *size,
            Entry::Dir { .. } => 0,
        })
        .sum();
    let mut out = Out::new(dest, settings.volume())?;
    let mut work = Work {
        opts,
        progress: ExtractProgress {
            total,
            ..ExtractProgress::default()
        },
        summary: &mut summary,
    };
    let written = match settings.format {
        Format::Zip => write_zip(&mut out, &entries, settings, &mut work),
        Format::SevenZip => write_7z(&mut out, &entries, settings, &mut work),
        _ => write_tar(&mut out, &entries, settings, &mut work),
    };
    let cancelled = opts.cancel.load(Ordering::Relaxed);
    match written {
        Ok(()) if !cancelled => {
            out.finish()?;
            Ok(summary)
        }
        Ok(()) => {
            out.discard();
            summary.cancelled = true;
            Ok(summary)
        }
        Err(_) if cancelled => {
            out.discard();
            summary.cancelled = true;
            Ok(summary)
        }
        Err(e) => {
            out.discard();
            Err(e)
        }
    }
}

/// What writing tells and asks as it goes.
pub(super) struct Work<'a, 'o> {
    pub(super) opts: &'a CompressOptions<'o>,
    progress: ExtractProgress,
    pub(super) summary: &'a mut CompressSummary,
}

impl<'a, 'o> Work<'a, 'o> {
    /// Writing with `opts`, counting into `summary`.
    pub(super) const fn new(
        opts: &'a CompressOptions<'o>,
        total: u64,
        summary: &'a mut CompressSummary,
    ) -> Self {
        Self {
            opts,
            progress: ExtractProgress {
                done: 0,
                total,
                files: 0,
            },
            summary,
        }
    }
}

impl<'o> Work<'_, 'o> {
    /// A file to read in, counted as it is read; stops it when cancelled.
    fn open(&self, path: &Path) -> Result<Counted<'o>, ArchiveError> {
        let file = File::open(path).map_err(|source| ArchiveError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(Counted {
            file,
            cancel: self.opts.cancel,
            progress: self.opts.progress,
            done: std::cell::Cell::new(self.progress),
            unreported: 0,
        })
    }

    /// A file went in whole (its bytes were counted as they were read).
    fn file_done(&mut self, size: u64) {
        self.progress.done = self.progress.done.saturating_add(size);
        self.progress.files += 1;
        self.summary.files += 1;
        (self.opts.progress)(self.progress);
    }
}

/// A file being read into the archive: reports the bytes now and then, and fails with
/// `Interrupted` once the job is cancelled.
struct Counted<'a> {
    file: File,
    cancel: &'a AtomicBool,
    progress: &'a (dyn Fn(ExtractProgress) + Sync),
    done: std::cell::Cell<ExtractProgress>,
    unreported: u64,
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.file.read(buf)?;
        self.unreported += n as u64;
        if self.unreported >= 1 << 20 {
            let mut done = self.done.get();
            done.done = done.done.saturating_add(self.unreported);
            self.done.set(done);
            self.unreported = 0;
            (self.progress)(done);
        }
        Ok(n)
    }
}

/// A local time as zip keeps it.
fn zip_time(opts: &CompressOptions<'_>, time: Option<SystemTime>) -> Option<zip::DateTime> {
    let [year, month, day, hour, minute, second] = (opts.local_time)(time?)?;
    zip::DateTime::from_date_and_time(
        year,
        u8::try_from(month).ok()?,
        u8::try_from(day).ok()?,
        u8::try_from(hour).ok()?,
        u8::try_from(minute).ok()?,
        u8::try_from(second).ok()?,
    )
    .ok()
}

pub(super) fn write_err(dest: &Path) -> impl Fn(io::Error) -> ArchiveError + '_ {
    move |source| {
        if source.kind() == io::ErrorKind::Interrupted {
            ArchiveError::Read {
                path: dest.to_path_buf(),
                source,
            }
        } else {
            ArchiveError::Create {
                path: dest.to_path_buf(),
                source,
            }
        }
    }
}

pub(super) fn zip_err(dest: &Path) -> impl Fn(zip::result::ZipError) -> ArchiveError + '_ {
    move |e| ArchiveError::Create {
        path: dest.to_path_buf(),
        source: io::Error::other(e),
    }
}

fn write_zip(
    out: &mut Out,
    entries: &[Entry],
    settings: &Settings,
    work: &mut Work<'_, '_>,
) -> Result<(), ArchiveError> {
    let dest = out.dest.clone();
    let mut zip = zip::ZipWriter::new(out.writer());
    zip_entries(&mut zip, entries, settings, work, &dest)?;
    zip.finish().map_err(zip_err(&dest))?;
    Ok(())
}

/// Writes `entries` into `zip` as `settings` say.
pub(super) fn zip_entries<W: Write + Seek>(
    zip: &mut zip::ZipWriter<W>,
    entries: &[Entry],
    settings: &Settings,
    work: &mut Work<'_, '_>,
    dest: &Path,
) -> Result<(), ArchiveError> {
    use zip::write::SimpleFileOptions;
    let method = match (settings.level, settings.method()) {
        (Level::Store, _) => zip::CompressionMethod::Stored,
        (_, Some(Method::Bzip2)) => zip::CompressionMethod::Bzip2,
        (_, Some(Method::Xz)) => zip::CompressionMethod::Xz,
        (_, Some(Method::Ppmd)) => zip::CompressionMethod::Ppmd,
        _ => zip::CompressionMethod::Deflated,
    };
    let level = match method {
        zip::CompressionMethod::Stored => None,
        // PPMd and BZip2 take 1-9.
        zip::CompressionMethod::Ppmd | zip::CompressionMethod::Bzip2 => {
            Some(i64::from(settings.level.number().max(1)))
        }
        _ => Some(i64::from(settings.level.number())),
    };
    let password = settings.password();
    for entry in entries {
        if work.opts.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        match entry {
            Entry::Dir { name, modified } => {
                let mut options = SimpleFileOptions::default();
                if let Some(time) = zip_time(work.opts, *modified) {
                    options = options.last_modified_time(time);
                }
                zip.add_directory(name.as_str(), options)
                    .map_err(zip_err(dest))?;
                work.summary.dirs += 1;
            }
            Entry::File {
                path,
                name,
                size,
                modified,
            } => {
                let mut options = SimpleFileOptions::default()
                    .compression_method(method)
                    .compression_level(level)
                    .large_file(*size >= u64::from(u32::MAX));
                if let Some(time) = zip_time(work.opts, *modified) {
                    options = options.last_modified_time(time);
                }
                let Ok(mut reader) = work.open(path) else {
                    work.summary.skipped += 1;
                    continue;
                };
                match password {
                    Some(password) => zip.start_file(
                        name.as_str(),
                        options.with_aes_encryption(zip::AesMode::Aes256, password),
                    ),
                    None => zip.start_file(name.as_str(), options),
                }
                .map_err(zip_err(dest))?;
                io::copy(&mut reader, zip).map_err(write_err(dest))?;
                work.file_done(*size);
            }
        }
    }
    Ok(())
}

fn write_7z(
    out: &mut Out,
    entries: &[Entry],
    settings: &Settings,
    work: &mut Work<'_, '_>,
) -> Result<(), ArchiveError> {
    use sevenz_rust2::encoder_options::{
        AesEncoderOptions, Bzip2Options, DeflateOptions, Lzma2Options, LzmaOptions, PpmdOptions,
    };
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod};
    let dest = out.dest.clone();
    let seven_err = |e: sevenz_rust2::Error| ArchiveError::Create {
        path: dest.clone(),
        source: io::Error::other(e.to_string()),
    };
    let mut writer = ArchiveWriter::new(out.writer()).map_err(seven_err)?;
    let level = settings.level.number();
    let method: EncoderConfiguration = match (settings.level, settings.method()) {
        (Level::Store, _) => EncoderConfiguration::new(EncoderMethod::COPY),
        (_, Some(Method::Lzma)) => LzmaOptions::from_level(level).into(),
        (_, Some(Method::Bzip2)) => Bzip2Options::from_level(level.max(1)).into(),
        (_, Some(Method::Ppmd)) => PpmdOptions::from_level(level.max(1)).into(),
        (_, Some(Method::Deflate)) => DeflateOptions::from_level(level).into(),
        _ => Lzma2Options::from_level(level).into(),
    };
    let mut methods = Vec::new();
    if let Some(password) = settings.password() {
        methods.push(AesEncoderOptions::new(password.into()).into());
        writer.set_encrypt_header(settings.hide_names);
    }
    methods.push(method);
    writer.set_content_methods(methods);
    // Folders first, then the files in solid blocks.
    let mut block: Vec<(ArchiveEntry, &Path, u64)> = Vec::new();
    let mut block_size = 0;
    for entry in entries {
        if work.opts.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        match entry {
            Entry::Dir { name, .. } => {
                let name = name.trim_end_matches('/');
                let item = ArchiveEntry::from_path(Path::new(""), name.to_owned());
                let item = ArchiveEntry {
                    is_directory: true,
                    ..item
                };
                writer
                    .push_archive_entry::<&[u8]>(item, None)
                    .map_err(seven_err)?;
                work.summary.dirs += 1;
            }
            Entry::File {
                path, name, size, ..
            } => {
                block.push((ArchiveEntry::from_path(path, name.clone()), path, *size));
                block_size += size;
                if block_size >= SOLID_BLOCK {
                    push_block(&mut writer, std::mem::take(&mut block), work, &dest)?;
                    block_size = 0;
                }
            }
        }
    }
    push_block(&mut writer, block, work, &dest)?;
    writer.finish().map_err(write_err(&dest))?;
    Ok(())
}

/// Files of a 7z compressed together.
pub(super) fn push_block<W: Write + Seek>(
    writer: &mut sevenz_rust2::ArchiveWriter<W>,
    block: Vec<(sevenz_rust2::ArchiveEntry, &Path, u64)>,
    work: &mut Work<'_, '_>,
    dest: &Path,
) -> Result<(), ArchiveError> {
    if block.is_empty() {
        return Ok(());
    }
    let mut items = Vec::new();
    let mut readers = Vec::new();
    let mut sizes = Vec::new();
    for (item, path, size) in block {
        match work.open(path) {
            Ok(reader) => {
                items.push(item);
                readers.push(sevenz_rust2::SourceReader::new(reader));
                sizes.push(size);
            }
            Err(_) => work.summary.skipped += 1,
        }
    }
    writer
        .push_archive_entries(items, readers)
        .map_err(|e| ArchiveError::Create {
            path: dest.to_path_buf(),
            source: io::Error::other(e.to_string()),
        })?;
    for size in sizes {
        work.file_done(size);
    }
    Ok(())
}

fn write_tar(
    out: &mut Out,
    entries: &[Entry],
    settings: &Settings,
    work: &mut Work<'_, '_>,
) -> Result<(), ArchiveError> {
    let dest = out.dest.clone();
    let level = settings.level.number();
    let sink = out.writer();
    match settings.format {
        Format::TarGz => {
            let gz = flate2::write::GzEncoder::new(sink, flate2::Compression::new(level));
            let gz = fill_tar(gz, entries, work, &dest)?;
            gz.finish().map_err(write_err(&dest))?;
        }
        Format::TarXz => {
            let options = lzma_rust2::XzOptions::with_preset(level);
            let xz = lzma_rust2::XzWriter::new(sink, options).map_err(write_err(&dest))?;
            let xz = fill_tar(xz, entries, work, &dest)?;
            xz.finish().map_err(write_err(&dest))?;
        }
        Format::TarBz2 => {
            let bz = bzip2::write::BzEncoder::new(sink, bzip2::Compression::new(level.max(1)));
            let bz = fill_tar(bz, entries, work, &dest)?;
            bz.finish().map_err(write_err(&dest))?;
        }
        Format::TarZst => {
            // ruzstd compresses from a reader: the tar is made on a thread of its own into a
            // pipe.
            let (from, into) = io::pipe().map_err(write_err(&dest))?;
            std::thread::scope(|scope| {
                let maker = scope.spawn(|| fill_tar(into, entries, work, &dest).map(drop));
                let mut sink = sink;
                ruzstd::encoding::compress(
                    from,
                    &mut sink,
                    ruzstd::encoding::CompressionLevel::Fastest,
                );
                sink.flush().map_err(write_err(&dest))?;
                maker.join().unwrap_or_else(|_| {
                    Err(ArchiveError::Create {
                        path: dest.clone(),
                        source: io::Error::other("the tar maker stopped"),
                    })
                })
            })?;
        }
        _ => {
            let mut plain = fill_tar(sink, entries, work, &dest)?;
            plain.flush().map_err(write_err(&dest))?;
        }
    }
    Ok(())
}

/// Writes the tar of `entries` into `sink`, which it gives back to be finished.
fn fill_tar<W: Write>(
    sink: W,
    entries: &[Entry],
    work: &mut Work<'_, '_>,
    dest: &Path,
) -> Result<W, ArchiveError> {
    let mut tar = tar::Builder::new(sink);
    tar.mode(tar::HeaderMode::Deterministic);
    tar_entries(&mut tar, entries, work, dest)?;
    tar.into_inner().map_err(write_err(dest))
}

/// Writes `entries` into `tar`.
pub(super) fn tar_entries<W: Write>(
    tar: &mut tar::Builder<W>,
    entries: &[Entry],
    work: &mut Work<'_, '_>,
    dest: &Path,
) -> Result<(), ArchiveError> {
    for entry in entries {
        if work.opts.cancel.load(Ordering::Relaxed) {
            break;
        }
        let mut header = tar::Header::new_gnu();
        let (name, modified) = match entry {
            Entry::Dir { name, modified } => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_size(0);
                (name.as_str(), modified)
            }
            Entry::File {
                name,
                size,
                modified,
                ..
            } => {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(0o644);
                header.set_size(*size);
                (name.as_str(), modified)
            }
        };
        let seconds = modified
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        header.set_mtime(seconds);
        match entry {
            Entry::Dir { .. } => {
                tar.append_data(&mut header, name, io::empty())
                    .map_err(write_err(dest))?;
                work.summary.dirs += 1;
            }
            Entry::File { path, size, .. } => {
                let Ok(reader) = work.open(path) else {
                    work.summary.skipped += 1;
                    continue;
                };
                // A file that changed size since it was looked at would break the tar: what is
                // read is what the header says.
                tar.append_data(&mut header, name, reader.take(*size))
                    .map_err(write_err(dest))?;
                work.file_done(*size);
            }
        }
    }
    Ok(())
}

/// Where the archive is written: one file beside its name (`name.partial`, moved there when
/// whole), or the volumes of a split one.
pub(super) struct Out {
    dest: PathBuf,
    target: Target,
}

enum Target {
    One {
        partial: PathBuf,
        file: Option<File>,
    },
    Split(Volumes),
}

impl Out {
    fn new(dest: &Path, volume: Option<u64>) -> Result<Self, ArchiveError> {
        let taken = |path: &Path| ArchiveError::Exists {
            path: path.to_path_buf(),
        };
        if dest.exists() {
            return Err(taken(dest));
        }
        let target = if let Some(size) = volume {
            let first = volume_path(dest, 1);
            if first.exists() {
                return Err(taken(&first));
            }
            Target::Split(Volumes {
                dest: dest.to_path_buf(),
                size,
                files: Vec::new(),
                pos: 0,
                len: 0,
            })
        } else {
            let mut partial = dest.as_os_str().to_owned();
            partial.push(".partial");
            let partial = PathBuf::from(partial);
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&partial)
                .map_err(|source| ArchiveError::Create {
                    path: partial.clone(),
                    source,
                })?;
            Target::One {
                partial,
                file: Some(file),
            }
        };
        Ok(Self {
            dest: dest.to_path_buf(),
            target,
        })
    }

    /// For an archive changed in place: written beside `original` (`original.partial`), which it
    /// replaces only when whole.
    pub(super) fn beside(original: &Path) -> Result<Self, ArchiveError> {
        let mut partial = original.as_os_str().to_owned();
        partial.push(".partial");
        let partial = PathBuf::from(partial);
        // One left by a crash: never the user's (`.partial` is what only this writes).
        let _ = fs::remove_file(&partial);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&partial)
            .map_err(|source| ArchiveError::Create {
                path: partial.clone(),
                source,
            })?;
        Ok(Self {
            dest: original.to_path_buf(),
            target: Target::One {
                partial,
                file: Some(file),
            },
        })
    }

    /// What the archive's writer writes into.
    pub(super) fn writer(&mut self) -> Sink<'_> {
        Sink(&mut self.target)
    }

    /// The archive is whole: moved to its name.
    pub(super) fn finish(self) -> Result<(), ArchiveError> {
        match self.target {
            Target::One { partial, file } => {
                drop(file);
                fs::rename(&partial, &self.dest).map_err(|source| {
                    let _ = fs::remove_file(&partial);
                    ArchiveError::Create {
                        path: self.dest.clone(),
                        source,
                    }
                })
            }
            Target::Split(volumes) => volumes.finish(),
        }
    }

    /// Cancelled or failed: nothing is left.
    pub(super) fn discard(self) {
        match self.target {
            Target::One { partial, file } => {
                drop(file);
                let _ = fs::remove_file(partial);
            }
            Target::Split(volumes) => volumes.discard(),
        }
    }
}

/// The archive's writer's way into [`Out`]: buffered writes, and seeks for the headers zip and 7z
/// write last.
pub(super) struct Sink<'a>(&'a mut Target);

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.0 {
            Target::One { file, .. } => file
                .as_mut()
                .ok_or_else(|| io::Error::other("closed"))?
                .write(buf),
            Target::Split(volumes) => volumes.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.0 {
            Target::One { file, .. } => file.as_mut().map_or(Ok(()), Write::flush),
            Target::Split(volumes) => volumes.flush(),
        }
    }
}

impl Seek for Sink<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self.0 {
            Target::One { file, .. } => file
                .as_mut()
                .ok_or_else(|| io::Error::other("closed"))?
                .seek(to),
            Target::Split(volumes) => volumes.seek(to),
        }
    }
}

/// One stream written into files of `size` bytes each (the last shorter). Seeking back, as zip and
/// 7z do for their headers, lands in the right file.
struct Volumes {
    dest: PathBuf,
    size: u64,
    files: Vec<BufWriter<File>>,
    pos: u64,
    len: u64,
}

impl Volumes {
    fn volume(&mut self, index: usize) -> io::Result<&mut BufWriter<File>> {
        while self.files.len() <= index {
            let path = volume_path(&self.dest, self.files.len() + 1);
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path)?;
            self.files.push(BufWriter::with_capacity(1 << 20, file));
        }
        Ok(&mut self.files[index])
    }

    fn finish(mut self) -> Result<(), ArchiveError> {
        for file in &mut self.files {
            file.flush().map_err(|source| ArchiveError::Create {
                path: self.dest.clone(),
                source,
            })?;
        }
        Ok(())
    }

    fn discard(self) {
        let count = self.files.len();
        drop(self.files);
        for n in 1..=count {
            let _ = fs::remove_file(volume_path(&self.dest, n));
        }
    }
}

impl Write for Volumes {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let index = usize::try_from(self.pos / self.size).map_err(io::Error::other)?;
        let offset = self.pos % self.size;
        let room = usize::try_from(self.size - offset).unwrap_or(usize::MAX);
        let take = buf.len().min(room);
        let file = self.volume(index)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&buf[..take])?;
        self.pos += take as u64;
        self.len = self.len.max(self.pos);
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        for file in &mut self.files {
            file.flush()?;
        }
        Ok(())
    }
}

impl Seek for Volumes {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        self.pos = pos.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}
