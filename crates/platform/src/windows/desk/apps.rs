//! What Arke's launcher finds besides files: every program Start lists (the Applications folder,
//! `shell:AppsFolder`, where Windows keeps the programs installed for the user and the computer,
//! Store apps among them), and every task of the Control Panel ("All Tasks": "Change the mouse
//! settings", "Add a printer"...), each under the name Windows shows in its own language.

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
    SHCreateItemFromParsingName, SHGetKnownFolderItem, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::w;

use crate::windows::fileops::Com;

/// A program of Start's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartApp {
    /// The name Start shows.
    pub name: String,
    /// Its id in the Applications folder: an AppUserModelID, or a known folder and path for a
    /// program without one.
    pub id: String,
}

impl StartApp {
    /// What opens it (`platform::desk::open`), and gives its icon.
    pub fn target(&self) -> String {
        format!("shell:AppsFolder\\{}", self.id)
    }
}

/// The programs Start lists now. Background thread: the shell reads the Start menu's shortcuts
/// and the installed apps.
pub fn start_apps() -> Vec<StartApp> {
    let Ok(_com) = Com::init() else {
        return Vec::new();
    };
    // SAFETY: COM is initialized on this thread; the folder id is Windows' own constant.
    let Ok(folder) = (unsafe {
        SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
    }) else {
        return Vec::new();
    };
    let mut apps: Vec<StartApp> = items_of(&folder)
        .into_iter()
        .filter_map(|item| {
            let name = name_of(&item, SIGDN_NORMALDISPLAY)?;
            let id = name_of(&item, SIGDN_PARENTRELATIVEPARSING)?;
            (!name.is_empty() && !id.is_empty()).then_some(StartApp { name, id })
        })
        .collect();
    apps.sort_by_cached_key(|app| app.name.to_lowercase());
    apps
}

/// A task of the Control Panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlTask {
    /// Its name in Windows' language.
    pub name: String,
    /// What opens it (`platform::desk::open`), and gives its icon.
    pub target: String,
}

/// Every task of the Control Panel ("All Tasks"). Background thread.
pub fn control_tasks() -> Vec<ControlTask> {
    let Ok(_com) = Com::init() else {
        return Vec::new();
    };
    // SAFETY: COM is initialized on this thread; the name is a static string.
    let Ok(folder) = (unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItem>(
            w!("shell:::{ED7BA470-8E54-465E-825C-99712043E01C}"),
            None,
        )
    }) else {
        return Vec::new();
    };
    let mut tasks: Vec<ControlTask> = items_of(&folder)
        .into_iter()
        .filter_map(|item| {
            let name = name_of(&item, SIGDN_NORMALDISPLAY)?;
            let target = name_of(&item, SIGDN_DESKTOPABSOLUTEPARSING)?;
            (!name.is_empty() && !target.is_empty()).then_some(ControlTask { name, target })
        })
        .collect();
    tasks.sort_by_cached_key(|task| task.name.to_lowercase());
    tasks.dedup_by(|a, b| a.name == b.name);
    tasks
}

/// The items of `folder`.
fn items_of(folder: &IShellItem) -> Vec<IShellItem> {
    // SAFETY: a COM call on the folder the caller got.
    let Ok(items) = (unsafe { folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) })
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    loop {
        let mut slot = [None];
        let mut fetched = 0u32;
        // SAFETY: a COM call on the enumerator; `slot` has room for the one item asked for.
        let next = unsafe { items.Next(&mut slot, Some(&raw mut fetched)) };
        if next.is_err() || fetched == 0 {
            break;
        }
        match slot[0].take() {
            Some(item) => found.push(item),
            None => break,
        }
    }
    found
}

