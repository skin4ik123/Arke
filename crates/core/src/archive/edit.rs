//! Changing an archive in place (`docs/fork/ARCHIVES.md`): items taken out, renamed or moved
//! inside, new folders and files, files of this computer added. zip, 7z, tar and tar.gz; the
//! formats Windows' libarchive reads (RAR, the xz / bzip2 / zstd tars) stay read-only.
//!
//! The archive is written anew beside itself and replaces itself only when whole, so a failure
//! or a cancel leaves it as it was. A zip's items are copied as they are stored (nothing is
//! decoded again); a 7z's and a compressed tar's are decoded and encoded again. Files added to a
//! password-protected archive get its password.

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use sevenz_rust2::{Archive, ArchiveReader, ArchiveWriter, EntryDecision, Password};

use super::browse::Contents;
use super::create::{
    Format, Out, Settings, Work, push_block, tar_entries, write_err, zip_entries, zip_err,
};
use super::split::Source;
use super::{
    ArchiveError, ArchiveKind, CompressOptions, CompressSummary, Entry, collect,
    safe_relative_path, sevenz,
};

/// One change to an archive. Paths are the archive's, `/`-separated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// These items go (a folder with everything in it).
    Delete(Vec<String>),
    /// `from`, and everything in it if it is a folder, gets the path `to`.
    Rename {
        /// Where it is.
        from: String,
        /// Where it goes.
        to: String,
    },
    /// A new empty folder.
    NewFolder(String),
    /// A new empty file.
    NewFile(String),
    /// Files and folders of this computer, each to a path in the archive. An item there by that
    /// path already is replaced.
    Add(Vec<(PathBuf, String)>),
}

impl Change {
    /// What becomes of the archive's item at `path`: its new path, or `None` when it goes.
    fn fate(&self, path: &str) -> Option<String> {
        let under = |p: &str, of: &str| {
            let (p, of) = (p.to_lowercase(), of.trim_matches('/').to_lowercase());
            p == of || (p.starts_with(&of) && p.as_bytes().get(of.len()) == Some(&b'/'))
        };
        match self {
            Self::Delete(paths) => (!paths.iter().any(|d| under(path, d))).then(|| path.to_owned()),
            Self::Rename { from, to } => Some(if under(path, from) {
                let rest = &path[from.trim_matches('/').len()..];
                format!("{}{rest}", to.trim_matches('/'))
            } else {
                path.to_owned()
            }),
            Self::Add(items) => {
                (!items.iter().any(|(_, to)| under(path, to))).then(|| path.to_owned())
            }
            Self::NewFolder(_) | Self::NewFile(_) => Some(path.to_owned()),
        }
    }

    /// What it adds, as the entries `create.rs` writes.
    fn entries(&self, summary: &mut CompressSummary, opts: &CompressOptions<'_>) -> Vec<Entry> {
        let mut entries = Vec::new();
        match self {
            Self::NewFolder(path) => entries.push(Entry::Dir {
                name: format!("{}/", path.trim_matches('/')),
                modified: Some(std::time::SystemTime::now()),
            }),
            Self::Add(items) => {
                for (from, to) in items {
                    collect(
                        from,
                        to.trim_matches('/'),
                        &mut entries,
                        summary,
                        opts.cancel,
                    );
                }
            }
            Self::Delete(_) | Self::Rename { .. } | Self::NewFile(_) => {}
        }
        entries
    }
}

/// Whether archives of `kind` can be changed here.
pub const fn changes(kind: ArchiveKind) -> bool {
    matches!(
        kind,
        ArchiveKind::Zip | ArchiveKind::SevenZip | ArchiveKind::Tar | ArchiveKind::TarGz
    )
}

/// Makes `change` to the archive at `path` (whose table of contents is `contents`); `password`
/// opens it and protects what is added, when it has one.
pub fn change(
    path: &Path,
    contents: &Contents,
    change: &Change,
    password: Option<&str>,
    opts: &CompressOptions<'_>,
) -> Result<CompressSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("change archive", path);
    let kind = contents
        .kind()
        .filter(|k| changes(*k))
        .ok_or_else(|| ArchiveError::Create {
            path: path.to_path_buf(),
            source: io::ErrorKind::ReadOnlyFilesystem.into(),
        })?;
    let mut summary = CompressSummary::default();
    let added = change.entries(&mut summary, opts);
    let total = added
        .iter()
        .map(|e| match e {
            Entry::File { size, .. } => *size,
            Entry::Dir { .. } => 0,
        })
        .sum();
    let mut out = Out::beside(path)?;
    let mut work = Work::new(opts, total, &mut summary);
    let protect = password.filter(|_| contents.needs_password() || kind == ArchiveKind::SevenZip);
    let written = match kind {
        ArchiveKind::Zip => change_zip(path, &mut out, change, &added, protect, &mut work),
        ArchiveKind::SevenZip => change_7z(path, &mut out, change, &added, password, &mut work),
        _ => change_tar(kind, path, &mut out, change, &added, &mut work),
    };
    if opts.cancel.load(Ordering::Relaxed) {
        out.discard();
        summary.cancelled = true;
        return Ok(summary);
    }
    match written {
        Ok(()) => {
            out.finish()?;
            Ok(summary)
        }
        Err(e) => {
            out.discard();
            Err(e)
        }
    }
}

