//! Archives as folders (`docs/fork/ARCHIVES.md`): an archive's whole table of contents, with the
//! times and what needs a password; one file streamed out of it; a part of it extracted in one
//! pass. The explorer reaches an archive's insides through these (`arke-remote`'s archive
//! backend), so an archive opens, previews and copies out as a folder does.
//!
//! Every name goes through [`safe_relative_path`] as for extracting, so what is shown is what
//! would be written; names it refuses (absolute paths, `..`) and links are left out.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sevenz_rust2::{Archive, ArchiveReader, EntryDecision, Password};

use super::external;
use super::split::Source;
use super::{
    ArchiveError, ArchiveKind, ExtractOptions, ExtractProgress, ExtractSummary, ZipEntryInfo,
    ZipOutcome, cancelled, extract_zip_entry, safe_relative_path, sevenz, write_new_file,
};

/// Whether an archive of `kind` can be opened as a folder on this computer: the formats Windows'
/// libarchive reads need Windows 11 23H2 or later (Windows 10's tar.exe can't stream one item).
pub fn opens_as_folder(kind: ArchiveKind) -> bool {
    match kind {
        // Read in this process; the files compressed on their own by `single.rs`.
        ArchiveKind::Zip
        | ArchiveKind::SevenZip
        | ArchiveKind::Tar
        | ArchiveKind::TarGz
        | ArchiveKind::Gz
        | ArchiveKind::Xz
        | ArchiveKind::Bz2
        | ArchiveKind::Zst => true,
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst => {
            super::system::in_process(kind)
        }
        // The built-in libarchive reads every RAR but an encrypted one; a program (Prostor's
        // UnRAR) that one too.
        ArchiveKind::Rar => super::system::in_process(kind) || external::installed().is_some(),
    }
}

/// The folder an archive file opens as: its path and `::` (`C:\x\a.zip::`), when it is an
/// archive that [opens as a folder](opens_as_folder).
pub fn folder_of(archive: &Path) -> Option<PathBuf> {
    let name = archive.file_name()?.to_str()?;
    let kind = super::archive_kind(name)?;
    if !opens_as_folder(kind) || crate::remote::is_remote(archive) {
        return None;
    }
    let mut folder = archive.as_os_str().to_owned();
    folder.push(crate::remote::ARCHIVE_MARK);
    Some(PathBuf::from(folder))
}

/// Turns a zip's local time (year, month, day, hour, minute, second) into a moment: zip keeps
/// the time of the computer that made it, without its time zone, and Windows shows it as the
/// time here.
pub type LocalToUtc<'a> = dyn Fn([u16; 6]) -> Option<SystemTime> + Sync + 'a;

/// One item of an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Its path in the archive, `/`-separated, with no `/` at either end.
    pub path: String,
    /// A folder (listed in the archive, or one its items' paths go through).
    pub is_dir: bool,
    /// Its size; 0 for a folder.
    pub size: u64,
    /// Its size in the archive, where the format keeps one for each item (zip).
    pub packed: Option<u64>,
    /// When it was last changed, where the archive says.
    pub modified: Option<SystemTime>,
    /// It needs the password.
    pub encrypted: bool,
    /// Where it is in the archive: zip's and 7z's index, the order of the others' items; `None`
    /// for a folder only its items' paths name.
    index: Option<usize>,
}

impl Item {
    /// Its name: the last part of its path.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// An archive's table of contents.
#[derive(Clone, Debug, Default)]
pub struct Contents {
    kind: Option<ArchiveKind>,
    /// Read by an archiver installed on the PC (RAR): its names for the items, by `index`.
    tool: Option<(external::Tool, Vec<String>)>,
    items: Vec<Item>,
    /// Each item by its path in lowercase (Windows tells names apart without case).
    by_key: HashMap<String, usize>,
    /// Each folder's items, by its path in lowercase (`""`: the archive's top).
    children: HashMap<String, Vec<usize>>,
}

impl Contents {
    /// The item at `path` (`/`-separated); `None` for the top and for what isn't there.
    pub fn item(&self, path: &str) -> Option<&Item> {
        self.by_key.get(&key(path)).map(|&ix| &self.items[ix])
    }

    /// The items in folder `path` (`""`: the top); `None` when there is no such folder.
    pub fn children(&self, path: &str) -> Option<Vec<&Item>> {
        let path = trim(path);
        if !path.is_empty() && !self.item(path)?.is_dir {
            return None;
        }
        Some(
            self.children
                .get(&key(path))
                .map_or_default(|items| items.iter().map(|&ix| &self.items[ix]).collect()),
        )
    }

    /// Whether an item needs the password.
    pub fn needs_password(&self) -> bool {
        self.items.iter().any(|i| i.encrypted)
    }

    /// Every item, in the archive's order (the folders its paths go through after the item that
    /// first named them).
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The format.
    pub const fn kind(&self) -> Option<ArchiveKind> {
        self.kind
    }

