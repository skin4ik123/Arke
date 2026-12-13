//! The taskbar's place on a screen, and Windows' own taskbar while Arke's is shown.
//!
//! Arke's taskbar keeps a strip of its screen as an app bar (`SHAppBarMessage`), so maximized
//! windows stop at it as they stop at Windows' taskbar. Windows' taskbars (`Shell_TrayWnd`, and
//! `Shell_SecondaryTrayWnd` on other screens) are set to hide automatically, so they keep no strip
//! of their own, and hidden.
//!
//! Nobody may be left without a taskbar: before Windows' is touched, how it was is written to a
//! file; [`restore_native`] puts it back from that file, and the resident Arke calls it whenever the
//! desktop's process ends, however it ends, and when it starts itself.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE,
    ABM_SETPOS, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow,
};
use windows::core::{PCWSTR, w};

use crate::types::WindowRef;

/// The edge of its screen a taskbar is at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    #[default]
    /// The bottom, as Windows has it.
    Bottom,
    /// The top.
    Top,
    /// The left.
    Left,
    /// The right.
    Right,
}

impl Edge {
    const fn code(self) -> u32 {
        match self {
            Self::Bottom => ABE_BOTTOM,
            Self::Top => ABE_TOP,
            Self::Left => ABE_LEFT,
            Self::Right => ABE_RIGHT,
        }
    }
}

/// A screen's rectangle, in physical pixels: left, top, right, bottom.
pub type ScreenRect = (i32, i32, i32, i32);

/// The strip of a screen a taskbar keeps, given back on drop.
pub struct Strip {
    window: HWND,
}

impl Strip {
    /// Keeps a strip `thickness` pixels wide at `edge` of `screen` for `window`. The strip it got
    /// (another app bar may already be at that edge), or `None` when Windows refused.
    pub fn keep(
        window: WindowRef,
        edge: Edge,
        screen: ScreenRect,
        thickness: i32,
    ) -> Option<(Self, ScreenRect)> {
        let window = HWND(window.raw() as *mut core::ffi::c_void);
        let mut data = data_for(window, edge);
        // SAFETY: `data` is a filled APPBARDATA that outlives the call.
        if unsafe { SHAppBarMessage(ABM_NEW, &raw mut data) } == 0 {
            return None;
        }
        let strip = Self { window };
        let rect = strip.place(edge, screen, thickness)?;
        Some((strip, rect))
    }

    /// Moves the strip to `edge` of `screen`, `thickness` wide (the screen or the taskbar's size
    /// changed). The strip it got.
    pub fn place(&self, edge: Edge, screen: ScreenRect, thickness: i32) -> Option<ScreenRect> {
        let mut data = data_for(self.window, edge);
        data.rc = wanted(edge, screen, thickness);
        // SAFETY: as above.
        unsafe { SHAppBarMessage(ABM_QUERYPOS, &raw mut data) };
        // Windows may have moved the proposed edge in for another app bar: keep the thickness
        // from the side it left.
        data.rc = settled(edge, data.rc, thickness);
        // SAFETY: as above.
        unsafe { SHAppBarMessage(ABM_SETPOS, &raw mut data) };
        let rc = data.rc;
        Some((rc.left, rc.top, rc.right, rc.bottom))
    }
}

impl Drop for Strip {
    fn drop(&mut self) {
        let mut data = data_for(self.window, Edge::Bottom);
        // SAFETY: as above; gives the strip back.
        unsafe { SHAppBarMessage(ABM_REMOVE, &raw mut data) };
    }
}

fn data_for(window: HWND, edge: Edge) -> APPBARDATA {
    APPBARDATA {
        cbSize: u32::try_from(size_of::<APPBARDATA>()).unwrap_or(0),
        hWnd: window,
        uEdge: edge.code(),
        ..Default::default()
    }
}

/// The strip asked for at `edge` of `screen`.
const fn wanted(edge: Edge, (left, top, right, bottom): ScreenRect, thickness: i32) -> RECT {
    match edge {
        Edge::Bottom => RECT {
            left,
            top: bottom - thickness,
            right,
            bottom,
        },
        Edge::Top => RECT {
            left,
            top,
            right,
            bottom: top + thickness,
        },
        Edge::Left => RECT {
            left,
            top,
            right: left + thickness,
            bottom,
        },
        Edge::Right => RECT {
            left: right - thickness,
            top,
            right,
            bottom,
        },
    }
}

