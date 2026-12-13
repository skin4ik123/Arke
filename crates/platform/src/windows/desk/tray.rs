//! The notification area for Arke's taskbar, kept as RetroBar and ManagedShell keep theirs:
//! programs reach the notification area through the first window of class `Shell_TrayWnd` they
//! find (`Shell_NotifyIcon` sends it `WM_COPYDATA`), so the taskbar's process makes one of its
//! own, hidden and kept above Windows' (found first), and tells every program to add its icons
//! again (`TaskbarCreated`).
//!
//! Nothing is taken from Windows' own: every icon message is passed on to its notification area
//! too, so its notifications (a program's balloon becomes a toast) work as ever, and it holds the
//! same icons the moment Arke's taskbar is gone. App bar messages (`SHAppBarMessage`, which
//! reach the same window) are passed on to it as well, except the questions about Windows'
//! taskbar hiding itself, which Arke's taskbar answers for itself (it is always shown): programs
//! that leave a pixel free for a hidden taskbar would otherwise do it beside Arke's.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicIsize, Ordering};

use arke_core::thumbs::Thumbnail;
use parking_lot::Mutex;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_STATE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION, NIN_SELECT, NIS_HIDDEN, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW,
    GetIconInfo, GetMessageW, GetPropW, GetWindowThreadProcessId, HICON, HWND_BROADCAST,
    HWND_TOPMOST, ICONINFO, IsWindow, MSG, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW, SetPropW,
    SetTimer, SetWindowPos, WINDOW_EX_STYLE, WM_COMMAND, WM_CONTEXTMENU, WM_COPYDATA,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Owned, PCWSTR, w};

use super::bar::ScreenRect;
use crate::types::WindowRef;

/// Which icon of which program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrayIconId {
    /// The program named its icon by a GUID.
    Guid(u128),
    /// Its window, and its number for that window.
    Window(isize, u32),
}

/// An icon in the notification area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayIcon {
    /// Which icon it is.
    pub id: TrayIconId,
    /// The window its clicks go to.
    pub window: WindowRef,
    /// Its number for that window.
    pub uid: u32,
    /// The message its clicks come as.
    pub callback: u32,
    /// How it wants its clicks (`NOTIFYICON_VERSION_4`, or older).
    pub version: u32,
    /// Its tooltip.
    pub tip: String,
    /// Its picture, when it could be read.
    pub pixels: Option<Thumbnail>,
    /// The program hid it for now.
    pub hidden: bool,
}

/// The tray window's handle, once it is made.
static TRAY_WINDOW: AtomicIsize = AtomicIsize::new(0);

/// When the taskbar last told the programs to add their icons again (ms since the epoch): the
/// desktop's watcher takes that `TaskbarCreated` for its own, not for Explorer starting again.
static ANNOUNCED_AT: AtomicI64 = AtomicI64::new(0);

/// How long after its own `TaskbarCreated` the taskbar ignores one.
const OWN_ANNOUNCE_MS: i64 = 3000;

/// Where Arke's taskbar drew each icon, for programs that ask (`Shell_NotifyIconGetRect`).
static ICON_PLACES: Mutex<Option<HashMap<TrayIconId, ScreenRect>>> = Mutex::new(None);

/// The property that marks the taskbar's own `Shell_TrayWnd`, so it is never taken for Windows'.
const OWN_MARK: PCWSTR = w!("ProstorTaskbarTray");

/// What a program asks of the notification area (`SHELLTRAYDATA`, laid out as 32-bit for every
/// program).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Notice {
    message: u32,
    window: u32,
    uid: u32,
    flags: u32,
    callback: u32,
    icon: u32,
    tip: String,
    state: u32,
    state_mask: u32,
    version: u32,
    guid: Option<u128>,
}

