//! What Arke's own desktop (`arke.exe --desk`) needs from the shell: the desktop view's window,
//! the icons where the shell's view has them, and the wallpaper.
//!
//! Arke's desktop is a child window of the desktop view (`SHELLDLL_DefView`), laid over the
//! shell's icon list, so Show desktop, the wallpaper's layer and the order of windows stay the
//! shell's own. If Arke's desktop goes away, its window goes with it and the shell's icons show
//! again: nothing of the shell is hidden or changed. The shell keeps the layout: positions are read
//! from its view (`IFolderView`) and moves are written back to it, so the icons stand where Windows
//! has them, and stay there when Arke's desktop is off.

pub mod apps;
pub mod bar;
pub mod clock;
pub mod drop;
pub mod input;
pub mod laid;
pub mod pins;
pub mod previews;
pub mod screens;
pub mod start_key;
pub mod status;
pub mod tasks;
pub mod tray;
mod watch;

use std::path::{Path, PathBuf};

use std::os::windows::ffi::OsStrExt as _;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, PROPERTYKEY, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_DateModified, PKEY_ItemNameDisplay, PKEY_ItemTypeText, PKEY_Size,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IDispatch, IServiceProvider,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RegSetKeyValueW};
use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    _SVGIO, DESKTOP_WALLPAPER_POSITION, DWPOS_CENTER, DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH,
    DWPOS_TILE, DesktopWallpaper, FOLDERFLAGS, FOLDERVIEWMODE, FVM_ICON, FWF_AUTOARRANGE,
    FWF_NOICONS, FWF_SNAPTOGRID, IDesktopWallpaper, IEnumIDList, IFolderView, IFolderView2,
    IShellBrowser, IShellFolder, IShellView, IShellWindows, SHGDN_FORPARSING, SHGDN_NORMAL, SHGDNF,
    SID_STopLevelBrowser, SORT_ASCENDING, SORT_DESCENDING, SORTCOLUMN, SVGIO_ALLVIEW,
    SVGIO_FLAG_VIEWORDER, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows, StrRetToStrW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_PublicDesktop, KF_FLAG_DEFAULT, SEE_MASK_INVOKEIDLIST,
    SEE_MASK_NOASYNC, SHBindToParent, SHELLEXECUTEINFOW, SHGDN_FOREDITING, SHGDN_INFOLDER,
    SHGetKnownFolderPath, SHParseDisplayName, SVSI_POSITIONITEM, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, EVENT_OBJECT_FOCUS, GA_ROOT, GetAncestor, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SW_SHOWNORMAL,
    SendMessageTimeoutW, SetForegroundWindow, WINEVENT_OUTOFCONTEXT, WindowFromPoint,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetWindowLongPtrW, HWND_TOP,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetParent, SetWindowLongPtrW, SetWindowPos,
    WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_EX_TOPMOST,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::{Interface, PCWSTR, PWSTR, w};

use crate::types::WindowRef;
use crate::windows::fileops::Com;
pub use watch::{DeskChange, watch};

/// One icon on the desktop, as the shell's view has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeskItem {
    /// The name shown under the icon.
    pub name: String,
    /// The shell's parsing name: a file system path, or `::{CLSID}` for the Recycle Bin, This PC
    /// and the other shell items.
    pub parsing: String,
    /// The item's top left corner in the view, in physical pixels.
    pub at: (i32, i32),
    /// What a drop on it does.
    pub kind: ItemKind,
}

/// What kind of item a desktop item is, for what a drop on it does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemKind {
    /// A file system folder: files dropped on it go into it.
    Folder,
    /// The Recycle Bin: files dropped on it are deleted to it.
    RecycleBin,
    /// A program or a shortcut to one: files dropped on it are opened with it.
    Program,
    /// Anything else: a drop on it is a drop on the desktop.
    #[default]
    Other,
}

/// The Recycle Bin's parsing name.
pub const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

/// What kind of item `parsing` (with the shell's attributes `attributes`) is.
fn kind_of(parsing: &str, attributes: u32) -> ItemKind {
    if parsing.eq_ignore_ascii_case(RECYCLE_BIN) {
        return ItemKind::RecycleBin;
    }
    let folder = attributes & SFGAO_FOLDER.0 != 0
        && attributes & SFGAO_FILESYSTEM.0 != 0
        // A zip is a folder to the shell, and a file (a stream) too.
        && attributes & SFGAO_STREAM.0 == 0;
    if folder {
        return ItemKind::Folder;
    }
    let program = std::path::Path::new(parsing)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            ["exe", "lnk", "bat", "cmd", "com"]
                .iter()
                .any(|p| e.eq_ignore_ascii_case(p))
        });
    if program {
        ItemKind::Program
    } else {
        ItemKind::Other
    }
}

/// The desktop's icons and how the shell's view lays them out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeskLayout {
    /// The icons, in the view's order.
    pub items: Vec<DeskItem>,
    /// One icon's cell (the step between neighbouring icons), in physical pixels.
    pub spacing: (i32, i32),
    /// The size the view draws icons at, as the view reports it (0: unknown).
    pub icon_size: i32,
}

/// How the wallpaper picture is placed on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WallpaperFit {
    /// At its own size, in the middle.
    Center,
    /// At its own size, repeated.
    Tile,
    /// Stretched to the screen, its shape lost.
    Stretch,
    /// As large as fits whole, bars around it.
    Fit,
    /// Covering the screen, the overflow cut off.
    #[default]
    Fill,
    /// One picture across all screens.
    Span,
}

/// One screen's part of the wallpaper.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenWallpaper {
    /// The screen, in physical pixels of the virtual screen: left, top, width, height.
    pub rect: (i32, i32, i32, i32),
    /// Its picture (each screen can have its own); `None`: the plain color.
    pub picture: Option<PathBuf>,
}

/// The desktop's wallpaper.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wallpaper {
    /// Every screen with its picture.
    pub screens: Vec<ScreenWallpaper>,
    /// How the pictures are placed (one setting for all screens, as in Windows).
    pub fit: WallpaperFit,
    /// The color around (or instead of) the pictures, as red, green, blue.
    pub background: (u8, u8, u8),
}

