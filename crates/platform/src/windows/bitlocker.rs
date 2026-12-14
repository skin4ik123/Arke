//! Drives BitLocker keeps locked: a BitLocker To Go flash drive, a second disk. They are told
//! by the shell's own `System.Volume.BitLockerProtection`, as File Explorer tells them to draw
//! their lock (6: BitLocker on and the drive locked), and unlocked by the drive's own
//! `unlock-bde` command, as File Explorer's "Unlock Drive...": Windows' window for the password
//! or the recovery key (`bdeunlock.exe`), so the key never passes through Prostor.

use std::path::Path;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    IShellItem2, SEE_MASK_FLAG_NO_UI, SHCreateItemFromParsingName, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

/// `System.Volume.BitLockerProtection` of a drive BitLocker keeps locked.
const LOCKED: i32 = 6;

/// Whether the drive at `root` (`E:\`) is locked by BitLocker. Asks the shell, which reads the
/// volume's state without touching its files: a background thread's work.
pub fn drive_locked(root: &Path) -> bool {
    let Ok(_com) = super::fileops::Com::init() else {
        return false;
    };
    let mut key = PROPERTYKEY::default();
    // SAFETY: COM is initialized on this thread; the name is a NUL-terminated literal and the
    // key a valid out pointer.
    let named =
        unsafe { PSGetPropertyKeyFromName(w!("System.Volume.BitLockerProtection"), &raw mut key) };
    if named.is_err() {
        return false;
    }
    let wide = arke_core::wide(root.as_os_str());
    // SAFETY: as above; `wide` is NUL-terminated and outlives the call.
    let Ok(item) =
        (unsafe { SHCreateItemFromParsingName::<_, _, IShellItem2>(PCWSTR(wide.as_ptr()), None) })
    else {
        return false;
    };
    // SAFETY: a call on the item got above; the key outlives it.
    let state = unsafe { item.GetInt32(std::ptr::from_ref(&key)) }
        // SAFETY: as above.
        .or_else(|_| unsafe { item.GetUInt32(std::ptr::from_ref(&key)) }.map(u32::cast_signed));
    state.is_ok_and(|state| state == LOCKED)
}

/// Opens Windows' own window to unlock the drive at `root` (the password, a smart card or the
/// recovery key), as File Explorer's "Unlock Drive..." does: the program that runs
/// (`bdeunlock.exe`, from System32), else the drive's `unlock-bde` verb. Returns once it is
/// started; the drive is open when [`drive_locked`] says so no longer.
pub fn unlock(root: &Path) -> std::io::Result<()> {
    // The verb alone opened nothing on a PC with a locked stick (14.12.2026): its program, as
    // `HKCR\Drive\shell\unlock-bde\command` names it, is started first.
    if let Some(program) = super::desk::apps::system_folder()
        .map(|dir| dir.join("bdeunlock.exe"))
        .filter(|program| program.is_file())
    {
        match std::process::Command::new(&program).arg(root).spawn() {
            Ok(_) => {
                log::info!("unlock {}: Windows' window started", root.display());
                return Ok(());
            }
            Err(e) => log::warn!(
                "unlock {}: {} not started: {e}",
                root.display(),
                program.display()
            ),
        }
    }
    log::info!("unlock {}: the drive's unlock-bde verb", root.display());
    let Ok(_com) = super::fileops::Com::init() else {
        return Err(std::io::Error::other("COM"));
    };
    let verb = arke_core::wide("unlock-bde");
    let file = arke_core::wide(root.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is filled for this call and the strings it points to outlive it.
    unsafe { ShellExecuteExW(&raw mut info) }.map_err(std::io::Error::other)
}

/// The verb File Explorer's "Unlock Drive..." runs (`HKEY_CLASSES_ROOT\Drive\shell\unlock-bde`),
/// for callers that hand it to the shell; [`unlock`] starts its program instead.
pub const UNLOCK_VERB: &str = "unlock-bde";

/// Arke's name for [`drive_locked`].
pub fn is_locked(root: &Path) -> bool {
    drive_locked(root)
}
