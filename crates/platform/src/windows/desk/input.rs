//! The taskbar's input indicator: the keyboard language of the window in front (ENG, RUS), the
//! languages the user has set up, and switching the window in front to another, as Windows'
//! language bar does.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, LCIDToLocaleName, LOCALE_ALLOW_NEUTRAL_NAMES, LOCALE_SISO639LANGNAME2,
    LOCALE_SLOCALIZEDDISPLAYNAME,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList, HKL};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
};
use windows::core::PCWSTR;

use crate::types::WindowRef;

/// A keyboard language the user has set up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputLanguage {
    /// Its keyboard layout (`HKL`), to switch to it.
    pub layout: isize,
    /// Three letters, as Windows' taskbar writes them: "ENG", "RUS".
    pub short: String,
    /// Its name in the user's language: "English (United States)".
    pub name: String,
}

/// The keyboard layout of the window in front (`HKL`): of the thread of the window typed into
/// (a program's text box may be another thread's than its frame); `None` when no window is.
pub fn input_now() -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};
    // SAFETY: plain Win32 calls; a window gone since gives thread 0, the caller's layout.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    // SAFETY: as above.
    let mut thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
    let mut info = GUITHREADINFO {
        cbSize: u32::try_from(size_of::<GUITHREADINFO>()).unwrap_or(72),
        ..GUITHREADINFO::default()
    };
    // SAFETY: `info` is the size it says; the thread may have ended since, which fails the call.
    if unsafe { GetGUIThreadInfo(thread, &raw mut info) }.is_ok() && !info.hwndFocus.is_invalid() {
        // SAFETY: as above.
        let focus = unsafe { GetWindowThreadProcessId(info.hwndFocus, None) };
        if focus != 0 {
            thread = focus;
        }
    }
    // SAFETY: as above.
    let layout = unsafe { GetKeyboardLayout(thread) };
    (!layout.is_invalid()).then_some(layout.0 as isize)
}

/// The keyboard languages set up, in Windows' order.
pub fn input_languages() -> Vec<InputLanguage> {
    // SAFETY: asks for the count only.
    let count = unsafe { GetKeyboardLayoutList(None) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    let mut layouts = vec![HKL::default(); count];
    // SAFETY: `layouts` outlives the call and its length is passed.
    let got = unsafe { GetKeyboardLayoutList(Some(&mut layouts)) };
    layouts.truncate(usize::try_from(got).unwrap_or(0));
    layouts
        .into_iter()
        .map(|layout| {
            let raw = layout.0 as isize;
            let (short, name) = language_of(raw);
            InputLanguage {
                layout: raw,
                short,
                name,
            }
        })
        .collect()
}

/// Switches `window` (else the window in front) to the keyboard `layout`, as a click in Windows'
/// language bar does: the window is asked, as Alt+Shift asks it.
pub fn switch_input(layout: isize, window: Option<WindowRef>) {
    let hwnd = window.map_or_else(
        // SAFETY: plain Win32 call.
        || unsafe { GetForegroundWindow() },
        |w| HWND(w.raw() as *mut core::ffi::c_void),
    );
    // SAFETY: posts to a window that may be gone, which fails harmlessly.
    if let Err(e) = unsafe {
        PostMessageW(
            Some(hwnd),
            WM_INPUTLANGCHANGEREQUEST,
            WPARAM(0),
            LPARAM(layout),
        )
    } {
        log::info!("input: switching to {layout:#x} not asked: {e}");
    }
}

/// The language a keyboard layout is for: its three letters and its name. The low word of an
/// `HKL` is the language's id.
fn language_of(layout: isize) -> (String, String) {
    let language = (layout as usize & 0xFFFF) as u32;
    let mut locale = [0u16; 85];
    // SAFETY: `locale` outlives the call and its length is passed.
    let len = unsafe { LCIDToLocaleName(language, Some(&mut locale), LOCALE_ALLOW_NEUTRAL_NAMES) };
    if len <= 0 {
        return (format!("{language:04X}"), format!("{language:04X}"));
    }
    let locale = PCWSTR(locale.as_ptr());
    let short = locale_text(locale, LOCALE_SISO639LANGNAME2)
        .map_or_else(|| format!("{language:04X}"), |s| s.to_uppercase());
    let name = locale_text(locale, LOCALE_SLOCALIZEDDISPLAYNAME).unwrap_or_else(|| short.clone());
    (short, name)
}

/// A value (`LOCALE_*`) of the locale named `locale`.
fn locale_text(locale: PCWSTR, kind: u32) -> Option<String> {
    let mut buffer = [0u16; 128];
    // SAFETY: `locale` is a NUL-ended name the caller keeps; `buffer` outlives the call and its
    // length is passed.
    let len = unsafe { GetLocaleInfoEx(locale, kind, Some(&mut buffer)) };
    let len = usize::try_from(len).ok()?.checked_sub(1)?;
    (len > 0).then(|| String::from_utf16_lossy(&buffer[..len.min(buffer.len())]))
}

#[cfg(test)]
mod tests {
    use super::language_of;

    /// The three letters Windows' taskbar shows, from a layout's language id.
    #[test]
    fn layouts_read_as_windows_writes_them() {
        assert_eq!(language_of(0x0409_0409).0, "ENG");
        assert_eq!(language_of(0x0419_0419).0, "RUS");
        assert_eq!(language_of(0x0422_0422).0, "UKR");
    }
}