    /// Adds `item` and the folders its path goes through. A name already there (another case,
    /// or a folder listed after its items) keeps the first; a listed folder fills in the time a
    /// made-up one lacks.
    fn add(&mut self, item: Item) {
        let path = trim(&item.path).to_owned();
        if path.is_empty() {
            return;
        }
        let mut at = 0;
        while let Some(slash) = path[at..].find('/') {
            let folder = &path[..at + slash];
            if !self.by_key.contains_key(&key(folder)) {
                self.push(Item {
                    path: folder.to_owned(),
                    is_dir: true,
                    size: 0,
                    packed: None,
                    modified: None,
                    encrypted: false,
                    index: None,
                });
            }
            at += slash + 1;
        }
        match self.by_key.get(&key(&path)) {
            Some(&ix) => {
                let had = &mut self.items[ix];
                if had.is_dir && item.is_dir && had.index.is_none() {
                    had.modified = item.modified;
                    had.index = item.index;
                }
            }
            None => self.push(Item { path, ..item }),
        }
    }

    fn push(&mut self, item: Item) {
        let ix = self.items.len();
        let parent = item.path.rsplit_once('/').map_or("", |(p, _)| p);
        self.children.entry(key(parent)).or_default().push(ix);
        self.by_key.insert(key(&item.path), ix);
        self.items.push(item);
    }
}

fn key(path: &str) -> String {
    trim(path).to_lowercase()
}

fn trim(path: &str) -> &str {
    path.trim_matches('/')
}

/// A safe relative path as the archive's `/`-separated path.
fn slashed(rel: &Path) -> String {
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.join("/")
}

/// The archive's path in the archive's `/` form as a relative path here.
fn native(path: &str) -> PathBuf {
    trim(path).split('/').collect()
}

fn open(path: &Path) -> Result<File, ArchiveError> {
    File::open(path).map_err(|source| ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    })
}

/// Reads the table of contents of the archive at `path`. A 7z whose names are hidden needs
/// `password` to be read at all ([`ArchiveError::Encrypted`] without it).
pub fn contents(
    kind: ArchiveKind,
    path: &Path,
    password: Option<&str>,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
    local_to_utc: &LocalToUtc<'_>,
) -> Result<Contents, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("archive contents", path);
    let mut contents = Contents {
        kind: Some(kind),
        ..Contents::default()
    };
    match kind {
        ArchiveKind::Zip => zip_contents(path, &mut contents, decode_legacy, local_to_utc)?,
        ArchiveKind::SevenZip => sevenz_contents(path, password, &mut contents, decode_legacy)?,
        ArchiveKind::Tar => tar_contents(open(path)?, &mut contents, decode_legacy)?,
        ArchiveKind::TarGz => tar_contents(
            flate2::read::GzDecoder::new(BufReader::new(open(path)?)),
            &mut contents,
            decode_legacy,
        )?,
        ArchiveKind::Rar => {
            rar_contents(path, password, &mut contents, decode_legacy, local_to_utc)?;
        }
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst => {
            let listing = super::system::list(kind, path, usize::MAX, decode_legacy)?;
            add_listing(&mut contents, listing, decode_legacy);
        }
        ArchiveKind::Gz | ArchiveKind::Xz | ArchiveKind::Bz2 | ArchiveKind::Zst => {
            let packed = fs::metadata(path).map_err(|source| ArchiveError::Open {
                path: path.to_path_buf(),
                source,
            })?;
            contents.add(Item {
                path: super::single::item_name(path),
                is_dir: false,
                size: super::single::item_size(kind, path),
                packed: Some(packed.len()),
                modified: super::single::item_modified(path),
                encrypted: false,
                index: Some(0),
            });
        }
    }
    Ok(contents)
}

/// A zip's items, from its directory alone.
fn zip_contents(
    path: &Path,
    contents: &mut Contents,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
    local_to_utc: &LocalToUtc<'_>,
) -> Result<(), ArchiveError> {
    let source = Source::open(open(path)?, path, ArchiveKind::Zip)?;
    let mut zip = zip::ZipArchive::new(BufReader::new(source))
        .map_err(|source| ArchiveError::NotZip { source })?;
    for i in 0..zip.len() {
        let entry = zip
            .by_index_raw(i)
            .map_err(|source| ArchiveError::CorruptZip { source })?;
        if entry.is_symlink() {
            continue;
        }
        let Some(rel) = safe_relative_path(entry.name_raw(), decode_legacy) else {
            continue;
        };
        let modified = entry.last_modified().and_then(|t| {
            local_to_utc([
                t.year(),
                t.month().into(),
                t.day().into(),
                t.hour().into(),
                t.minute().into(),
                t.second().into(),
            ])
        });
        let is_dir = entry.is_dir();
        contents.add(Item {
            path: slashed(&rel),
            is_dir,
            size: if is_dir { 0 } else { entry.size() },
            packed: (!is_dir).then(|| entry.compressed_size()),
            modified,
            encrypted: entry.encrypted() && !is_dir,
            index: Some(i),
        });
    }
    Ok(())
}

