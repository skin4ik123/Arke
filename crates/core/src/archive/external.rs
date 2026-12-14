//! RAR through a command-line program (`docs/fork/ARCHIVES.md`, phase 4): a RAR with a password
//! (Windows' own libarchive decrypts none) and any RAR on Windows 10 (which has no libarchive to
//! load), read by the UnRAR Prostor installs beside itself, so nothing has to be installed first;
//! by 7-Zip's or WinRAR's when that is what there is.
//!
//! Prostor's code holds no RAR decoder: the UnRAR license can't join an AGPL program. UnRAR is a
//! program of its own beside it (`installer/unrar/`), which its license lets any package carry,
//! and runs as one, as Explorer runs an archiver from its menu.
//!
//! The password goes to 7-Zip on its input, never on the command line (where other programs
//! could read it); UnRAR reads it only from its arguments, so an installed 7-Zip is tried first.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use super::ArchiveError;

/// An archiver's command-line program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tool {
    /// 7-Zip's `7z.exe` (or NanaZip's, which is 7-Zip).
    SevenZip(PathBuf),
    /// WinRAR's `UnRAR.exe`.
    UnRar(PathBuf),
}

/// One item listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// Its path in the archive, as the tool gives it (`\` or `/` separated).
    pub path: String,
    /// A folder.
    pub is_dir: bool,
    /// Its size.
    pub size: u64,
    /// When it was changed, as the archive says (local time).
    pub modified: Option<[u16; 6]>,
    /// It needs the password.
    pub encrypted: bool,
}

/// The first of the programs to read RAR with ([`tools`]).
pub fn installed() -> Option<&'static Tool> {
    tools().first()
}

/// The programs to read RAR with, looked for once, in the order they are tried: the UnRAR
/// installed with Prostor ([`BUNDLED_UNRAR`]), which reads every RAR; then an installed 7-Zip
/// (an old one, as 9.20, knows no RAR 5: "Can not open file as archive" on a ship's PC,
/// 14.12.2026); then WinRAR's UnRAR.
pub fn tools() -> &'static [Tool] {
    static FOUND: std::sync::OnceLock<Vec<Tool>> = std::sync::OnceLock::new();
    FOUND.get_or_init(find)
}

/// [`tools`], looked for now.
pub fn find() -> Vec<Tool> {
    let mut found = Vec::new();
    #[cfg(windows)]
    {
        if let Some(exe) = bundled_unrar() {
            found.push(Tool::UnRar(exe));
        }
        let candidates = installed_dirs();
        if let Some(exe) = candidates
            .seven
            .iter()
            .map(|dir| dir.join("7z.exe"))
            .find(|exe| exe.is_file())
        {
            found.push(Tool::SevenZip(exe));
        }
        if let Some(exe) = candidates
            .rar
            .iter()
            .map(|dir| dir.join("UnRAR.exe"))
            .find(|exe| exe.is_file())
        {
            found.push(Tool::UnRar(exe));
        }
    }
    found
}

/// Lists `archive` with the first of [`tools`] that can: one that can't read it (an old 7-Zip
/// and a RAR 5) hands it to the next. A wrong or missing password is the answer, not tried
/// further. `None`: no tool read it (with what the last one said), or there is none.
pub fn list_with_any(
    archive: &Path,
    password: Option<&str>,
) -> Result<Option<(&'static Tool, Vec<Listed>)>, ArchiveError> {
    let mut last = None;
    for tool in tools() {
        match list(tool, archive, password) {
            Ok(listed) => return Ok(Some((tool, listed))),
            Err(e @ (ArchiveError::WrongPassword | ArchiveError::Encrypted)) => return Err(e),
            Err(e) => {
                log::warn!("archive: {tool:?} can't read {}: {e}", archive.display());
                last = Some(e);
            }
        }
    }
    last.map_or(Ok(None), Err)
}

/// The UnRAR the installer puts beside `prostor.exe` (`installer/unrar/`).
pub const BUNDLED_UNRAR: &str = "unrar.exe";