/// The desktop view's window (`SHELLDLL_DefView`): under Progman, or under one of the WorkerW
/// windows, where the shell moves it once a wallpaper slideshow or an animated wallpaper ran.
/// `None` while Explorer isn't running.
pub fn desk_view() -> Option<WindowRef> {
    // SAFETY: FindWindowW reads only the static class name.
    let progman = unsafe { FindWindowW(w!("Progman"), PCWSTR::null()) }.ok()?;
    if let Some(view) = child_of_class(progman, w!("SHELLDLL_DefView")) {
        return Some(to_ref(view));
    }
    let mut after: Option<HWND> = None;
    loop {
        // SAFETY: reads only the static class name; `after` is a window this loop got from
        // FindWindowExW.
        let worker = unsafe { FindWindowExW(None, after, w!("WorkerW"), PCWSTR::null()) }.ok()?;
        if worker.is_invalid() {
            return None;
        }
        if let Some(view) = child_of_class(worker, w!("SHELLDLL_DefView")) {
            return Some(to_ref(view));
        }
        after = Some(worker);
    }
}

/// Makes `window` (Arke's desktop, a top-level window of this process) a child of the desktop view
/// `view`, laid over the shell's icon list and as large as the view. Called again when the view
/// changes size; harmless when it is in place already. Whether it went in.
pub fn embed(window: WindowRef, view: WindowRef) -> bool {
    let child = to_hwnd(window);
    let parent = to_hwnd(view);
    let drop_style = isize::try_from(
        WS_POPUP.0
            | WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_SYSMENU.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0,
    )
    .unwrap_or(0);
    let add_style =
        isize::try_from(WS_CHILD.0 | WS_CLIPSIBLINGS.0 | WS_CLIPCHILDREN.0).unwrap_or(0);
    // SAFETY: reads the style of a window this process created.
    let style = unsafe { GetWindowLongPtrW(child, GWL_STYLE) };
    // SAFETY: sets the style of this process's own window.
    unsafe { SetWindowLongPtrW(child, GWL_STYLE, (style & !drop_style) | add_style) };
    let drop_ex = isize::try_from(WS_EX_TOPMOST.0 | WS_EX_APPWINDOW.0).unwrap_or(0);
    // SAFETY: as above.
    let ex = unsafe { GetWindowLongPtrW(child, GWL_EXSTYLE) };
    // SAFETY: as above.
    unsafe { SetWindowLongPtrW(child, GWL_EXSTYLE, ex & !drop_ex) };
    // SAFETY: both windows exist; the child is this process's own window.
    if unsafe { SetParent(child, Some(parent)) }.is_err() {
        // Not a child after all: its own styles back, or it would be a child of nothing.
        // SAFETY: this process's own window, as above.
        unsafe { SetWindowLongPtrW(child, GWL_STYLE, style) };
        // SAFETY: as above.
        unsafe { SetWindowLongPtrW(child, GWL_EXSTYLE, ex) };
        return false;
    }
    keep_menus_here(child);
    // Files dragged in from other programs: this window takes them and hands them to the shell
    // (`drop.rs`); the shell's own target is on its icon list, a sibling OLE never reaches.
    drop::take_drops(window);
    pop_list_tooltip(parent);
    let Some((width, height)) = client_size(view) else {
        return false;
    };
    // SAFETY: positions this process's own window inside its new parent's client area.
    unsafe {
        SetWindowPos(
            child,
            Some(HWND_TOP),
            0,
            0,
            width,
            height,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    }
    .is_ok()
}

/// Sizes `window`, already in the desktop view `view` ([`embed`]), to the view again: the screens
/// changed. Only a move and size, so it can be called from any thread: the calls wait for nothing
/// of this process's UI thread but its own window's messages, which that thread answers while it
/// waits for messages, and Explorer, busy laying the icons out after the change, can keep them
/// waiting for seconds (13 s in the test machine) without the desktop and the taskbars standing
/// still. A fit that took long is logged. Whether it fitted.
pub fn fit_into_view(window: WindowRef, view: WindowRef) -> bool {
    let started = std::time::Instant::now();
    let Some((width, height)) = client_size(view) else {
        return false;
    };
    // SAFETY: positions this process's own window inside its parent's client area.
    let fitted = unsafe {
        SetWindowPos(
            to_hwnd(window),
            Some(HWND_TOP),
            0,
            0,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    }
    .is_ok();
    let took = started.elapsed();
    if took > std::time::Duration::from_millis(250) {
        log::info!(
            "desktop: fitting the desktop to the view ({width} x {height}) took {} ms",
            took.as_millis()
        );
    }
    fitted
}

/// Deletes the desktop's items `paths` as the shell's desktop does on Delete (to the Recycle Bin)
/// or Shift+Delete (`permanent`): Windows' own confirmation, as the user set it, its progress and
/// its messages, owned by `owner`. Blocks until done: a background thread's work. Whether it ran
/// (cancelled counts as run).
pub fn delete_items(
    paths: &[std::path::PathBuf],
    permanent: bool,
    owner: Option<WindowRef>,
) -> bool {
    use windows::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, SHFILEOPSTRUCTW, SHFileOperationW};
    if paths.is_empty() {
        return false;
    }
    // The list: each path NUL-terminated, one more NUL at the end.
    let mut from: Vec<u16> = Vec::new();
    for path in paths {
        from.extend(path.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: owner.map_or_else(HWND::default, to_hwnd),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: if permanent { 0 } else { FOF_ALLOWUNDO.0 as u16 },
        ..Default::default()
    };
    // SAFETY: `from` is double-NUL terminated and outlives the call; `op` is filled for FO_DELETE.
    let code = unsafe { SHFileOperationW(&raw mut op) };
    if code != 0 {
        log::warn!("desktop: delete failed ({code:#x})");
    }
    code == 0
}

/// A child window's unhandled `WM_CONTEXTMENU` goes to its parent: embedded, Arke's desktop
/// handed every right click to the shell's view under it too, which showed its own menu for a
/// moment before Arke's. This window keeps the message (Arke shows its menu on the click itself).
/// Harmless when done again.
fn keep_menus_here(window: HWND) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    /// This subclass's id.
    const KEEP_MENUS: usize = 0x4D45_4E55;
    // SAFETY: this process's own window, on the thread that made it; the procedure lives as long
    // as the process.
    if !unsafe { SetWindowSubclass(window, Some(menus_stay), KEEP_MENUS, 0) }.as_bool() {
        log::warn!("desktop: the shell's menu may show for a moment on a right click");
    }
}

/// The subclass of [`keep_menus_here`]: `WM_CONTEXTMENU` stops here, the rest goes on.
///
/// # Safety
///
/// Called by Windows for the subclassed window, with its message.
unsafe extern "system" fn menus_stay(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    use windows::Win32::UI::Shell::DefSubclassProc;
    use windows::Win32::UI::WindowsAndMessaging::WM_CONTEXTMENU;
    if message == WM_CONTEXTMENU {
        return LRESULT(0);
    }
    // SAFETY: passes the message on along the window's procedures.
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

/// Opens a desktop item (`parsing`: its parsing name, a path or `::{CLSID}`) as double-clicking it
/// on the shell's desktop does: its default command, through its item id, so shortcuts, folders
/// (and whatever handles folders), the Recycle Bin and the other shell items all go where the
/// shell sends them. Whether it was started.
pub fn open(parsing: &str) -> bool {
    open_with_verb(parsing, None)
}

/// [`open`], as administrator (the `runas` verb: Windows asks for consent).
pub fn open_as_admin(parsing: &str) -> bool {
    open_with_verb(parsing, Some(w!("runas")))
}

fn open_with_verb(parsing: &str, verb: Option<PCWSTR>) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    let name = arke_core::wide(parsing);
    let mut id: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated and outlives the call; `id` receives an item id we free.
    if unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut id, 0, None) }.is_err()
        || id.is_null()
    {
        return false;
    }
    let id = ChildId(id);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC,
        nShow: SW_SHOWNORMAL.0,
        lpIDList: id.0.cast(),
        lpVerb: verb.unwrap_or(PCWSTR::null()),
        ..Default::default()
    };
    // What opens comes up in another process: let it come to the front. Ignored when this
    // process may not hand that on itself.
    // SAFETY: plain Win32 call.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    // SAFETY: the item id (only read) stays valid for the call.
    unsafe { ShellExecuteExW(&raw mut info) }.is_ok()
}

