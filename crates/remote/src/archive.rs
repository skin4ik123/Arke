//! Archives as remote locations (`docs/fork/ARCHIVES.md`): an archive opens as a folder, as a
//! server or a phone does, so the explorer lists, previews, opens and copies out of it with the
//! code it has for those. The location is `RemoteUrl { scheme: Archive, host: <the archive's
//! path>, path: "/inside/it" }`.
//!
//! An archive's table of contents is read once and kept while the file's size and time stay as
//! they were. A password typed for it is kept for the session only, never saved.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::archive::browse::{self, Contents, Feed, Item};
use arke_core::archive::edit::{self, Change};
use arke_core::archive::{ArchiveError, archive_kind};
use arke_core::remote::RemoteUrl;
use arke_core::{Entry, EntryKind};
use parking_lot::Mutex;

use crate::error::{RemoteError, RemoteResult};
use crate::hub::TransferSink;

/// How many archives' tables of contents are kept.
const KEPT: usize = 16;

/// The archives opened as folders.
#[derive(Default)]
pub(crate) struct Archives {
    open: Mutex<HashMap<PathBuf, Opened>>,
}

/// An archive's table of contents, as it was when read.
struct Opened {
    size: u64,
    modified: Option<SystemTime>,
    contents: Arc<Contents>,
    used: SystemTime,
}

/// The archive's file of `url`.
fn file_of(url: &RemoteUrl) -> PathBuf {
    PathBuf::from(&url.host)
}

/// The item's path in the archive (`/`-separated, no leading `/`).
fn inside(url: &RemoteUrl) -> &str {
    url.path.trim_matches('/')
}

/// An archive's failure as what the explorer knows how to say.
fn remote_error(error: ArchiveError) -> RemoteError {
    match error {
        ArchiveError::Encrypted => RemoteError::ArchivePassword,
        ArchiveError::WrongPassword => RemoteError::ArchiveWrongPassword,
        ref e if browse::is_cancel(e) => RemoteError::Cancelled,
        ArchiveError::Open { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            RemoteError::NotFound
        }
        ArchiveError::Read { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            RemoteError::NotFound
        }
        error => RemoteError::Archive(error.to_string()),
    }
}

/// A name in an archive made on a computer whose names weren't UTF-8 (old zips): read in this
/// computer's code page, as Windows' own zip folders read it.
fn decode_legacy(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{
            CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
        };
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        // SAFETY: the bytes are read only; no output buffer: asks for the length.
        let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
        if let Ok(len) = usize::try_from(len)
            && len > 0
        {
            let mut wide = vec![0u16; len];
            // SAFETY: `wide` holds the length asked for just before.
            let n = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut wide)) };
            if let Ok(n) = usize::try_from(n) {
                return String::from_utf16_lossy(&wide[..n.min(len)]);
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// A zip's local time as a moment, by this computer's time zone at that date.
fn local_to_utc([year, month, day, hour, minute, second]: [u16; 6]) -> Option<SystemTime> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
        let local = SYSTEMTIME {
            wYear: year,
            wMonth: month,
            wDay: day,
            wHour: hour,
            wMinute: minute,
            wSecond: second,
            ..Default::default()
        };
        let mut utc = SYSTEMTIME::default();
        let mut file = FILETIME::default();
        // SAFETY: a plain conversion between stack values.
        unsafe {
            windows::Win32::System::Time::TzSpecificLocalTimeToSystemTime(
                None,
                &raw const local,
                &raw mut utc,
            )
        }
        .ok()?;
        // SAFETY: a plain conversion between stack values.
        unsafe {
            windows::Win32::System::Time::SystemTimeToFileTime(&raw const utc, &raw mut file)
        }
        .ok()?;
        let ticks = (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime);
        arke_core::time::system_time_from_filetime(ticks).filter(|t| *t >= SystemTime::UNIX_EPOCH)
    }
    #[cfg(not(windows))]
    {
        let date = jiff::civil::date(
            i16::try_from(year).ok()?,
            i8::try_from(month).ok()?,
            i8::try_from(day).ok()?,
        );
        let time = jiff::civil::time(
            i8::try_from(hour).ok()?,
            i8::try_from(minute).ok()?,
            i8::try_from(second).ok()?,
            0,
        );
        let at = date
            .to_datetime(time)
            .to_zoned(jiff::tz::TimeZone::UTC)
            .ok()?;
        Some(SystemTime::from(at.timestamp()))
    }
}

