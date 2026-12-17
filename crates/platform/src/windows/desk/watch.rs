//! What changes the desktop: its items (the user's and the public desktop's, and the shell's own
//! items), the wallpaper, the screens, and Explorer starting again (which makes a new desktop view
//! for Arke's desktop to lay itself into). A hidden top-level window on a thread of its own hears
//! them, as broadcasts reach only top-level windows, and passes them on. The taskbar hears
//! Windows' look and clock changing the same way.
//!
//! Explorer starting again is also looked for every few seconds ([`SHELL_CHECK_MS`]): the
//! shell's desktop view or its taskbar is another window than before. Its "TaskbarCreated"
//! broadcast doesn't always come (an Explorer started while Arke's notification area window,
//! of the same class as its taskbar, is there), and Arke's desktop, a child of the old view,
//! would stay gone.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_PublicDesktop, KF_FLAG_DEFAULT, SHCNE_ASSOCCHANGED,
    SHCNE_ATTRIBUTES, SHCNE_CREATE, SHCNE_DELETE, SHCNE_MKDIR, SHCNE_RENAMEFOLDER,
    SHCNE_RENAMEITEM, SHCNE_RMDIR, SHCNE_UPDATEDIR, SHCNE_UPDATEIMAGE, SHCNE_UPDATEITEM,
    SHCNRF_InterruptLevel, SHCNRF_ShellLevel, SHChangeNotifyEntry, SHChangeNotifyRegister,
    SHGetKnownFolderIDList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    RegisterWindowMessageW, SPI_SETDESKWALLPAPER, SPI_SETWORKAREA, SetTimer, WM_APP,
    WM_DISPLAYCHANGE, WM_DWMCOLORIZATIONCOLORCHANGED, WM_SETTINGCHANGE, WM_TIMECHANGE, WM_TIMER,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::w;

/// A change to the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeskChange {
    /// An item came, went, was renamed or changed (its icon too).
    Items,
    /// The wallpaper or how it is placed.
    Wallpaper,
    /// The screens: resolution, scale, a monitor added or taken away.
    Screens,
    /// Explorer started again: the desktop view is a new one.
    ShellRestarted,
    /// Windows' light or dark mode, or its accent color.
    Look,
    /// The time zone, the clock's time, or how the user has dates and times written.
    Clock,
}

/// The message the shell's change notices come as.
const WM_DESK_ITEMS: u32 = WM_APP + 41;