/// A 7z's items, from its header alone (nothing is decoded).
fn sevenz_contents(
    path: &Path,
    password: Option<&str>,
    contents: &mut Contents,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
) -> Result<(), ArchiveError> {
    let source = Source::open(open(path)?, path, ArchiveKind::SevenZip)?;
    let mut reader = BufReader::new(source);
    let given = password.is_some();
    let password = password.map_or_else(Password::empty, Password::from);
    let archive =
        Archive::read(&mut reader, &password).map_err(|e| sevenz::map_error(e, false, given))?;
    for (i, entry) in archive.files.iter().enumerate() {
        if entry.is_anti_item || sevenz::is_link(entry) {
            continue;
        }
        let Some(rel) = safe_relative_path(entry.name.as_bytes(), decode_legacy) else {
            continue;
        };
        contents.add(Item {
            path: slashed(&rel),
            is_dir: entry.is_directory,
            size: if entry.is_directory { 0 } else { entry.size },
            packed: None,
            modified: entry
                .has_last_modified_date
                .then(|| SystemTime::from(entry.last_modified_date)),
            encrypted: !entry.is_directory && archive.is_file_encrypted(i),
            index: Some(i),
        });
    }
    Ok(())
}

/// A tar's items, read through to the end.
fn tar_contents(
    reader: impl Read,
    contents: &mut Contents,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
) -> Result<(), ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|source| ArchiveError::NotTar { source })?;
    for (i, entry) in entries.enumerate() {
        let entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let header = entry.header();
        let kind = header.entry_type();
        let is_dir = kind == tar::EntryType::Directory;
        if !is_dir && !kind.is_file() && kind != tar::EntryType::Continuous {
            continue;
        }
        let Some(rel) = safe_relative_path(&entry.path_bytes(), decode_legacy) else {
            continue;
        };
        contents.add(Item {
            path: slashed(&rel),
            is_dir,
            size: if is_dir {
                0
            } else {
                header.size().unwrap_or(0)
            },
            packed: None,
            modified: header
                .mtime()
                .ok()
                .map(|s| UNIX_EPOCH + Duration::from_secs(s)),
            encrypted: false,
            index: Some(i),
        });
    }
    Ok(())
}

/// How much of the first password-protected zip file is decoded to check a password: ZipCrypto's
/// own check is one byte, so one wrong password in 256 passes it and only decoding tells.
const PASSWORD_PROBE: u64 = 64 * 1024;

/// Checks `password` against the archive before anything is opened with it: the first
/// password-protected file starts to decode (a 7z with hidden names is checked by reading them).
pub fn check_password(
    path: &Path,
    contents: &Contents,
    password: &str,
) -> Result<(), ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("archive password", path);
    if let Some((tool, names)) = &contents.tool {
        // The first protected file starts to come out: the tool says if the password is wrong.
        let Some(first) = contents
            .items()
            .iter()
            .find(|i| i.encrypted && !i.is_dir)
            .and_then(|i| names.get(i.index?))
        else {
            return Ok(());
        };
        return external::stream(tool, path, first, Some(password), &mut io::sink());
    }
    match contents.kind {
        Some(ArchiveKind::Zip) => {
            let Some(index) = contents
                .items()
                .iter()
                .find(|i| i.encrypted)
                .and_then(|i| i.index)
            else {
                return Ok(());
            };
            let source = Source::open(open(path)?, path, ArchiveKind::Zip)?;
            let mut zip = zip::ZipArchive::new(BufReader::new(source))
                .map_err(|source| ArchiveError::NotZip { source })?;
            #[expect(
                deprecated,
                reason = "the number names the methods the crate has no constant for"
            )]
            let method = zip
                .by_index_raw(index)
                .map_err(|source| ArchiveError::CorruptZip { source })?
                .compression()
                .to_u16();
            let entry = zip
                .by_index_decrypt(index, password.as_bytes())
                .map_err(|source| super::zip_error(source, true, method))?;
            match io::copy(&mut entry.take(PASSWORD_PROBE), &mut io::sink()) {
                Ok(_) => Ok(()),
                // Garbage from a wrong key fails to decode.
                Err(e) => {
                    log::debug!("archive password: {e}");
                    Err(ArchiveError::WrongPassword)
                }
            }
        }
        Some(ArchiveKind::SevenZip) => {
            let source = Source::open(open(path)?, path, ArchiveKind::SevenZip)?;
            let mut file = BufReader::new(source);
            let secret = Password::from(password);
            let header =
                Archive::read(&mut file, &secret).map_err(|e| sevenz::map_error(e, false, true))?;
            if (0..header.files.len()).any(|i| header.is_file_encrypted(i)) {
                sevenz::check_password(&mut file, header, &secret)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// What a stream or a partial extraction is told and asked as it goes.
pub struct Feed<'a> {
    /// Stop as soon as possible.
    pub cancel: &'a dyn Fn() -> bool,
    /// More bytes written out.
    pub on_bytes: &'a mut dyn FnMut(u64),
}

/// An error for a stream stopped by the user.
fn stopped() -> ArchiveError {
    ArchiveError::Read {
        path: PathBuf::new(),
        source: io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
    }
}

/// Whether `error` is [`stream`]'s for a cancel.
pub fn is_cancel(error: &ArchiveError) -> bool {
    matches!(error, ArchiveError::Read { source, .. } if source.kind() == io::ErrorKind::Interrupted)
}

/// Copies `reader` into `out` in pieces, asking `feed` before each.
fn pour(reader: &mut dyn Read, out: &mut dyn Write, feed: &mut Feed<'_>) -> io::Result<()> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if (feed.cancel)() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        out.write_all(&buf[..n])?;
        (feed.on_bytes)(n as u64);
    }
}