/// Whether this is Windows 10 (a build before 22000): its sound and network have flyouts of
/// their own on the taskbar, and Win+A is its action center, not quick settings.
pub fn windows_10() -> bool {
    static TEN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TEN.get_or_init(|| {
        crate::windows::read_reg_string(
            windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "CurrentBuildNumber",
        )
        .and_then(|build| build.trim().parse::<u32>().ok())
        .is_some_and(|build| build < 22_000)
    })
}

/// Windows' volume slider (the flyout `SndVol.exe -f` shows), placed by the pointer as Windows
/// 10's taskbar places it by its sound icon (the click on it was just made). Whether it started.
pub fn open_volume_flyout() -> bool {
    use std::os::windows::process::CommandExt as _;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut at = POINT::default();
    // SAFETY: `at` outlives the call.
    if unsafe { GetCursorPos(&raw mut at) }.is_err() {
        return false;
    }
    let x = u32::try_from(at.x.max(0)).unwrap_or(0) & 0xFFFF;
    let y = u32::try_from(at.y.max(0)).unwrap_or(0) & 0xFFFF;
    let Ok(child) = std::process::Command::new("SndVol.exe")
        .args(["-f", &((y << 16) | x).to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return false;
    };
    // SndVol places its slider by the taskbar it asks the notification area about, which is
    // Prostor's: it came out at the screen's top left. It goes where Windows 10 puts it, above the
    // taskbar by the sound icon, once its window is there.
    let pid = child.id();
    crate::spawn_thread("volume-flyout", move || {
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            if let Some(flyout) = window_of_process(pid, "#32770") {
                place_above_taskbar(flyout, at);
                return;
            }
        }
    });
    true
}

/// A visible top-level window of process `pid` with the class `class`.
fn window_of_process(pid: u32, class: &str) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible,
    };
    struct Search<'a> {
        pid: u32,
        class: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: `data` is the `Search` passed below, alive while EnumWindows runs.
        let search = unsafe { &mut *(data.0 as *mut Search<'_>) };
        let mut pid = 0u32;
        // SAFETY: plain Win32 call on a window handle Windows handed over; `pid` outlives it.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        // SAFETY: as above.
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if pid != search.pid || !visible {
            return true.into();
        }
        let mut name = [0u16; 64];
        // SAFETY: `name` outlives the call; its length bounds what is written.
        let len = unsafe { GetClassNameW(hwnd, &mut name) };
        let name = String::from_utf16_lossy(&name[..usize::try_from(len).unwrap_or(0)]);
        if name == search.class {
            search.found = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut search = Search {
        pid,
        class,
        found: None,
    };
    // SAFETY: `visit` only reads `search` through the pointer for the call.
    let _ = unsafe {
        EnumWindows(
            Some(visit),
            LPARAM(std::ptr::from_mut(&mut search) as isize),
        )
    };
    search.found
}

/// Puts `window` above the taskbar of the screen at `at`, its right edge by `at` (kept on the
/// screen), as Windows 10 places its flyouts.
fn place_above_taskbar(window: HWND, at: POINT) {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };
    let mut rect = RECT::default();
    // SAFETY: `rect` outlives the call; a window that is gone fails it.
    if unsafe { GetWindowRect(window, &raw mut rect) }.is_err() {
        return;
    }
    // SAFETY: plain Win32 call on a point.
    let monitor = unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(0),
        ..MONITORINFO::default()
    };
    // SAFETY: `info` is sized and outlives the call.
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return;
    }
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    let work = info.rcWork;
    let x = (at.x - width / 2).clamp(work.left, (work.right - width).max(work.left));
    let y = (work.bottom - height).max(work.top);
    // SAFETY: moves the slider's window, as its own taskbar would place it.
    let _ = unsafe {
        SetWindowPos(
            window,
            None,
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
        )
    };
}

/// Opens `uri` (`ms-settings:display`, a web address) with what handles it.
pub fn open_uri(uri: &str) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    let file = arke_core::wide(uri);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: plain Win32 call.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    // SAFETY: `file` is NUL-terminated and outlives the call.
    unsafe { ShellExecuteExW(&raw mut info) }.is_ok()
}

/// Opens `files` with the program `program` (or the shortcut to one), as files dropped on its icon
/// are: each path quoted, in order.
pub fn open_with_files(program: &Path, files: &[PathBuf]) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    let arguments = files
        .iter()
        .map(|f| format!("\"{}\"", f.display()))
        .collect::<Vec<_>>()
        .join(" ");
    let file = arke_core::wide(program.as_os_str());
    let parameters = arke_core::wide(&arguments);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: plain Win32 call.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { ShellExecuteExW(&raw mut info) }.is_ok()
}