thread_local! {
    /// Where the window's procedure passes changes on to, and `TaskbarCreated`'s number.
    static SINK: Cell<Option<(flume::Sender<DeskChange>, u32)>> = const { Cell::new(None) };
    /// The shell's desktop view and taskbar windows at the last look (0: none).
    static SHELL: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

/// Starts watching; changes arrive on the returned channel.
pub fn watch() -> flume::Receiver<DeskChange> {
    let (tx, rx) = flume::unbounded();
    let wallpapers = tx.clone();
    let folders = tx.clone();
    crate::spawn_thread("desk-watch", move || {
        if let Err(err) = run(tx) {
            log::warn!("desktop: changes unheard: {err}");
        }
    });
    crate::spawn_thread("desk-wallpaper-watch", move || {
        watch_wallpaper_keys(&wallpapers);
    });
    crate::spawn_thread("desk-folders-watch", move || watch_folders(&folders));
    rx
}

/// How long the desktop folders stay still before their changes are told ([`watch_folders`]),
/// and the longest a stream of them (a long copy) goes untold.
const FOLDERS_PAUSE: std::time::Duration = std::time::Duration::from_millis(300);
const FOLDERS_MOST: std::time::Duration = std::time::Duration::from_secs(2);

/// Watches the desktop folders themselves (`ReadDirectoryChangesW`) and tells of their changes,
/// a burst at a time: the shell's notices come through Explorer, which on a slow PC passes them
/// on seconds late (in the test machine a file another program saved showed 15 s later). Ends
/// when the channel's receiver is gone.
fn watch_folders(changes: &flume::Sender<DeskChange>) {
    use arke_core::fs::Fs as _;
    let (heard, hear) = flume::unbounded::<()>();
    let mut watches = Vec::new();
    for folder in super::desktop_folders() {
        let heard = heard.clone();
        let on_event: arke_core::fs::WatchCallback = Box::new(move |_| {
            let _ = heard.send(());
        });
        match arke_core::RealFs.watch(&folder, on_event) {
            Ok(watch) => watches.push(watch),
            Err(err) => log::warn!("desktop: {} unwatched: {err}", folder.display()),
        }
    }
    drop(heard);
    while hear.recv().is_ok() {
        let first = std::time::Instant::now();
        while first.elapsed() < FOLDERS_MOST && hear.recv_timeout(FOLDERS_PAUSE).is_ok() {}
        if changes.send(DeskChange::Items).is_err() {
            break;
        }
    }
    drop(watches);
}

/// Where Windows keeps the desktop's picture (`WallPaper`, the picture it composed) and the
/// pictures used lately: written whichever way the picture is set. The shell's "Set as desktop
/// background" (Explorer's menu, File Explorer's or Prostor's) sends no `SPI_SETDESKWALLPAPER`
/// notice, and Prostor's desktop kept the old picture (Artur, 14.12).
const WALLPAPER_KEYS: [windows::core::PCWSTR; 2] = [
    w!(r"Control Panel\Desktop"),
    w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers"),
];

/// Waits on [`WALLPAPER_KEYS`] (a value set in them or under them) and tells of a wallpaper change
/// each time; the desktop reads the wallpaper again and draws it only when it differs. Nothing is
/// polled. Ends when the channel's receiver is gone.
fn watch_wallpaper_keys(changes: &flume::Sender<DeskChange>) {
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RegNotifyChangeKeyValue,
        RegOpenKeyExW,
    };
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};
    use windows::core::Owned;
    let mut watched: Vec<(Owned<HKEY>, Owned<HANDLE>)> = Vec::new();
    for name in WALLPAPER_KEYS {
        let mut key = HKEY::default();
        // SAFETY: a static name; `key` is a valid out pointer.
        let opened =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name, None, KEY_NOTIFY, &raw mut key) };
        if opened.is_err() {
            continue;
        }
        // SAFETY: RegOpenKeyExW just opened this key for us; Owned closes it once.
        let key = unsafe { Owned::new(key) };
        // SAFETY: an unnamed auto-reset event, no security attributes.
        let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
            continue;
        };
        // SAFETY: CreateEventW made this handle for us; Owned closes it once.
        let event = unsafe { Owned::new(event) };
        watched.push((key, event));
    }
    let arm = |key: HKEY, event: HANDLE| {
        // SAFETY: an open key and a live event; the call returns at once (asynchronous) and sets
        // the event on the next change.
        unsafe { RegNotifyChangeKeyValue(key, true, REG_NOTIFY_CHANGE_LAST_SET, Some(event), true) }
            .is_ok()
    };
    watched.retain(|(key, event)| arm(**key, **event));
    if watched.is_empty() {
        log::warn!("desktop: the wallpaper's settings can't be watched");
        return;
    }
    let events: Vec<HANDLE> = watched.iter().map(|(_, event)| **event).collect();
    loop {
        // SAFETY: live events, kept by `watched` for this whole loop.
        let woke = unsafe { WaitForMultipleObjects(&events, false, INFINITE) };
        let index = woke.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        let Some((key, event)) = watched.get(index) else {
            return;
        };
        if !arm(**key, **event) || changes.send(DeskChange::Wallpaper).is_err() {
            return;
        }
    }
}