/// A moment as this computer's local time (year, month, day, hour, minute, second): what zip
/// keeps.
fn local_parts(time: SystemTime) -> Option<[u16; 6]> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
        let since = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        let ticks = since.as_secs() * 10_000_000
            + u64::from(since.subsec_nanos() / 100)
            + 116_444_736_000_000_000;
        let file = FILETIME {
            dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        // SAFETY: plain conversions between stack values.
        unsafe {
            windows::Win32::System::Time::FileTimeToSystemTime(&raw const file, &raw mut utc)
        }
        .ok()?;
        // SAFETY: as above.
        unsafe {
            windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime(
                None,
                &raw const utc,
                &raw mut local,
            )
        }
        .ok()?;
        Some([
            local.wYear,
            local.wMonth,
            local.wDay,
            local.wHour,
            local.wMinute,
            local.wSecond,
        ])
    }
    #[cfg(not(windows))]
    {
        let at = jiff::Timestamp::try_from(time)
            .ok()?
            .to_zoned(jiff::tz::TimeZone::UTC);
        let part = |v: i8| u16::try_from(v).ok();
        Some([
            u16::try_from(at.year()).ok()?,
            part(at.month())?,
            part(at.day())?,
            part(at.hour())?,
            part(at.minute())?,
            part(at.second())?,
        ])
    }
}