/// SHA-256 of the UnRAR built for this Prostor (`installer/unrar/build.sh`), given to its build
/// as `PROSTOR_UNRAR_SHA256`; a build without one runs none.
#[cfg(windows)]
const BUNDLED_UNRAR_SHA256: Option<&str> = option_env!("PROSTOR_UNRAR_SHA256");

/// The UnRAR beside `prostor.exe`, when it is the very one built with it ([`BUNDLED_UNRAR_SHA256`]):
/// a program of that name put beside a copy of Prostor by anything else (in Downloads, say) is
/// never run. Reads the file once (some 600 KB).
#[cfg(windows)]
fn bundled_unrar() -> Option<PathBuf> {
    use sha2::{Digest as _, Sha256};
    let want = BUNDLED_UNRAR_SHA256.filter(|hash| !hash.is_empty())?;
    let exe = std::env::current_exe().ok()?.parent()?.join(BUNDLED_UNRAR);
    let bytes = std::fs::read(&exe).ok()?;
    let got = Sha256::digest(&bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
            hex
        });
    if got.eq_ignore_ascii_case(want.trim()) {
        Some(exe)
    } else {
        log::warn!(
            "archive: {} is not the UnRAR built with Prostor, not run",
            exe.display()
        );
        None
    }
}

#[cfg(windows)]
struct Dirs {
    seven: Vec<PathBuf>,
    rar: Vec<PathBuf>,
}

/// Where 7-Zip and WinRAR say they are (their own registry keys), then where they install.
#[cfg(windows)]
fn installed_dirs() -> Dirs {
    let mut seven = Vec::new();
    let mut rar = Vec::new();
    for key in [r"SOFTWARE\7-Zip", r"SOFTWARE\WOW6432Node\7-Zip"] {
        for value in ["Path64", "Path"] {
            if let Some(dir) = registry_string(key, value) {
                seven.push(PathBuf::from(dir));
            }
        }
    }
    for key in [r"SOFTWARE\WinRAR", r"SOFTWARE\WOW6432Node\WinRAR"] {
        for value in ["exe64", "exe32"] {
            if let Some(exe) = registry_string(key, value)
                && let Some(dir) = Path::new(&exe).parent()
            {
                rar.push(dir.to_path_buf());
            }
        }
    }
    for root in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(base) = std::env::var_os(root) {
            seven.push(Path::new(&base).join("7-Zip"));
            rar.push(Path::new(&base).join("WinRAR"));
        }
    }
    Dirs { seven, rar }
}