/// What [`stream`] reads: the archive, its table of contents and the item.
struct Wanted<'a> {
    path: &'a Path,
    contents: &'a Contents,
    item: &'a str,
    password: Option<&'a str>,
    decode_legacy: &'a (dyn Fn(&[u8]) -> String + Sync),
}

impl Wanted<'_> {
    /// A failure reading the item: a cancel stays one.
    fn read_err(&self, source: io::Error) -> ArchiveError {
        if source.kind() == io::ErrorKind::Interrupted {
            stopped()
        } else {
            ArchiveError::Read {
                path: native(self.item),
                source,
            }
        }
    }
}

/// Writes the file at `item` (its path in the archive) into `out`.
pub fn stream(
    path: &Path,
    contents: &Contents,
    item: &str,
    password: Option<&str>,
    out: &mut dyn Write,
    feed: &mut Feed<'_>,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
) -> Result<(), ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("archive stream", path);
    let found = contents.item(item).filter(|i| !i.is_dir);
    let (Some(found), Some(kind)) = (found, contents.kind) else {
        return Err(ArchiveError::Read {
            path: native(item),
            source: io::ErrorKind::NotFound.into(),
        });
    };
    let wanted = Wanted {
        path,
        contents,
        item,
        password,
        decode_legacy,
    };
    let index = found.index.unwrap_or_default();
    match kind {
        ArchiveKind::Zip => zip_stream(&wanted, index, out, feed),
        ArchiveKind::SevenZip => sevenz_stream(&wanted, index, out, feed),
        ArchiveKind::Tar => tar_stream(open(path)?, item, out, feed, decode_legacy),
        ArchiveKind::TarGz => tar_stream(
            flate2::read::GzDecoder::new(BufReader::new(open(path)?)),
            item,
            out,
            feed,
            decode_legacy,
        ),
        ArchiveKind::Rar if let Some((tool, names)) = &contents.tool => {
            let name = names.get(index).map_or(item, String::as_str);
            external::stream(tool, path, name, password, out)
        }
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst | ArchiveKind::Rar => {
            stream_through_folder(&wanted, out, feed)
        }
        ArchiveKind::Gz | ArchiveKind::Xz | ArchiveKind::Bz2 | ArchiveKind::Zst => {
            let mut decoded = super::single::open_item(kind, path)?;
            pour(&mut decoded, out, feed).map_err(|source| wanted.read_err(source))
        }
    }
}

/// A zip's entry `index`, read straight from its place.
fn zip_stream(
    wanted: &Wanted<'_>,
    index: usize,
    out: &mut dyn Write,
    feed: &mut Feed<'_>,
) -> Result<(), ArchiveError> {
    let source = Source::open(open(wanted.path)?, wanted.path, ArchiveKind::Zip)?;
    let mut zip = zip::ZipArchive::new(BufReader::new(source))
        .map_err(|source| ArchiveError::NotZip { source })?;
    let (method, encrypted) = {
        let raw = zip
            .by_index_raw(index)
            .map_err(|source| ArchiveError::CorruptZip { source })?;
        #[expect(
            deprecated,
            reason = "the number names the methods the crate has no constant for"
        )]
        let method = raw.compression().to_u16();
        (method, raw.encrypted())
    };
    let zstd = method == super::zstd::ZIP_ZSTD && !encrypted;
    let entry = match wanted.password.filter(|_| encrypted) {
        Some(password) => zip.by_index_decrypt(index, password.as_bytes()),
        None if encrypted => return Err(ArchiveError::Encrypted),
        None if zstd => zip.by_index_raw(index),
        None => zip.by_index(index),
    };
    let mut entry = entry.map_err(|source| super::zip_error(source, encrypted, method))?;
    let result = if zstd {
        let (packed, crc) = (entry.compressed_size(), entry.crc32());
        super::zstd::ZstdEntry::new(&mut entry, packed, crc)
            .and_then(|mut decoded| pour(&mut decoded, out, feed))
    } else {
        pour(&mut entry, out, feed)
    };
    match result {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(stopped()),
        // ZipCrypto's one-byte check lets one wrong password in 256 through: it decodes to
        // garbage that fails here.
        Err(_) if encrypted => Err(ArchiveError::WrongPassword),
        Err(source) => Err(wanted.read_err(source)),
    }
}

