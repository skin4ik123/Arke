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
