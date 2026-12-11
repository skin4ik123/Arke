//! The programs pinned to Windows' taskbar, for Arke's to show in the same order: the shortcuts in
//! `User Pinned\TaskBar`, ordered as the taskbar keeps them (its `Taskband\Favorites` record).

use std::path::{Path, PathBuf};

use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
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
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return Vec::new();
    };
    let [folder, _] = crate::windows::app_id::pin_folders(Path::new(&appdata));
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
    let appdata = std::env::var_os("APPDATA")?;
    let [folder, _] = crate::windows::app_id::pin_folders(Path::new(&appdata));
    std::fs::metadata(folder).ok()?.modified().ok()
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

fn name_of(link: &Path) -> String {
    link.file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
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
