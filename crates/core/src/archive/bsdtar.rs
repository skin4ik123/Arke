//! Fallback when archiveint.dll is missing (Windows 10, Server 2019/2022): `System32\tar.exe`.
//!
//! tar.exe is used only as a decoder: `tar.exe --format pax -cf - @-` reads the archive from stdin
//! and writes every entry back out as a pax tar on stdout, which the tar crate reads with the same
//! checks as a plain `.tar` (safe paths, no overwrite, links skipped). Letting tar.exe extract
//! itself (`-x -k`) was rejected: it can't skip links, and it reports neither skipped existing files
//! nor what it refused except as ANSI text on stderr.
//!
//! Known limits, all from tar.exe's ANSI front end or its age:
//! - stdin is the archive's own file handle: tar.exe reads command-line paths in the ANSI code
//!   page (a path outside it fails to open), and RAR needs a seekable input. pax names on stdout
//!   are UTF-8, so every name that fits the code page comes out exact.
//! - A name that doesn't fit the ANSI code page makes tar.exe crash; that is reported as
//!   [`ArchiveError::TarNames`] (files before it are kept).
//! - Windows 10's tar.exe has no RAR5, xz or zstd: [`ArchiveError::SystemUnsupported`].
//! - Only the first volume of a multi-volume RAR is read.
//! - Some RAR5 archives make tar.exe warn "Truncated write" for every entry and break the pax
//!   stream; a RAR whose stream fails is extracted by tar.exe itself instead ([`extract_staged`]).

use super::system::system_dir;
use super::{
    ArchiveError, ArchiveKind, ArchiveListing, ExtractOptions, ExtractProgress, ExtractSummary,
    SystemReaderError,
};
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;

/// No console window flashes up for the child.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// NTSTATUS of an access violation, as an exit code.
const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
/// How much of tar.exe's stderr is kept for the error message.
const STDERR_LIMIT: u64 = 16 * 1024;

/// `System32\tar.exe`, if present. Never `tar` from `PATH`: Git for Windows puts GNU tar there,
/// which has no RAR support and different options.
pub(super) fn tar_exe() -> Option<PathBuf> {
    let path = system_dir()?.join("tar.exe");
    path.is_file().then_some(path)
}

/// The decoding command: `archive` on stdin, pax on stdout.
fn command(tar: &Path, archive: File) -> Command {
    let mut cmd = Command::new(tar);
    cmd.args(["--format", "pax", "-cf", "-", "@-"])
        // bsdtar applies these to every run; a user's setting must not change our stream.
        .env_remove("TAR_READER_OPTIONS")
        .env_remove("TAR_WRITER_OPTIONS")
        // The file itself, not a pipe: libarchive's RAR reader needs to seek, and from a pipe
        // tar.exe silently outputs no entries and exits 0.
        .stdin(Stdio::from(archive))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// tar.exe's stdout, noting whether the stream reached its end-of-archive block. The tar reader
/// stops at a zero block (the end tar.exe writes once every entry is out) and also, without an
/// error, at the end of the stream between two entries (tar.exe stopped early): only the first
/// means every entry came through.
struct Marked<R> {
    inner: R,
    /// How many zero bytes the stream read so far ends with (a pipe may hand a block over in
    /// pieces).
    trailing_zeros: usize,
    /// A read returned nothing: the stream ended.
    ended: bool,
}

impl<R> Marked<R> {
    const fn new(inner: R) -> Self {
        Self {
            inner,
            trailing_zeros: 0,
            ended: false,
        }
    }

    /// The reader stopped at the end-of-archive block, not at the stream's end.
    const fn whole(&self) -> bool {
        self.trailing_zeros >= 512 && !self.ended
    }
}

impl<R: Read> Read for Marked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let got = &buf[..n];
        if n == 0 {
            self.ended = !buf.is_empty();
        } else if got.iter().all(|b| *b == 0) {
            self.trailing_zeros += n;
        } else {
            self.trailing_zeros = got.iter().rev().take_while(|b| **b == 0).count();
        }
        Ok(n)
    }
}