/// A string value under HKEY_LOCAL_MACHINE (or the user's own key when not there).
#[cfg(windows)]
fn registry_string(key: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::HSTRING;
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let mut buf = vec![0u16; 1024];
        let mut len = u32::try_from(buf.len() * 2).unwrap_or(0);
        // SAFETY: the buffer and its length in bytes are passed together; the strings are
        // NUL-terminated HSTRINGs that outlive the call.
        let read = unsafe {
            RegGetValueW(
                root,
                &key,
                &value,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&raw mut len),
            )
        };
        if read.is_ok() {
            let units = (len as usize / 2).min(buf.len());
            let text = String::from_utf16_lossy(&buf[..units]);
            let text = text.trim_end_matches('\0').to_owned();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// The program, with no window of its own.
fn command(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW: no console flashes up.
        command.creation_flags(0x0800_0000);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn failed(archive: &Path, source: io::Error) -> ArchiveError {
    ArchiveError::Open {
        path: archive.to_path_buf(),
        source,
    }
}

/// What the tool's output and exit say went wrong: a password, a wrong one, or another failure.
fn judge(
    archive: &Path,
    status: std::process::ExitStatus,
    errors: &str,
) -> Result<(), ArchiveError> {
    if status.success() {
        return Ok(());
    }
    let lower = errors.to_lowercase();
    if lower.contains("wrong password") || lower.contains("incorrect password") {
        return Err(ArchiveError::WrongPassword);
    }
    if lower.contains("enter password") || lower.contains("encrypted") {
        return Err(ArchiveError::Encrypted);
    }
    Err(failed(
        archive,
        io::Error::other(
            errors
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("failed")
                .trim()
                .to_owned(),
        ),
    ))
}

/// Runs the tool, giving it the password on its input (7-Zip's always, UnRAR's when it can read
/// it there), and returns what it wrote.
fn run(
    tool: &Tool,
    args: &[&std::ffi::OsStr],
    password: Option<&str>,
    archive: &Path,
) -> Result<Vec<u8>, ArchiveError> {
    let (exe, mut extra): (&Path, Vec<std::ffi::OsString>) = match tool {
        Tool::SevenZip(exe) => (exe, Vec::new()),
        // UnRAR asks for the password (`-p`) and reads it from its input, in the ANSI code page:
        // one in plain Latin letters, digits and signs goes there, off the command line. Another
        // only as an argument, as UnRAR can't read it otherwise; another user's programs can't
        // read a process's command line on Windows, and this user's could read Prostor's memory
        // as well. `-p-`: there is none to ask for.
        Tool::UnRar(exe) => (
            exe,
            vec![match password {
                Some(p) if unrar_reads(p) => "-p".into(),
                Some(p) => format!("-p{p}").into(),
                None => "-p-".into(),
            }],
        ),
    };
    let mut command = command(exe);
    let mut all: Vec<std::ffi::OsString> = args.iter().map(|a| (*a).to_owned()).collect();
    // The switches go before `--` (after it everything is a name).
    let at = all.iter().position(|a| a == "--").unwrap_or(all.len());
    for (i, e) in extra.drain(..).enumerate() {
        all.insert(at + i, e);
    }
    command.args(&all);
    let mut child = command.spawn().map_err(|e| failed(archive, e))?;
    if let Some(mut stdin) = child.stdin.take() {
        let line = match tool {
            // 7-Zip asks on its input when it needs the password; an empty line says there is
            // none.
            Tool::SevenZip(_) => Some(password.unwrap_or("")),
            // UnRAR asked to (`-p`, above).
            Tool::UnRar(_) => password.filter(|p| unrar_reads(p)),
        };
        if let Some(line) = line {
            let _ = stdin.write_all(format!("{line}\n").as_bytes());
        }
    }
    let output = child.wait_with_output().map_err(|e| failed(archive, e))?;
    let errors = String::from_utf8_lossy(&output.stderr).into_owned()
        + &String::from_utf8_lossy(&output.stdout);
    match judge(archive, output.status, &errors) {
        // No password given (an empty one was): the archive asks for one.
        Err(ArchiveError::WrongPassword) if password.is_none() => Err(ArchiveError::Encrypted),
        Err(e) => Err(e),
        Ok(()) => Ok(output.stdout),
    }
}

/// The program to give `password` to: an installed 7-Zip instead of UnRAR when UnRAR could take
/// it only on its command line ([`unrar_reads`]); `tool` otherwise. Both name a RAR's items the
/// same way (as stored), so a listing of one serves the other.
fn for_password<'a>(tool: &'a Tool, password: Option<&str>) -> &'a Tool {
    if matches!(tool, Tool::UnRar(_)) && password.is_some_and(|p| !unrar_reads(p)) {
        tools()
            .iter()
            .find(|t| matches!(t, Tool::SevenZip(_)))
            .unwrap_or(tool)
    } else {
        tool
    }
}

/// Whether UnRAR reads `password` from its input as it is: printable ASCII (it reads in the ANSI
/// code page, the same for these in every one), no line break.
fn unrar_reads(password: &str) -> bool {
    !password.is_empty() && password.bytes().all(|b| (0x20..0x7F).contains(&b))
}

