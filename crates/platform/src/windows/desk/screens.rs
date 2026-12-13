//! The screens, in physical pixels, and windows placed on them: the taskbar's own window, and a
//! window laid on the left or right half of its screen (the taskbar's "side by side").

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, IsZoomed, SW_RESTORE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindow,
};
use windows::core::BOOL;

use super::bar::ScreenRect;
use crate::types::WindowRef;

/// `MONITORINFOF_PRIMARY`: the screen with the Start menu's taskbar.
const PRIMARY: u32 = 1;

/// A screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    /// Tells the screen apart while it stays connected (its monitor handle).
    pub id: isize,
    /// The whole screen.
    pub whole: ScreenRect,
    /// The part windows maximize to: the whole less the app bars' strips.
    pub work: ScreenRect,
    /// The main screen.
    pub primary: bool,
    /// Its scale (1.0 at 96 DPI).
    pub scale: f32,
}

/// The screens now, the main one first.
pub fn screens() -> Vec<Screen> {
    let mut found: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes to `found`, which outlives the call; the LPARAM carries a
    // pointer to it.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut found) as isize),
        )
    };
    let mut screens: Vec<Screen> = found.into_iter().filter_map(screen_of).collect();
    screens.sort_by_key(|s| (!s.primary, s.whole.0, s.whole.1));
    screens
}

/// Collects every screen (EnumDisplayMonitors' callback).
///
/// # Safety
///
/// `lparam` is a pointer to the `Vec<HMONITOR>` `screens` passed, alive for the enumeration.
unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, lparam: LPARAM) -> BOOL {
    // SAFETY: see above.
    let found = unsafe { &mut *(lparam.0 as *mut Vec<HMONITOR>) };
    found.push(monitor);
    true.into()
}

fn screen_of(monitor: HMONITOR) -> Option<Screen> {
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `info` outlives the call and its size is set.
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return None;
    }
    let (mut dpi, mut dpi_y) = (96u32, 96u32);
    // SAFETY: plain out parameters; when the DPI can't be read the screen counts as unscaled.
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut dpi_y) };
    Some(Screen {
        id: monitor.0 as isize,
        whole: rect(info.rcMonitor),
        work: rect(info.rcWork),
        primary: info.dwFlags & PRIMARY != 0,
        scale: dpi as f32 / 96.,
    })
}

const fn rect(r: RECT) -> ScreenRect {
    (r.left, r.top, r.right, r.bottom)
}

/// The screen the pointer is on.
pub fn screen_at_pointer() -> Option<Screen> {
    let mut at = windows::Win32::Foundation::POINT::default();
    // SAFETY: `at` outlives the call.
    unsafe { GetCursorPos(&raw mut at) }.ok()?;
    screens().into_iter().find(|s| {
        let (left, top, right, bottom) = s.whole;
        (left..right).contains(&at.x) && (top..bottom).contains(&at.y)
    })
}

/// Whether the pointer is in the strip under its screen's work area, where the taskbar is: a
/// press there is one on the taskbar (Start, say).
pub fn pointer_on_taskbar() -> bool {
    let mut at = windows::Win32::Foundation::POINT::default();
    // SAFETY: `at` outlives the call.
    if unsafe { GetCursorPos(&raw mut at) }.is_err() {
        return false;
    }
    screens().into_iter().any(|s| {
        let (left, top, right, bottom) = s.whole;
        (left..right).contains(&at.x) && (top..bottom).contains(&at.y) && at.y >= s.work.3
    })
}

/// The screen most of `window` is on.
pub fn screen_of_window(window: WindowRef) -> Option<Screen> {
    // SAFETY: plain Win32 call; a window gone since gives the nearest screen to nothing, the main.
    let monitor = unsafe { MonitorFromWindow(to_hwnd(window), MONITOR_DEFAULTTONEAREST) };
    screen_of(monitor)
}