/// The strip after Windows' answer: as thick as asked, from the side Windows settled.
const fn settled(edge: Edge, rc: RECT, thickness: i32) -> RECT {
    match edge {
        Edge::Bottom => RECT {
            top: rc.bottom - thickness,
            ..rc
        },
        Edge::Top => RECT {
            bottom: rc.top + thickness,
            ..rc
        },
        Edge::Left => RECT {
            right: rc.left + thickness,
            ..rc
        },
        Edge::Right => RECT {
            left: rc.right - thickness,
            ..rc
        },
    }
}

/// Windows' taskbar windows: the main one and those on other screens.
fn native_bars() -> Vec<HWND> {
    let mut bars = Vec::new();
    // SAFETY (each FindWindowExW below): reads only the static class names.
    // The first that isn't the taskbar's own notification area (`tray`), which takes the class
    // to be found first.
    let mut after: Option<HWND> = None;
    loop {
        // SAFETY: as above; `after` is a window this loop got from FindWindowExW.
        let Ok(next) = (unsafe { FindWindowExW(None, after, w!("Shell_TrayWnd"), PCWSTR::null()) })
        else {
            break;
        };
        if next.is_invalid() {
            break;
        }
        if !super::tray::is_own(next) {
            bars.push(next);
            break;
        }
        after = Some(next);
    }
    let mut after: Option<HWND> = None;
    loop {
        // SAFETY: as above; `after` is a window this loop got from FindWindowExW.
        let Ok(next) =
            (unsafe { FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) })
        else {
            break;
        };
        if next.is_invalid() {
            break;
        }
        bars.push(next);
        after = Some(next);
    }
    bars
}

/// Windows' taskbar state: hides automatically, stays on top (`ABS_*`).
fn native_state(main: HWND) -> u32 {
    let mut data = data_for(main, Edge::Bottom);
    // SAFETY: as above.
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &raw mut data) };
    u32::try_from(state).unwrap_or(0)
}

fn set_native_state(main: HWND, state: u32) {
    let mut data = data_for(main, Edge::Bottom);
    data.lParam = LPARAM(isize::try_from(state).unwrap_or(0));
    // SAFETY: as above.
    unsafe { SHAppBarMessage(ABM_SETSTATE, &raw mut data) };
}

/// Hides Windows' taskbars for Arke's, after writing how they were to `saved` (for
/// [`restore_native`]). Whether they were hidden; nothing is touched when the state couldn't be
/// written.
pub fn hide_native(saved: &Path) -> bool {
    let bars = native_bars();
    let Some(&main) = bars.first() else {
        return false;
    };
    // A file left by an Arke that ended without putting them back holds how they really were.
    // With the state, how thick the taskbar is while shown: hidden ("hide automatically"),
    // Windows 11's taskbar window doesn't keep its size, and Arke's strip must be as thick as
    // the one Windows' takes back when it ends, or the desktop's icons move then.
    if !saved.exists() {
        let state = native_state(main);
        if let Some(dir) = saved.parent()
            && std::fs::create_dir_all(dir).is_err()
        {
            return false;
        }
        let text = match native_thickness() {
            Some(thickness) if state & ABS_AUTOHIDE == 0 => format!("{state}\n{thickness}"),
            _ => state.to_string(),
        };
        if std::fs::write(saved, text).is_err() {
            return false;
        }
    } else if native_state(main) & ABS_AUTOHIDE == 0
        && let Some(thickness) = native_thickness()
        && let Ok(text) = std::fs::read_to_string(saved)
        && let Some(state) = text.lines().next()
    {
        // A file left from before (an Arke that ended without putting the taskbar back), the
        // taskbar shown now: its thickness now is the one to keep (another scale, another size).
        let _ = std::fs::write(saved, format!("{}\n{thickness}", state.trim()));
    }
    let state = native_state(main);
    set_native_state(main, (state & ABS_ALWAYSONTOP) | ABS_AUTOHIDE);
    for bar in bars {
        // SAFETY: a window of the shell's; hiding it is undone by `restore_native`.
        let _ = unsafe { ShowWindow(bar, SW_HIDE) };
    }
    true
}