/// The user's desktop folder (where new files and pasted ones go).
pub fn desktop_folder() -> Option<PathBuf> {
    // SAFETY: plain Win32 call; the returned string is ours to free (`take_string`).
    let path = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) }.ok()?;
    take_string(path).map(PathBuf::from)
}

/// The folders the desktop shows the files of: the user's desktop and the public one.
pub fn desktop_folders() -> Vec<PathBuf> {
    [FOLDERID_Desktop, FOLDERID_PublicDesktop]
        .iter()
        .filter_map(|id| {
            // SAFETY: plain Win32 call; the returned string is ours to free (`take_string`).
            let path = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
            take_string(path).map(PathBuf::from)
        })
        .collect()
}

/// An item's parent folder and its id in it, for its names: the item parsed from `parsing` and
/// bound to its parent in this process (the user's and the public desktop's items alike).
fn in_parent(parsing: &str) -> Option<(IShellFolder, ItemId, *const ITEMIDLIST)> {
    let name = arke_core::wide(parsing);
    let mut id: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated and outlives the call; `id` receives an id we free.
    unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut id, 0, None) }.ok()?;
    if id.is_null() {
        return None;
    }
    let id = ItemId(ChildId(id));
    let mut last: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `id` is a full item id; `last` points into it (not ours to free), valid while `id`
    // lives, which the caller keeps alongside.
    let parent: IShellFolder = unsafe { SHBindToParent(id.0.0, Some(&raw mut last)) }.ok()?;
    (!last.is_null()).then_some((parent, id, last.cast_const()))
}

/// A full item id, kept while its last part is used.
struct ItemId(ChildId);

/// The name an item is renamed from, as the shell edits it: without the extension when extensions
/// are hidden.
pub fn edit_name(parsing: &str) -> Option<String> {
    let _com = Com::init().ok()?;
    let (parent, _id, last) = in_parent(parsing)?;
    display_name(&parent, last, SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FOREDITING.0))
}

/// The desktop item `parsing` is, standing at `at` (the view's physical pixels), as [`layout`]
/// would list it: for an item the desktop just made that the shell's view doesn't show yet (in a
/// slow PC it learns of a new file seconds later).
pub fn item_at(parsing: &str, at: (i32, i32)) -> Option<DeskItem> {
    let _com = Com::init().ok()?;
    let (parent, _id, last) = in_parent(parsing)?;
    let name = display_name(&parent, last, SHGDNF(SHGDN_INFOLDER.0 | SHGDN_NORMAL.0))?;
    let mut attributes = (SFGAO_FOLDER | SFGAO_FILESYSTEM | SFGAO_STREAM).0;
    // SAFETY: `last` is the item's id in `parent`, alive with `_id`; `attributes` outlives the call.
    if unsafe { parent.GetAttributesOf(&[last], &raw mut attributes) }.is_err() {
        attributes = 0;
    }
    Some(DeskItem {
        kind: kind_of(parsing, attributes),
        name,
        parsing: parsing.to_owned(),
        at,
    })
}

/// Renames an item as the shell's desktop does (`new` is the edited name: the shell keeps a hidden
/// extension). The item's parsing name after it, or why not.
pub fn rename(parsing: &str, new: &str, owner: Option<WindowRef>) -> Result<String, String> {
    let _com = Com::init().map_err(|e| e.to_string())?;
    let (parent, _id, last) = in_parent(parsing).ok_or_else(|| "not found".to_owned())?;
    let name = arke_core::wide(new);
    let mut renamed: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `last` is the item's id in `parent`; `name` is NUL-terminated; `renamed` receives an
    // id we free. The owner window parents any message the shell shows (name taken, ...).
    unsafe {
        parent.SetNameOf(
            owner.map(to_hwnd),
            last,
            PCWSTR(name.as_ptr()),
            SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FOREDITING.0),
            Some(&raw mut renamed),
        )
    }
    .map_err(|e| e.message())?;
    if renamed.is_null() {
        return Ok(parsing.to_owned());
    }
    let renamed = ChildId(renamed);
    Ok(display_name(&parent, renamed.0, SHGDN_FORPARSING).unwrap_or_else(|| parsing.to_owned()))
}

/// Gives `window` (Arke's desktop, a child of the shell's) the keyboard, as a click on the shell's
/// desktop does: the desktop comes to the front (a press in a client area doesn't activate the
/// window by itself) and the keys go to this window.
pub fn take_keyboard(window: WindowRef) {
    let hwnd = to_hwnd(window);
    // SAFETY: plain Win32 calls; `hwnd` is this process's own window.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    // SAFETY: as above.
    let front = unsafe { GetForegroundWindow() };
    if !root.is_invalid() && front != root {
        // SAFETY: as above. Allowed: this thread has just been given the click.
        let _ = unsafe { SetForegroundWindow(root) };
    }
    // SAFETY: as above.
    let _ = unsafe { SetFocus(Some(hwnd)) };
}

thread_local! {
    /// While a [`KeyboardKeeper`] lives on this thread: the shell's icon list and Arke's desktop.
    static KEEPING: std::cell::Cell<Option<(isize, isize)>> = const { std::cell::Cell::new(None) };
}

/// Keeps the keyboard on Arke's desktop while the shell's desktop has it: whenever the shell gives
/// it to its own icon list under Arke's (a click activates the desktop, Alt+Tab, Win+D, a window
/// closing), it goes on to Arke's window. Dropping it stops that.
pub struct KeyboardKeeper(HWINEVENTHOOK, (isize, isize));

