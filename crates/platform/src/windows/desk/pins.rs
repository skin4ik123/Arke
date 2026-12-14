//! The programs pinned to Windows' taskbar, for Arke's to show in the same order: the shortcuts in
//! `User Pinned\TaskBar`, ordered as the taskbar keeps them (its `Taskband\Favorites` record).
//! Pinning from Arke's taskbar adds a shortcut there, and unpinning takes one away.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SHParseDisplayName, ShellLink};
use windows::core::{Interface as _, PCWSTR, w};

use crate::windows::fileops::Com;

/// A program pinned to the taskbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    /// Its shortcut (opened to start it).
    pub link: PathBuf,
    /// Its name: the shortcut's, as Windows shows it.
    pub name: String,
    /// The program the shortcut starts, if it starts a file.
    pub target: Option<PathBuf>,
    /// The AppUserModelID the shortcut carries, if any (a window of the app has the same).
    pub model_id: Option<String>,
}

/// The pinned programs, in the taskbar's order. Background thread (reads shortcuts).
pub fn pins() -> Vec<Pin> {
    let Some(folder) = pins_folder() else {
        return Vec::new();
    };
    let links = crate::windows::app_id::shortcuts_in(&folder, false);
    let record = favorites().unwrap_or_default();
    let Ok(_com) = Com::init() else {
        return Vec::new();
    };
    in_order(links, &record)
        .into_iter()
        .map(|link| {
            read_pin(&link).unwrap_or_else(|| Pin {
                name: name_of(&link),
                link,
                target: None,
                model_id: None,
            })
        })
        .collect()
}

/// When the pins' folder last changed (a pin added or taken away), to tell when to read them
/// again; `None` when there is no such folder.
pub fn pins_stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(pins_folder()?).ok()?.modified().ok()
}

/// `links` in the order their names come in the taskbar's record (each pin's entry holds its
/// shortcut's name); any it doesn't name go last, by name.
fn in_order(mut links: Vec<PathBuf>, record: &[u8]) -> Vec<PathBuf> {
    links.sort_by_cached_key(|link| {
        let name = link.file_name().map(|n| n.to_string_lossy().into_owned());
        let at = name
            .and_then(|n| find_utf16(record, &n))
            .unwrap_or(usize::MAX);
        (at, link.clone())
    });
    links
}

/// Where `text` first comes in `bytes` as UTF-16 (little-endian), ignoring case.
fn find_utf16(bytes: &[u8], text: &str) -> Option<usize> {
    let wanted: Vec<u16> = text.to_lowercase().encode_utf16().collect();
    if wanted.is_empty() {
        return None;
    }
    let width = wanted.len() * 2;
    (0..bytes.len().saturating_sub(width - 1)).find(|&at| {
        let units = bytes[at..at + width]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair));
        String::from_utf16_lossy(&units.collect::<Vec<_>>())
            .to_lowercase()
            .encode_utf16()
            .eq(wanted.iter().copied())
    })
}

/// The taskbar's record of its pins (`HKCU\…\Explorer\Taskband`, `Favorites`).
fn favorites() -> Option<Vec<u8>> {
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband");
    let value = w!("Favorites");
    let mut size = 0u32;
    // SAFETY: asks only for the value's size; nothing is written to the registry.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&raw mut size),
        )
    };
    if code.0 != 0 || size == 0 {
        return None;
    }
    let mut bytes = vec![0u8; size as usize];
    // SAFETY: `bytes` is writable for `size` bytes.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_BINARY,
            None,
            Some(bytes.as_mut_ptr().cast()),
            Some(&raw mut size),
        )
    };
    if code.0 != 0 {
        return None;
    }
    bytes.truncate(size as usize);
    Some(bytes)
}

