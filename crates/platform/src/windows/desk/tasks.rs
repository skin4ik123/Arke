//! The windows a taskbar shows, decided as Windows' own taskbar does, and what a taskbar button
//! does to its window: bring it forward (restoring it when minimized), minimize it, close it.
//!
//! A window is on the taskbar when it is visible, top-level, and either has no owner and isn't a
//! tool window, or asks to be there (`WS_EX_APPWINDOW`); not when the shell has cloaked it (a window
//! on another virtual desktop, a suspended Store app's frame). Buttons group by the window's app
//! (its AppUserModelID, as Windows groups them, else its program's file).

use std::path::{Path, PathBuf};

use arke_core::thumbs::Thumbnail;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_LWIN, VK_MENU, VK_TAB,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    RegisterShellHookWindow, RegisterWindowMessageW, WNDCLASSW, WS_POPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetShellWindow,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, PostMessageW, SC_MINIMIZE,
    SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindowAsync, WM_CLOSE, WM_SYSCOMMAND,
    WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR, w};

use crate::types::WindowRef;
use crate::windows::fileops::Com;

/// What a window belongs to, for grouping its button with its app's others and for the app's
/// icon.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AppId {
    /// The AppUserModelID the window or its program set (Store apps, most programs that pin).
    Model(String),
    /// The program's file, when no model id is set.
    Program(PathBuf),
}

/// A window on the taskbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskWindow {
    /// The window.
    pub window: WindowRef,
    /// Its title.
    pub title: String,
    /// What it belongs to; `None` when neither its model id nor its program could be read.
    pub app: Option<AppId>,
    /// Its program's file.
    pub program: Option<PathBuf>,
    /// Minimized now.
    pub minimized: bool,
}

/// The windows the taskbar shows now, in z-order (top first), leaving out process `except` (the
/// taskbar's own).
pub fn task_windows(except: u32) -> Vec<TaskWindow> {
    listed(except).into_iter().map(describe).collect()
}

/// The windows the taskbar shows now, in z-order (top first), leaving out process `except`: only
/// which they are, a few quick calls each ([`describe`] reads the rest).
pub fn listed(except: u32) -> Vec<WindowRef> {
    let mut found: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes to `found`, which outlives the call; the LPARAM carries a
    // pointer to it.
    let _ = unsafe {
        EnumWindows(
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut found) as isize),
        )
    };
    found
        .into_iter()
        .filter(|hwnd| process_of(*hwnd) != except && shows_on_taskbar(*hwnd))
        .map(to_ref)
        .collect()
}

/// What the taskbar shows of `window`: its title, app and program, and whether it is minimized.
/// Reads its process and property store: call once per window, then [`title`] and
/// [`is_minimized`] for what changes.
pub fn describe(window: WindowRef) -> TaskWindow {
    let hwnd = to_hwnd(window);
    let program = program_of(process_of(hwnd));
    let app = model_id_of(hwnd)
        .map(AppId::Model)
        .or_else(|| program.clone().map(AppId::Program));
    TaskWindow {
        window,
        title: title_of(hwnd),
        app,
        program,
        minimized: is_minimized(window),
    }
}

/// The process `window` belongs to.
pub fn process_of_window(window: WindowRef) -> u32 {
    process_of(to_hwnd(window))
}

/// `window`'s title now.
pub fn title(window: WindowRef) -> String {
    title_of(to_hwnd(window))
}

/// Whether `window` is minimized now.
pub fn is_minimized(window: WindowRef) -> bool {
    // SAFETY: plain Win32 call; a window gone since isn't.
    unsafe { IsIconic(to_hwnd(window)) }.as_bool()
}

/// The window that owns `window` at the top of its owners (a program's main window for its
/// dialog), `None` when it has no owner.
pub fn root_owner(window: WindowRef) -> Option<WindowRef> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor};
    let hwnd = to_hwnd(window);
    // SAFETY: plain Win32 call; a window gone since gives none.
    let root = unsafe { GetAncestor(hwnd, GA_ROOTOWNER) };
    (!root.is_invalid() && root != hwnd).then(|| to_ref(root))
}

