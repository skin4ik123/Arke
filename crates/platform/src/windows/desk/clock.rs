//! The taskbar's clock: the time and date as the user has Windows write them (12 or 24 hours, the
//! date's order), and the time in UTC.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    DATE_LONGDATE, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetTimeFormatEx,
    TIME_NOSECONDS,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::core::PCWSTR;

/// What the clock shows now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockFace {
    /// The local time, without seconds, in the user's format.
    pub time: String,
    /// The local date, short, in the user's format.
    pub date: String,
    /// The time in UTC, 24 hours (`HH:MM`).
    pub utc: String,
    /// The local date, long ("Friday, 11 December 2026"), for the clock's tooltip.
    pub long_date: String,
    /// Seconds until the minute changes.
    pub next_minute: u64,
}

/// The clock now.
pub fn clock_face() -> ClockFace {
    // SAFETY: plain Win32 calls that return a SYSTEMTIME.
    let local = unsafe { GetLocalTime() };
    // SAFETY: as above.
    let utc = unsafe { GetSystemTime() };
    ClockFace {
        time: time_text(&local),
        date: date_text(&local, DATE_SHORTDATE),
        utc: format!("{:02}:{:02}", utc.wHour, utc.wMinute),
        long_date: date_text(&local, DATE_LONGDATE),
        next_minute: u64::from(60u16.saturating_sub(local.wSecond).max(1)),
    }
}

fn time_text(at: &SYSTEMTIME) -> String {
    let mut buffer = [0u16; 64];
    // SAFETY: `at` and `buffer` outlive the call; the user's locale and format.
    let len = unsafe {
        GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            Some(std::ptr::from_ref(at)),
            PCWSTR::null(),
            Some(&mut buffer),
        )
    };
    text_of(&buffer, len).unwrap_or_else(|| format!("{:02}:{:02}", at.wHour, at.wMinute))
}

fn date_text(at: &SYSTEMTIME, flags: ENUM_DATE_FORMATS_FLAGS) -> String {
    let mut buffer = [0u16; 128];
    // SAFETY: as above.
    let len = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            flags,
            Some(std::ptr::from_ref(at)),
            PCWSTR::null(),
            Some(&mut buffer),
            PCWSTR::null(),
        )
    };
    text_of(&buffer, len)
        .unwrap_or_else(|| format!("{:04}-{:02}-{:02}", at.wYear, at.wMonth, at.wDay))
}

/// The text a `Get*FormatEx` call wrote: `len` characters with the closing NUL.
fn text_of(buffer: &[u16], len: i32) -> Option<String> {
    let len = usize::try_from(len).ok()?.checked_sub(1)?;
    (len > 0).then(|| String::from_utf16_lossy(&buffer[..len.min(buffer.len())]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closing_nul_is_left_out() {
        let buffer: Vec<u16> = "14:32\0".encode_utf16().collect();
        assert_eq!(text_of(&buffer, 6).as_deref(), Some("14:32"));
        assert_eq!(text_of(&buffer, 0), None);
        assert_eq!(text_of(&buffer, 1), None);
    }
}