/// A 7z's entry `index`: only its block is decoded, up to it.
fn sevenz_stream(
    wanted: &Wanted<'_>,
    index: usize,
    out: &mut dyn Write,
    feed: &mut Feed<'_>,
) -> Result<(), ArchiveError> {
    let source = Source::open(open(wanted.path)?, wanted.path, ArchiveKind::SevenZip)?;
    let mut file = BufReader::new(source);
    let given = wanted.password.is_some();
    let password = wanted.password.map_or_else(Password::empty, Password::from);
    let header =
        Archive::read(&mut file, &password).map_err(|e| sevenz::map_error(e, false, given))?;
    if header.is_file_encrypted(index) && !given {
        return Err(ArchiveError::Encrypted);
    }
    let blocks: Vec<Option<usize>> = (0..header.files.len())
        .map(|i| header.stream_map.file_block_index.get(i).copied().flatten())
        .collect();
    let target_block = blocks.get(index).copied().flatten();
    let mut reader = ArchiveReader::from_archive(header, &mut file, password);
    let place = index_of(reader.archive());
    let mut failure = None;
    let result = reader.for_each_entries_with_decision(|entry, data| {
        let at = place(entry);
        if at == index {
            if let Err(e) = pour(data, out, feed) {
                failure = Some(e);
            }
            return Ok(EntryDecision::Stop);
        }
        if (feed.cancel)() {
            failure = Some(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            return Ok(EntryDecision::Stop);
        }
        // Another block: none of it is needed.
        Ok(if blocks.get(at).copied().flatten() == target_block {
            EntryDecision::Continue
        } else {
            EntryDecision::SkipBlock
        })
    });
    if let Some(e) = failure {
        return Err(wanted.read_err(e));
    }
    result.map_err(|e| sevenz::map_error(e, true, given))
}

/// The index in `archive`'s files of an entry its reader hands over: the reader goes through
/// them block by block, then the empty ones, not in their order, and hands over the entries
/// themselves.
fn index_of(archive: &Archive) -> impl Fn(&sevenz_rust2::ArchiveEntry) -> usize + use<> {
    let base = archive.files.as_ptr().addr();
    let size = size_of::<sevenz_rust2::ArchiveEntry>().max(1);
    move |entry| (std::ptr::from_ref(entry).addr().wrapping_sub(base)) / size
}

/// A tar's item `item` into `out`.
fn tar_stream(
    reader: impl Read,
    item: &str,
    out: &mut dyn Write,
    feed: &mut Feed<'_>,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
) -> Result<(), ArchiveError> {
    let wanted = key(item);
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|source| ArchiveError::NotTar { source })?;
    for entry in entries {
        if (feed.cancel)() {
            return Err(stopped());
        }
        let mut entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let Some(rel) = safe_relative_path(&entry.path_bytes(), decode_legacy) else {
            continue;
        };
        if key(&slashed(&rel)) == wanted && entry.header().entry_type().is_file() {
            return pour(&mut entry, out, feed).map_err(|source| {
                if source.kind() == io::ErrorKind::Interrupted {
                    stopped()
                } else {
                    ArchiveError::Read { path: rel, source }
                }
            });
        }
    }
    Err(ArchiveError::Read {
        path: native(item),
        source: io::ErrorKind::NotFound.into(),
    })
}