/// The window in front now, `None` for none (the desktop, say).
pub fn foreground() -> Option<WindowRef> {
    // SAFETY: plain Win32 call.
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_invalid()).then(|| to_ref(hwnd))
}

/// Whether `window` covers its whole screen (a film, a game, a slide show, F11 in a browser): the
/// taskbar on that screen steps behind it then, as Windows' does. Neither the desktop nor a
/// maximized window counts, as they leave the taskbar its strip.
pub fn covers_its_screen(window: WindowRef) -> bool {
    let hwnd = to_hwnd(window);
    // SAFETY: plain Win32 calls; a window gone since fails them.
    if hwnd == unsafe { GetShellWindow() } || unsafe { IsZoomed(hwnd) }.as_bool() {
        return false;
    }
    let class = class_of(hwnd);
    if matches!(class.as_str(), "Progman" | "WorkerW") {
        return false;
    }
    let mut rect = RECT::default();
    // SAFETY: `rect` outlives the call.
    if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_err() {
        return false;
    }
    super::screens::screen_of_window(window).is_some_and(|screen| {
        let (left, top, right, bottom) = screen.whole;
        rect.left <= left && rect.top <= top && rect.right >= right && rect.bottom >= bottom
    })
}

pub(super) fn class_of(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    // SAFETY: `buffer` outlives the call; its length bounds what is written.
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(len).unwrap_or(0)])
}

/// Collects every top-level window (EnumWindows' callback).
///
/// # Safety
///
/// `lparam` is a pointer to the `Vec<HWND>` `listed` passed, alive for the enumeration.
unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: see above.
    let found = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    found.push(hwnd);
    true.into()
}

/// Whether Windows' taskbar would show `hwnd`.
fn shows_on_taskbar(hwnd: HWND) -> bool {
    // SAFETY: plain Win32 calls on a window EnumWindows gave; a window gone since fails them.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return false;
    }
    // SAFETY: as above.
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let has = |flag: u32| ex & isize::try_from(flag).unwrap_or(0) != 0;
    // SAFETY: as above.
    let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| !o.is_invalid());
    let listed = if has(WS_EX_APPWINDOW.0) {
        true
    } else {
        !owned && !has(WS_EX_TOOLWINDOW.0) && !has(WS_EX_NOACTIVATE.0)
    };
    listed && !cloaked(hwnd)
}

/// Whether the shell has cloaked `hwnd` (another virtual desktop, a suspended Store app).
fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    // SAFETY: `value` outlives the call and is as large as the attribute.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut value).cast(),
            u32::try_from(size_of::<u32>()).unwrap_or(4),
        )
    }
    .is_ok()
        && value != 0
}

fn title_of(hwnd: HWND) -> String {
    // SAFETY: plain Win32 call.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    let mut buffer = vec![0u16; usize::try_from(len).unwrap_or(0) + 1];
    // SAFETY: `buffer` outlives the call; its length bounds what is written.
    let read = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(read).unwrap_or(0)])
}

pub(super) fn process_of(hwnd: HWND) -> u32 {
    let mut process = 0u32;
    // SAFETY: `process` outlives the call.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut process)) };
    process
}

/// The program file of process `pid`.
pub(super) fn program_of(pid: u32) -> Option<PathBuf> {
    // SAFETY: plain Win32 call; the handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0u16; 1024];
    let mut len = u32::try_from(buffer.len()).unwrap_or(0);
    // SAFETY: `buffer` is writable for `len` characters; the handle has query access.
    let read = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &raw mut len,
        )
    };
    // SAFETY: the handle OpenProcess gave, closed once.
    let _ = unsafe { CloseHandle(process) };
    read.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &buffer[..len as usize],
    )))
}