fn run(changes: flume::Sender<DeskChange>) -> windows::core::Result<()> {
    let class = w!("ArkeDeskWatch");
    // SAFETY: module handle of this exe; the class struct and its strings outlive the call.
    let instance = unsafe { GetModuleHandleW(None) }?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..WNDCLASSW::default()
    };
    // SAFETY: wc is fully initialized.
    if unsafe { RegisterClassW(&raw const wc) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    // SAFETY: reads only the static name.
    let restarted = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    SINK.with(|s| s.set(Some((changes, restarted))));
    // Hidden, top-level (broadcasts reach only those), a tool window: never in the taskbar.
    // SAFETY: the class was registered above on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("Prostor desktop changes"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }?;
    // The desktop itself (the shell's items), and the user's and the public desktop folders.
    let folders: Vec<KnownList> = [FOLDERID_Desktop, FOLDERID_PublicDesktop]
        .iter()
        .filter_map(|id| {
            // SAFETY: plain Win32 call; the id list is ours to free (`KnownList`).
            unsafe { SHGetKnownFolderIDList(id, KF_FLAG_DEFAULT.0.cast_unsigned(), None) }
                .ok()
                .map(KnownList)
        })
        .collect();
    let mut entries = vec![SHChangeNotifyEntry {
        pidl: std::ptr::null_mut(),
        fRecursive: false.into(),
    }];
    entries.extend(folders.iter().map(|f| SHChangeNotifyEntry {
        pidl: f.0,
        fRecursive: false.into(),
    }));
    let events = SHCNE_CREATE.0
        | SHCNE_DELETE.0
        | SHCNE_MKDIR.0
        | SHCNE_RMDIR.0
        | SHCNE_RENAMEITEM.0
        | SHCNE_RENAMEFOLDER.0
        | SHCNE_UPDATEITEM.0
        | SHCNE_UPDATEDIR.0
        | SHCNE_ATTRIBUTES.0
        | SHCNE_UPDATEIMAGE.0
        | SHCNE_ASSOCCHANGED.0;
    // SAFETY: hwnd is this thread's window; the entries and their id lists live as long as the
    // registration (this thread's whole life).
    let id = unsafe {
        SHChangeNotifyRegister(
            hwnd,
            SHCNRF_ShellLevel | SHCNRF_InterruptLevel,
            events.cast_signed(),
            WM_DESK_ITEMS,
            i32::try_from(entries.len()).unwrap_or(1),
            entries.as_ptr(),
        )
    };
    if id == 0 {
        log::info!("desktop: no shell change notices");
    }
    SHELL.with(|s| s.set(shell_windows()));
    // SAFETY: a timer of this thread's own window; WM_TIMER comes to `window_proc`.
    unsafe { SetTimer(Some(hwnd), SHELL_TIMER, SHELL_CHECK_MS, None) };
    let mut msg = MSG::default();
    // SAFETY: standard message loop for this thread's window.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
        // SAFETY: msg was filled in by GetMessageW.
        unsafe { DispatchMessageW(&raw const msg) };
    }
    drop(folders);
    Ok(())
}

/// How often the shell's windows are looked at, for Explorer starting again.
const SHELL_CHECK_MS: u32 = 3000;
/// The timer that looks.
const SHELL_TIMER: usize = 0x5E11;

/// The shell's desktop view and its taskbar (not Arke's notification area), as numbers; 0 for
/// one that isn't there.
fn shell_windows() -> (isize, isize) {
    let view = super::desk_view().map_or(0, crate::types::WindowRef::raw);
    let taskbar = super::tray::windows_tray().map_or(0, |hwnd| hwnd.0 as isize);
    (view, taskbar)
}

/// Whether the shell's windows went from `before` to `now` the way Explorer starting again makes
/// them: another view or taskbar than before, there now.
const fn shell_started_again(before: (isize, isize), now: (isize, isize)) -> bool {
    (now.0 != 0 && now.0 != before.0) || (now.1 != 0 && before.1 != 0 && now.1 != before.1)
}

/// What a message to the window means for the desktop; `area` is the name a setting change
/// carries (`ImmersiveColorSet`, `intl`).
fn change_of(msg: u32, wparam: WPARAM, area: Option<&str>, restarted: u32) -> Option<DeskChange> {
    match msg {
        WM_DESK_ITEMS => Some(DeskChange::Items),
        WM_SETTINGCHANGE if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize => {
            Some(DeskChange::Wallpaper)
        }
        // The work area changed (a taskbar or another program's bar took or gave back a strip):
        // the shell lays its view out again.
        WM_SETTINGCHANGE if wparam.0 == SPI_SETWORKAREA.0 as usize => Some(DeskChange::Screens),
        WM_SETTINGCHANGE if area == Some("ImmersiveColorSet") => Some(DeskChange::Look),
        WM_SETTINGCHANGE if area == Some("intl") => Some(DeskChange::Clock),
        WM_DWMCOLORIZATIONCOLORCHANGED => Some(DeskChange::Look),
        WM_TIMECHANGE => Some(DeskChange::Clock),
        WM_DISPLAYCHANGE => Some(DeskChange::Screens),
        // The taskbar's own call for icons (its notification area) isn't Explorer starting again.
        m if restarted != 0 && m == restarted && !super::tray::announced_lately() => {
            Some(DeskChange::ShellRestarted)
        }
        _ => None,
    }
}