/// Lists `archive`. A RAR whose names are hidden needs `password` for it.
pub fn list(
    tool: &Tool,
    archive: &Path,
    password: Option<&str>,
) -> Result<Vec<Listed>, ArchiveError> {
    let tool = for_password(tool, password);
    let name = archive.as_os_str();
    let out = match tool {
        Tool::SevenZip(_) => run(
            tool,
            &[
                "l".as_ref(),
                "-slt".as_ref(),
                "-ba".as_ref(),
                "-sccUTF-8".as_ref(),
                "--".as_ref(),
                name,
            ],
            password,
            archive,
        )?,
        Tool::UnRar(_) => run(
            tool,
            &["lta".as_ref(), "--".as_ref(), name],
            password,
            archive,
        )?,
    };
    Ok(match tool {
        Tool::SevenZip(_) => parse_7z(&String::from_utf8_lossy(&out)),
        Tool::UnRar(_) => parse_unrar(&unrar_text(&out)),
    })
}

/// UnRAR's listing as text, in whatever its version writes: UTF-16 (low byte first, with its
/// mark or without), else UTF-8. Never asked for with `-sc`, which its versions spell
/// differently: `-scuo` was an unknown option to one, and no RAR opened (14.12.2026).
fn unrar_text(bytes: &[u8]) -> String {
    let utf16 = |bytes: &[u8]| {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest);
    }
    // Text in UTF-16 has a zero in most second bytes (Latin letters, digits, the keys).
    let seconds = bytes.len() / 2;
    let zeros = bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    if seconds > 0 && zeros * 2 > seconds {
        return utf16(bytes);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// 7-Zip's technical listing: blocks of `Key = value`, one per item.
fn parse_7z(text: &str) -> Vec<Listed> {
    let mut items = Vec::new();
    let mut current: Option<Listed> = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(" = ") else {
            if line.trim().is_empty()
                && let Some(item) = current.take()
            {
                items.push(item);
            }
            continue;
        };
        let item = current.get_or_insert_with(|| Listed {
            path: String::new(),
            is_dir: false,
            size: 0,
            modified: None,
            encrypted: false,
        });
        match key.trim() {
            "Path" => value.clone_into(&mut item.path),
            "Folder" => item.is_dir = value.trim() == "+",
            "Attributes" if value.starts_with('D') => item.is_dir = true,
            "Size" => item.size = value.trim().parse().unwrap_or(0),
            "Modified" => item.modified = parse_time(value),
            "Encrypted" => item.encrypted = value.trim() == "+",
            _ => {}
        }
    }
    items.extend(current);
    items.retain(|i| !i.path.is_empty());
    items
}

/// UnRAR's technical listing: blocks of `Key: value`, one per item.
fn parse_unrar(text: &str) -> Vec<Listed> {
    let mut items = Vec::new();
    let mut current: Option<Listed> = None;
    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once(": ") else {
            continue;
        };
        if key == "Name" {
            items.extend(current.take());
            current = Some(Listed {
                path: value.to_owned(),
                is_dir: false,
                size: 0,
                modified: None,
                encrypted: false,
            });
            continue;
        }
        let Some(item) = current.as_mut() else {
            continue;
        };
        match key {
            "Type" => item.is_dir = value.eq_ignore_ascii_case("Directory"),
            "Size" => item.size = value.trim().parse().unwrap_or(0),
            "mtime" | "Modified" => item.modified = parse_time(value),
            "Flags" => item.encrypted = value.to_lowercase().contains("encrypted"),
            _ => {}
        }
    }
    items.extend(current);
    items
}

/// `2024-05-06 07:08:09[.fraction][ zone]`.
fn parse_time(text: &str) -> Option<[u16; 6]> {
    let text = text.trim();
    let (date, time) = text.split_once([' ', 'T'])?;
    let mut d = date.split('-').map(|p| p.parse::<u16>().ok());
    let mut t = time
        .split([':', '.', ',', ' '])
        .map(|p| p.parse::<u16>().ok());
    Some([
        d.next()??,
        d.next()??,
        d.next()??,
        t.next()??,
        t.next()??,
        t.next()??,
    ])
}