/// The AppUserModelID set on `hwnd` (its property store), if any.
fn model_id_of(hwnd: HWND) -> Option<String> {
    let _com = Com::init().ok()?;
    // SAFETY: COM is initialized on this thread; a window gone since fails the call.
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd) }.ok()?;
    // SAFETY: a COM call on the store got above.
    let value = unsafe { store.GetValue(&PKEY_AppUserModel_ID) }.ok()?;
    // SAFETY: `value` is a PROPVARIANT the store filled; an empty one fails the call.
    let text = unsafe { PropVariantToStringAlloc(&raw const value) }.ok()?;
    let id = super::take_string(text)?;
    (!id.is_empty()).then_some(id)
}

/// What happened to a window, for the taskbar to follow (the shell's hook).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskEvent {
    /// A top-level window came.
    Created(WindowRef),
    /// One went.
    Destroyed(WindowRef),
    /// One came to the front (`None`: none of the taskbar's, the desktop say).
    Activated(Option<WindowRef>),
    /// One's title or icon changed.
    Redrawn(WindowRef),
    /// One asks for attention (its button flashes).
    Flashing(WindowRef),
    /// One moved to another screen.
    MovedScreen(WindowRef),
    /// The keyboard language of the window in front changed.
    Language,
}

/// The shell hook's codes (`HSHELL_*`); with the high bit, the "rude" activation and the flash.
mod hook {
    pub(super) const CREATED: usize = 1;
    pub(super) const DESTROYED: usize = 2;
    pub(super) const ACTIVATED: usize = 4;
    pub(super) const GETMINRECT: usize = 5;
    pub(super) const REDRAW: usize = 6;
    pub(super) const LANGUAGE: usize = 8;
    pub(super) const REPLACED: usize = 13;
    pub(super) const MONITOR: usize = 16;
    pub(super) const HIGH: usize = 0x8000;
}

/// Where each window's taskbar button is on the screen (physical pixels), by taskbar (its
/// screen's id): Windows minimizes a window into it and restores it out of it, asking the taskbar
/// (`HSHELL_GETMINRECT`), as its own taskbar's buttons are. Set by the taskbars as they draw.
static BUTTONS: parking_lot::Mutex<Vec<(isize, Buttons)>> = parking_lot::Mutex::new(Vec::new());

/// A taskbar's windows and their buttons' places.
type Buttons = Vec<(isize, RECT)>;

/// The taskbar on screen `bar` has its windows' buttons at these places (left, top, right,
/// bottom, the screen's physical pixels).
pub fn set_buttons(bar: isize, buttons: Vec<(WindowRef, (i32, i32, i32, i32))>) {
    let rects = buttons
        .into_iter()
        .map(|(w, (left, top, right, bottom))| {
            (
                w.raw(),
                RECT {
                    left,
                    top,
                    right,
                    bottom,
                },
            )
        })
        .collect();
    let mut all = BUTTONS.lock();
    all.retain(|(b, _)| *b != bar);
    all.push((bar, rects));
}

/// The button of `window` on any taskbar.
fn button_of(window: isize) -> Option<RECT> {
    let all = BUTTONS.lock();
    all.iter()
        .flat_map(|(_, rects)| rects.iter())
        .find(|(w, _)| *w == window)
        .map(|(_, rect)| *rect)
}

/// A rectangle of the screen in physical pixels: left, top, right, bottom.
pub type Place = (i32, i32, i32, i32);

/// Where a window is on the screen, for the overview of the windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPlace {
    /// Its whole rectangle, the invisible resize border with it: what a DWM picture of it fills.
    /// Minimized, where it comes back to.
    pub whole: Place,
    /// The part of it that shows (the whole, minimized).
    pub visible: Place,
    /// Minimized: its button on Arke's taskbar, `None` when it has none.
    pub minimized: Option<Option<Place>>,
}