impl Drop for KeyboardKeeper {
    fn drop(&mut self) {
        // Not a newer keeper's (made for a new desktop window before this one went).
        KEEPING.with(|k| {
            if k.get() == Some(self.1) {
                k.set(None);
            }
        });
        // SAFETY: the hook was set by `keep_keyboard` on this thread and is unhooked once.
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

/// Starts a [`KeyboardKeeper`] for Arke's desktop `window` laid over the shell's desktop view
/// `view`, on the calling thread (the UI thread, which has a message loop). Only the shell's
/// thread that owns the icon list is watched. `None` when the list isn't there.
pub fn keep_keyboard(window: WindowRef, view: WindowRef) -> Option<KeyboardKeeper> {
    let list = child_of_class(to_hwnd(view), w!("SysListView32"))?;
    let mut process = 0u32;
    // SAFETY: `list` is a window FindWindowEx returned; `process` outlives the call.
    let thread = unsafe { GetWindowThreadProcessId(list, Some(&raw mut process)) };
    if thread == 0 {
        return None;
    }
    let keeping = (list.0 as isize, window.raw());
    let before = KEEPING.with(|k| k.replace(Some(keeping)));
    // SAFETY: an out-of-context hook: Windows posts the events to this thread, which pumps
    // messages, and calls `on_focus` from it; nothing is loaded into the shell's process.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_FOCUS,
            EVENT_OBJECT_FOCUS,
            None,
            Some(on_focus),
            process,
            thread,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_invalid() {
        KEEPING.with(|k| k.set(before));
        return None;
    }
    Some(KeyboardKeeper(hook, keeping))
}

/// The keyboard went somewhere in the shell's desktop thread: from its icon list, on to Arke's
/// desktop.
///
/// # Safety
///
/// Called by Windows for the hook `keep_keyboard` set, on that thread.
unsafe extern "system" fn on_focus(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let Some((list, desk)) = KEEPING.with(std::cell::Cell::get) else {
        return;
    };
    if hwnd.0 as isize == list {
        // SAFETY: plain Win32 call on this process's own window; the desktop's thread shares its
        // input with the shell's.
        let _ = unsafe { SetFocus(Some(HWND(desk as *mut core::ffi::c_void))) };
    }
}

/// Whether the window under the cursor belongs to the desktop (Arke's or the shell's: Progman,
/// a WorkerW, the desktop view): a drag there stays the desktop's own, one over any other
/// program's window is that program's.
pub fn desktop_at_cursor() -> bool {
    let mut at = POINT::default();
    // SAFETY: `at` outlives the call.
    if unsafe { GetCursorPos(&raw mut at) }.is_err() {
        return true;
    }
    // SAFETY: plain Win32 call.
    let under = unsafe { WindowFromPoint(at) };
    if under.is_invalid() {
        return true;
    }
    // SAFETY: as above; `under` is a window WindowFromPoint returned.
    let root = unsafe { GetAncestor(under, GA_ROOT) };
    let mut class = [0u16; 64];
    // SAFETY: `class` outlives the call; its length bounds what is written.
    let len = unsafe { GetClassNameW(root, &mut class) };
    let class = String::from_utf16_lossy(&class[..usize::try_from(len).unwrap_or(0)]);
    class == "Progman" || class == "WorkerW"
}

/// Whether the desktop is the window in front: the shell's (Progman, a WorkerW) that Prostor's
/// desktop lies in, or nothing in front at all. Another program's window in front says the user
/// went on to it.
pub fn desktop_in_front() -> bool {
    // SAFETY: plain Win32 call.
    let front = unsafe { GetForegroundWindow() };
    if front.is_invalid() {
        return true;
    }
    // SAFETY: as above; `front` is a window GetForegroundWindow returned.
    let root = unsafe { GetAncestor(front, GA_ROOT) };
    let mut class = [0u16; 64];
    // SAFETY: `class` outlives the call; its length bounds what is written.
    let len = unsafe { GetClassNameW(root, &mut class) };
    let class = String::from_utf16_lossy(&class[..usize::try_from(len).unwrap_or(0)]);
    class == "Progman" || class == "WorkerW"
}

/// Whether `window` has the keyboard now (another window was clicked, Alt+Tab...).
pub fn has_keyboard(window: WindowRef) -> bool {
    // SAFETY: plain Win32 call; the desktop's thread shares its input with the shell's.
    let focus = unsafe { GetFocus() };
    focus == to_hwnd(window)
}

/// Whether Windows draws the marquee translucent ("Show translucent selection rectangle" in the
/// performance options, on unless "Adjust for best performance" turned it off); otherwise it is a
/// dotted outline.
pub fn translucent_marquee() -> bool {
    crate::windows::read_reg_dword(
        windows::Win32::System::Registry::HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced",
        "ListviewAlphaSelect",
    )
    .is_none_or(|v| v != 0)
}

/// Closes the tooltip of the shell's icon list under Arke's desktop: covered, the list never hears
/// the pointer leave, so a tooltip it showed would stay. Asks with a short timeout, so a shell
/// that hangs doesn't hang the desktop.
fn pop_list_tooltip(view: HWND) {
    /// `LVM_GETTOOLTIPS`: the list's tooltip window.
    const LVM_GETTOOLTIPS: u32 = 0x1000 + 78;
    /// `TTM_POP`: hide the tooltip.
    const TTM_POP: u32 = 0x0400 + 28;
    let Some(list) = child_of_class(view, w!("SysListView32")) else {
        return;
    };
    let mut tooltip = 0usize;
    // SAFETY: a message without pointers to another process's window; `tooltip` outlives the call.
    let asked = unsafe {
        SendMessageTimeoutW(
            list,
            LVM_GETTOOLTIPS,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            200,
            Some(&raw mut tooltip),
        )
    };
    if asked.0 == 0 || tooltip == 0 {
        return;
    }
    let tooltip = HWND(tooltip as *mut core::ffi::c_void);
    let mut ignored = 0usize;
    // SAFETY: as above.
    let _ = unsafe {
        SendMessageTimeoutW(
            tooltip,
            TTM_POP,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            200,
            Some(&raw mut ignored),
        )
    };
}

/// The size of `window`'s client area, in physical pixels.
pub fn client_size(window: WindowRef) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    // SAFETY: `rect` outlives the call; a window that is gone fails the call.
    unsafe { GetClientRect(to_hwnd(window), &raw mut rect) }.ok()?;
    Some((rect.right - rect.left, rect.bottom - rect.top))
}

/// The desktop's icons where the shell's view has them, with its spacing and icon size. `None`
/// when the desktop view isn't there (Explorer not running) or doesn't answer.
pub fn layout() -> Option<DeskLayout> {
    let _com = Com::init().ok()?;
    let view = folder_view().ok()?;
    // SAFETY: a COM call on the view got above, on this thread.
    let folder: IShellFolder = unsafe { view.GetFolder() }.ok()?;
    // In the view's order (as Home, End and Shift+click go), not the folder's.
    let order = _SVGIO(SVGIO_ALLVIEW.0 | SVGIO_FLAG_VIEWORDER.0);
    // SAFETY: as above.
    let list: IEnumIDList = unsafe { view.Items(order) }.ok()?;
    let mut items = Vec::new();
    loop {
        let mut one = [std::ptr::null_mut::<ITEMIDLIST>()];
        let mut fetched = 0u32;
        // SAFETY: `one` and `fetched` outlive the call; the item id written is ours to free.
        let hr = unsafe { list.Next(&mut one, Some(&raw mut fetched)) };
        if hr != S_OK || fetched == 0 || one[0].is_null() {
            break;
        }
        let id = ChildId(one[0]);
        // SAFETY: `id` is a live item id of this view's folder.
        let at = unsafe { view.GetItemPosition(id.0) }.unwrap_or_default();
        let name = display_name(&folder, id.0, SHGDN_NORMAL);
        let parsing = display_name(&folder, id.0, SHGDN_FORPARSING);
        if let (Some(name), Some(parsing)) = (name, parsing) {
            let mut attributes = (SFGAO_FOLDER | SFGAO_FILESYSTEM | SFGAO_STREAM).0;
            // SAFETY: `id` is a live item id of this folder; `attributes` outlives the call.
            if unsafe { folder.GetAttributesOf(&[id.0.cast_const()], &raw mut attributes) }.is_err()
            {
                attributes = 0;
            }
            items.push(DeskItem {
                kind: kind_of(&parsing, attributes),
                name,
                parsing,
                at: (at.x, at.y),
            });
        }
    }
    let mut spacing = POINT::default();
    // SAFETY: `spacing` outlives the call.
    if unsafe { view.GetSpacing(&raw mut spacing) }.is_err() {
        spacing = POINT::default();
    }
    let mut icon_size = 0i32;
    if let Ok(view2) = view.cast::<IFolderView2>() {
        let mut mode = FOLDERVIEWMODE::default();
        // SAFETY: `mode` and `icon_size` outlive the call.
        if unsafe { view2.GetViewModeAndIconSize(&raw mut mode, &raw mut icon_size) }.is_err() {
            icon_size = 0;
        }
    }
    Some(DeskLayout {
        items,
        spacing: (spacing.x, spacing.y),
        icon_size,
    })
}

/// Makes `path` the desktop's picture on every screen, as Windows' "Set as desktop background"
/// does, and tells every window (Prostor's desktop among them) with Windows' own notice of it:
/// the shell's menu command left Prostor's desktop showing the old one (Artur, 14.12), and ran
/// through a menu that could expire. Whether Windows took it.
pub fn set_wallpaper(path: &std::path::Path) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW,
    };
    let mut wide = arke_core::wide(path.as_os_str());
    // SAFETY: `wide` is a NUL-terminated path that outlives the call, which only reads it.
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_mut_ptr().cast()),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
    .is_ok()
}