/// The formats Windows' libarchive reads: the item is extracted alone into a folder of its own
/// under the temporary folder, then copied into `out`.
fn stream_through_folder(
    wanted: &Wanted<'_>,
    out: &mut dyn Write,
    feed: &mut Feed<'_>,
) -> Result<(), ArchiveError> {
    let stage = staging_folder()?;
    let item = trim(wanted.item);
    let result = (|| {
        let summary = extract_some(
            wanted.path,
            wanted.contents,
            &[item.to_owned()],
            &stage,
            wanted.password,
            feed,
            wanted.decode_legacy,
            // Read back as a stream: the copy's date isn't kept.
            &|_| None,
        )?;
        if summary.cancelled {
            return Err(stopped());
        }
        let name = item.rsplit('/').next().unwrap_or(item);
        let mut file = File::open(stage.join(name)).map_err(|e| wanted.read_err(e))?;
        io::copy(&mut file, out).map_err(|e| wanted.read_err(e))?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

/// A new empty folder under the temporary folder.
fn staging_folder() -> Result<PathBuf, ArchiveError> {
    let temp = std::env::temp_dir();
    fresh_folder(&temp, "prostor-archive-")
        .map_err(|source| ArchiveError::Create { path: temp, source })
}

/// A new folder in `parent` that nothing was in before: made in one step under a name not taken
/// (never one that is there already, a link someone put in its way included).
pub fn fresh_folder(parent: &Path, prefix: &str) -> io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    for _ in 0..100 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = parent.join(format!("{prefix}{}-{nanos:x}-{n}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Where an item of the archive goes when `wanted` (paths of the archive's items) are
/// extracted: each under its own name, a folder's items under the folder's name. `None`: not
/// one of them.
fn picked(path: &str, wanted: &[String]) -> Option<PathBuf> {
    let path = trim(path);
    let lower = path.to_lowercase();
    wanted.iter().find_map(|w| {
        let w = trim(w);
        let w_lower = w.to_lowercase();
        let inside = lower == w_lower
            || (lower.starts_with(&w_lower) && lower.as_bytes().get(w_lower.len()) == Some(&b'/'));
        if !inside {
            return None;
        }
        let parent = w.rsplit_once('/').map_or(0, |(p, _)| p.len() + 1);
        Some(native(&path[parent..]))
    })
}

/// One pass taking some of an archive's items out: where they go, and how.
struct Pass<'a> {
    dest: &'a Path,
    opts: &'a ExtractOptions<'a>,
    /// The items wanted, by their index, with where each goes under `dest`.
    chosen: &'a HashMap<usize, PathBuf>,
}

/// Extracts the items at `wanted` (paths in the archive; a folder brings everything in it) into
/// `dest`, each under its own name, in one pass over the archive. The rules are
/// [`super::extract`]'s: safe paths, nothing written over, links skipped.
pub fn extract_some(
    path: &Path,
    contents: &Contents,
    wanted: &[String],
    dest: &Path,
    password: Option<&str>,
    feed: &mut Feed<'_>,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
    local_time: &(dyn Fn(std::time::SystemTime) -> Option<[u16; 6]> + Sync),
) -> Result<ExtractSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("archive extract_some", path);
    let kind = contents.kind.ok_or_else(|| ArchiveError::Read {
        path: path.to_path_buf(),
        source: io::ErrorKind::NotFound.into(),
    })?;
    fs::create_dir_all(dest).map_err(|source| ArchiveError::Create {
        path: dest.to_path_buf(),
        source,
    })?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = |_: ExtractProgress| {};
    let opts = ExtractOptions {
        cancel: &cancel,
        progress: &progress,
        decode_legacy,
        local_time,
        password,
        workers: 1,
    };
    let mut summary = ExtractSummary::default();
    // Nothing goes into or over a link that is in the destination (`Places`).
    let places = super::Places::new(dest);
    let mut chosen: HashMap<usize, PathBuf> = HashMap::new();
    for item in contents.items() {
        if let (Some(index), Some(rel)) = (item.index, picked(&item.path, wanted)) {
            if places.clear(&rel) {
                chosen.insert(index, rel);
            } else {
                summary.skipped_unsafe += 1;
            }
        }
    }
    // Folders only paths name are made too, so an empty one comes out as well.
    for item in contents.items().iter().filter(|i| i.is_dir) {
        if let Some(rel) = picked(&item.path, wanted).filter(|rel| places.clear(rel)) {
            let target = dest.join(rel);
            fs::create_dir_all(&target).map_err(|source| ArchiveError::Create {
                path: target,
                source,
            })?;
            summary.dirs += 1;
        }
    }
    let Feed {
        cancel: stop,
        on_bytes: bytes,
    } = feed;
    let mut on_bytes = |n: u64| bytes(n);
    let mut check = || {
        if stop() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        cancelled(&opts)
    };
    let pass = Pass {
        dest,
        opts: &opts,
        chosen: &chosen,
    };
    match kind {
        ArchiveKind::Zip => zip_some(path, &pass, &mut check, &mut on_bytes, &mut summary)?,
        ArchiveKind::SevenZip => {
            sevenz_some(path, &pass, &mut check, &mut on_bytes, &mut summary)?;
        }
        ArchiveKind::Tar | ArchiveKind::TarGz => {
            tar_some(kind, path, &pass, &mut check, &mut on_bytes, &mut summary)?;
        }
        ArchiveKind::Rar if let Some((tool, names)) = &contents.tool => {
            external_some(
                tool,
                names,
                path,
                contents,
                wanted,
                dest,
                password,
                &mut summary,
            )?;
        }
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst | ArchiveKind::Rar => {
            let pick = |rel: &Path| picked(&slashed(rel), wanted);
            let got = super::system::extract_picked(kind, path, dest, &opts, &pick)?;
            summary.files += got.files;
            summary.skipped_existing += got.skipped_existing;
            summary.skipped_unsafe += got.skipped_unsafe;
        }
        ArchiveKind::Gz | ArchiveKind::Xz | ArchiveKind::Bz2 | ArchiveKind::Zst => {
            if let Some(rel) = chosen.get(&0) {
                let decoded = super::single::open_item(kind, path)?;
                write_new_file(&dest.join(rel), decoded, None, None, &mut on_bytes, &opts)?
                    .count(&mut summary);
            }
        }
    }
    summary.cancelled = check();
    Ok(summary)
}

/// The zip's items wanted, each read straight from its place.
fn zip_some(
    path: &Path,
    pass: &Pass<'_>,
    check: &mut dyn FnMut() -> bool,
    on_bytes: &mut dyn FnMut(u64),
    summary: &mut ExtractSummary,
) -> Result<(), ArchiveError> {
    let source = Source::open(open(path)?, path, ArchiveKind::Zip)?;
    let mut zip = zip::ZipArchive::new(BufReader::new(source))
        .map_err(|source| ArchiveError::NotZip { source })?;
    let mut indexes: Vec<usize> = pass.chosen.keys().copied().collect();
    indexes.sort_unstable();
    for i in indexes {
        if check() {
            return Ok(());
        }
        let (method, encrypted, dir) = {
            let raw = zip
                .by_index_raw(i)
                .map_err(|source| ArchiveError::CorruptZip { source })?;
            #[expect(
                deprecated,
                reason = "the number names the methods the crate has no constant for"
            )]
            let method = raw.compression().to_u16();
            (method, raw.encrypted() && !raw.is_dir(), raw.is_dir())
        };
        if encrypted && pass.opts.password.is_none() {
            return Err(ArchiveError::Encrypted);
        }
        // Only files are taken out of an archive shown as a folder: no folder of its is made.
        let info = ZipEntryInfo {
            encrypted,
            method,
            rel: pass.chosen.get(&i).cloned(),
            dir,
            makes: false,
        };
        match extract_zip_entry(&mut zip, i, &info, pass.dest, pass.opts, on_bytes)? {
            ZipOutcome::Unsafe => summary.skipped_unsafe += 1,
            ZipOutcome::Dir(_) => {}
            ZipOutcome::File(written) => written.count(summary),
        }
    }
    Ok(())
}

/// The 7z's items wanted: blocks holding none of them are skipped, not decoded.
fn sevenz_some(
    path: &Path,
    pass: &Pass<'_>,
    check: &mut dyn FnMut() -> bool,
    on_bytes: &mut dyn FnMut(u64),
    summary: &mut ExtractSummary,
) -> Result<(), ArchiveError> {
    let source = Source::open(open(path)?, path, ArchiveKind::SevenZip)?;
    let mut file = BufReader::new(source);
    let given = pass.opts.password.is_some();
    let secret = pass
        .opts
        .password
        .map_or_else(Password::empty, Password::from);
    let header =
        Archive::read(&mut file, &secret).map_err(|e| sevenz::map_error(e, false, given))?;
    if pass.chosen.keys().any(|&i| header.is_file_encrypted(i)) && !given {
        return Err(ArchiveError::Encrypted);
    }
    let blocks: Vec<Option<usize>> = (0..header.files.len())
        .map(|i| header.stream_map.file_block_index.get(i).copied().flatten())
        .collect();
    let wanted_blocks: std::collections::HashSet<Option<usize>> =
        pass.chosen.keys().map(|&i| blocks[i]).collect();
    let mut reader = ArchiveReader::from_archive(header, &mut file, secret);
    let place = index_of(reader.archive());
    let mut failure = None;
    let result = reader.for_each_entries_with_decision(|entry, data| {
        let at = place(entry);
        if check() {
            return Ok(EntryDecision::Stop);
        }
        let Some(rel) = pass.chosen.get(&at) else {
            return Ok(if wanted_blocks.contains(&blocks[at]) {
                EntryDecision::Continue
            } else {
                EntryDecision::SkipBlock
            });
        };
        if entry.is_directory {
            return Ok(EntryDecision::Continue);
        }
        let target = pass.dest.join(rel);
        let modified = entry
            .has_last_modified_date
            .then(|| super::dates::from_filetime(entry.last_modified_date.into()))
            .flatten();
        match write_new_file(
            &target,
            data,
            Some(entry.size),
            modified,
            on_bytes,
            pass.opts,
        ) {
            Ok(written) => written.count(summary),
            Err(e) => {
                failure = Some(e);
                return Ok(EntryDecision::Stop);
            }
        }
        Ok(EntryDecision::Continue)
    });
    if let Some(e) = failure {
        return Err(e);
    }
    result.map_err(|e| sevenz::map_error(e, true, given))
}

/// The items wanted of an archive an installed archiver reads: it writes them with their folders
/// into a folder of its own inside `dest`, from where each moves under its own name.
fn external_some(
    tool: &external::Tool,
    names: &[String],
    path: &Path,
    contents: &Contents,
    wanted: &[String],
    dest: &Path,
    password: Option<&str>,
    summary: &mut ExtractSummary,
) -> Result<(), ArchiveError> {
    let stage = fresh_folder(dest, ".prostor-rar-").map_err(|source| ArchiveError::Create {
        path: dest.to_path_buf(),
        source,
    })?;
    let result = (|| {
        let tool_names: Vec<String> = wanted
            .iter()
            .map(|w| {
                contents
                    .item(w)
                    .and_then(|i| names.get(i.index?))
                    .cloned()
                    .unwrap_or_else(|| trim(w).replace('/', std::path::MAIN_SEPARATOR_STR))
            })
            .collect();
        external::extract(tool, path, &tool_names, &stage, password)?;
        for w in wanted {
            let from = stage.join(native(w));
            let Some(name) = trim(w).rsplit('/').next() else {
                continue;
            };
            let to = dest.join(name);
            if to.exists() {
                summary.skipped_existing += 1;
                continue;
            }
            if std::fs::rename(&from, &to).is_ok() {
                summary.files += contents
                    .items()
                    .iter()
                    .filter(|i| !i.is_dir && picked(&i.path, std::slice::from_ref(w)).is_some())
                    .count() as u64;
            }
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

/// The tar's items wanted, read through to the last one.
fn tar_some(
    kind: ArchiveKind,
    path: &Path,
    pass: &Pass<'_>,
    check: &mut dyn FnMut() -> bool,
    on_bytes: &mut dyn FnMut(u64),
    summary: &mut ExtractSummary,
) -> Result<(), ArchiveError> {
    let file = BufReader::new(open(path)?);
    let reader: Box<dyn Read> = if kind == ArchiveKind::TarGz {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let last = pass.chosen.keys().max().copied().unwrap_or_default();
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|source| ArchiveError::NotTar { source })?;
    for (i, entry) in entries.enumerate() {
        if check() || i > last {
            return Ok(());
        }
        let mut entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let Some(rel) = pass.chosen.get(&i) else {
            continue;
        };
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let size = entry.header().size().ok();
        let secs = entry.header().mtime().ok();
        let modified = secs.and_then(|s| super::dates::from_unix(i64::try_from(s).ok()?, 0));
        write_new_file(
            &pass.dest.join(rel),
            &mut entry,
            size,
            modified,
            on_bytes,
            pass.opts,
        )?
        .count(summary);
    }
    Ok(())
}

/// A RAR's items: read by the libarchive built in when it can, which is every RAR but one whose
/// files are encrypted (libarchive decrypts none); else by a program ([`external::tools`]:
/// Prostor's UnRAR first), which also takes `password`. With no program, an encrypted RAR still
/// shows what it holds.
fn rar_contents(
    path: &Path,
    password: Option<&str>,
    contents: &mut Contents,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
    local_to_utc: &LocalToUtc<'_>,
) -> Result<(), ArchiveError> {
    let mut built_in = None;
    if super::system::in_process(ArchiveKind::Rar) {
        match super::system::list(ArchiveKind::Rar, path, usize::MAX, decode_legacy) {
            Ok(listing) if !listing.encrypted => {
                add_listing(contents, listing, decode_legacy);
                return Ok(());
            }
            Ok(listing) => built_in = Some(listing),
            Err(e) if external::tools().is_empty() => return Err(e),
            Err(e) => log::info!("archive: {} goes to a program: {e}", path.display()),
        }
    }
    let Some((tool, listed)) = external::list_with_any(path, password)? else {
        let Some(listing) = built_in else {
            return Err(ArchiveError::SystemReaderMissing {
                format: ArchiveKind::Rar.label(),
            });
        };
        add_listing(contents, listing, decode_legacy);
        return Ok(());
    };
    let mut names = Vec::with_capacity(listed.len());
    for (i, item) in listed.iter().enumerate() {
        names.push(item.path.clone());
        let Some(rel) = safe_relative_path(item.path.as_bytes(), decode_legacy) else {
            continue;
        };
        contents.add(Item {
            path: slashed(&rel),
            is_dir: item.is_dir,
            size: item.size,
            packed: None,
            modified: external::modified(item, local_to_utc),
            encrypted: item.encrypted,
            index: Some(i),
        });
    }
    contents.tool = Some((tool.clone(), names));
    Ok(())
}

/// The items of a libarchive `listing` into `contents`.
fn add_listing(
    contents: &mut Contents,
    listing: super::ArchiveListing,
    decode_legacy: &(dyn Fn(&[u8]) -> String + Sync),
) {
    for (i, item) in listing.items.into_iter().enumerate() {
        let Some(rel) = safe_relative_path(item.path.as_bytes(), decode_legacy) else {
            continue;
        };
        contents.add(Item {
            path: slashed(&rel),
            is_dir: item.is_dir,
            size: item.size,
            packed: None,
            modified: None,
            encrypted: false,
            index: Some(i),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, is_dir: bool) -> Item {
        Item {
            path: path.into(),
            is_dir,
            size: if is_dir { 0 } else { 3 },
            packed: None,
            modified: None,
            encrypted: false,
            index: Some(0),
        }
    }

    #[test]
    fn folders_are_made_up_from_the_paths() {
        let mut c = Contents::default();
        c.add(item("a/b/c.txt", false));
        c.add(item("A/d.txt", false));
        c.add(item("top.txt", false));
        let top: Vec<&str> = c.children("").unwrap().iter().map(|i| i.name()).collect();
        assert_eq!(top, ["a", "top.txt"]);
        let a: Vec<&str> = c.children("a").unwrap().iter().map(|i| i.name()).collect();
        assert_eq!(a, ["b", "d.txt"]);
        assert!(c.item("a/b").unwrap().is_dir);
        assert!(c.children("top.txt").is_none());
        assert!(c.children("nope").is_none());
    }

    #[test]
    fn a_listed_folder_after_its_items_gives_its_time() {
        let mut c = Contents::default();
        c.add(item("docs/x.txt", false));
        let time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        c.add(Item {
            modified: Some(time),
            index: Some(5),
            ..item("docs", true)
        });
        assert_eq!(c.item("docs").unwrap().modified, Some(time));
        assert_eq!(c.children("").unwrap().len(), 1);
    }

    #[test]
    fn picked_items_keep_their_own_name() {
        let wanted = ["photos/2024".to_owned(), "notes.txt".to_owned()];
        assert_eq!(
            picked("photos/2024/a.jpg", &wanted),
            Some(PathBuf::from("2024").join("a.jpg"))
        );
        assert_eq!(picked("Photos/2024", &wanted), Some(PathBuf::from("2024")));
        assert_eq!(
            picked("notes.txt", &wanted),
            Some(PathBuf::from("notes.txt"))
        );
        assert_eq!(picked("photos/20245/a.jpg", &wanted), None);
        assert_eq!(picked("photos/b.jpg", &wanted), None);
    }
}