/// One of `item`'s names.
fn name_of(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: a COM call on an item the enumerator gave.
    let name = unsafe { item.GetDisplayName(kind) }.ok()?;
    // SAFETY: a NUL-terminated string the call allocated.
    let text = unsafe { name.to_string() }.ok();
    // SAFETY: allocated with CoTaskMemAlloc for this caller; copied above, not used after.
    unsafe { CoTaskMemFree(Some(name.0.cast_const().cast())) };
    text
}

/// A document opened lately, as Windows keeps them (the Recent folder's shortcuts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentDocument {
    /// The file.
    pub path: std::path::PathBuf,
    /// When it was opened last.
    pub opened: std::time::SystemTime,
}

/// The documents opened lately, the last first, at most `limit`: files that are still there
/// (folders and shortcuts to nothing are left out). Background thread: reads the Recent folder's
/// shortcuts, and checks each file.
pub fn recent_documents(limit: usize) -> Vec<RecentDocument> {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return Vec::new();
    };
    let folder = std::path::Path::new(&appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Recent");
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut links: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    links.sort_by_key(|(opened, _)| std::cmp::Reverse(*opened));
    let Ok(_com) = Com::init() else {
        return Vec::new();
    };
    let network = crate::windows::network_drive_roots();
    let mut found = Vec::new();
    for (opened, link) in links {
        if found.len() >= limit {
            break;
        }
        let Some(path) = crate::windows::desk::pins::link_target(&link) else {
            continue;
        };
        // A document: a file that is still there. One on the network isn't looked at: a share
        // that is gone would hold the launcher up for half a minute (and be asked who we are);
        // listed when it looks like a file, it says so itself when it is opened.
        let on_network = {
            let text = path.to_string_lossy();
            (text.starts_with(r"\\") && !text.starts_with(r"\\?\") && !text.starts_with(r"\\.\"))
                || path.components().next().is_some_and(|first| {
                    let root = std::path::PathBuf::from(format!(
                        "{}\\",
                        first.as_os_str().to_string_lossy()
                    ));
                    network.contains(&root)
                })
        };
        let document = if on_network {
            path.extension().is_some()
        } else {
            std::fs::metadata(&path).is_ok_and(|m| m.is_file())
        };
        if document {
            found.push(RecentDocument { path, opened });
        }
    }
    found
}

/// What the launcher's power commands do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    /// Shut the computer down.
    ShutDown,
    /// Restart it.
    Restart,
    /// Sleep.
    Sleep,
    /// Lock it (back to the sign-in screen, everything kept running).
    Lock,
    /// The sign-in screen to choose another account, this one kept running (Start's "Switch
    /// user").
    SwitchUser,
    /// Sign out of the account.
    SignOut,
}

/// Does `power`. Whether Windows took it.
pub fn power(power: Power) -> bool {
    use std::os::windows::process::CommandExt as _;
    use windows::Win32::System::Power::SetSuspendState;
    /// No console window flashing up for Windows' shutdown tool.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    use windows::Win32::System::Shutdown::LockWorkStation;
    match power {
        // SAFETY: plain Win32 calls.
        Power::Lock => unsafe { LockWorkStation() }.is_ok(),
        // Leaves this session for the sign-in screen, as Start's "Switch user" does.
        // SAFETY: plain Win32 call on this session.
        Power::SwitchUser => unsafe {
            windows::Win32::System::RemoteDesktop::WTSDisconnectSession(
                Some(windows::Win32::System::RemoteDesktop::WTS_CURRENT_SERVER_HANDLE),
                windows::Win32::System::RemoteDesktop::WTS_CURRENT_SESSION,
                false,
            )
        }
        .is_ok(),
        // Sleep, not hibernate, waking events allowed.
        // SAFETY: as above.
        Power::Sleep => unsafe { SetSuspendState(false, false, false) },
        // Windows' own tool: it asks programs to close and holds the right to shut down.
        Power::ShutDown | Power::Restart | Power::SignOut => {
            let flag = match power {
                Power::ShutDown => "/s",
                Power::Restart => "/r",
                _ => "/l",
            };
            let Some(system) = system_folder() else {
                return false;
            };
            let mut command = std::process::Command::new(system.join("shutdown.exe"));
            command.arg(flag).creation_flags(CREATE_NO_WINDOW);
            if power != Power::SignOut {
                command.args(["/t", "0"]);
            }
            command.spawn().is_ok()
        }
    }
}

/// Windows' System32 folder, from Windows itself (not from the environment, which a program
/// that started this one could have set).
pub(crate) fn system_folder() -> Option<std::path::PathBuf> {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = [0u16; 260];
    // SAFETY: `buffer` is writable for its length; the length written comes back.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    (len > 0 && len < buffer.len())
        .then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

/// Empties the Recycle Bin of every drive, with Windows' progress but not its question (the
/// launcher asked). Whether Windows did it. Background thread.
pub fn empty_recycle_bin() -> bool {
    use windows::Win32::UI::Shell::{SHERB_NOCONFIRMATION, SHERB_NOSOUND, SHEmptyRecycleBinW};
    // The shell's bins are COM objects behind this call.
    let Ok(_com) = Com::init() else {
        return false;
    };
    // SAFETY: plain shell call: every drive's bin, no owner window.
    unsafe {
        SHEmptyRecycleBinW(
            None,
            windows::core::PCWSTR::null(),
            SHERB_NOCONFIRMATION | SHERB_NOSOUND,
        )
    }
    .is_ok()
}

/// Whether the Recycle Bin holds anything, as its icon on Windows' own desktop shows: Explorer
/// sets the bin's current icon (`DefaultIcon`'s default) to its full or its empty one, so this
/// reads the registry and counts nothing (counting reads every item: seconds on a big bin).
pub fn recycle_bin_looks_full() -> bool {
    const ICON: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\DefaultIcon";
    let read = |value: &str| {
        crate::windows::read_reg_string(
            windows::Win32::System::Registry::HKEY_CURRENT_USER,
            ICON,
            value,
        )
    };
    match (read(""), read("Full")) {
        (Some(now), Some(full)) => now.eq_ignore_ascii_case(&full),
        _ => false,
    }
}

/// Bytes and items in every drive's Recycle Bin, as Windows counts them. Windows reads each item
/// for it: seconds on a big bin. Background thread.
pub fn recycle_bin_holds() -> Option<(u64, u64)> {
    use windows::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    let Ok(_com) = Com::init() else {
        return None;
    };
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: no root (every drive); info is a properly sized out struct.
    unsafe { SHQueryRecycleBinW(windows::core::PCWSTR::null(), &raw mut info) }.ok()?;
    Some((
        u64::try_from(info.i64Size).ok()?,
        u64::try_from(info.i64NumItems).ok()?,
    ))
}

/// Empties the Recycle Bin of every drive as Windows' desktop does it: Windows asks first, over
/// `owner`, and shows its progress. Whether it was emptied. Background thread.
pub fn empty_recycle_bin_asking(owner: Option<crate::types::WindowRef>) -> bool {
    use windows::Win32::UI::Shell::SHEmptyRecycleBinW;
    let Ok(_com) = Com::init() else {
        return false;
    };
    let owner = owner.map(|w| windows::Win32::Foundation::HWND(w.raw() as *mut _));
    // SAFETY: plain shell call: every drive's bin, the owner window ours (or none).
    unsafe { SHEmptyRecycleBinW(owner, windows::core::PCWSTR::null(), 0) }.is_ok()
}

/// Starts Windows' `program` by its file name (found where Windows finds programs: System32,
/// App Paths) with `arguments`. Whether it started.
pub fn run_program(program: &str, arguments: &str) -> bool {
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(_com) = Com::init() else {
        return false;
    };
    let file = arke_core::wide(program);
    let parameters = arke_core::wide(arguments);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_NOASYNC,
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(parameters.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to outlive the call.
    unsafe { ShellExecuteExW(&raw mut info) }.is_ok()
}