/// Puts the taskbar's `window` at `place`, above ordinary windows, without taking the keyboard.
pub fn place_bar(window: WindowRef, (left, top, right, bottom): ScreenRect) {
    // SAFETY: plain Win32 call on the taskbar's own window.
    let _ = unsafe {
        SetWindowPos(
            to_hwnd(window),
            Some(HWND_TOPMOST),
            left,
            top,
            right - left,
            bottom - top,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
}

/// Puts the taskbar's `window` above ordinary windows, or, with `on_top` false, behind the window
/// covering its screen (a film, a game), as Windows' taskbar steps back for one.
pub fn keep_bar_on_top(window: WindowRef, on_top: bool) {
    // Behind: out of the topmost band first, as HWND_BOTTOM alone leaves a topmost window topmost.
    let steps: &[HWND] = if on_top {
        &[HWND_TOPMOST]
    } else {
        &[HWND_NOTOPMOST, HWND_BOTTOM]
    };
    for &after in steps {
        // SAFETY: plain Win32 call on the taskbar's own window.
        let _ = unsafe {
            SetWindowPos(
                to_hwnd(window),
                Some(after),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
        };
    }
}

/// A half of a screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    /// The left one.
    Left,
    /// The right one.
    Right,
}

/// Lays `window` on `half` of its screen's work area, as Windows' snapping does: restored first
/// when maximized; its visible frame, not its invisible resize border, meets the area's edges.
/// Where it was is kept for the way back ([`super::laid`]).
pub fn snap(window: WindowRef, half: Half) {
    let hwnd = to_hwnd(window);
    let Some(screen) = screen_of_window(window) else {
        return;
    };
    let before = super::laid::placement_of(hwnd);
    // SAFETY: plain Win32 calls on another program's window; a window gone since fails them.
    if unsafe { IsZoomed(hwnd) }.as_bool() {
        // SAFETY: as above.
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
    }
    let target = half_of(screen.work, half);
    let (left, top, right, bottom) = grown(target, border_of(hwnd));
    // SAFETY: as above.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            left,
            top,
            right - left,
            bottom - top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    if let Some(before) = before {
        super::laid::note(hwnd, before);
    }
}

/// `half` of `area`; the right half takes the odd pixel.
const fn half_of((left, top, right, bottom): ScreenRect, half: Half) -> ScreenRect {
    let middle = left + (right - left) / 2;
    match half {
        Half::Left => (left, top, middle, bottom),
        Half::Right => (middle, top, right, bottom),
    }
}

/// How far `hwnd`'s window rectangle reaches past its visible frame on each side (the invisible
/// resize border of Windows 10 and 11): left, top, right, bottom.
fn border_of(hwnd: HWND) -> ScreenRect {
    let mut outer = RECT::default();
    let mut frame = RECT::default();
    // SAFETY: both rectangles outlive the calls; the attribute is a RECT.
    let read = unsafe { GetWindowRect(hwnd, &raw mut outer) }.is_ok()
        && unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut frame).cast(),
                u32::try_from(size_of::<RECT>()).unwrap_or(16),
            )
        }
        .is_ok();
    if !read {
        return (0, 0, 0, 0);
    }
    (
        frame.left - outer.left,
        frame.top - outer.top,
        outer.right - frame.right,
        outer.bottom - frame.bottom,
    )
}

/// `area` grown by `border` on each side, so that a window with that invisible border shows its
/// frame exactly on `area`.
const fn grown(
    (left, top, right, bottom): ScreenRect,
    (b_left, b_top, b_right, b_bottom): ScreenRect,
) -> ScreenRect {
    (
        left - b_left,
        top - b_top,
        right + b_right,
        bottom + b_bottom,
    )
}

fn to_hwnd(window: WindowRef) -> HWND {
    HWND(window.raw() as *mut core::ffi::c_void)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_split_the_work_area_and_frames_meet_its_edges() {
        let work = (0, 0, 1921, 1032);
        assert_eq!(half_of(work, Half::Left), (0, 0, 960, 1032));
        assert_eq!(half_of(work, Half::Right), (960, 0, 1921, 1032));
        // Windows 10/11: 7 invisible pixels left, right and bottom; none on top.
        assert_eq!(
            grown(half_of(work, Half::Left), (7, 0, 7, 7)),
            (-7, 0, 967, 1039)
        );
    }
}