/// [`hold_native_hidden`]'s thread runs.
static HOLDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keeps Windows' taskbars hidden from now on: one set to hide automatically comes back when the
/// pointer touches the screen's edge (Windows 10 does that even to a hidden one), and would take
/// the clicks meant for Arke's. A hook on a thread of its own hears any window being shown and
/// hides Windows' taskbars again at once; nothing is polled. Called after [`hide_native`] took;
/// again, it does nothing.
pub fn hold_native_hidden() {
    // Once: called again whenever Windows' taskbar was hidden (also later, when the first hide
    // didn't take).
    if HOLDING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    crate::spawn_thread("native-taskbar", || {
        use windows::Win32::UI::Accessibility::SetWinEventHook;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, EVENT_OBJECT_SHOW, GetMessageW, MSG, WINEVENT_OUTOFCONTEXT,
        };
        // SAFETY: an out-of-context hook: Windows calls `shown` on this thread, which runs a
        // message loop for it below; the hook ends with the thread.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(shown),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_invalid() {
            log::warn!("taskbar: Windows' taskbar may come back at the screen's edge");
            HOLDING.store(false, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let mut msg = MSG::default();
        // SAFETY: standard message loop for this thread.
        while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
            // SAFETY: msg was filled in by GetMessageW.
            unsafe { DispatchMessageW(&raw const msg) };
        }
    });
}

/// Set once this process lets Windows' taskbars be ([`let_native_go`]): the hook of
/// [`hold_native_hidden`] stops hiding them.
static LET_GO: AtomicBool = AtomicBool::new(false);

/// Stops [`hold_native_hidden`] from hiding Windows' taskbars again, before they are put back for
/// good while this process ends.
pub fn let_native_go() {
    LET_GO.store(true, Ordering::SeqCst);
}

/// [`hold_native_hidden`] keeps Windows' taskbars hidden again (they were hidden anew after
/// [`let_native_go`]).
pub fn hold_native_again() {
    LET_GO.store(false, Ordering::SeqCst);
}