/// Pins an app to the taskbar, as Windows does: its Start menu shortcut (the one that starts
/// `program` or carries `model_id`) is copied to `User Pinned\TaskBar`. An app with none gets a
/// shortcut of its own named `name`: to `program`, carrying `model_id` so the app's windows group
/// under it, or, for a Store app (a `model_id` with `!`, or no program), to the app itself. The
/// new shortcut, or why there is none. Windows' own taskbar keeps a record of what it shows, so a
/// pin made here shows on Arke's. Background thread.
pub fn pin(name: &str, program: Option<&Path>, model_id: Option<&str>) -> Result<PathBuf, String> {
    let folder = pins_folder().ok_or("APPDATA isn't set")?;
    let start_menus: Vec<PathBuf> = ["APPDATA", "ProgramData"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| {
            Path::new(&dir)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
        .collect();
    let _com = Com::init().map_err(|err| err.to_string())?;
    pin_in(&folder, &start_menus, name, program, model_id)
}

/// [`pin`] into `folder`, with the Start menu's shortcuts in `start_menus` (the user's first).
/// COM is initialized on this thread.
fn pin_in(
    folder: &Path,
    start_menus: &[PathBuf],
    name: &str,
    program: Option<&Path>,
    model_id: Option<&str>,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(folder).map_err(|err| err.to_string())?;
    let store_app = model_id.is_some_and(|id| id.contains('!')) || program.is_none();
    let found = (!store_app)
        .then(|| {
            start_menus
                .iter()
                .flat_map(|menu| crate::windows::app_id::shortcuts_in(menu, true))
                .find(|link| read_pin(link).is_some_and(|pin| starts_app(&pin, program, model_id)))
        })
        .flatten();
    if let Some(found) = found {
        let to = free_name(folder, &name_of(&found));
        std::fs::copy(&found, &to).map_err(|err| err.to_string())?;
        return Ok(to);
    }
    let to = free_name(folder, &file_safe(name));
    write_link(&to, if store_app { None } else { program }, model_id)
        .map_err(|err| err.to_string())?;
    Ok(to)
}

/// Whether `path` can be pinned by dropping it on the taskbar: a shortcut or a program.
pub fn pinnable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("exe"))
}

/// Pins a shortcut or a program dropped on the taskbar, as Windows' own taskbar does: a shortcut is
/// copied into `User Pinned\TaskBar`, a program gets a shortcut of its own there. The new pin, or
/// why there is none. Background thread.
pub fn pin_file(path: &Path) -> Result<PathBuf, String> {
    if !pinnable(path) {
        return Err(format!(
            "{} is neither a shortcut nor a program",
            path.display()
        ));
    }
    let folder = pins_folder().ok_or("APPDATA isn't set")?;
    std::fs::create_dir_all(&folder).map_err(|err| err.to_string())?;
    let to = free_name(&folder, &name_of(path));
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
    {
        std::fs::copy(path, &to).map_err(|err| err.to_string())?;
    } else {
        let _com = Com::init().map_err(|err| err.to_string())?;
        write_link(&to, Some(path), None).map_err(|err| err.to_string())?;
    }
    Ok(to)
}

/// Takes the pin `link` away: deletes its shortcut, which must be one in `User Pinned\TaskBar`.
pub fn unpin(link: &Path) -> Result<(), String> {
    unpin_in(&pins_folder().ok_or("APPDATA isn't set")?, link)
}

/// [`unpin`] for the pins in `folder`.
fn unpin_in(folder: &Path, link: &Path) -> Result<(), String> {
    if link.parent() != Some(folder)
        || !link
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
    {
        return Err(format!("{} isn't a pin", link.display()));
    }
    std::fs::remove_file(link).map_err(|err| err.to_string())
}

/// `User Pinned\TaskBar`, where the taskbar's pins are.
fn pins_folder() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let [folder, _] = crate::windows::app_id::pin_folders(Path::new(&appdata));
    Some(folder)
}

/// Whether the shortcut `pin` starts the app: the same AppUserModelID where both have one, else
/// the same program (as the taskbar groups windows under pins).
fn starts_app(pin: &Pin, program: Option<&Path>, model_id: Option<&str>) -> bool {
    match (pin.model_id.as_deref(), model_id) {
        (Some(pin_id), Some(id)) => pin_id.eq_ignore_ascii_case(id),
        _ => matches!((&pin.target, program), (Some(target), Some(program))
            if arke_core::path::same(target, program)),
    }
}