/// Extracts the items `wanted` (paths as listed; all when empty) of `archive` into `dest`, with
/// their folders. Nothing there already is written over.
pub fn extract(
    tool: &Tool,
    archive: &Path,
    wanted: &[String],
    dest: &Path,
    password: Option<&str>,
) -> Result<(), ArchiveError> {
    let tool = for_password(tool, password);
    let mut output = std::ffi::OsString::from(match tool {
        Tool::SevenZip(_) => "-o",
        Tool::UnRar(_) => "",
    });
    output.push(dest.as_os_str());
    // The names come from the archive: none may read as a list file or a wildcard. 7-Zip is told
    // so (`-spd`; `--` ends its switches and list files); UnRAR has no such switch, so a name it
    // would take otherwise isn't asked for.
    if matches!(tool, Tool::UnRar(_))
        && wanted
            .iter()
            .any(|w| w.starts_with('@') || w.contains(['*', '?']))
    {
        return Err(failed(
            archive,
            io::Error::new(io::ErrorKind::InvalidInput, "a name UnRAR would misread"),
        ));
    }
    let mut args: Vec<std::ffi::OsString> = match tool {
        // `-aos`: skip names there already; `-spd`: names are names, not wildcards.
        Tool::SevenZip(_) => vec![
            "x".into(),
            "-y".into(),
            "-aos".into(),
            "-spd".into(),
            "-sccUTF-8".into(),
            output,
        ],
        // `-o-`: never write over.
        Tool::UnRar(_) => vec!["x".into(), "-y".into(), "-o-".into()],
    };
    args.push("--".into());
    args.push(archive.as_os_str().to_owned());
    args.extend(wanted.iter().map(std::ffi::OsString::from));
    if let Tool::UnRar(_) = tool {
        // UnRAR takes the destination last, ending with a separator.
        let mut to = dest.as_os_str().to_owned();
        to.push(std::path::MAIN_SEPARATOR_STR);
        args.push(to);
    }
    let refs: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsString::as_os_str).collect();
    run(tool, &refs, password, archive).map(drop)
}