/// A window was shown: hidden again when it is one of Windows' taskbars.
///
/// # Safety
///
/// Called by Windows for the hook [`hold_native_hidden`] set.
unsafe extern "system" fn shown(
    _: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, OBJID_WINDOW};
    if object != OBJID_WINDOW.0 || hwnd.is_invalid() || LET_GO.load(Ordering::SeqCst) {
        return;
    }
    let mut class = [0u16; 32];
    // SAFETY: `class` outlives the call; its length bounds what is written.
    let len = unsafe { GetClassNameW(hwnd, &mut class) };
    let class = String::from_utf16_lossy(&class[..usize::try_from(len).unwrap_or(0)]);
    if matches!(class.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
        && !super::tray::is_own(hwnd)
    {
        // SAFETY: a window of the shell's, hidden as `hide_native` hid it.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

/// Puts Windows' taskbars back as `saved` says they were, and forgets it once Windows has taken
/// it. Nothing happens when there is no such file (they weren't touched). Whether they were put
/// back; when not (no taskbar of Windows' yet: Explorer restarting; Windows didn't take the
/// state), the file stays for the next try, at the next start or `--restore-taskbar`.
///
/// Call it once this process's own notification area window is gone ([`super::tray::step_aside`]):
/// it would answer the state's question in Windows' place.
pub fn restore_native(saved: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(saved) else {
        return false;
    };
    let bars = native_bars();
    let Some(&main) = bars.first() else {
        log::warn!("taskbar: no Windows taskbar to give back yet; kept for the next try");
        return false;
    };
    let state = text
        .lines()
        .next()
        .and_then(|line| line.trim().parse::<u32>().ok())
        .unwrap_or(ABS_ALWAYSONTOP);
    // Arke hides Windows' taskbar by turning "hide automatically" on. With it off now, the
    // taskbar isn't as Arke left it: the user set it since (an old file, from an Arke that
    // ended without putting it back), and their setting stays.
    if native_state(main) & ABS_AUTOHIDE == 0 {
        log::info!("taskbar: Windows' taskbar was set since; its old state is not put back");
        for bar in bars {
            // SAFETY: a window of the shell's, shown again without taking the keyboard.
            let _ = unsafe { ShowWindow(bar, SW_SHOWNOACTIVATE) };
        }
        let _ = std::fs::remove_file(saved);
        return true;
    }
    // Asked again while Windows hasn't taken it (a busy Explorer): "hide automatically" must
    // not stay on.
    let mut taken = false;
    for _ in 0..RESTORE_TRIES {
        set_native_state(main, state);
        if native_state(main) & ABS_AUTOHIDE == state & ABS_AUTOHIDE {
            taken = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(RESTORE_PAUSE_MS));
    }
    for bar in bars {
        // SAFETY: a window of the shell's, shown again without taking the keyboard.
        let _ = unsafe { ShowWindow(bar, SW_SHOWNOACTIVATE) };
    }
    if !taken {
        log::warn!("taskbar: Windows didn't take its taskbar's state back; kept for the next try");
        return false;
    }
    let _ = std::fs::remove_file(saved);
    true
}

/// How many times [`restore_native`] asks for the taskbar's state, and the pause between.
const RESTORE_TRIES: u32 = 10;
const RESTORE_PAUSE_MS: u64 = 200;

/// How thick Windows' main taskbar was while shown, as [`hide_native`] wrote it down in `saved`
/// before hiding it; `None` when it wasn't (an older file, or a taskbar that hid itself already).
pub fn saved_thickness(saved: &Path) -> Option<i32> {
    let text = std::fs::read_to_string(saved).ok()?;
    text.lines()
        .nth(1)?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|&px| px > 0)
}

/// How thick Windows' main taskbar is, in physical pixels: Arke's keeps the same strip, so the
/// work area, and with it where the shell keeps the desktop's icons, stays as it was. Read from
/// its window; while it is hidden, [`saved_thickness`] is the one to go by.
pub fn native_thickness() -> Option<i32> {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let main = *native_bars().first()?;
    let mut rect = RECT::default();
    // SAFETY: a window of the shell's; the rectangle outlives the call.
    unsafe { GetWindowRect(main, &raw mut rect) }.ok()?;
    let thickness = (rect.right - rect.left).min(rect.bottom - rect.top);
    (thickness > 0).then_some(thickness)
}

/// Gives back the strips of Arke's taskbars `windows` (window handles as numbers, written down
/// when they were kept), whether those windows are still there or not: a taskbar's process that
/// was ended without giving its strip back leaves Windows keeping it, which shrinks the work area
/// and moves the desktop's icons when Windows' taskbar takes its own strip again.
pub fn remove_strips(windows: &[isize]) {
    for &window in windows {
        let mut data = data_for(HWND(window as *mut core::ffi::c_void), Edge::Bottom);
        // SAFETY: a filled APPBARDATA; the shell matches the handle against its list only.
        unsafe { SHAppBarMessage(ABM_REMOVE, &raw mut data) };
    }
}

/// Waits, up to `limit`, until the primary screen's work area reaches its bottom again: Windows'
/// taskbar, set to hide automatically, has given its strip up. Arke's strip is kept only then, so
/// the two never take room together (the icons in the band between would move).
pub fn wait_for_native_strip_gone(limit: std::time::Duration) {
    let until = std::time::Instant::now() + limit;
    while std::time::Instant::now() < until {
        let gone = super::screens::screens()
            .iter()
            .find(|s| s.primary)
            // A taskbar hiding automatically keeps a line or two at the edge.
            .is_none_or(|s| s.work.3 >= s.whole.3 - 2);
        if gone {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_keeps_its_thickness_from_the_side_windows_settled() {
        let screen = (0, 0, 1920, 1080);
        let asked = wanted(Edge::Bottom, screen, 48);
        assert_eq!((asked.top, asked.bottom), (1032, 1080));
        // Another app bar took the bottom 30 pixels first.
        let answer = RECT {
            bottom: 1050,
            ..asked
        };
        let rc = settled(Edge::Bottom, answer, 48);
        assert_eq!((rc.top, rc.bottom), (1002, 1050));
        let left = settled(Edge::Left, wanted(Edge::Left, screen, 60), 60);
        assert_eq!((left.left, left.right), (0, 60));
    }
}