/// `name` as a shortcut's file name: characters a file name can't have become `_`.
fn file_safe(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim().trim_end_matches('.').trim();
    if name.is_empty() {
        "Program".to_owned()
    } else {
        name.to_owned()
    }
}

/// `folder\name.lnk`, or `name (2).lnk`… when that is taken.
fn free_name(folder: &Path, name: &str) -> PathBuf {
    let mut at = folder.join(format!("{name}.lnk"));
    let mut n = 2;
    while at.exists() {
        at = folder.join(format!("{name} ({n}).lnk"));
        n += 1;
    }
    at
}

/// Writes the shortcut `to`: starting `program`, or else the Store app `model_id`; carrying
/// `model_id` when there is one. COM is initialized on this thread.
fn write_link(
    to: &Path,
    program: Option<&Path>,
    model_id: Option<&str>,
) -> windows::core::Result<()> {
    use windows::Win32::Foundation::E_INVALIDARG;
    // SAFETY: COM is initialized (the caller's word); ShellLink is Windows' own component.
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    match (program, model_id) {
        (Some(program), _) => {
            let program = arke_core::wide(program.as_os_str());
            // SAFETY: a COM call on the link; `program` is NUL-terminated and outlives it.
            unsafe { link.SetPath(PCWSTR(program.as_ptr())) }?;
        }
        (None, Some(id)) if crate::windows::desk::tasks::is_model_id(id) => {
            let name = windows::core::HSTRING::from(format!("shell:AppsFolder\\{id}"));
            let mut list = std::ptr::null_mut();
            // SAFETY: `name` is NUL-terminated; `list` is a valid out pointer.
            unsafe { SHParseDisplayName(&name, None, &raw mut list, 0, None) }?;
            // SAFETY: a COM call on the link; `list` is the ID list just parsed.
            let set = unsafe { link.SetIDList(list) };
            // SAFETY: the list was allocated for this function and isn't used after this.
            unsafe { CoTaskMemFree(Some(list.cast_const().cast())) };
            set?;
        }
        _ => return Err(E_INVALIDARG.into()),
    }
    if let Some(id) = model_id {
        crate::windows::app_id::set_for_link(&link, id)?;
    }
    let file: IPersistFile = link.cast()?;
    let path = arke_core::wide(to.as_os_str());
    // SAFETY: a COM call on the link; `path` is NUL-terminated and outlives it.
    unsafe { file.Save(PCWSTR(path.as_ptr()), true) }
}

fn name_of(link: &Path) -> String {
    link.file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

/// Whether the shortcut `link` starts a folder and shows the folder's own icon (it names none of
/// its own): on Windows 10 that is the older folder, which Prostor's desktop draws in Windows
/// 11's look with the shortcut's arrow. Background thread.
pub fn plain_folder_shortcut(link: &Path) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    // SAFETY: COM is initialized above; ShellLink is Windows' own component.
    let Ok(shell_link) =
        (unsafe { CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) })
    else {
        return false;
    };
    let Ok(file) = shell_link.cast::<IPersistFile>() else {
        return false;
    };
    let path = arke_core::wide(link.as_os_str());
    // SAFETY: a COM call on the link; `path` is NUL-terminated and outlives it.
    if unsafe { file.Load(PCWSTR(path.as_ptr()), STGM_READ) }.is_err() {
        return false;
    }
    let mut icon = [0u16; 260];
    let mut index = 0i32;
    // SAFETY: a COM call on the loaded link; the buffer and index outlive it.
    let named =
        unsafe { shell_link.GetIconLocation(&mut icon, &raw mut index) }.is_ok() && icon[0] != 0;
    // What the shortcut keeps of its target, never the target itself: one on a share out of
    // reach, or on a drive gone, would hold the desktop's every read for half a minute (0.1.42
    // asked, and the desktop showed a deleted shortcut gone that late). One that kept nothing
    // keeps Windows' icon.
    !named
        && link_target_attributes(link)
            .is_some_and(|attributes| attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0)
}