/// The watch window's procedure.
///
/// # Safety
///
/// Called by Windows for this thread's window.
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let sink = SINK.with(|s| {
        let sink = s.take();
        let copy = sink.as_ref().map(|(tx, r)| (tx.clone(), *r));
        s.set(sink);
        copy
    });
    let area = (msg == WM_SETTINGCHANGE && lparam.0 != 0).then(|| {
        // SAFETY: a setting change's LPARAM, when not 0, is a NUL-terminated string that lives
        // for the call: the message is sent (it can't be posted with a pointer), and from another
        // process the system copies the string over (WM_SETTINGCHANGE is one it marshals).
        unsafe { windows::core::PCWSTR(lparam.0 as *const u16).to_string() }.unwrap_or_default()
    });
    if let Some((tx, restarted)) = sink
        && let Some(change) = change_of(msg, wparam, area.as_deref(), restarted)
    {
        let _ = tx.send(change);
    }
    if msg == WM_TIMER && wparam.0 == SHELL_TIMER {
        let now = shell_windows();
        let before = SHELL.with(|s| s.replace(now));
        if shell_started_again(before, now)
            && let Some((tx, _)) = SINK.with(|s| {
                let sink = s.take();
                let copy = sink.as_ref().map(|(tx, r)| (tx.clone(), *r));
                s.set(sink);
                copy
            })
        {
            log::info!("desktop: the shell's windows are new (Explorer started again)");
            let _ = tx.send(DeskChange::ShellRestarted);
        }
    }
    // SAFETY: default handling for every message of our own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// An id list the shell allocated, freed on drop.
struct KnownList(*mut ITEMIDLIST);

impl Drop for KnownList {
    fn drop(&mut self) {
        // SAFETY: allocated by SHGetKnownFolderIDList with CoTaskMemAlloc; ours alone.
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_shell_windows_are_explorer_starting_again() {
        // Explorer gone: nothing yet; back with a new view: started again.
        assert!(!shell_started_again((10, 20), (0, 0)));
        assert!(shell_started_again((0, 0), (11, 21)));
        // The view moved (from Progman to a WorkerW), or a new taskbar of Windows'.
        assert!(shell_started_again((10, 20), (12, 20)));
        assert!(shell_started_again((10, 20), (10, 22)));
        // The same windows, or the taskbar found for the first time: nothing.
        assert!(!shell_started_again((10, 20), (10, 20)));
        assert!(!shell_started_again((10, 0), (10, 20)));
    }

    #[test]
    fn messages_map_to_changes() {
        let restarted = 0xC123;
        assert_eq!(
            change_of(WM_DESK_ITEMS, WPARAM(0), None, restarted),
            Some(DeskChange::Items)
        );
        assert_eq!(
            change_of(
                WM_SETTINGCHANGE,
                WPARAM(SPI_SETDESKWALLPAPER.0 as usize),
                None,
                restarted
            ),
            Some(DeskChange::Wallpaper)
        );
        assert_eq!(
            change_of(WM_SETTINGCHANGE, WPARAM(0x2A), None, restarted),
            None
        );
        assert_eq!(
            change_of(
                WM_SETTINGCHANGE,
                WPARAM(0),
                Some("ImmersiveColorSet"),
                restarted
            ),
            Some(DeskChange::Look)
        );
        assert_eq!(
            change_of(WM_SETTINGCHANGE, WPARAM(0), Some("intl"), restarted),
            Some(DeskChange::Clock)
        );
        assert_eq!(
            change_of(WM_TIMECHANGE, WPARAM(0), None, restarted),
            Some(DeskChange::Clock)
        );
        assert_eq!(
            change_of(WM_DISPLAYCHANGE, WPARAM(0), None, restarted),
            Some(DeskChange::Screens)
        );
        assert_eq!(
            change_of(
                WM_SETTINGCHANGE,
                WPARAM(SPI_SETWORKAREA.0 as usize),
                None,
                restarted
            ),
            Some(DeskChange::Screens),
            "the work area changed"
        );
        assert_eq!(
            change_of(restarted, WPARAM(0), None, restarted),
            Some(DeskChange::ShellRestarted)
        );
        assert_eq!(change_of(0, WPARAM(0), None, 0), None);
    }
}