/// `SHELLTRAYDATA`'s mark.
const TRAY_SIGNATURE: u32 = 0x3475_3423;

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// The UTF-16 text at `at`, at most `chars` long, up to its NUL.
fn text_at(data: &[u8], at: usize, chars: usize) -> String {
    let end = data.len().min(at + chars * 2);
    let units: Vec<u16> = data
        .get(at..end)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Reads a notice: the header, then `NOTIFYICONDATA` from its 9th byte.
fn parse(data: &[u8]) -> Option<Notice> {
    if u32_at(data, 0)? != TRAY_SIGNATURE {
        return None;
    }
    let flags = u32_at(data, 20)?;
    let guid = (flags & NIF_GUID.0 != 0)
        .then(|| data.get(944..960))
        .flatten()
        .map(|bytes| {
            let mut raw = [0u8; 16];
            raw.copy_from_slice(bytes);
            u128::from_le_bytes(raw)
        });
    Some(Notice {
        message: u32_at(data, 4)?,
        window: u32_at(data, 12)?,
        uid: u32_at(data, 16)?,
        flags,
        callback: u32_at(data, 24).unwrap_or(0),
        icon: u32_at(data, 28).unwrap_or(0),
        tip: text_at(data, 32, 128),
        state: u32_at(data, 288).unwrap_or(0),
        state_mask: u32_at(data, 292).unwrap_or(0),
        version: u32_at(data, 808).unwrap_or(0),
        guid,
    })
}

impl Notice {
    fn id(&self) -> TrayIconId {
        self.guid.map_or_else(
            || TrayIconId::Window(sign_extend(self.window), self.uid),
            TrayIconId::Guid,
        )
    }

    const fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }
}

/// A 32-bit window or icon handle as the 64-bit one (handles are sign-extended).
const fn sign_extend(handle: u32) -> isize {
    handle.cast_signed() as isize
}

/// A GUID as the 128-bit number [`parse`] reads from its 16 bytes (Windows' layout: the first
/// three fields little-endian, then the bytes as they are).
const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> u128 {
    let a = data1.to_le_bytes();
    let b = data2.to_le_bytes();
    let c = data3.to_le_bytes();
    u128::from_le_bytes([
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], data4[0], data4[1], data4[2], data4[3],
        data4[4], data4[5], data4[6], data4[7],
    ])
}

/// The last eight bytes of Windows' own notification area icons' GUIDs.
const SYSTEM_ICON: [u8; 8] = [0x82, 0xc1, 0xe4, 0x1c, 0xb6, 0x7d, 0x5b, 0x9c];

/// Windows' own sound and network icons, which Explorer adds to the notification area: Arke's
/// taskbar has buttons of its own for both, so these would show twice. (Safely Remove Hardware,
/// power, the microphone and the others stay.)
const DRAWN_BY_ARKE: [u128; 2] = [
    guid(0x7820_ae73, 0x23e3, 0x4229, SYSTEM_ICON),
    guid(0x7820_ae74, 0x23e3, 0x4229, SYSTEM_ICON),
];

/// Applies `notice` to `icons`, reading an icon's pixels with `pixels`. Whether it was done, as
/// Windows answers the program (an icon added twice, or one that isn't there, is refused).
/// Windows' own icons Arke draws itself ([`DRAWN_BY_ARKE`]) are taken and not listed.
fn apply(
    icons: &mut Vec<TrayIcon>,
    notice: &Notice,
    pixels: &dyn Fn(u32) -> Option<Thumbnail>,
) -> bool {
    if notice.guid.is_some_and(|g| DRAWN_BY_ARKE.contains(&g)) {
        return true;
    }
    let id = notice.id();
    let at = icons.iter().position(|icon| icon.id == id);
    match (notice.message, at) {
        // More icons than any notification area shows: a program adding them without end
        // doesn't take the memory and the bar with it.
        (m, None) if m == NIM_ADD.0 && icons.len() >= MAX_ICONS => false,
        (m, None) if m == NIM_ADD.0 => {
            let mut icon = TrayIcon {
                id,
                window: WindowRef::from_raw(sign_extend(notice.window)),
                uid: notice.uid,
                callback: 0,
                version: 0,
                tip: String::new(),
                pixels: None,
                hidden: false,
            };
            update(&mut icon, notice, pixels);
            icons.push(icon);
            true
        }
        (m, Some(at)) if m == NIM_MODIFY.0 => {
            update(&mut icons[at], notice, pixels);
            true
        }
        (m, Some(at)) if m == NIM_DELETE.0 => {
            icons.remove(at);
            true
        }
        (m, Some(at)) if m == NIM_SETVERSION.0 => {
            icons[at].version = notice.version;
            true
        }
        _ => false,
    }
}