/// Where `window` is on the screen; `None` when that can't be read (a window gone).
pub fn window_place(window: WindowRef) -> Option<WindowPlace> {
    use windows::Win32::Graphics::Dwm::DWMWA_EXTENDED_FRAME_BOUNDS;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
    };
    let hwnd = to_hwnd(window);
    let place = |r: RECT| (r.left, r.top, r.right, r.bottom);
    // SAFETY: plain Win32 call; a window gone since fails it.
    if unsafe { IsIconic(hwnd) }.as_bool() {
        let mut placement = WINDOWPLACEMENT {
            length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(0),
            ..Default::default()
        };
        // SAFETY: `placement` outlives the call, its length set.
        unsafe { GetWindowPlacement(hwnd, &raw mut placement) }.ok()?;
        // In workspace coordinates: from the main screen's work area, not the screen's corner.
        let screens = super::screens::screens();
        let main = screens.iter().find(|s| s.primary);
        let (dx, dy) = main.map_or((0, 0), |s| (s.work.0 - s.whole.0, s.work.1 - s.whole.1));
        let normal = placement.rcNormalPosition;
        let mut whole = (
            normal.left + dx,
            normal.top + dy,
            normal.right + dx,
            normal.bottom + dy,
        );
        // Maximized before it was minimized: it comes back filling its screen's work area.
        if placement.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0 {
            let (cx, cy) = (
                i32::midpoint(whole.0, whole.2),
                i32::midpoint(whole.1, whole.3),
            );
            if let Some(screen) = screens.iter().find(|s| {
                (s.whole.0..s.whole.2).contains(&cx) && (s.whole.1..s.whole.3).contains(&cy)
            }) {
                whole = screen.work;
            }
        }
        if whole.2 <= whole.0 || whole.3 <= whole.1 {
            return None;
        }
        let button = button_of(window.raw()).map(place);
        return Some(WindowPlace {
            whole,
            visible: whole,
            minimized: Some(button),
        });
    }
    let mut rect = RECT::default();
    // SAFETY: `rect` outlives the call.
    unsafe { GetWindowRect(hwnd, &raw mut rect) }.ok()?;
    let whole = place(rect);
    let mut frame = RECT::default();
    // SAFETY: `frame` outlives the call and its size is passed.
    let framed = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            u32::try_from(size_of::<RECT>()).unwrap_or(0),
        )
    }
    .is_ok();
    let visible = if framed { place(frame) } else { whole };
    (whole.2 > whole.0 && whole.3 > whole.1).then_some(WindowPlace {
        whole,
        visible,
        minimized: None,
    })
}

/// `SHELLHOOKINFO` (winuser.h): the window and the place, for `HSHELL_GETMINRECT`.
#[repr(C)]
struct ShellHookInfo {
    hwnd: HWND,
    rc: RECT,
}

/// `HSHELL_GETMINRECT`: Windows asks where a window being minimized or restored goes to or comes
/// from; `info` names the window and takes the place. Whether it was answered.
fn answer_min_rect(info: *mut ShellHookInfo) -> bool {
    if info.is_null() {
        return false;
    }
    // SAFETY: Windows hands the hook a valid `SHELLHOOKINFO` for this message, read and written
    // while it waits for the answer.
    let window = unsafe { (*info).hwnd }.0 as isize;
    let Some(rect) = button_of(window) else {
        return false;
    };
    // SAFETY: as above.
    unsafe { (*info).rc = rect };
    true
}

/// What a shell hook message (`code`, `window`) means for the taskbar.
fn event_of(code: usize, window: isize) -> Option<TaskEvent> {
    let target = WindowRef::from_raw(window);
    match code {
        hook::CREATED | hook::REPLACED => Some(TaskEvent::Created(target)),
        hook::DESTROYED => Some(TaskEvent::Destroyed(target)),
        c if c == hook::ACTIVATED || c == hook::ACTIVATED | hook::HIGH => {
            Some(TaskEvent::Activated((window != 0).then_some(target)))
        }
        hook::REDRAW => Some(TaskEvent::Redrawn(target)),
        c if c == hook::REDRAW | hook::HIGH => Some(TaskEvent::Flashing(target)),
        hook::MONITOR => Some(TaskEvent::MovedScreen(target)),
        hook::LANGUAGE => Some(TaskEvent::Language),
        _ => None,
    }
}