/// The wallpaper: every screen with its picture, how the pictures are placed, and the background
/// color. When Windows composes a screen's picture itself (Windows spotlight, a slideshow), the
/// composed file it shows (`TranscodedWallpaper`) stands in for it.
pub fn wallpaper() -> Option<Wallpaper> {
    let _com = Com::init().ok()?;
    // SAFETY: COM is initialized on this thread.
    let desktop: IDesktopWallpaper =
        unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }.ok()?;
    // A plain color has no picture: the composed file left from a picture before would show
    // instead of it.
    let solid_color = solid_color_background();
    // SAFETY: a COM call on the object got above.
    let count = unsafe { desktop.GetMonitorDevicePathCount() }.unwrap_or(0);
    let mut screens = Vec::new();
    for index in 0..count {
        // SAFETY: as above; the index is below the count the object gave.
        let Some(id) = unsafe { desktop.GetMonitorDevicePathAt(index) }
            .ok()
            .and_then(take_string)
        else {
            continue;
        };
        let wide_id = arke_core::wide(&id);
        let id_ptr = PCWSTR(wide_id.as_ptr());
        // SAFETY: `wide_id` is NUL-terminated and outlives the call. A screen that is attached
        // but off has no rectangle and is left out.
        let Ok(rect) = (unsafe { desktop.GetMonitorRECT(id_ptr) }) else {
            continue;
        };
        if rect.right <= rect.left || rect.bottom <= rect.top {
            continue;
        }
        // SAFETY: as above.
        let picture = unsafe { desktop.GetWallpaper(id_ptr) }
            .ok()
            .and_then(take_string)
            .and_then(existing_picture)
            .or_else(|| (!solid_color).then(transcoded_wallpaper).flatten());
        screens.push(ScreenWallpaper {
            rect: (
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ),
            picture,
        });
    }
    // SAFETY: a COM call on the object got above.
    let fit = unsafe { desktop.GetPosition() }.map_or(WallpaperFit::Fill, fit_of);
    // SAFETY: as above.
    let background = unsafe { desktop.GetBackgroundColor() }.map_or((0, 0, 0), |c| {
        let [r, g, b, _] = c.0.to_le_bytes();
        (r, g, b)
    });
    Some(Wallpaper {
        screens,
        fit,
        background,
    })
}

/// Where `window`'s client area starts on the virtual screen, in physical pixels.
pub fn client_origin(window: WindowRef) -> Option<(i32, i32)> {
    let mut at = POINT::default();
    // SAFETY: `at` outlives the call; a window that is gone fails it.
    unsafe { ClientToScreen(to_hwnd(window), &raw mut at) }
        .as_bool()
        .then_some((at.x, at.y))
}

/// A picture path the shell gave, if it is a file that is there.
fn existing_picture(path: String) -> Option<PathBuf> {
    let path = PathBuf::from(path);
    (!path.as_os_str().is_empty() && path.is_file()).then_some(path)
}

/// Whether the desktop's background is a plain color: Personalize's "Background" says so
/// (`BackgroundType` 1), or, where Windows doesn't keep that, the desktop has no wallpaper file
/// at all.
fn solid_color_background() -> bool {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    if let Some(kind) = crate::windows::read_reg_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers",
        "BackgroundType",
    ) {
        return kind == 1;
    }
    crate::windows::read_reg_string(HKEY_CURRENT_USER, r"Control Panel\Desktop", "WallPaper")
        .is_some_and(|path| path.trim().is_empty())
}

/// The picture Windows composed for the desktop, which it shows whatever the source is.
fn transcoded_wallpaper() -> Option<PathBuf> {
    let roaming = std::env::var_os("APPDATA")?;
    let path = PathBuf::from(roaming).join(r"Microsoft\Windows\Themes\TranscodedWallpaper");
    path.is_file().then_some(path)
}