fn update(icon: &mut TrayIcon, notice: &Notice, pixels: &dyn Fn(u32) -> Option<Thumbnail>) {
    if notice.has(NIF_MESSAGE.0) {
        icon.callback = notice.callback;
    }
    if notice.has(NIF_ICON.0) {
        icon.pixels = pixels(notice.icon);
    }
    if notice.has(NIF_TIP.0) {
        icon.tip.clone_from(&notice.tip);
    }
    if notice.has(NIF_STATE.0) && notice.state_mask & NIS_HIDDEN.0 != 0 {
        icon.hidden = notice.state & NIS_HIDDEN.0 != 0;
    }
}

/// The pixels of another program's icon (it stays the program's; only its bitmaps are copied).
fn icon_pixels(handle: u32) -> Option<Thumbnail> {
    if handle == 0 {
        return None;
    }
    let icon = HICON(sign_extend(handle) as *mut core::ffi::c_void);
    let mut parts = ICONINFO::default();
    // SAFETY: an icon handle is valid in every process of the session; a stale one fails the
    // call. `parts` is a valid out struct.
    unsafe { GetIconInfo(icon, &raw mut parts) }.ok()?;
    // SAFETY: GetIconInfo made both bitmaps for this caller; deleted on drop, after they are read.
    let color = unsafe { Owned::new(parts.hbmColor) };
    // SAFETY: as above.
    let mask = unsafe { Owned::new(parts.hbmMask) };
    // A notification area icon is drawn at 16 to 32 pixels; a huge bitmap isn't kept.
    crate::windows::icons::icon_pixels(*color, *mask)
        .filter(|p| p.width <= MAX_ICON_SIDE && p.height <= MAX_ICON_SIDE)
}

/// The most icons the notification area keeps.
const MAX_ICONS: usize = 128;
/// The largest icon bitmap side it keeps, in pixels.
const MAX_ICON_SIDE: u32 = 256;

/// The tray thread's state.
struct TrayState {
    icons: Vec<TrayIcon>,
    events: flume::Sender<Vec<TrayIcon>>,
}

thread_local! {
    static TRAY: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

/// Starts the notification area (a thread of its own); its icons, whenever they change, arrive on
/// the returned channel. Start it after Windows' taskbar was hidden: from then on, the taskbar's
/// own questions about Windows' (`SHAppBarMessage`) come here first.
pub fn host_tray() -> flume::Receiver<Vec<TrayIcon>> {
    let (tx, rx) = flume::unbounded();
    crate::spawn_thread("taskbar-tray", move || {
        if let Err(err) = run_tray(tx) {
            log::warn!("taskbar: no notification area: {err}");
        }
    });
    rx
}

fn run_tray(events: flume::Sender<Vec<TrayIcon>>) -> windows::core::Result<()> {
    // SAFETY: module handle of this exe.
    let instance = unsafe { GetModuleHandleW(None) }?;
    for (class, proc) in [
        (w!("Shell_TrayWnd"), Some(tray_proc as WindowProc)),
        // Some programs look for the notification area's own window under the taskbar.
        (w!("TrayNotifyWnd"), Some(plain_proc as WindowProc)),
    ] {
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: instance.into(),
            lpszClassName: class,
            ..WNDCLASSW::default()
        };
        // SAFETY: wc is fully initialized and its strings are static.
        if unsafe { RegisterClassW(&raw const wc) } == 0 {
            let err = windows::core::Error::from_thread();
            // Registered already by this process (the notification area started again after
            // Explorer did): the class is there to use.
            if err.code() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(err);
            }
        }
    }
    TRAY.with(|t| {
        *t.borrow_mut() = Some(TrayState {
            icons: Vec::new(),
            events,
        });
    });
    // Hidden, topmost so FindWindow comes to it before Windows' own, never on a taskbar.
    // SAFETY: the class was registered above on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("Shell_TrayWnd"),
            PCWSTR::null(),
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
    // SAFETY: this thread's window; the mark is a static string.
    unsafe { SetPropW(hwnd, OWN_MARK, Some(HANDLE(std::ptr::dangling_mut()))) }?;
    // SAFETY: as above; a child of the window made above.
    let _ = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("TrayNotifyWnd"),
            PCWSTR::null(),
            WS_CHILD,
            0,
            0,
            0,
            0,
            Some(hwnd),
            None,
            Some(instance.into()),
            None,
        )
    };
    TRAY_WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
    // SAFETY: this thread's window; the timer ends with it.
    unsafe { SetTimer(Some(hwnd), KEEP_TIMER, KEEP_EVERY_MS, None) };
    announce();
    let mut msg = MSG::default();
    // SAFETY: standard message loop for this thread's windows.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
        // SAFETY: msg was filled in by GetMessageW.
        unsafe { DispatchMessageW(&raw const msg) };
    }
    Ok(())
}

type WindowProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// The timer that keeps the tray window first and drops the icons of programs that are gone.
const KEEP_TIMER: usize = 1;
const KEEP_EVERY_MS: u32 = 500;

/// Tells every program to add its icons again (`TaskbarCreated`), to this notification area.
pub fn announce() {
    ANNOUNCED_AT.store(now_ms(), Ordering::Relaxed);
    // SAFETY: reads only the static name; the broadcast is posted, nothing is waited for.
    let message = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    // SAFETY: as above.
    let _ = unsafe { PostMessageW(Some(HWND_BROADCAST), message, WPARAM(0), LPARAM(0)) };
}

/// Whether the taskbar told the programs to add their icons just now (its `TaskbarCreated`, not
/// Explorer's).
pub fn announced_lately() -> bool {
    let at = ANNOUNCED_AT.load(Ordering::Relaxed);
    at != 0 && now_ms() - at < OWN_ANNOUNCE_MS
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Puts the tray window where Arke's taskbar is on the main screen: programs that place their
/// popups by the taskbar read its rectangle.
pub fn place_tray((left, top, right, bottom): ScreenRect) {
    let hwnd = TRAY_WINDOW.load(Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    // SAFETY: the tray thread's window, moved without being shown or activated.
    let _ = unsafe {
        SetWindowPos(
            HWND(hwnd as *mut core::ffi::c_void),
            Some(HWND_TOPMOST),
            left,
            top,
            right - left,
            bottom - top,
            SWP_NOACTIVATE,
        )
    };
}

/// Where Arke's taskbar drew the icons now, for programs that ask where theirs is.
pub fn place_icons(places: Vec<(TrayIconId, ScreenRect)>) {
    *ICON_PLACES.lock() = Some(places.into_iter().collect());
}

/// A click on an icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayClick {
    /// The left button.
    Left,
    /// The left button twice.
    Double,
    /// The right button (its menu).
    Right,
    /// The middle button.
    Middle,
}

/// Tells `icon`'s program of `click` at `at` (physical screen pixels), as Windows' notification
/// area does: the button's messages, then what the click means (`NIN_SELECT`, `WM_CONTEXTMENU`)
/// to a program that asked for it. The program may come to the front to show its window or menu.
pub fn click(icon: &TrayIcon, click: TrayClick, at: (i32, i32)) {
    let hwnd = HWND(icon.window.raw() as *mut core::ffi::c_void);
    let mut process = 0u32;
    // SAFETY: `process` outlives the call; a window gone since leaves it 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut process)) };
    if process != 0 {
        // SAFETY: plain Win32 call; allowed, as the taskbar's process just got the click.
        let _ = unsafe { AllowSetForegroundWindow(process) };
    }
    for (wparam, lparam) in click_messages(icon, click, at) {
        // SAFETY: posts to the icon's window; nothing is waited for.
        let _ = unsafe { PostMessageW(Some(hwnd), icon.callback, wparam, lparam) };
    }
}

/// The messages a click comes as, by the icon's version.
fn click_messages(icon: &TrayIcon, click: TrayClick, (x, y): (i32, i32)) -> Vec<(WPARAM, LPARAM)> {
    let mut messages: Vec<u32> = match click {
        TrayClick::Left => vec![WM_LBUTTONDOWN, WM_LBUTTONUP],
        TrayClick::Double => vec![WM_LBUTTONDBLCLK, WM_LBUTTONUP],
        TrayClick::Right => vec![WM_RBUTTONDOWN, WM_RBUTTONUP],
        TrayClick::Middle => vec![WM_MBUTTONDOWN, WM_MBUTTONUP],
    };
    // Version 3 and later hear what the click means.
    if icon.version >= 3 {
        match click {
            TrayClick::Left => messages.push(NIN_SELECT),
            TrayClick::Right => messages.push(WM_CONTEXTMENU),
            TrayClick::Double | TrayClick::Middle => {}
        }
    }
    let word = |v: i32| (v as u32) & 0xFFFF;
    messages
        .into_iter()
        .map(|message| {
            if icon.version >= NOTIFYICON_VERSION_4 {
                (
                    WPARAM((word(x) | (word(y) << 16)) as usize),
                    LPARAM(isize::try_from((message & 0xFFFF) | (icon.uid << 16)).unwrap_or(0)),
                )
            } else {
                (
                    WPARAM(icon.uid as usize),
                    LPARAM(isize::try_from(message).unwrap_or(0)),
                )
            }
        })
        .collect()
}

/// Windows' own `Shell_TrayWnd`: the first one that isn't the taskbar's.
pub(super) fn windows_tray() -> Option<HWND> {
    let mut after: Option<HWND> = None;
    loop {
        // SAFETY: reads only the static class name; `after` came from this loop.
        let next =
            unsafe { FindWindowExW(None, after, w!("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
        if next.is_invalid() {
            return None;
        }
        // SAFETY: plain Win32 call on a window FindWindowExW gave.
        if unsafe { GetPropW(next, OWN_MARK) }.is_invalid() {
            return Some(next);
        }
        after = Some(next);
    }
}

/// Closes this process's notification area window, so `SHAppBarMessage` and `Shell_NotifyIcon`
/// reach Windows' own again: Windows' taskbar is being given back as this process ends. Waits a
/// moment for the window to go. Harmless when there is none.
pub fn step_aside() {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, PostMessageW, WM_CLOSE};
    let raw = TRAY_WINDOW.swap(0, Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: this process's window; its own thread destroys it (DefWindowProc on WM_CLOSE).
    if unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_err() {
        return;
    }
    for _ in 0..50 {
        // SAFETY: plain Win32 call on a handle value.
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Whether `hwnd` is the taskbar's own `Shell_TrayWnd` (for [`super::bar`], which hides Windows'
/// taskbars and must leave it alone).
pub(crate) fn is_own(hwnd: HWND) -> bool {
    // SAFETY: plain Win32 call; any window answers.
    !unsafe { GetPropW(hwnd, OWN_MARK) }.is_invalid()
}

/// Passes a message on to Windows' notification area; its answer, `None` without one.
fn pass_on(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let target = windows_tray()?;
    let mut answer = 0usize;
    // SAFETY: WM_COPYDATA's data is copied across by Windows; `answer` outlives the call. A hung
    // Explorer is given up on.
    let sent = unsafe {
        SendMessageTimeoutW(
            target,
            msg,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG,
            PASS_ON_WAIT_MS,
            Some(&raw mut answer),
        )
    };
    (sent.0 != 0).then_some(LRESULT(answer.cast_signed()))
}

const PASS_ON_WAIT_MS: u32 = 3000;

/// `COPYDATASTRUCT::dwData` of the notification area's messages.
mod kind {
    pub(super) const APP_BAR: usize = 0;
    pub(super) const ICON: usize = 1;
    pub(super) const ICON_PLACE: usize = 3;
}

/// The app bar questions answered here: Windows' taskbar state, and the bars that hide.
mod app_bar {
    pub(super) const GET_STATE: u32 = 4;
    pub(super) const GET_AUTOHIDE_BAR: u32 = 7;
    pub(super) const GET_AUTOHIDE_BAR_EX: u32 = 11;
    /// `ABS_ALWAYSONTOP`: shown, never hiding.
    pub(super) const SHOWN: isize = 2;
    /// Where `APPBARMSGDATAV3::dwMessage` is.
    pub(super) const MESSAGE_AT: usize = 40;
}

/// The tray window's procedure.
///
/// # Safety
///
/// Called by Windows for the tray thread's window.
unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COPYDATA if lparam.0 != 0 => {
            // SAFETY: WM_COPYDATA's LPARAM is a COPYDATASTRUCT that lives for the call.
            let copy = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            let data: &[u8] = if copy.lpData.is_null() {
                &[]
            } else {
                // SAFETY: `lpData` holds `cbData` bytes for the call.
                unsafe {
                    std::slice::from_raw_parts(copy.lpData.cast::<u8>(), copy.cbData as usize)
                }
            };
            match copy.dwData {
                kind::ICON => {
                    let done = took_icon(data);
                    // Windows' notification area gets it too: its toasts, and its icons for when
                    // Arke's taskbar is gone.
                    let _ = pass_on(msg, wparam, lparam);
                    LRESULT(isize::from(done))
                }
                kind::APP_BAR => match u32_at(data, app_bar::MESSAGE_AT) {
                    Some(app_bar::GET_STATE) => LRESULT(app_bar::SHOWN),
                    Some(app_bar::GET_AUTOHIDE_BAR | app_bar::GET_AUTOHIDE_BAR_EX) => LRESULT(0),
                    _ => pass_on(msg, wparam, lparam).unwrap_or_default(),
                },
                kind::ICON_PLACE => icon_place(data)
                    .or_else(|| pass_on(msg, wparam, lparam))
                    .unwrap_or_default(),
                _ => pass_on(msg, wparam, lparam).unwrap_or_default(),
            }
        }
        WM_TIMER if wparam.0 == KEEP_TIMER => {
            keep(hwnd);
            LRESULT(0)
        }
        // The shell's commands to the taskbar (Shell.Application's MinimizeAll, ToggleDesktop,
        // UndoMinimizeALL, the "Show desktop" shortcut...): Windows' own taskbar does them.
        WM_COMMAND => {
            if let Some(target) = windows_tray() {
                // SAFETY: posts plain numbers to Explorer's window; nothing is waited for.
                let _ = unsafe { PostMessageW(Some(target), msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        // SAFETY: default handling for every other message of our own window.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The notification area's child window's procedure: nothing of its own.
///
/// # Safety
///
/// Called by Windows for the tray thread's window.
unsafe extern "system" fn plain_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: default handling for every message of our own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Takes an icon message; whether it was done.
fn took_icon(data: &[u8]) -> bool {
    let Some(notice) = parse(data) else {
        return false;
    };
    TRAY.with(|t| {
        let mut t = t.borrow_mut();
        let Some(state) = t.as_mut() else {
            return false;
        };
        let done = apply(&mut state.icons, &notice, &icon_pixels);
        if done {
            let _ = state.events.send(state.icons.clone());
        }
        done
    })
}

/// The answer to "where is my icon" (`Shell_NotifyIconGetRect`), from where Arke's taskbar drew
/// it: asked twice, for the top-left corner (`1`) and for the size (`2`), each packed as two
/// 16-bit numbers.
fn icon_place(data: &[u8]) -> Option<LRESULT> {
    let (which, id) = place_question(data)?;
    let (left, top, right, bottom) = ICON_PLACES.lock().as_ref().and_then(|places| {
        id.guid
            .filter(|&g| g != 0)
            .and_then(|g| places.get(&TrayIconId::Guid(g)))
            .or_else(|| places.get(&TrayIconId::Window(sign_extend(id.window), id.uid)))
            .copied()
    })?;
    Some(LRESULT(place_answer(which, (left, top, right, bottom))))
}

/// Which icon a "where is my icon" question names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlaceAsked {
    window: u32,
    uid: u32,
    guid: Option<u128>,
}

/// The part asked for (1: the top-left corner, 2: the size) and the icon, from the question's
/// bytes: the signature, the part, then the program's `NOTIFYICONIDENTIFIER` as its process
/// laid it out. A 64-bit program's is 32 bytes (4 of padding before its 32-bit window), a 32-bit
/// program's 28.
fn place_question(data: &[u8]) -> Option<(u32, PlaceAsked)> {
    if u32_at(data, 0)? != TRAY_SIGNATURE {
        return None;
    }
    let which = u32_at(data, 4)?;
    let at = if u32_at(data, 8)? >= 32 { 16 } else { 12 };
    let window = u32_at(data, at)?;
    let uid = u32_at(data, at + 4)?;
    let guid = data.get(at + 8..at + 24).map(|bytes| {
        let mut raw = [0u8; 16];
        raw.copy_from_slice(bytes);
        u128::from_le_bytes(raw)
    });
    Some((which, PlaceAsked { window, uid, guid }))
}

/// The answer to part `which` of the question for an icon drawn at `place`.
fn place_answer(which: u32, (left, top, right, bottom): ScreenRect) -> isize {
    let pack = |x: i32, y: i32| ((x as u32) & 0xFFFF) | (((y as u32) & 0xFFFF) << 16);
    let packed = if which == 2 {
        pack(right - left, bottom - top)
    } else {
        pack(left, top)
    };
    isize::try_from(packed).unwrap_or(0)
}

/// Every half second: the tray window first again (Explorer may have put its own above it), and
/// the icons of programs that ended without taking them away dropped.
fn keep(hwnd: HWND) {
    // SAFETY: this thread's window, kept hidden and inactive.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    TRAY.with(|t| {
        let mut t = t.borrow_mut();
        let Some(state) = t.as_mut() else {
            return;
        };
        let before = state.icons.len();
        state.icons.retain(|icon| {
            // SAFETY: plain Win32 call; any handle answers.
            unsafe { IsWindow(Some(HWND(icon.window.raw() as *mut core::ffi::c_void))) }.as_bool()
        });
        if state.icons.len() != before {
            let _ = state.events.send(state.icons.clone());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Where is my icon" from a 64-bit program, as Windows 10 sent it (window 0x1001B8, icon
    /// 1, no GUID): the size asked first, then the corner.
    #[test]
    fn a_64_bit_programs_place_question_is_read_past_its_padding() {
        let mut data = vec![0u8; 40];
        data[0..4].copy_from_slice(&TRAY_SIGNATURE.to_le_bytes());
        data[4..8].copy_from_slice(&2u32.to_le_bytes());
        data[8..12].copy_from_slice(&32u32.to_le_bytes());
        data[16..20].copy_from_slice(&0x0010_01B8u32.to_le_bytes());
        data[20..24].copy_from_slice(&1u32.to_le_bytes());
        let asked = PlaceAsked {
            window: 0x0010_01B8,
            uid: 1,
            guid: Some(0),
        };
        assert_eq!(place_question(&data), Some((2, asked)));
    }

    #[test]
    fn a_32_bit_programs_place_question_has_no_padding() {
        let mut data = vec![0u8; 36];
        data[0..4].copy_from_slice(&TRAY_SIGNATURE.to_le_bytes());
        data[4..8].copy_from_slice(&1u32.to_le_bytes());
        data[8..12].copy_from_slice(&28u32.to_le_bytes());
        data[12..16].copy_from_slice(&0x0012_3456u32.to_le_bytes());
        data[16..20].copy_from_slice(&9u32.to_le_bytes());
        data[20..24].copy_from_slice(&0xAABB_CCDDu32.to_le_bytes());
        let (which, asked) = place_question(&data).unwrap();
        assert_eq!((which, asked.window, asked.uid), (1, 0x0012_3456, 9));
        assert_eq!(asked.guid, Some(0xAABB_CCDD));
    }

    /// Windows adds the second answer to the first: it is the size, not the far corner.
    #[test]
    fn the_place_answers_are_the_corner_then_the_size() {
        let place = (768, 731, 798, 765);
        assert_eq!(place_answer(1, place), 0x02DB_0300); // 731, 768
        assert_eq!(place_answer(2, place), 0x0022_001E); // 34, 30
    }

    /// A `SHELLTRAYDATA` as `Shell_NotifyIcon` sends it.
    fn notice_bytes(message: u32, flags: u32, tip: &str) -> Vec<u8> {
        let mut data = vec![0u8; 964];
        data[0..4].copy_from_slice(&TRAY_SIGNATURE.to_le_bytes());
        data[4..8].copy_from_slice(&message.to_le_bytes());
        data[8..12].copy_from_slice(&956u32.to_le_bytes());
        data[12..16].copy_from_slice(&0x0012_3456u32.to_le_bytes());
        data[16..20].copy_from_slice(&7u32.to_le_bytes());
        data[20..24].copy_from_slice(&flags.to_le_bytes());
        data[24..28].copy_from_slice(&0x8001u32.to_le_bytes());
        data[28..32].copy_from_slice(&0x55u32.to_le_bytes());
        for (i, unit) in tip.encode_utf16().enumerate() {
            data[32 + i * 2..34 + i * 2].copy_from_slice(&unit.to_le_bytes());
        }
        data
    }

    #[test]
    fn icons_are_added_changed_hidden_and_taken_away() {
        let pixels = |_: u32| None;
        let mut icons = Vec::new();
        let add = parse(&notice_bytes(
            NIM_ADD.0,
            NIF_MESSAGE.0 | NIF_ICON.0 | NIF_TIP.0,
            "Volume",
        ))
        .unwrap();
        assert!(apply(&mut icons, &add, &pixels));
        assert_eq!(icons[0].tip, "Volume");
        assert_eq!(icons[0].callback, 0x8001);
        assert_eq!(icons[0].id, TrayIconId::Window(0x0012_3456, 7));
        // Added twice: refused, as Windows does.
        assert!(!apply(&mut icons, &add, &pixels));
        let mut hide = parse(&notice_bytes(NIM_MODIFY.0, NIF_STATE.0, "")).unwrap();
        hide.state = NIS_HIDDEN.0;
        hide.state_mask = NIS_HIDDEN.0;
        assert!(apply(&mut icons, &hide, &pixels));
        assert!(icons[0].hidden);
        // The tip is kept when a change doesn't carry one.
        assert_eq!(icons[0].tip, "Volume");
        let delete = parse(&notice_bytes(NIM_DELETE.0, 0, "")).unwrap();
        assert!(apply(&mut icons, &delete, &pixels));
        assert!(icons.is_empty());
        assert!(!apply(&mut icons, &delete, &pixels));
    }

    /// Windows' own sound and network icons are Arke's buttons already: taken, not listed. Its
    /// Safely Remove Hardware icon is listed.
    #[test]
    fn windows_sound_and_network_icons_show_once() {
        let pixels = |_: u32| None;
        let mut icons = Vec::new();
        let with_guid = |guid: &[u8; 16]| {
            let mut bytes = notice_bytes(NIM_ADD.0, NIF_GUID.0 | NIF_TIP.0, "System");
            bytes[944..960].copy_from_slice(guid);
            parse(&bytes).unwrap()
        };
        // {7820AE73-23E3-4229-82C1-E41CB67D5B9C} as Windows lays it out: the volume.
        let volume = [
            0x73, 0xae, 0x20, 0x78, 0xe3, 0x23, 0x29, 0x42, 0x82, 0xc1, 0xe4, 0x1c, 0xb6, 0x7d,
            0x5b, 0x9c,
        ];
        assert!(apply(&mut icons, &with_guid(&volume), &pixels));
        let mut network = volume;
        network[0] = 0x74;
        assert!(apply(&mut icons, &with_guid(&network), &pixels));
        assert!(icons.is_empty());
        let mut hardware = volume;
        hardware[0] = 0x78;
        assert!(apply(&mut icons, &with_guid(&hardware), &pixels));
        assert_eq!(icons.len(), 1);
    }

    #[test]
    fn a_foreign_message_is_no_notice() {
        assert_eq!(parse(&[0u8; 964]), None);
        assert_eq!(parse(&[1, 2]), None);
    }

    #[test]
    fn clicks_come_as_each_version_expects() {
        let mut icon = TrayIcon {
            id: TrayIconId::Window(1, 9),
            window: WindowRef::from_raw(1),
            uid: 9,
            callback: 0x8001,
            version: 0,
            tip: String::new(),
            pixels: None,
            hidden: false,
        };
        let old = click_messages(&icon, TrayClick::Right, (100, 200));
        assert_eq!(
            old,
            [(WPARAM(9), LPARAM(0x204)), (WPARAM(9), LPARAM(0x205)),]
        );
        icon.version = NOTIFYICON_VERSION_4;
        let new = click_messages(&icon, TrayClick::Left, (100, 200));
        assert_eq!(new.len(), 3);
        // x 100, y 200; NIN_SELECT for icon 9.
        assert_eq!(new[2].0, WPARAM(0x00C8_0064));
        assert_eq!(new[2].1, LPARAM(0x0009_0400));
    }
}
