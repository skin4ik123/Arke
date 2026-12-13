//! The windows the taskbar laid side by side, and the way back: the button pressed again puts
//! those still where they were laid back as they were (maximized again if they were), and one
//! dragged away by its title takes back the size it had before, as Windows' snapped windows do.
//!
//! A window counts as laid while it is exactly where it was put: one the user moved, resized,
//! maximized or minimized since is left as it is.

use std::sync::Once;

use parking_lot::{Mutex, MutexGuard};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GetCursorPos,
    GetMessageW, GetWindowPlacement, GetWindowRect, IsIconic, IsWindow, IsZoomed, MSG,
    OBJID_WINDOW, SW_SHOWMAXIMIZED, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT,
};

use crate::types::WindowRef;

/// A window laid on a half of its screen.
struct Laid {
    window: isize,
    /// Where it was before, and whether maximized.
    before: WINDOWPLACEMENT,
    /// Where it was put.
    put: RECT,
    /// While it is dragged: where the pointer holds it, as a share of its width.
    grip: Option<f64>,
}

static LAID: Mutex<Vec<Laid>> = Mutex::new(Vec::new());
static WATCH: Once = Once::new();

fn laid() -> MutexGuard<'static, Vec<Laid>> {
    LAID.lock()
}

/// Where `hwnd` is now, and whether maximized: read before it is laid.
pub(super) fn placement_of(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(44),
        ..Default::default()
    };
    // SAFETY: `placement` outlives the call, its length set; a window gone since fails it.
    unsafe { GetWindowPlacement(hwnd, &raw mut placement) }.ok()?;
    Some(placement)
}

/// `hwnd` was just laid on a half of its screen; `before`, where it was.
pub(super) fn note(hwnd: HWND, before: WINDOWPLACEMENT) {
    let Some(put) = rect_of(hwnd) else {
        return;
    };
    WATCH.call_once(|| crate::spawn_thread("laid-windows", watch));
    let mut laid = laid();
    laid.retain(|l| l.window != hwnd.0 as isize);
    laid.push(Laid {
        window: hwnd.0 as isize,
        before,
        put,
        grip: None,
    });
}

/// The taskbar's "side by side" pressed again: the windows it laid that are still where it put
/// them go back as they were. False when none is (they were moved since, or none was laid):
/// the button lays the windows anew. The windows laid are forgotten either way.
pub fn put_back_laid() -> bool {
    let windows = std::mem::take(&mut *laid());
    let mut any = false;
    for l in windows {
        let hwnd = to_hwnd(l.window);
        if !in_place(hwnd, &l) {
            continue;
        }
        let mut before = l.before;
        before.showCmd = if before.showCmd == SW_SHOWMAXIMIZED.0.cast_unsigned() {
            SW_SHOWMAXIMIZED.0.cast_unsigned()
        } else {
            SW_SHOWNOACTIVATE.0.cast_unsigned()
        };
        // SAFETY: a placement GetWindowPlacement filled in for this window; a window gone
        // since fails the call.
        let _ = unsafe { SetWindowPlacement(hwnd, &raw const before) };
        any = true;
    }
    any
}

/// Whether `hwnd` is still exactly where it was laid.
fn in_place(hwnd: HWND, laid: &Laid) -> bool {
    // SAFETY: plain Win32 calls; a window gone since answers false.
    let there = unsafe { IsWindow(Some(hwnd)) }.as_bool()
        && !unsafe { IsIconic(hwnd) }.as_bool()
        && !unsafe { IsZoomed(hwnd) }.as_bool();
    there && rect_of(hwnd) == Some(laid.put)
}

fn rect_of(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` outlives the call; a window gone since fails it.
    unsafe { GetWindowRect(hwnd, &raw mut rect) }.ok()?;
    Some(rect)
}

/// Follows windows being dragged or resized, for the laid ones.
fn watch() {
    // SAFETY: an out-of-context hook: Windows posts the events to this thread, which pumps
    // messages below, and calls `on_move` from it; nothing is loaded into other processes.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_MOVESIZESTART,
            EVENT_SYSTEM_MOVESIZEEND,
            None,
            Some(on_move),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_invalid() {
        log::warn!("taskbar: windows laid side by side keep their halves when dragged");
        return;
    }
    let mut msg = MSG::default();
    // SAFETY: this thread's message loop; `msg` outlives each call.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
        // SAFETY: msg was filled in by GetMessageW.
        unsafe {
            DispatchMessageW(&raw const msg);
        }
    }
}

/// A window started or ended being dragged or resized.
///
/// # Safety
///
/// Called by Windows for the event hook `watch` set, on that thread.
unsafe extern "system" fn on_move(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_WINDOW.0 {
        return;
    }
    if event == EVENT_SYSTEM_MOVESIZESTART {
        taken(hwnd);
    } else if event == EVENT_SYSTEM_MOVESIZEEND
        && let Some(rect) = dropped(hwnd)
    {
        // SAFETY: plain Win32 call on another program's window; a window gone since fails it.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
}

/// A laid window is taken by the pointer: where it holds the window is noted.
fn taken(hwnd: HWND) {
    let mut laid = laid();
    let Some(at) = laid.iter().position(|l| l.window == hwnd.0 as isize) else {
        return;
    };
    let mut pointer = POINT::default();
    // SAFETY: `pointer` outlives the call.
    let read = unsafe { GetCursorPos(&raw mut pointer) }.is_ok();
    match rect_of(hwnd) {
        Some(rect) if read => {
            let width = f64::from((rect.right - rect.left).max(1));
            laid[at].grip = Some((f64::from(pointer.x - rect.left) / width).clamp(0., 1.));
        }
        _ => {
            laid.remove(at);
        }
    }
}

/// A laid window is let go: where it goes when it was dragged away from its half (its size
/// from before, under the pointer as it held it); none when it was resized, snapped or
/// maximized by Windows, or not moved at all.
fn dropped(hwnd: HWND) -> Option<RECT> {
    let mut laid = laid();
    let at = laid.iter().position(|l| l.window == hwnd.0 as isize)?;
    let now = rect_of(hwnd)?;
    let put = laid[at].put;
    if now == put {
        laid[at].grip = None;
        return None;
    }
    let was = laid.remove(at);
    drop(laid);
    let grip = was.grip?;
    let size = |r: &RECT| (r.right - r.left, r.bottom - r.top);
    // SAFETY: plain Win32 calls; a window gone since answers false.
    let changed = unsafe { IsZoomed(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool();
    if changed || size(&now) != size(&put) {
        return None;
    }
    let (width, height) = size(&was.before.rcNormalPosition);
    let (old_width, _) = size(&now);
    let held = f64::from(now.left) + grip * f64::from(old_width);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a position on the screen, well inside i32"
    )]
    let mut left = (held - grip * f64::from(width)).round() as i32;
    let mut top = now.top;
    if let Some(screen) = super::screens::screen_of_window(WindowRef::from_raw(was.window)) {
        let (area_left, area_top, area_right, area_bottom) = screen.work;
        left = left.clamp(area_left, (area_right - width).max(area_left));
        top = top.clamp(area_top, (area_bottom - height).max(area_top));
    }
    Some(RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    })
}

fn to_hwnd(window: isize) -> HWND {
    HWND(window as *mut core::ffi::c_void)
}