/// The archive's path of a name as stored: the safe relative path, `/`-separated; `None` for a
/// name extracting would refuse (kept as it is).
fn shown(raw: &[u8]) -> Option<String> {
    let rel = safe_relative_path(raw, &|b| String::from_utf8_lossy(b).into_owned())?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

fn change_zip(
    path: &Path,
    out: &mut Out,
    change: &Change,
    added: &[Entry],
    password: Option<&str>,
    work: &mut Work<'_, '_>,
) -> Result<(), ArchiveError> {
    let source = Source::open(open(path)?, path, ArchiveKind::Zip)?;
    let mut zip = zip::ZipArchive::new(BufReader::new(source))
        .map_err(|source| ArchiveError::NotZip { source })?;
    let mut writer = zip::ZipWriter::new(out.writer());
    for i in 0..zip.len() {
        if work.opts.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let entry = zip
            .by_index_raw(i)
            .map_err(|source| ArchiveError::CorruptZip { source })?;
        let is_dir = entry.is_dir();
        match shown(entry.name_raw()).map(|p| (change.fate(&p), p)) {
            Some((None, _)) => continue,
            Some((Some(new), old)) if new != old => {
                let name = if is_dir { format!("{new}/") } else { new };
                writer.raw_copy_file_rename(entry, name)
            }
            _ => writer.raw_copy_file(entry),
        }
        .map_err(zip_err(path))?;
    }
    if let Change::NewFile(name) = change {
        writer
            .start_file(
                name.trim_matches('/'),
                zip::write::SimpleFileOptions::default(),
            )
            .map_err(zip_err(path))?;
    }
    let settings = Settings {
        password: password.map(str::to_owned),
        ..Settings::plain(Format::Zip)
    };
    zip_entries(&mut writer, added, &settings, work, path)?;
    writer.finish().map_err(zip_err(path))?;
    Ok(())
}

fn change_7z(
    path: &Path,
    out: &mut Out,
    change: &Change,
    added: &[Entry],
    password: Option<&str>,
    work: &mut Work<'_, '_>,
) -> Result<(), ArchiveError> {
    use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
    let given = password.is_some();
    let secret = password.map_or_else(Password::empty, Password::from);
    // The names were hidden behind the password: they stay so.
    let hidden = {
        let mut file = BufReader::new(Source::open(open(path)?, path, ArchiveKind::SevenZip)?);
        matches!(
            Archive::read(&mut file, &Password::empty()),
            Err(sevenz_rust2::Error::PasswordRequired)
        )
    };
    let mut file = BufReader::new(Source::open(open(path)?, path, ArchiveKind::SevenZip)?);
    let header =
        Archive::read(&mut file, &secret).map_err(|e| sevenz::map_error(e, false, given))?;
    let encrypted = (0..header.files.len()).any(|i| header.is_file_encrypted(i));
    if encrypted && !given {
        return Err(ArchiveError::Encrypted);
    }
    let seven_err = |e: sevenz_rust2::Error| ArchiveError::Create {
        path: path.to_path_buf(),
        source: io::Error::other(e.to_string()),
    };
    let mut writer = ArchiveWriter::new(out.writer()).map_err(seven_err)?;
    let mut methods = Vec::new();
    if let Some(password) = password.filter(|_| encrypted || hidden) {
        methods.push(AesEncoderOptions::new(password.into()).into());
        writer.set_encrypt_header(hidden);
    }
    methods.push(Lzma2Options::from_level(6).into());
    writer.set_content_methods(methods);
    let mut reader = ArchiveReader::from_archive(header, &mut file, secret);
    let mut failure = None;
    let result = reader.for_each_entries_with_decision(|entry, data| {
        if work.opts.cancel.load(Ordering::Relaxed) {
            return Ok(EntryDecision::Stop);
        }
        if entry.is_anti_item {
            return Ok(EntryDecision::Continue);
        }
        let Some(new) = shown(entry.name.as_bytes()).and_then(|p| change.fate(&p)) else {
            return Ok(EntryDecision::Continue);
        };
        let mut kept = entry.clone();
        kept.name = new;
        let pushed = if entry.is_directory || !entry.has_stream {
            writer.push_archive_entry::<&[u8]>(kept, None)
        } else {
            writer.push_archive_entry(kept, Some(data))
        };
        if let Err(e) = pushed {
            failure = Some(seven_err(e));
            return Ok(EntryDecision::Stop);
        }
        Ok(EntryDecision::Continue)
    });
    if let Some(e) = failure {
        return Err(e);
    }
    result.map_err(|e| sevenz::map_error(e, true, given))?;
    if let Change::NewFile(name) = change {
        let item = sevenz_rust2::ArchiveEntry::new_file(name.trim_matches('/'));
        writer
            .push_archive_entry::<&[u8]>(item, None)
            .map_err(seven_err)?;
    }
    let mut block = Vec::new();
    for entry in added {
        match entry {
            Entry::Dir { name, .. } => {
                let item = sevenz_rust2::ArchiveEntry::new_directory(name.trim_end_matches('/'));
                writer
                    .push_archive_entry::<&[u8]>(item, None)
                    .map_err(seven_err)?;
                work.summary.dirs += 1;
            }
            Entry::File {
                path: from,
                name,
                size,
                ..
            } => block.push((
                sevenz_rust2::ArchiveEntry::from_path(from, name.clone()),
                from.as_path(),
                *size,
            )),
        }
    }
    push_block(&mut writer, block, work, path)?;
    writer.finish().map_err(write_err(path))?;
    Ok(())
}

fn change_tar(
    kind: ArchiveKind,
    path: &Path,
    out: &mut Out,
    change: &Change,
    added: &[Entry],
    work: &mut Work<'_, '_>,
) -> Result<(), ArchiveError> {
    let file = BufReader::new(open(path)?);
    let reader: Box<dyn Read> = if kind == ArchiveKind::TarGz {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let sink: Box<dyn Write + '_> = if kind == ArchiveKind::TarGz {
        Box::new(flate2::write::GzEncoder::new(
            out.writer(),
            flate2::Compression::default(),
        ))
    } else {
        Box::new(out.writer())
    };
    let mut builder = tar::Builder::new(sink);
    builder.mode(tar::HeaderMode::Deterministic);
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|source| ArchiveError::NotTar { source })?;
    for entry in entries {
        if work.opts.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let Some(new) = shown(&entry.path_bytes()).and_then(|p| change.fate(&p)) else {
            continue;
        };
        let mut header = entry.header().clone();
        builder
            .append_data(&mut header, &new, &mut entry)
            .map_err(write_err(path))?;
    }
    if let Change::NewFile(name) = change {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_size(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        header.set_mtime(now);
        builder
            .append_data(&mut header, name.trim_matches('/'), io::empty())
            .map_err(write_err(path))?;
    }
    tar_entries(&mut builder, added, work, path)?;
    let mut sink = builder.into_inner().map_err(write_err(path))?;
    sink.flush().map_err(write_err(path))?;
    drop(sink);
    Ok(())
}

fn open(path: &Path) -> Result<File, ArchiveError> {
    File::open(path).map_err(|source| ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fates_follow_the_change() {
        let delete = Change::Delete(vec!["docs".into(), "a.txt".into()]);
        assert_eq!(delete.fate("docs/b.txt"), None);
        assert_eq!(delete.fate("Docs"), None);
        assert_eq!(delete.fate("docs2/b.txt").as_deref(), Some("docs2/b.txt"));
        assert_eq!(delete.fate("a.txt"), None);
        let rename = Change::Rename {
            from: "docs".into(),
            to: "papers/old".into(),
        };
        assert_eq!(
            rename.fate("docs/b.txt").as_deref(),
            Some("papers/old/b.txt")
        );
        assert_eq!(rename.fate("docs").as_deref(), Some("papers/old"));
        assert_eq!(rename.fate("docs.txt").as_deref(), Some("docs.txt"));
        let add = Change::Add(vec![(PathBuf::from("x"), "docs/b.txt".into())]);
        assert_eq!(add.fate("docs/b.txt"), None);
        assert_eq!(add.fate("docs/c.txt").as_deref(), Some("docs/c.txt"));
    }
}