/// An item as the explorer lists it.
fn entry_of(item: &Item) -> Entry {
    let kind = if item.is_dir {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    Entry::new(item.name(), kind, item.size, item.modified, 0)
}

impl Archives {
    /// The table of contents of `url`'s archive: kept, or read now.
    fn contents(&self, url: &RemoteUrl, password: Option<&str>) -> RemoteResult<Arc<Contents>> {
        let file = file_of(url);
        let kind = archive_kind(&file.file_name().map_or_default(|n| n.to_string_lossy()))
            .ok_or(RemoteError::NotFound)?;
        let meta = std::fs::metadata(&file)?;
        let modified = meta.modified().ok();
        let key = PathBuf::from(file.to_string_lossy().to_lowercase());
        if let Some(opened) = self.open.lock().get_mut(&key)
            && opened.size == meta.len()
            && opened.modified == modified
        {
            opened.used = SystemTime::now();
            return Ok(Arc::clone(&opened.contents));
        }
        let contents = Arc::new(
            browse::contents(kind, &file, password, &decode_legacy, &local_to_utc)
                .map_err(remote_error)?,
        );
        let opened = Opened {
            size: meta.len(),
            modified,
            contents: Arc::clone(&contents),
            used: SystemTime::now(),
        };
        let mut open = self.open.lock();
        if open.len() >= KEPT
            && let Some(oldest) = open
                .iter()
                .min_by_key(|(_, o)| o.used)
                .map(|(k, _)| k.clone())
        {
            open.remove(&oldest);
        }
        open.insert(key, opened);
        drop(open);
        Ok(contents)
    }

    /// Checks a password typed for `url`'s archive.
    pub(crate) fn check(&self, url: &RemoteUrl, password: &str) -> RemoteResult<()> {
        let contents = self.contents(url, Some(password))?;
        browse::check_password(&file_of(url), &contents, password).map_err(remote_error)
    }

    /// Forgets `url`'s archive's table of contents (it was changed, or another password).
    pub(crate) fn forget(&self, url: &RemoteUrl) {
        let key = PathBuf::from(file_of(url).to_string_lossy().to_lowercase());
        self.open.lock().remove(&key);
    }

    /// A folder's items. An archive whose files need a password asks for it before it is
    /// opened, as Windows asks for it when the first one opens.
    pub(crate) fn list(&self, url: &RemoteUrl, password: Option<&str>) -> RemoteResult<Vec<Entry>> {
        let contents = self.contents(url, password)?;
        if contents.needs_password() && password.is_none() {
            return Err(RemoteError::ArchivePassword);
        }
        let items = contents
            .children(inside(url))
            .ok_or(RemoteError::NotFound)?;
        Ok(items.into_iter().map(entry_of).collect())
    }

    /// One item; the archive's top is a folder named as the archive.
    pub(crate) fn stat(&self, url: &RemoteUrl, password: Option<&str>) -> RemoteResult<Entry> {
        let contents = self.contents(url, password)?;
        if inside(url).is_empty() {
            let file = file_of(url);
            let name = file.file_name().map_or_default(|n| n.to_string_lossy());
            let modified = std::fs::metadata(&file)
                .ok()
                .and_then(|m| m.modified().ok());
            return Ok(Entry::new(name.as_ref(), EntryKind::Dir, 0, modified, 0));
        }
        contents
            .item(inside(url))
            .map(entry_of)
            .ok_or(RemoteError::NotFound)
    }

    /// Writes one file of the archive into `out`.
    pub(crate) fn download_to(
        &self,
        url: &RemoteUrl,
        password: Option<&str>,
        out: &mut dyn Write,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        let contents = self.contents(url, password)?;
        let cancel = || sink.cancelled();
        let mut on_bytes = |n: u64| sink.add_bytes(n);
        let mut feed = Feed {
            cancel: &cancel,
            on_bytes: &mut on_bytes,
        };
        browse::stream(
            &file_of(url),
            &contents,
            inside(url),
            password,
            out,
            &mut feed,
            &decode_legacy,
        )
        .map_err(remote_error)
    }

    /// Extracts `urls` (items of one archive) into the folder `dest`, each under its own name,
    /// in one pass over the archive. Names there already are left alone. Returns how many
    /// files were written.
    pub(crate) fn extract(
        &self,
        urls: &[RemoteUrl],
        password: Option<&str>,
        dest: &Path,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        let Some(first) = urls.first() else {
            return Ok(0);
        };
        let contents = self.contents(first, password)?;
        let wanted: Vec<String> = urls.iter().map(|u| inside(u).to_owned()).collect();
        let cancel = || sink.cancelled();
        let mut on_bytes = |n: u64| sink.add_bytes(n);
        let mut feed = Feed {
            cancel: &cancel,
            on_bytes: &mut on_bytes,
        };
        let summary = browse::extract_some(
            &file_of(first),
            &contents,
            &wanted,
            dest,
            password,
            &mut feed,
            &decode_legacy,
            &local_parts,
        )
        .map_err(remote_error)?;
        if summary.cancelled {
            return Err(RemoteError::Cancelled);
        }
        Ok(summary.files)
    }

    /// Makes `change` to `url`'s archive: written anew beside itself and put in its place when
    /// whole. The formats only Windows' libarchive reads can't be changed.
    pub(crate) fn change(
        &self,
        url: &RemoteUrl,
        password: Option<&str>,
        change: &Change,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let contents = self.contents(url, password)?;
        if !contents.kind().is_some_and(edit::changes) {
            return Err(RemoteError::ArchiveReadOnly);
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let opts = arke_core::archive::CompressOptions {
            cancel: &cancel,
            progress: &|_| {},
            local_time: &local_parts,
        };
        let file = file_of(url);
        let result = edit::change(&file, &contents, change, password, &opts);
        self.forget(url);
        let summary = result.map_err(remote_error)?;
        sink.add_bytes(summary.files);
        Ok(())
    }

    /// A picture in a zip, whole, for its thumbnail: read straight from its place (other
    /// formats would decode everything before it for each one). `None` for anything else.
    pub(crate) fn picture(
        &self,
        url: &RemoteUrl,
        password: Option<&str>,
    ) -> RemoteResult<Option<Vec<u8>>> {
        const PICTURES: [&str; 7] = ["jpg", "jpeg", "png", "gif", "bmp", "webp", "tif"];
        const MOST: u64 = 16 * 1024 * 1024;
        let extension = url
            .path
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase());
        if !extension.is_some_and(|e| PICTURES.contains(&e.as_str())) {
            return Ok(None);
        }
        let contents = self.contents(url, password)?;
        let small = contents
            .item(inside(url))
            .is_some_and(|i| !i.is_dir && !i.encrypted && i.size <= MOST);
        if contents.kind() != Some(arke_core::archive::ArchiveKind::Zip) || !small {
            return Ok(None);
        }
        // What is written is capped, not only what the archive says: a lying size reads no more.
        let mut out = Capped {
            bytes: Vec::new(),
            left: usize::try_from(MOST).unwrap_or(usize::MAX),
        };
        match self.download_to(url, password, &mut out, &crate::hub::NoProgress) {
            Ok(()) => Ok(Some(out.bytes)),
            Err(_) if out.left == 0 => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The total size of the files at and under `url`, for a progress bar.
    pub(crate) fn size_under(&self, url: &RemoteUrl, password: Option<&str>) -> RemoteResult<u64> {
        let contents = self.contents(url, password)?;
        let at = inside(url).to_lowercase();
        Ok(contents
            .items()
            .iter()
            .filter(|i| {
                let p = i.path.to_lowercase();
                at.is_empty()
                    || p == at
                    || (p.starts_with(&at) && p.as_bytes().get(at.len()) == Some(&b'/'))
            })
            .map(|i| i.size)
            .sum())
    }
}

/// A picture read for its thumbnail, refused past `left` more bytes.
struct Capped {
    bytes: Vec<u8>,
    left: usize,
}

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.left {
            self.left = 0;
            return Err(std::io::Error::other("too big for a thumbnail"));
        }
        self.left -= buf.len();
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