/// The file `item` of `archive` into `out`, through a folder of its own under the temporary
/// folder (the tools write files, not streams, the same way for both).
pub fn stream(
    tool: &Tool,
    archive: &Path,
    item: &str,
    password: Option<&str>,
    out: &mut dyn Write,
) -> Result<(), ArchiveError> {
    let stage = super::browse::fresh_folder(&std::env::temp_dir(), "prostor-rar-")
        .map_err(|e| failed(archive, e))?;
    let result = (|| {
        extract(tool, archive, &[item.to_owned()], &stage, password)?;
        let file = stage.join(item.replace('/', std::path::MAIN_SEPARATOR_STR));
        let mut file = std::fs::File::open(&file).map_err(|e| failed(archive, e))?;
        io::copy(&mut file, out).map_err(|e| failed(archive, e))?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// A listed time as a moment, by `local_to_utc`.
pub fn modified(
    listed: &Listed,
    local_to_utc: &super::browse::LocalToUtc<'_>,
) -> Option<SystemTime> {
    local_to_utc(listed.modified?)
}

/// Both listings read (tests).
#[cfg(test)]
fn parse_both(seven: &str, unrar: &str) -> (Vec<Listed>, Vec<Listed>) {
    (parse_7z(seven), parse_unrar(unrar))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 7-Zip where it is on this computer (fort's Linux build is the same program).
    fn seven_zip() -> Option<Tool> {
        if cfg!(windows) {
            return installed().cloned();
        }
        let exe = PathBuf::from("/usr/bin/7z");
        exe.is_file().then_some(Tool::SevenZip(exe))
    }

    fn fixture(name: &str) -> PathBuf {
        [
            env!("CARGO_MANIFEST_DIR"),
            "src",
            "archive",
            "tests",
            "fixtures",
            name,
        ]
        .iter()
        .collect()
    }

    /// The protected fixtures (made by 7-Zip, password "secret") through a real 7-Zip: names
    /// listed, the password on its input, a wrong one and a missing one told apart.
    #[test]
    fn a_real_seven_zip_reads_protected_archives() {
        let Some(tool) = seven_zip() else {
            return;
        };
        let body = b"Arke reads this back unchanged. ".repeat(500);
        let zip = fixture("aes.zip");
        let listed = list(&tool, &zip, None).unwrap();
        assert!(
            listed.iter().any(|i| i.path == "a.txt" && i.encrypted),
            "{listed:?}"
        );
        let mut out = Vec::new();
        stream(&tool, &zip, "a.txt", Some("secret"), &mut out).unwrap();
        assert_eq!(out, body);
        let wrong = stream(&tool, &zip, "a.txt", Some("wrong"), &mut io::sink());
        assert!(
            matches!(wrong, Err(ArchiveError::WrongPassword)),
            "{wrong:?}"
        );
        let none = stream(&tool, &zip, "a.txt", None, &mut io::sink());
        assert!(matches!(none, Err(ArchiveError::Encrypted)), "{none:?}");
        // Names hidden: listing needs the password.
        let seven = fixture("aes.7z");
        let hidden = list(&tool, &seven, None);
        assert!(matches!(hidden, Err(ArchiveError::Encrypted)), "{hidden:?}");
        let listed = list(&tool, &seven, Some("secret")).unwrap();
        assert!(listed.iter().any(|i| i.path == "a.txt"), "{listed:?}");
    }

    /// A password goes to UnRAR on its input when it is plain ASCII, as UnRAR reads it there
    /// (in the ANSI code page); another only as an argument.
    #[test]
    fn unrar_reads_plain_passwords_on_its_input() {
        assert!(unrar_reads("Secret-2025!"));
        assert!(!unrar_reads("пароль"));
        assert!(!unrar_reads("two\nlines"));
        assert!(!unrar_reads(""));
    }

    /// UnRAR's listing is read in the encoding its version wrote it in, no switch asked.
    #[test]
    fn unrar_listings_are_read_in_utf16_or_utf8() {
        let text = "        Name: Отчёт\\b.txt\n        Type: File\n";
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let marked: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(utf16.iter().copied())
            .collect();
        for bytes in [utf16.as_slice(), marked.as_slice(), text.as_bytes()] {
            let read = parse_unrar(&unrar_text(bytes));
            assert_eq!(read.len(), 1);
            assert_eq!(read[0].path, "Отчёт\\b.txt");
        }
    }

    #[test]
    fn listings_are_read() {
        let seven = "Path = Документы\nFolder = +\nSize = 0\nModified = 2024-05-06 07:08:09.1234567\n\nPath = Документы\\a.txt\nFolder = -\nSize = 12\nModified = 2024-05-06 07:08:10\nEncrypted = +\n\n";
        let unrar = "Archive: x.rar\n\n        Name: docs\n        Type: Directory\n       mtime: 2024-05-06 07:08:09,000000000\n\n        Name: docs\\b.txt\n        Type: File\n        Size: 34\n       mtime: 2024-05-06 07:08:11,000\n       Flags: encrypted\n";
        let (s, u) = parse_both(seven, unrar);
        assert_eq!(s.len(), 2);
        assert!(s[0].is_dir && !s[1].is_dir);
        assert_eq!((s[1].size, s[1].encrypted), (12, true));
        assert_eq!(s[1].modified, Some([2024, 5, 6, 7, 8, 10]));
        assert_eq!(u.len(), 2);
        assert!(u[0].is_dir);
        assert_eq!(
            (u[1].path.as_str(), u[1].size, u[1].encrypted),
            (r"docs\b.txt", 34, true)
        );
        assert_eq!(u[1].modified, Some([2024, 5, 6, 7, 8, 11]));
    }
}