/// The attributes a shortcut file keeps of its target, as it was when the shortcut was made
/// ([MS-SHLLINK] 2.1: `FileAttributes`, after the header's size, class id and flags). `None`
/// when `link` is not a shortcut file.
fn link_target_attributes(link: &Path) -> Option<u32> {
    use std::io::Read;
    const HEADER_SIZE: u32 = 0x4C;
    let mut head = [0u8; 0x1C];
    std::fs::File::open(link).ok()?.read_exact(&mut head).ok()?;
    let size = u32::from_le_bytes(head[0..4].try_into().ok()?);
    (size == HEADER_SIZE)
        .then(|| u32::from_le_bytes([head[0x18], head[0x19], head[0x1A], head[0x1B]]))
}

/// The file or folder the shortcut `link` starts, if it starts one. Background thread.
pub fn shortcut_target(link: &Path) -> Option<PathBuf> {
    let _com = Com::init().ok()?;
    link_target(link)
}

/// The file the shortcut `link` starts, if it starts one. COM is initialized on this thread.
pub(crate) fn link_target(link: &Path) -> Option<PathBuf> {
    // SAFETY: COM is initialized (the caller's word); ShellLink is Windows' own component.
    let shell_link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let file: IPersistFile = shell_link.cast().ok()?;
    let path = arke_core::wide(link.as_os_str());
    // SAFETY: a COM call on the link; `path` is NUL-terminated and outlives it.
    unsafe { file.Load(PCWSTR(path.as_ptr()), STGM_READ) }.ok()?;
    crate::windows::app_id::target_of(&shell_link)
}