fn fit_of(position: DESKTOP_WALLPAPER_POSITION) -> WallpaperFit {
    match position {
        DWPOS_CENTER => WallpaperFit::Center,
        DWPOS_TILE => WallpaperFit::Tile,
        DWPOS_STRETCH => WallpaperFit::Stretch,
        DWPOS_FIT => WallpaperFit::Fit,
        DWPOS_SPAN => WallpaperFit::Span,
        // DWPOS_FILL, and whatever a later Windows adds
        _ => WallpaperFit::Fill,
    }
}

/// Puts the desktop's items `items` (parsing name, top left corner in the view's physical pixels,
/// as [`DeskItem::at`]) where they were dropped, in the shell's own view, which keeps them there
/// (or arranges them its way when "Auto arrange" or "Align to grid" is on). Whether it took them.
pub fn place_items(items: &[(String, (i32, i32))]) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    let Ok(view) = folder_view() else {
        return false;
    };
    // SAFETY: a COM call on the view got above, on this thread.
    let Ok(folder) = (unsafe { view.GetFolder::<IShellFolder>() }) else {
        return false;
    };
    // SAFETY: as above.
    let Ok(list) = (unsafe { view.Items::<IEnumIDList>(SVGIO_ALLVIEW) }) else {
        return false;
    };
    let mut ids: Vec<ChildId> = Vec::new();
    let mut points: Vec<POINT> = Vec::new();
    loop {
        let mut one = [std::ptr::null_mut::<ITEMIDLIST>()];
        let mut fetched = 0u32;
        // SAFETY: `one` and `fetched` outlive the call; the item id written is ours to free.
        let hr = unsafe { list.Next(&mut one, Some(&raw mut fetched)) };
        if hr != S_OK || fetched == 0 || one[0].is_null() {
            break;
        }
        let id = ChildId(one[0]);
        let Some(parsing) = display_name(&folder, id.0, SHGDN_FORPARSING) else {
            continue;
        };
        if let Some((_, (x, y))) = items.iter().find(|(name, _)| *name == parsing) {
            ids.push(id);
            points.push(POINT { x: *x, y: *y });
        }
    }
    if ids.is_empty() {
        return false;
    }
    let raw: Vec<*const ITEMIDLIST> = ids.iter().map(|id| id.0.cast_const()).collect();
    // SAFETY: `raw` holds live child ids of the view's folder (kept by `ids`), `points` one point
    // for each; both outlive the call.
    unsafe {
        view.SelectAndPositionItems(
            u32::try_from(raw.len()).unwrap_or(0),
            raw.as_ptr(),
            Some(points.as_ptr()),
            SVSI_POSITIONITEM.0.cast_unsigned(),
        )
    }
    .is_ok()
}

/// What the desktop's "View" and "Sort by" menus show: how the shell's desktop view lays out its
/// icons. Kept by Windows itself, which these change in its own view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewState {
    /// The icons' size at 100 % (32 small, 48 medium, 96 large).
    pub icon_size: i32,
    /// "Auto arrange icons".
    pub auto_arrange: bool,
    /// "Align icons to grid".
    pub align_to_grid: bool,
    /// "Show desktop icons".
    pub show_icons: bool,
    /// What the icons were last sorted by, and whether up.
    pub sort: Option<(SortBy, bool)>,
}

/// What the desktop's icons can be sorted by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    /// Name.
    Name,
    /// Size.
    Size,
    /// Item type.
    Type,
    /// Date modified.
    Modified,
}

impl SortBy {
    fn key(self) -> PROPERTYKEY {
        match self {
            Self::Name => PKEY_ItemNameDisplay,
            Self::Size => PKEY_Size,
            Self::Type => PKEY_ItemTypeText,
            Self::Modified => PKEY_DateModified,
        }
    }

    fn of_key(key: &PROPERTYKEY) -> Option<Self> {
        [Self::Name, Self::Size, Self::Type, Self::Modified]
            .into_iter()
            .find(|by| by.key() == *key)
    }
}

/// A switch of the desktop's "View" menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewSwitch {
    /// "Auto arrange icons".
    AutoArrange,
    /// "Align icons to grid".
    AlignToGrid,
    /// "Show desktop icons".
    ShowIcons,
}

/// How the shell's desktop view lays out its icons now.
pub fn view_state() -> Option<ViewState> {
    let _com = Com::init().ok()?;
    let view: IFolderView2 = folder_view().ok()?.cast().ok()?;
    // SAFETY: a COM call on the view got above, on this thread.
    let flags = unsafe { view.GetCurrentFolderFlags() }.unwrap_or(0);
    let has = |flag: FOLDERFLAGS| flags & flag.0.cast_unsigned() != 0;
    let mut mode = FOLDERVIEWMODE::default();
    let mut icon_size = 0i32;
    // SAFETY: as above; `mode` and `icon_size` outlive the call.
    if unsafe { view.GetViewModeAndIconSize(&raw mut mode, &raw mut icon_size) }.is_err() {
        icon_size = 0;
    }
    // SAFETY: as above.
    let sorted = unsafe { view.GetSortColumnCount() }.unwrap_or(0) > 0;
    let mut columns = [SORTCOLUMN::default()];
    // SAFETY: as above; `columns` outlives the call.
    let read = sorted && unsafe { view.GetSortColumns(&mut columns) }.is_ok();
    let sort = if read {
        SortBy::of_key(&columns[0].propkey).map(|by| (by, columns[0].direction != SORT_DESCENDING))
    } else {
        None
    };
    Some(ViewState {
        icon_size,
        auto_arrange: has(FWF_AUTOARRANGE),
        align_to_grid: has(FWF_SNAPTOGRID),
        show_icons: !has(FWF_NOICONS),
        sort,
    })
}

/// The desktop's icons at `size` (32, 48 or 96 at 100 %), as "View" sets it.
pub fn set_icon_size(size: i32) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    let Some(view) = folder_view()
        .ok()
        .and_then(|v| v.cast::<IFolderView2>().ok())
    else {
        return false;
    };
    // SAFETY: a COM call on the view got above, on this thread.
    unsafe { view.SetViewModeAndIconSize(FVM_ICON, size) }.is_ok()
}