/// A running tar.exe decoding one archive. Dropping it kills the process (cancel, or enough
/// entries listed).
struct Decoder {
    child: Child,
    stdout: ChildStdout,
    /// A duplicate of tar.exe's stdin handle. Duplicates share the file position, so this tells
    /// how far tar.exe has read (progress).
    position: File,
    stderr: Option<JoinHandle<Vec<u8>>>,
    done: bool,
}

impl Decoder {
    fn spawn(tar: &Path, archive: &Path) -> Result<Self, ArchiveError> {
        Self::spawn_with(tar, archive, command)
    }

    /// [`Self::spawn`] with the command built by `build` (given tar.exe and the archive's handle).
    fn spawn_with(
        tar: &Path,
        archive: &Path,
        build: impl FnOnce(&Path, File) -> Command,
    ) -> Result<Self, ArchiveError> {
        let open_error = |source| ArchiveError::Open {
            path: archive.to_path_buf(),
            source,
        };
        let file = File::open(archive).map_err(open_error)?;
        let position = file.try_clone().map_err(open_error)?;
        let run_error = |source| ArchiveError::RunTar {
            path: tar.to_path_buf(),
            source,
        };
        let mut child = build(tar, file).spawn().map_err(run_error)?;
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(run_error(io::Error::other("tar.exe pipes")));
        };
        // Drained on its own thread so a chatty tar.exe never blocks on a full stderr pipe.
        let stderr = std::thread::Builder::new()
            .name("tar-stderr".into())
            .spawn(move || {
                let mut kept = Vec::new();
                let _ = (&mut stderr).take(STDERR_LIMIT).read_to_end(&mut kept);
                let _ = io::copy(&mut stderr, &mut io::sink());
                kept
            })
            .ok();
        Ok(Self {
            child,
            stdout,
            position,
            stderr,
            done: false,
        })
    }

    /// Reads the rest of stdout, waits for tar.exe and turns a failure into an error.
    fn finish(
        mut self,
        kind: ArchiveKind,
        decode_legacy: &dyn Fn(&[u8]) -> String,
    ) -> Result<(), ArchiveError> {
        // The pax end-of-archive padding may still be in the pipe; tar.exe can't exit until
        // it's read.
        let _ = io::copy(&mut self.stdout, &mut io::sink());
        let status = self.child.wait();
        self.done = true;
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
        let message = match std::str::from_utf8(&stderr) {
            Ok(s) => s.trim().to_owned(),
            Err(_) => decode_legacy(&stderr).trim().to_owned(),
        };
        status_error(kind, code, message).map_or(Ok(()), Err)
    }

    /// [`Self::finish`] after every entry came through (`whole`): a failure exit that only means
    /// warnings is no failure then. Some tar.exe versions warn about every entry of some RAR5
    /// archives ("Truncated write; file may have grown while being archived", worded differently
    /// from one version to another) and exit with an error, though the stream is complete.
    fn finish_whole(
        self,
        kind: ArchiveKind,
        decode_legacy: &dyn Fn(&[u8]) -> String,
        whole: bool,
    ) -> Result<(), ArchiveError> {
        match self.finish(kind, decode_legacy) {
            Err(ArchiveError::TarFailed { source }) if whole => {
                log::warn!(
                    "tar.exe exited {} after a complete stream; taken as warnings: {}",
                    source.code,
                    source
                        .message
                        .lines()
                        .take(3)
                        .collect::<Vec<_>>()
                        .join(" | ")
                );
                Ok(())
            }
            other => other,
        }
    }

    /// [`Self::finish`] after our reader failed on the stream (`ours`): tar.exe's own error says
    /// more when it crashed or can't read the archive, ours when it only warned (the stream broke
    /// on our side, and a list of its warnings would hide where).
    fn finish_broken(
        self,
        kind: ArchiveKind,
        decode_legacy: &dyn Fn(&[u8]) -> String,
        ours: ArchiveError,
    ) -> ArchiveError {
        match self.finish(kind, decode_legacy) {
            Err(ArchiveError::TarFailed { source }) => {
                log::warn!(
                    "the stream from tar.exe broke ({ours}); tar.exe exited {}: {}",
                    source.code,
                    source
                        .message
                        .lines()
                        .take(3)
                        .collect::<Vec<_>>()
                        .join(" | ")
                );
                ours
            }
            Err(theirs) => theirs,
            Ok(()) => ours,
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        // Ends once the process is gone (the pipe breaks).
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
    }
}

