//! What changes the desktop: its items (the user's and the public desktop's, and the shell's own
//! items), the wallpaper, the screens, and Explorer starting again (which makes a new desktop view
//! for Arke's desktop to lay itself into). A hidden top-level window on a thread of its own hears
//! them, as broadcasts reach only top-level windows, and passes them on; nothing is polled. The
//! taskbar hears Windows' look and clock changing the same way.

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
    RegisterWindowMessageW, SPI_SETDESKWALLPAPER, SPI_SETWORKAREA, WM_APP, WM_DISPLAYCHANGE,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_SETTINGCHANGE, WM_TIMECHANGE, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_POPUP,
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
}

/// Starts watching; changes arrive on the returned channel.
pub fn watch() -> flume::Receiver<DeskChange> {
    let (tx, rx) = flume::unbounded();
    crate::spawn_thread("desk-watch", move || {
        if let Err(err) = run(tx) {
            log::warn!("desktop: changes unheard: {err}");
        }
    });
    rx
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
    let mut msg = MSG::default();
    // SAFETY: standard message loop for this thread's window.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
        // SAFETY: msg was filled in by GetMessageW.
        unsafe { DispatchMessageW(&raw const msg) };
    }
    drop(folders);
    Ok(())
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