/// Turns a switch of "View" on or off in the shell's desktop view. "Show desktop icons" is also
/// kept where the shell keeps it (`HideIcons`), so it holds after a restart as the shell's own
/// menu makes it.
pub fn set_view_switch(switch: ViewSwitch, on: bool) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    let Some(view) = folder_view()
        .ok()
        .and_then(|v| v.cast::<IFolderView2>().ok())
    else {
        return false;
    };
    let (flag, set) = match switch {
        ViewSwitch::AutoArrange => (FWF_AUTOARRANGE, on),
        ViewSwitch::AlignToGrid => (FWF_SNAPTOGRID, on),
        ViewSwitch::ShowIcons => (FWF_NOICONS, !on),
    };
    let mask = flag.0.cast_unsigned();
    // SAFETY: a COM call on the view got above, on this thread.
    let done = unsafe { view.SetCurrentFolderFlags(mask, if set { mask } else { 0 }) }.is_ok();
    if done && switch == ViewSwitch::ShowIcons {
        let hide: u32 = u32::from(!on);
        let key = arke_core::wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
        let value = arke_core::wide("HideIcons");
        // SAFETY: the names are NUL-terminated; the data is the 4 bytes of a REG_DWORD.
        let _ = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
                REG_DWORD.0,
                Some((&raw const hide).cast()),
                4,
            )
        };
    }
    done
}

/// Sorts the desktop's icons by `by` (`ascending` or not), as "Sort by" does: the shell arranges
/// them in that order.
pub fn sort_by(by: SortBy, ascending: bool) -> bool {
    let Ok(_com) = Com::init() else {
        return false;
    };
    let Some(view) = folder_view()
        .ok()
        .and_then(|v| v.cast::<IFolderView2>().ok())
    else {
        return false;
    };
    let column = SORTCOLUMN {
        propkey: by.key(),
        direction: if ascending {
            SORT_ASCENDING
        } else {
            SORT_DESCENDING
        },
    };
    // SAFETY: a COM call on the view got above, on this thread.
    unsafe { view.SetSortColumns(&[column]) }.is_ok()
}

/// The desktop's shell view: the desktop among the shell's windows, its browser, its view.
fn folder_view() -> windows_core::Result<IFolderView> {
    // SAFETY: COM is initialized on this thread by the caller.
    let shell_windows: IShellWindows =
        unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }?;
    // The desktop (CSIDL_DESKTOP, 0) among the shell's windows.
    let location = VARIANT::from(0i32);
    let root = VARIANT::default();
    let mut hwnd = 0i32;
    // SAFETY: the variants and `hwnd` outlive the call.
    let desktop: IDispatch = unsafe {
        shell_windows.FindWindowSW(
            &raw const location,
            &raw const root,
            SWC_DESKTOP,
            &raw mut hwnd,
            SWFO_NEEDDISPATCH,
        )
    }?;
    let provider: IServiceProvider = desktop.cast()?;
    // SAFETY: a COM call on the interface got above.
    let browser: IShellBrowser = unsafe { provider.QueryService(&SID_STopLevelBrowser) }?;
    // SAFETY: as above.
    let view: IShellView = unsafe { browser.QueryActiveShellView() }?;
    view.cast()
}

/// An item's name as the folder gives it (`flags`: shown or parsing name).
fn display_name(folder: &IShellFolder, id: *const ITEMIDLIST, flags: SHGDNF) -> Option<String> {
    let mut ret = STRRET::default();
    // SAFETY: `ret` outlives the call; `id` is a live item id of this folder.
    unsafe { folder.GetDisplayNameOf(id, flags, &raw mut ret) }.ok()?;
    let mut text = PWSTR::null();
    // SAFETY: `ret` was filled by the folder above; the call frees what it holds and hands over a
    // new string.
    unsafe { StrRetToStrW(&raw mut ret, Some(id), &raw mut text) }.ok()?;
    take_string(text)
}

/// A string the shell allocated with `CoTaskMemAlloc`, read and freed.
pub(crate) fn take_string(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: `text` is a NUL-terminated string the shell allocated.
    let out = unsafe { text.to_string() }.ok();
    // SAFETY: frees that string, which nothing uses after this.
    unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
    out
}

/// An item id the shell's list handed over, freed on drop.
struct ChildId(*mut ITEMIDLIST);

impl Drop for ChildId {
    fn drop(&mut self) {
        // SAFETY: the id was allocated by the shell with CoTaskMemAlloc and is ours alone.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

fn child_of_class(parent: HWND, class: PCWSTR) -> Option<HWND> {
    // SAFETY: reads only the static class name; `parent` is a window FindWindow returned.
    unsafe { FindWindowExW(Some(parent), None, class, PCWSTR::null()) }
        .ok()
        .filter(|h| !h.is_invalid())
}

fn to_ref(hwnd: HWND) -> WindowRef {
    WindowRef::from_raw(hwnd.0 as isize)
}

fn to_hwnd(window: WindowRef) -> HWND {
    HWND(window.raw() as *mut core::ffi::c_void)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::DWPOS_FILL;

    #[test]
    fn wallpaper_positions_map_to_fits() {
        assert_eq!(fit_of(DWPOS_CENTER), WallpaperFit::Center);
        assert_eq!(fit_of(DWPOS_TILE), WallpaperFit::Tile);
        assert_eq!(fit_of(DWPOS_STRETCH), WallpaperFit::Stretch);
        assert_eq!(fit_of(DWPOS_FIT), WallpaperFit::Fit);
        assert_eq!(fit_of(DWPOS_FILL), WallpaperFit::Fill);
        assert_eq!(fit_of(DWPOS_SPAN), WallpaperFit::Span);
    }

    #[test]
    fn kinds_follow_what_a_drop_does() {
        let folder = (SFGAO_FOLDER | SFGAO_FILESYSTEM).0;
        let zip = (SFGAO_FOLDER | SFGAO_FILESYSTEM | SFGAO_STREAM).0;
        assert_eq!(kind_of(r"C:\d\Projects", folder), ItemKind::Folder);
        assert_eq!(kind_of(r"C:\d\a.zip", zip), ItemKind::Other);
        assert_eq!(kind_of(RECYCLE_BIN, 0), ItemKind::RecycleBin);
        assert_eq!(kind_of(r"C:\d\Notepad.lnk", 0), ItemKind::Program);
        assert_eq!(kind_of(r"C:\d\Report.TXT", 0), ItemKind::Other);
    }

    #[test]
    fn take_string_of_null_is_none() {
        assert_eq!(take_string(PWSTR::null()), None);
    }
}