thread_local! {
    /// Where the hook window passes events on to, and the hook message's number.
    static HOOK_SINK: std::cell::Cell<Option<(flume::Sender<TaskEvent>, u32)>> =
        const { std::cell::Cell::new(None) };
}

/// Starts following the windows (the shell's hook, on a hidden window of a thread of its own);
/// what happens to them arrives on the returned channel.
pub fn watch_windows() -> flume::Receiver<TaskEvent> {
    let (tx, rx) = flume::unbounded();
    crate::spawn_thread("taskbar-hook", move || {
        if let Err(err) = run_hook(tx) {
            log::warn!("taskbar: windows unheard: {err}");
        }
    });
    rx
}

fn run_hook(events: flume::Sender<TaskEvent>) -> windows::core::Result<()> {
    let class = w!("ArkeTaskbarHook");
    // SAFETY: module handle of this exe; the class struct and its strings outlive the call.
    let instance = unsafe { GetModuleHandleW(None) }?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(hook_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..WNDCLASSW::default()
    };
    // SAFETY: wc is fully initialized.
    if unsafe { RegisterClassW(&raw const wc) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    // SAFETY: reads only the static name.
    let message = unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) };
    HOOK_SINK.with(|s| s.set(Some((events, message))));
    // Hidden and top-level (the shell hook takes only those), a tool window: never on a taskbar.
    // SAFETY: the class was registered above on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("Prostor taskbar windows"),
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
    // SAFETY: this thread's own window.
    if !unsafe { RegisterShellHookWindow(hwnd) }.as_bool() {
        return Err(windows::core::Error::from_thread());
    }
    let mut msg = MSG::default();
    // SAFETY: standard message loop for this thread's window.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
        // SAFETY: msg was filled in by GetMessageW.
        unsafe { DispatchMessageW(&raw const msg) };
    }
    Ok(())
}

/// The hook window's procedure.
///
/// # Safety
///
/// Called by Windows for this thread's window.
unsafe extern "system" fn hook_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let sink = HOOK_SINK.with(|s| {
        let sink = s.take();
        let copy = sink.as_ref().map(|(tx, m)| (tx.clone(), *m));
        s.set(sink);
        copy
    });
    if let Some((tx, message)) = sink
        && msg == message
    {
        // Where a window is minimized to: its button on Prostor's taskbar.
        if wparam.0 == hook::GETMINRECT && answer_min_rect(lparam.0 as *mut ShellHookInfo) {
            return LRESULT(1);
        }
        if let Some(event) = event_of(wparam.0, lparam.0) {
            let _ = tx.send(event);
        }
    }
    // SAFETY: default handling for every message of our own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The icon of app `app`, `px` pixels: an app with a model id from the Applications folder, a
/// program from its file. The model id comes from another program, so it is used in the shell's
/// parsing name only when it is one ([`is_model_id`]); otherwise the program's file gives it.
pub fn app_icon(app: &AppId, program: Option<&Path>, px: u32) -> Option<Thumbnail> {
    match app {
        AppId::Model(id) if is_model_id(id) => {
            crate::windows::icons::file_icon(Path::new(&format!("shell:AppsFolder\\{id}")), px)
                .or_else(|| program.and_then(|p| crate::windows::icons::file_icon(p, px)))
        }
        AppId::Model(_) => program.and_then(|p| crate::windows::icons::file_icon(p, px)),
        AppId::Program(path) => crate::windows::icons::file_icon(path, px),
    }
}

/// Whether `id` can be an AppUserModelID: at most 128 characters of letters, digits and
/// `. _ - !` (a Store app's is `PackageFamilyName!App`). Nothing else reaches a shell parsing name,
/// so a program can't point it at a path or another namespace (`..\`, `\\server\`, `C:`).
pub fn is_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '!'))
}