/// Maps tar.exe's exit code and stderr to an error; `None` on success.
fn status_error(kind: ArchiveKind, code: i32, message: String) -> Option<ArchiveError> {
    if code == 0 {
        return None;
    }
    // Exit codes are NTSTATUS values for crashes; compare the bit pattern.
    let source = SystemReaderError { code, message };
    let lower = source.message.to_ascii_lowercase();
    Some(if code.cast_unsigned() == STATUS_ACCESS_VIOLATION {
        ArchiveError::TarNames { source }
    } else if lower.contains("encrypt") {
        ArchiveError::Encrypted
    } else if lower.contains("unrecognized archive format")
        || lower.contains("not supported")
        || lower.contains("unsupported")
        || lower.contains("can't initialize filter")
    {
        ArchiveError::SystemUnsupported {
            format: kind.label(),
            source,
        }
    } else {
        ArchiveError::TarFailed { source }
    })
}

/// Lists through tar.exe, stopping (and killing it) at item `max`.
pub(super) fn list(
    tar: &Path,
    kind: ArchiveKind,
    path: &Path,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let mut decoder = Decoder::spawn(tar, path)?;
    let mut stdout = Marked::new(&mut decoder.stdout);
    let listed = super::list_tar(&mut stdout, max, decode_legacy);
    let whole = stdout.whole();
    match listed {
        Ok(listing) if !listing.complete => Ok(listing),
        Ok(listing) => decoder
            .finish_whole(kind, decode_legacy, whole)
            .map(|()| listing),
        Err(e) => Err(decoder.finish_broken(kind, decode_legacy, e)),
    }
}

/// Extracts through tar.exe; progress is how far tar.exe has read the archive.
///
/// For RAR, a stream that breaks (some RAR5 archives make tar.exe warn "Truncated write" for
/// every entry and write them short into the pax stream) gets a second try through tar.exe's own
/// extraction, which does extract them: [`extract_staged`].
pub(super) fn extract(
    tar: &Path,
    kind: ArchiveKind,
    archive: &Path,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    match extract_stream(tar, kind, archive, dest, opts) {
        Err(first) if kind == ArchiveKind::Rar && broke_stream(&first) => {
            log::warn!("the stream from tar.exe failed ({first}); extracting with tar.exe itself");
            // Anything but the second try's own disk or write trouble is reported as the first
            // failure was, as before.
            extract_staged(tar, kind, archive, dest, opts).map_err(|second| {
                if matches!(second, ArchiveError::Write { .. }) {
                    second
                } else {
                    first
                }
            })
        }
        other => other,
    }
}

/// Whether `error` is the pax stream failing (as opposed to the archive, the names or the
/// destination).
const fn broke_stream(error: &ArchiveError) -> bool {
    matches!(
        error,
        ArchiveError::TarFailed { .. }
            | ArchiveError::NotTar { .. }
            | ArchiveError::CorruptTar { .. }
            | ArchiveError::Read { .. }
    )
}

/// The command extracting `archive` (stdin) into `dir`, tar.exe's own way. `dir` is the working
/// directory, not `-C`: tar.exe reads command-line paths in the ANSI code page.
fn extract_command(tar: &Path, archive: File, dir: &Path) -> Command {
    let mut cmd = Command::new(tar);
    cmd.args(["-xf", "-"])
        .current_dir(dir)
        .env_remove("TAR_READER_OPTIONS")
        .env_remove("TAR_WRITER_OPTIONS")
        .stdin(Stdio::from(archive))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// A folder inside the destination where tar.exe extracts; deleted when dropped.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One file or folder tar.exe wrote into the staging folder.
struct Staged {
    /// Path below the staging folder.
    rel: PathBuf,
    size: u64,
    is_dir: bool,
}

/// What is in the staging folder, and how many links were left out (never followed or moved).
fn staged_items(root: &Path) -> io::Result<(Vec<Staged>, u64)> {
    let mut found = Vec::new();
    let mut skipped = 0;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let kind = item.file_type()?;
            let path = item.path();
            let rel = path
                .strip_prefix(root)
                .map_or_else(|_| path.clone(), Path::to_path_buf);
            if kind.is_symlink() {
                skipped += 1;
            } else if kind.is_dir() {
                found.push(Staged {
                    rel,
                    size: 0,
                    is_dir: true,
                });
                pending.push(path);
            } else if kind.is_file() {
                found.push(Staged {
                    rel,
                    size: item.metadata()?.len(),
                    is_dir: false,
                });
            } else {
                skipped += 1;
            }
        }
    }
    Ok((found, skipped))
}

