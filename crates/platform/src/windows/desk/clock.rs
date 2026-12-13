//! The taskbar's clock: the time and date as the user has Windows write them (12 or 24 hours, the
//! date's order), the time in UTC, and the clocks Windows was asked to show beside its own.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    DATE_LONGDATE, DATE_SHORTDATE, DATE_YEARMONTH, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx,
    GetLocaleInfoEx, GetTimeFormatEx, LOCALE_IFIRSTDAYOFWEEK, LOCALE_SSHORTESTDAYNAME1,
    TIME_NOSECONDS,
};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation,
    SystemTimeToTzSpecificLocalTimeEx,
};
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
    /// Windows' "Additional clocks" (Date & time settings, up to two), in their order.
    pub others: Vec<OtherClock>,
}

/// A clock Windows was asked to show beside the local one: the name given to it and the time there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OtherClock {
    /// The name given in Windows' settings ("Home"), or its time zone's when none was.
    pub name: String,
    /// The time there, the date before it when the day there isn't today here.
    pub time: String,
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
        others: other_clocks(&utc, &local),
    }
}

/// Where Windows keeps its additional clocks: a key per clock, `1` and `2`.
const OTHER_CLOCKS: &str = r"Control Panel\TimeDate\AdditionalClocks";

/// Windows' additional clocks that are on, at `utc`. Two registry reads a minute when none is
/// on; the time zones are only listed when one is.
fn other_clocks(utc: &SYSTEMTIME, local: &SYSTEMTIME) -> Vec<OtherClock> {
    let wanted: Vec<(Option<String>, String)> = ["1", "2"]
        .iter()
        .filter_map(|n| {
            let key = format!(r"{OTHER_CLOCKS}\{n}");
            (crate::windows::read_reg_dword(HKEY_CURRENT_USER, &key, "Enable")? == 1)
                .then_some(())?;
            let zone = crate::windows::read_reg_string(HKEY_CURRENT_USER, &key, "TzRegKeyName")?;
            let name = crate::windows::read_reg_string(HKEY_CURRENT_USER, &key, "DisplayName")
                .filter(|name| !name.trim().is_empty());
            Some((name, zone))
        })
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let Some(zones) = known_time_zones() else {
        return Vec::new();
    };
    wanted
        .into_iter()
        .filter_map(|(name, zone)| {
            let Some(info) = zones
                .iter()
                .find(|z| zone_key(z).eq_ignore_ascii_case(&zone))
            else {
                log::warn!("clock: no time zone {zone} for an additional clock");
                return None;
            };
            let mut there = SYSTEMTIME::default();
            // SAFETY: `info` and `utc` are valid for the call; `there` is written.
            unsafe { SystemTimeToTzSpecificLocalTimeEx(Some(info), utc, &raw mut there) }.ok()?;
            let today =
                (there.wYear, there.wMonth, there.wDay) == (local.wYear, local.wMonth, local.wDay);
            let time = if today {
                time_text(&there)
            } else {
                format!(
                    "{} {}",
                    date_text(&there, DATE_SHORTDATE),
                    time_text(&there)
                )
            };
            let name = name.unwrap_or_else(|| wide_text(&info.StandardName));
            Some(OtherClock { name, time })
        })
        .collect()
}

/// Reads the time zones ahead, off the UI thread, so the clock's first minute with an additional
/// clock doesn't go through them all there. Background thread.
pub fn read_time_zones() {
    let _ = known_time_zones();
}

/// The time zones, read once they are there: a minute's tick doesn't go through them all again.
/// `None` when Windows listed none (not kept: asked again next time).
fn known_time_zones() -> Option<std::sync::Arc<Vec<DYNAMIC_TIME_ZONE_INFORMATION>>> {
    if let Some(zones) = TIME_ZONES.lock().as_ref() {
        return Some(std::sync::Arc::clone(zones));
    }
    // Read without the lock held: two first reads at once read twice, nothing waits on the other.
    let zones = time_zones();
    if zones.is_empty() {
        return None;
    }
    let zones = std::sync::Arc::new(zones);
    *TIME_ZONES.lock() = Some(std::sync::Arc::clone(&zones));
    Some(zones)
}

/// The time zones Windows knows, once read ([`known_time_zones`]).
static TIME_ZONES: parking_lot::Mutex<Option<std::sync::Arc<Vec<DYNAMIC_TIME_ZONE_INFORMATION>>>> =
    parking_lot::Mutex::new(None);

/// The time zones Windows knows, with their daylight saving rules.
fn time_zones() -> Vec<DYNAMIC_TIME_ZONE_INFORMATION> {
    let mut zones = Vec::new();
    for index in 0..1000 {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: `zone` is written; a non-zero answer (ERROR_NO_MORE_ITEMS) ends the list.
        if unsafe { EnumDynamicTimeZoneInformation(index, &raw mut zone) } != 0 {
            break;
        }
        zones.push(zone);
    }
    zones
}

/// A time zone's registry name ("Russian Standard Time"), which the additional clocks keep.
fn zone_key(zone: &DYNAMIC_TIME_ZONE_INFORMATION) -> String {
    wide_text(&zone.TimeZoneKeyName)
}