/// The pin `link` is: its target and model id. COM is initialized on this thread.
fn read_pin(link: &Path) -> Option<Pin> {
    // SAFETY: COM is initialized (the caller's word); ShellLink is Windows' own component.
    let shell_link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let file: IPersistFile = shell_link.cast().ok()?;
    let path = arke_core::wide(link.as_os_str());
    // SAFETY: a COM call on the link; `path` is NUL-terminated and outlives it.
    unsafe { file.Load(PCWSTR(path.as_ptr()), STGM_READ) }.ok()?;
    let model_id = shell_link.cast::<IPropertyStore>().ok().and_then(|store| {
        // SAFETY: a COM call on the link's property store.
        let value = unsafe { store.GetValue(&PKEY_AppUserModel_ID) }.ok()?;
        let id = value.to_string();
        (!id.is_empty()).then_some(id)
    });
    Some(Pin {
        name: name_of(link),
        link: link.to_path_buf(),
        target: crate::windows::app_id::target_of(&shell_link),
        model_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder under %TEMP% for one test; only it is ever touched.
    fn scratch(tag: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("arke-test-pin-{tag}-"))
            .tempdir()
            .unwrap()
    }

    fn notepad() -> PathBuf {
        PathBuf::from(std::env::var_os("WINDIR").unwrap())
            .join("System32")
            .join("notepad.exe")
    }

    #[test]
    fn pinning_copies_the_apps_start_menu_shortcut() {
        let root = scratch("copy");
        let pins = root.path().join("TaskBar");
        let menu = root.path().join("Programs");
        std::fs::create_dir_all(menu.join("Accessories")).unwrap();
        let _com = Com::init().unwrap();
        let program = notepad();
        write_link(
            &menu.join("Accessories").join("My Notes.lnk"),
            Some(&program),
            None,
        )
        .unwrap();
        write_link(
            &menu.join("Other.lnk"),
            Some(&notepad().with_file_name("cmd.exe")),
            None,
        )
        .unwrap();
        let pinned = pin_in(&pins, &[menu], "notepad", Some(&program), None).unwrap();
        assert_eq!(pinned, pins.join("My Notes.lnk"));
        let read = read_pin(&pinned).unwrap();
        assert!(arke_core::path::same(
            read.target.as_deref().unwrap(),
            &program
        ));
        // Pinned again: a name of its own, not the first one overwritten.
        let again = pin_in(&pins, &[], "My Notes", Some(&program), None).unwrap();
        assert_eq!(again, pins.join("My Notes (2).lnk"));
    }

    #[test]
    fn an_app_without_a_start_menu_shortcut_gets_one_with_its_id() {
        let root = scratch("write");
        let pins = root.path().join("TaskBar");
        let _com = Com::init().unwrap();
        let program = notepad();
        let pinned = pin_in(
            &pins,
            &[],
            "Notes: daily",
            Some(&program),
            Some("Test.Notes"),
        )
        .unwrap();
        assert_eq!(pinned, pins.join("Notes_ daily.lnk"));
        let read = read_pin(&pinned).unwrap();
        assert!(arke_core::path::same(
            read.target.as_deref().unwrap(),
            &program
        ));
        assert_eq!(read.model_id.as_deref(), Some("Test.Notes"));
        unpin_in(&pins, &pinned).unwrap();
        assert!(!pinned.exists());
    }

    #[test]
    fn only_a_pins_shortcut_is_unpinned() {
        let root = scratch("unpin");
        let pins = root.path().join("TaskBar");
        std::fs::create_dir_all(&pins).unwrap();
        let elsewhere = root.path().join("Kept.lnk");
        let text = pins.join("notes.txt");
        std::fs::write(&elsewhere, b"").unwrap();
        std::fs::write(&text, b"").unwrap();
        assert!(unpin_in(&pins, &elsewhere).is_err());
        assert!(unpin_in(&pins, &text).is_err());
        assert!(elsewhere.exists() && text.exists());
    }

    #[test]
    fn a_pin_is_named_as_a_file_can_be() {
        assert_eq!(file_safe("Word"), "Word");
        assert_eq!(file_safe("a/b: c?"), "a_b_ c_");
        assert_eq!(file_safe("  name. "), "name");
        assert_eq!(file_safe("..."), "Program");
    }

    #[test]
    fn a_start_menu_shortcut_starts_the_app_by_id_or_program() {
        let pin = |target: Option<&str>, id: Option<&str>| Pin {
            link: PathBuf::from("x.lnk"),
            name: "x".into(),
            target: target.map(PathBuf::from),
            model_id: id.map(String::from),
        };
        let word = Path::new(r"C:\Office\WINWORD.EXE");
        assert!(starts_app(
            &pin(Some(r"C:\Office\winword.exe"), None),
            Some(word),
            None
        ));
        assert!(starts_app(
            &pin(None, Some("Office.Word")),
            None,
            Some("office.word")
        ));
        // Two ids that differ: other apps, whatever they start.
        assert!(!starts_app(
            &pin(Some(r"C:\Office\WINWORD.EXE"), Some("Other")),
            Some(word),
            Some("Office.Word")
        ));
        assert!(!starts_app(&pin(None, None), Some(word), None));
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn pins_follow_the_taskbars_record_and_the_rest_go_last_by_name() {
        let mut record = vec![0u8, 1, 2];
        record.extend(utf16("Microsoft Edge.lnk"));
        record.extend([9u8; 7]);
        record.extend(utf16("FILE EXPLORER.lnk"));
        let links = vec![
            PathBuf::from(r"C:\p\File Explorer.lnk"),
            PathBuf::from(r"C:\p\Zeta.lnk"),
            PathBuf::from(r"C:\p\Alpha.lnk"),
            PathBuf::from(r"C:\p\Microsoft Edge.lnk"),
        ];
        let names: Vec<String> = in_order(links, &record)
            .iter()
            .map(|p| name_of(p))
            .collect();
        assert_eq!(names, ["Microsoft Edge", "File Explorer", "Alpha", "Zeta"]);
    }

    #[test]
    fn a_name_is_found_at_an_odd_offset_too() {
        let mut record = vec![7u8];
        record.extend(utf16("Word.lnk"));
        assert_eq!(find_utf16(&record, "word.lnk"), Some(1));
        assert_eq!(find_utf16(&record, "Excel.lnk"), None);
        assert_eq!(find_utf16(&[], "a"), None);
    }
}