/// A name as compared between the archive's listing and the disk: `/`-separated, any case.
fn name_key(name: &str) -> String {
    name.replace('\\', "/").trim_matches('/').to_lowercase()
}

/// Whether every file the archive lists is on disk with the size it lists. This, not tar.exe's
/// exit code, tells a run that only warned from one that left files out or short.
fn all_there(staged: &[Staged], listed: &ArchiveListing) -> bool {
    let on_disk: std::collections::HashMap<String, u64> = staged
        .iter()
        .filter(|s| !s.is_dir)
        .map(|s| (name_key(&s.rel.to_string_lossy()), s.size))
        .collect();
    listed.complete
        && listed
            .items
            .iter()
            .filter(|item| !item.is_dir)
            .all(|item| on_disk.get(&name_key(&item.path)) == Some(&item.size))
}

/// Moves a staged file to its place, on the same drive.
fn move_into_place(from: &Path, to: &Path) -> Result<(), ArchiveError> {
    fs::rename(from, to)
        .or_else(|_| fs::copy(from, to).map(drop))
        .map_err(|source| ArchiveError::Write {
            path: to.to_path_buf(),
            source,
        })
}

/// Extracts with `tar.exe -x` into a folder inside `dest`, then moves the result into place. For
/// archives whose pax stream tar.exe breaks (see [`extract`]). tar.exe's exit code alone doesn't
/// decide: when it fails, the files are kept only if the archive's listing is all there with its
/// sizes ([`all_there`]); otherwise nothing is moved and tar.exe's error is returned. tar.exe's
/// own extraction keeps its defaults (no absolute or `..` paths, no links through links), links
/// are left behind, and names go through the same checks as the stream's.
///
/// Files already in `dest` stay: a file of the same size counts as extracted (the stream pass
/// before this one wrote it), any other as skipped. The room left on the drive is watched while
/// tar.exe writes, as it is for every other extraction.
pub(super) fn extract_staged(
    tar: &Path,
    kind: ArchiveKind,
    archive: &Path,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    /// How long between looks at the process, and how many of those between looks at the room.
    const TICK: std::time::Duration = std::time::Duration::from_millis(100);
    const ROOM_EVERY: u32 = 5;

    let total = fs::metadata(archive).map_or(0, |m| m.len());
    let places = super::Places::new(dest);
    let staging = Staging(dest.join(format!(".arke-tar-{}", std::process::id())));
    fs::create_dir_all(&staging.0).map_err(|source| ArchiveError::Create {
        path: staging.0.clone(),
        source,
    })?;
    let mut decoder = Decoder::spawn_with(tar, archive, |tar, file| {
        extract_command(tar, file, &staging.0)
    })?;
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    let mut since_room = 0;
    // Dropping the decoder kills tar.exe on every way out of this loop but the end.
    while matches!(decoder.child.try_wait(), Ok(None)) {
        if super::cancelled(opts) {
            return Ok(ExtractSummary {
                cancelled: true,
                ..ExtractSummary::default()
            });
        }
        since_room += 1;
        if since_room >= ROOM_EVERY {
            since_room = 0;
            if !super::has_room(&staging.0, 0) {
                return Err(ArchiveError::Write {
                    path: staging.0.clone(),
                    source: super::disk_full(),
                });
            }
        }
        progress.done = (&decoder.position).stream_position().unwrap_or(0);
        (opts.progress)(progress);
        std::thread::sleep(TICK);
    }
    let outcome = decoder.finish(kind, opts.decode_legacy);
    let (staged, links) = staged_items(&staging.0).map_err(|source| ArchiveError::Read {
        path: staging.0.clone(),
        source,
    })?;
    if let Err(error) = outcome {
        let listed = list(tar, kind, archive, usize::MAX, opts.decode_legacy);
        if !listed.as_ref().is_ok_and(|l| all_there(&staged, l)) {
            return Err(error);
        }
        log::warn!(
            "tar.exe exited with an error ({error}) but every listed file is there; taken as warnings"
        );
    }

    let mut summary = ExtractSummary {
        skipped_unsafe: links,
        ..ExtractSummary::default()
    };
    for item in &staged {
        if super::cancelled(opts) {
            summary.cancelled = true;
            break;
        }
        let name = item.rel.to_string_lossy();
        let Some(rel) = places.relative(name.as_bytes(), opts.decode_legacy) else {
            summary.skipped_unsafe += 1;
            continue;
        };
        let target = dest.join(rel);
        if item.is_dir {
            fs::create_dir_all(&target).map_err(|source| ArchiveError::Create {
                path: target.clone(),
                source,
            })?;
            summary.dirs += 1;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|source| ArchiveError::Create {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        match fs::symlink_metadata(&target) {
            Ok(there) if there.is_file() && there.len() == item.size => summary.files += 1,
            Ok(_) => summary.skipped_existing += 1,
            Err(_) => {
                move_into_place(&staging.0.join(&item.rel), &target)?;
                summary.files += 1;
            }
        }
        progress.files = summary.files;
        (opts.progress)(progress);
    }
    progress.done = total;
    (opts.progress)(progress);
    Ok(summary)
}

/// The stream path: tar.exe writes a pax stream, which is read and written out entry by entry.
fn extract_stream(
    tar: &Path,
    kind: ArchiveKind,
    archive: &Path,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let total = fs::metadata(archive).map_or(0, |m| m.len());
    let mut decoder = Decoder::spawn(tar, archive)?;
    let Decoder {
        stdout, position, ..
    } = &mut decoder;
    let read = || (&*position).stream_position().unwrap_or(0);
    let mut stdout = Marked::new(stdout);
    let extracted = super::extract_tar_with_counter(&mut stdout, &read, total, dest, opts);
    let whole = stdout.whole();
    match extracted {
        // Dropping the decoder kills tar.exe.
        Ok(summary) if summary.cancelled => Ok(summary),
        Ok(summary) => decoder
            .finish_whole(kind, opts.decode_legacy, whole)
            .map(|()| summary),
        Err(
            e @ (ArchiveError::NotTar { .. }
            | ArchiveError::CorruptTar { .. }
            | ArchiveError::Read { .. }),
        ) => Err(decoder.finish_broken(kind, opts.decode_legacy, e)),
        // Our side failed (e.g. the destination is full): stop tar.exe instead of draining it.
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_through_system_tar_with_stdin_and_no_window() {
        let tar = PathBuf::from(r"C:\Windows\System32\tar.exe");
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        fs::write(&input, b"").unwrap();
        let cmd = command(&tar, File::open(&input).unwrap());
        assert_eq!(cmd.get_program(), tar.as_os_str());
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        // `@-`: the archive comes from stdin, never as an ANSI command-line path; no `-P`.
        assert_eq!(args, ["--format", "pax", "-cf", "-", "@-"]);
        let removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert!(removed.contains(&"TAR_READER_OPTIONS".to_owned()));
        drop(cmd);
        if let Some(found) = tar_exe() {
            let found = found.to_string_lossy().to_ascii_lowercase();
            assert!(found.ends_with(r"\system32\tar.exe"), "{found}");
        }
    }

    /// A stream read up to its end-of-archive block is whole; one that ends between two entries
    /// (tar.exe stopped early) isn't, even if the reader saw no error. The end block may come in
    /// pieces, as from a pipe.
    #[test]
    fn a_stream_is_whole_only_up_to_its_end_block() {
        /// Hands the stream over 100 bytes at a time.
        struct Pieces<'a>(&'a [u8]);
        impl Read for Pieces<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = buf.len().min(self.0.len()).min(100);
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let mut built = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_cksum();
        built
            .append_data(&mut header, "a.txt", &b"abc"[..])
            .unwrap();
        let complete = built.into_inner().unwrap();
        let cut = complete[..1024].to_vec();
        let names = |stream: &mut Marked<Pieces<'_>>| {
            tar::Archive::new(stream)
                .entries()
                .unwrap()
                .map(|e| e.unwrap().path().unwrap().display().to_string())
                .collect::<Vec<_>>()
        };
        let mut whole = Marked::new(Pieces(&complete));
        assert_eq!(names(&mut whole), ["a.txt"]);
        assert!(whole.whole());
        let mut early = Marked::new(Pieces(&cut));
        assert_eq!(names(&mut early), ["a.txt"], "no error either");
        assert!(!early.whole());
    }

    fn staged(name: &str, size: u64) -> Staged {
        Staged {
            rel: PathBuf::from(name),
            size,
            is_dir: false,
        }
    }

    fn listing(items: &[(&str, u64)], complete: bool) -> ArchiveListing {
        ArchiveListing {
            items: items
                .iter()
                .map(|(path, size)| super::super::ArchiveItem {
                    path: (*path).to_owned(),
                    size: *size,
                    is_dir: false,
                })
                .collect(),
            complete,
            ..ArchiveListing::default()
        }
    }

    /// A tar.exe that only warned left every listed file on disk at its listed size; one that
    /// left a file out or short didn't, whatever its exit code was.
    #[test]
    fn warnings_pass_only_when_every_listed_file_is_whole() {
        let on_disk = [staged(r"dir\A.txt", 5), staged("b.bin", 7)];
        let listed = listing(&[("dir/a.txt", 5), ("b.bin", 7)], true);
        assert!(
            all_there(&on_disk, &listed),
            "names compare as paths, any case"
        );
        let short = listing(&[("dir/a.txt", 5), ("b.bin", 9)], true);
        assert!(!all_there(&on_disk, &short), "a file shorter than listed");
        let missing = listing(&[("dir/a.txt", 5), ("b.bin", 7), ("c.txt", 1)], true);
        assert!(!all_there(&on_disk, &missing), "a file that never came out");
        let partial = listing(&[("dir/a.txt", 5), ("b.bin", 7)], false);
        assert!(
            !all_there(&on_disk, &partial),
            "a listing cut short proves nothing"
        );
    }

    /// Only a broken pax stream is retried with tar.exe's own extraction, not a refusal or a
    /// problem on the destination's side.
    #[test]
    fn only_a_broken_stream_is_retried() {
        let broken = || io::Error::from(io::ErrorKind::UnexpectedEof);
        assert!(broke_stream(&ArchiveError::Read {
            path: PathBuf::from("a"),
            source: broken(),
        }));
        assert!(broke_stream(&ArchiveError::CorruptTar { source: broken() }));
        assert!(!broke_stream(&ArchiveError::Encrypted));
        assert!(!broke_stream(&ArchiveError::Write {
            path: PathBuf::from("a"),
            source: broken(),
        }));
    }

    #[test]
    fn maps_tar_exe_failures() {
        let kind = ArchiveKind::Rar;
        assert!(status_error(kind, 0, String::new()).is_none());
        assert!(matches!(
            status_error(kind, STATUS_ACCESS_VIOLATION.cast_signed(), String::new()),
            Some(ArchiveError::TarNames { .. })
        ));
        assert!(matches!(
            status_error(kind, 1, "tar.exe: Unrecognized archive format".into()),
            Some(ArchiveError::SystemUnsupported { format: "RAR", .. })
        ));
        assert!(matches!(
            status_error(kind, 1, "tar.exe: Encrypted file is unsupported".into()),
            Some(ArchiveError::Encrypted)
        ));
        let other = status_error(kind, 2, "tar.exe: Truncated input file".into());
        assert!(
            matches!(&other, Some(ArchiveError::TarFailed { source }) if source.code == 2),
            "{other:?}"
        );
    }
}