/// A fixed UTF-16 buffer up to its first NUL.
fn wide_text(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// `at` (local time) as File Explorer writes a date in its lists: the user's short date and their
/// time without seconds ("12-Dec-26 20:06", "12.12.2026 20:06").
pub fn date_time_text(at: &SYSTEMTIME) -> String {
    format!("{} {}", date_text(at, DATE_SHORTDATE), time_text(at))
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

/// This month as the clock's calendar shows it, in the user's language and week.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Month {
    /// The month and the year ("December 2026"), as Windows writes them.
    pub title: String,
    /// The days' short names, in the week's order (the user's first day first).
    pub weekdays: Vec<String>,
    /// Six weeks of cells: the day of the month, or `None` before the 1st and after the last.
    pub cells: Vec<Option<u32>>,
    /// Today's day of the month.
    pub today: u32,
}

/// This month, for the clock's calendar.
pub fn this_month() -> Month {
    month(0)
}

/// The month `offset` months from this one (back when negative), for the clock's calendar: today
/// is marked in this month only.
pub fn month(offset: i32) -> Month {
    // SAFETY: plain Win32 call that returns a SYSTEMTIME.
    let today = unsafe { GetLocalTime() };
    let (year, month) = shifted(u32::from(today.wYear), u32::from(today.wMonth), offset);
    let week_start = locale_text(LOCALE_IFIRSTDAYOFWEEK)
        .and_then(|t| t.trim().parse::<u32>().ok())
        .filter(|&d| d < 7)
        .unwrap_or(0);
    let weekdays = (0..7)
        .map(|i| {
            let weekday = (week_start + i) % 7;
            locale_text(LOCALE_SSHORTESTDAYNAME1 + weekday).unwrap_or_default()
        })
        .collect();
    let first = SYSTEMTIME {
        wYear: u16::try_from(year).unwrap_or(today.wYear),
        wMonth: u16::try_from(month).unwrap_or(today.wMonth),
        wDay: 1,
        ..today
    };
    Month {
        title: date_text(&first, DATE_YEARMONTH),
        weekdays,
        cells: month_cells(weekday_of(year, month, 1), days_in(year, month), week_start),
        today: if offset == 0 {
            u32::from(today.wDay)
        } else {
            0
        },
    }
}

/// The year and month `offset` months from `month` (1–12) of `year`.
fn shifted(year: u32, month: u32, offset: i32) -> (u32, u32) {
    let index = i64::from(year) * 12 + i64::from(month) - 1 + i64::from(offset);
    let year = u32::try_from(index.div_euclid(12)).unwrap_or(year);
    let month = u32::try_from(index.rem_euclid(12)).map_or(month, |m| m + 1);
    (year, month)
}

/// The day of the week of `day` of `month` (1–12) of `year`: Monday 0 … Sunday 6.
fn weekday_of(year: u32, month: u32, day: u32) -> u32 {
    const SHIFT: [u32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let year = if month < 3 { year - 1 } else { year };
    let sunday_first =
        (year + year / 4 - year / 100 + year / 400 + SHIFT[(month - 1) as usize] + day) % 7;
    (sunday_first + 6) % 7
}

/// Six weeks of a month whose 1st falls on `first_weekday` and that has `days` days, with weeks
/// starting on `week_start` (both Monday 0 … Sunday 6).
fn month_cells(first_weekday: u32, days: u32, week_start: u32) -> Vec<Option<u32>> {
    let lead = (first_weekday + 7 - week_start) % 7;
    (0..42)
        .map(|cell| {
            let day = cell + 1;
            (day > lead && day - lead <= days).then(|| day - lead)
        })
        .collect()
}

/// How many days `month` (1–12) of `year` has.
const fn days_in(year: u32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        _ => 31,
    }
}

/// A value of the user's locale (`LOCALE_*`).
fn locale_text(kind: u32) -> Option<String> {
    let mut buffer = [0u16; 64];
    // SAFETY: the user's locale; `buffer` outlives the call and its length is passed.
    let len = unsafe { GetLocaleInfoEx(PCWSTR::null(), kind, Some(&mut buffer)) };
    text_of(&buffer, len)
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
    fn a_month_is_laid_out_from_the_users_first_day() {
        // December 2026 starts on a Tuesday (1).
        let monday_first = month_cells(1, 31, 0);
        assert_eq!(&monday_first[..3], &[None, Some(1), Some(2)]);
        assert_eq!(monday_first.iter().flatten().count(), 31);
        assert_eq!(monday_first[31], Some(31));
        // Weeks from Sunday (6): Sunday, Monday, then the 1st.
        let sunday_first = month_cells(1, 31, 6);
        assert_eq!(&sunday_first[..3], &[None, None, Some(1)]);
        assert_eq!(
            (days_in(2028, 2), days_in(2100, 2), days_in(2000, 2)),
            (29, 28, 29)
        );
    }

    #[test]
    fn months_go_back_and_on_across_years() {
        assert_eq!(shifted(2026, 12, 1), (2027, 1));
        assert_eq!(shifted(2026, 1, -1), (2025, 12));
        assert_eq!(shifted(2026, 6, -18), (2024, 12));
        // 1 December 2026 is a Tuesday, 1 January 2027 a Friday, 29 February 2028 a Tuesday.
        assert_eq!(weekday_of(2026, 12, 1), 1);
        assert_eq!(weekday_of(2027, 1, 1), 4);
        assert_eq!(weekday_of(2028, 2, 29), 1);
    }

    #[test]
    fn the_closing_nul_is_left_out() {
        let buffer: Vec<u16> = "14:32\0".encode_utf16().collect();
        assert_eq!(text_of(&buffer, 6).as_deref(), Some("14:32"));
        assert_eq!(text_of(&buffer, 0), None);
        assert_eq!(text_of(&buffer, 1), None);
    }
}