/// Lets any process bring its window forward (the taskbar's click hands that on, as the
/// launcher's window is the resident Arke's, another process).
pub fn let_others_forward() {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: plain Win32 call; refused when this process may not hand it on.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

/// A taskbar button's click on its window: forward, restored when minimized. When Windows refuses
/// the taskbar's process the foreground (its window doesn't take the focus, so Windows may not
/// count the click as its), an Alt press and release from it gives the right, as for
/// [`take_foreground`].
pub fn bring_forward(window: WindowRef) {
    let hwnd = to_hwnd(window);
    // SAFETY: plain Win32 calls; a window gone since fails them harmlessly.
    if unsafe { IsIconic(hwnd) }.as_bool() {
        // Not waited for: a program that doesn't answer (or runs as administrator) doesn't
        // hold the taskbar up.
        // SAFETY: as above.
        let _ = unsafe { ShowWindowAsync(hwnd, SW_RESTORE) };
    }
    // SAFETY: as above.
    if unsafe { SetForegroundWindow(hwnd) }.as_bool() && unsafe { GetForegroundWindow() } == hwnd {
        return;
    }
    let alt = [key(VK_MENU, false), key(VK_MENU, true)];
    // SAFETY: keyboard INPUTs, their size passed.
    let _ = unsafe { SendInput(&alt, i32::try_from(size_of::<INPUT>()).unwrap_or(0)) };
    // SAFETY: as above.
    let _ = unsafe { SetForegroundWindow(hwnd) };
}

/// Brings this process's `window` to the front with the keyboard (the launcher, opened by the
/// Windows key the taskbar's process heard): when Windows refuses, as it does a process the
/// user's last input didn't go to, an Alt press and release from this process gives it the right,
/// as launchers do.
pub fn take_foreground(window: WindowRef) {
    let hwnd = to_hwnd(window);
    // SAFETY: plain Win32 calls on this process's own window.
    if unsafe { SetForegroundWindow(hwnd) }.as_bool() && unsafe { GetForegroundWindow() } == hwnd {
        return;
    }
    let alt = [key(VK_MENU, false), key(VK_MENU, true)];
    // SAFETY: keyboard INPUTs, their size passed.
    let _ = unsafe { SendInput(&alt, i32::try_from(size_of::<INPUT>()).unwrap_or(0)) };
    // SAFETY: as above.
    let _ = unsafe { SetForegroundWindow(hwnd) };
}

/// A taskbar button's click on the window already in front: minimized, as Windows' button does.
pub fn minimize(window: WindowRef) {
    let hwnd = to_hwnd(window);
    // SAFETY: posts a message to another window; nothing is waited for.
    let posted = unsafe {
        PostMessageW(
            Some(hwnd),
            WM_SYSCOMMAND,
            WPARAM(SC_MINIMIZE as usize),
            LPARAM(0),
        )
    };
    // A window of a program run as administrator doesn't take this process's messages
    // (Windows' integrity levels): it is minimized the way Windows' own taskbar does it.
    if posted.is_err() {
        // SAFETY: plain Win32 call; nothing is waited for.
        let _ = unsafe { ShowWindowAsync(hwnd, SW_MINIMIZE) };
    }
}

/// "Close window" in a button's menu.
pub fn close(window: WindowRef) {
    // SAFETY: as above.
    let _ = unsafe { PostMessageW(Some(to_hwnd(window)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

/// A panel of Windows' own the taskbar opens: Windows still draws them all, reached through the keys
/// Windows gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    /// The Start menu (Win).
    Start,
    /// The Start button's own menu: Power, Device Manager, Terminal… (Win+X).
    StartButtonMenu,
    /// Search (Win+S).
    Search,
    /// Task view and the virtual desktops (Win+Tab).
    TaskView,
    /// Windows 11's quick settings: network, sound, brightness; Windows 10's action center (Win+A).
    QuickSettings,
    /// Windows 11's notifications and calendar (Win+N).
    Notifications,
    /// Windows 11's widgets (Win+W).
    Widgets,
    /// The date and the calendar (Win+Alt+D).
    Calendar,
    /// Every window minimized, and back again (Win+D).
    ShowDesktop,
}

impl Panel {
    /// The keys pressed with Win, in order.
    const fn keys(self) -> &'static [VIRTUAL_KEY] {
        match self {
            Self::Start => &[],
            Self::StartButtonMenu => &[VIRTUAL_KEY(b'X' as u16)],
            Self::Search => &[VIRTUAL_KEY(b'S' as u16)],
            Self::TaskView => &[VK_TAB],
            Self::QuickSettings => &[VIRTUAL_KEY(b'A' as u16)],
            Self::Notifications => &[VIRTUAL_KEY(b'N' as u16)],
            Self::Widgets => &[VIRTUAL_KEY(b'W' as u16)],
            Self::Calendar => &[VK_MENU, VIRTUAL_KEY(b'D' as u16)],
            Self::ShowDesktop => &[VIRTUAL_KEY(b'D' as u16)],
        }
    }
}

/// Opens (or, pressed again, closes) Windows' `panel`, as its keys would. Works while the taskbar's
/// process has just been clicked, as Windows lets the foreground's process send keys.
pub fn open_panel(panel: Panel) {
    if panel == Panel::Start {
        super::start_key::let_windows_start_open();
    }
    let with = panel.keys();
    let mut keys = vec![key(VK_LWIN, false)];
    keys.extend(with.iter().map(|&k| key(k, false)));
    keys.extend(with.iter().rev().map(|&k| key(k, true)));
    keys.push(key(VK_LWIN, true));
    // SAFETY: `keys` is a filled slice of keyboard INPUTs, its element size passed.
    let sent = unsafe { SendInput(&keys, i32::try_from(size_of::<INPUT>()).unwrap_or(0)) };
    if sent as usize != keys.len() {
        log::warn!(
            "taskbar: {panel:?} unopened: {}",
            windows::core::Error::from_thread()
        );
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                dwExtraInfo: super::start_key::ARKE_KEYS,
                ..Default::default()
            },
        },
    }
}

fn to_ref(hwnd: HWND) -> WindowRef {
    WindowRef::from_raw(hwnd.0 as isize)
}

fn to_hwnd(window: WindowRef) -> HWND {
    HWND(window.raw() as *mut core::ffi::c_void)
}

#[cfg(test)]
mod tests {
    use super::is_model_id;

    #[test]
    fn shell_hook_codes_map_to_events() {
        use super::{TaskEvent, event_of, hook};
        let w = crate::types::WindowRef::from_raw(42);
        assert_eq!(event_of(hook::CREATED, 42), Some(TaskEvent::Created(w)));
        assert_eq!(event_of(hook::DESTROYED, 42), Some(TaskEvent::Destroyed(w)));
        assert_eq!(
            event_of(hook::ACTIVATED | hook::HIGH, 42),
            Some(TaskEvent::Activated(Some(w)))
        );
        assert_eq!(
            event_of(hook::ACTIVATED, 0),
            Some(TaskEvent::Activated(None))
        );
        assert_eq!(
            event_of(hook::REDRAW | hook::HIGH, 42),
            Some(TaskEvent::Flashing(w))
        );
        assert_eq!(event_of(99, 42), None);
    }

    #[test]
    fn only_a_model_id_reaches_the_applications_folder() {
        assert!(is_model_id("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(is_model_id("Chrome"));
        assert!(is_model_id("Microsoft.Office.WINWORD.EXE.15"));
        assert!(!is_model_id(r"..\..\Windows"));
        assert!(!is_model_id(r"\\server\share\x"));
        assert!(!is_model_id("C:x"));
        assert!(!is_model_id("a/b"));
        assert!(!is_model_id("a b"));
        assert!(!is_model_id(""));
        assert!(!is_model_id(&"a".repeat(129)));
    }
}
