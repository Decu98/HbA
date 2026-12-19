//! Calendar dates without external crates. Dates are stored as ISO `YYYY-MM-DD` text, so SQL string
//! comparison orders them correctly. Day arithmetic uses Howard Hinnant's days-from-civil
//! algorithms (proleptic Gregorian calendar); "today" asks the OS for the local date.

use crate::err::{error, Result};
use crate::i18n::trf;

/// A calendar date. Field order makes the derived ordering chronological.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: i32,
    month: u8,
    day: u8,
}

pub fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Days in `month` (1-12) of `year`; 0 for an invalid month.
pub fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01.
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let (m, d) = (i64::from(month), i64::from(day));
    let y = i64::from(year) - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as i32, month as u8, day as u8)
}

impl Date {
    /// Earliest representable date, used as a placeholder.
    pub const MIN: Date = Date {
        year: -9999,
        month: 1,
        day: 1,
    };

    pub fn from_ymd(year: i32, month: u8, day: u8) -> Option<Date> {
        (day >= 1 && day <= days_in_month(year, month) && (-9999..=9999).contains(&year))
            .then_some(Date { year, month, day })
    }

    pub fn year(self) -> i32 {
        self.year
    }

    /// 1 = January … 12 = December.
    pub fn month(self) -> u8 {
        self.month
    }

    pub fn day(self) -> u8 {
        self.day
    }

    /// 0 = Monday … 6 = Sunday.
    pub fn weekday_from_monday(self) -> u8 {
        // 1970-01-01 was a Thursday (3).
        (self.days() + 3).rem_euclid(7) as u8
    }

    fn days(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    pub fn plus_days(self, n: i64) -> Date {
        let (year, month, day) = civil_from_days(self.days() + n);
        Date { year, month, day }
    }

    /// Whole days from `earlier` to `self` (negative if `self` is earlier).
    pub fn days_since(self, earlier: Date) -> i64 {
        self.days() - earlier.days()
    }

    pub fn with_day(self, day: u8) -> Option<Date> {
        Date::from_ymd(self.year, self.month, day)
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// A date from literal parts; panics on an invalid date (for tests and constants).
pub fn ymd(year: i32, month: u8, day: u8) -> Date {
    Date::from_ymd(year, month, day).unwrap_or_else(|| panic!("invalid date {year}-{month}-{day}"))
}

/// The local calendar date, falling back to UTC if the OS call fails.
pub fn today() -> Date {
    local_ymd()
        .and_then(|(y, m, d)| Date::from_ymd(y, m, d))
        .unwrap_or_else(|| {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            ymd(1970, 1, 1).plus_days(secs.div_euclid(86_400))
        })
}

#[cfg(windows)]
fn local_ymd() -> Option<(i32, u8, u8)> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
    }
    let mut st = SystemTime::default();
    // SAFETY: GetLocalTime only writes into the SYSTEMTIME struct we own.
    unsafe { GetLocalTime(&mut st) };
    Some((i32::from(st.year), st.month as u8, st.day as u8))
}

#[cfg(unix)]
fn local_ymd() -> Option<(i32, u8, u8)> {
    use std::os::raw::{c_char, c_int, c_long};
    // POSIX `struct tm` plus the gmtoff/zone fields glibc, musl and macOS all append.
    #[repr(C)]
    struct Tm {
        sec: c_int,
        min: c_int,
        hour: c_int,
        mday: c_int,
        mon: c_int,
        year: c_int,
        wday: c_int,
        yday: c_int,
        isdst: c_int,
        gmtoff: c_long,
        zone: *const c_char,
    }
    extern "C" {
        fn time(t: *mut i64) -> i64;
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }
    // SAFETY: `time` accepts null; `localtime_r` writes only into our `tm` and returns null on error.
    unsafe {
        let now = time(std::ptr::null_mut());
        let mut tm: Tm = std::mem::zeroed();
        if localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        Some((tm.year + 1900, (tm.mon + 1) as u8, tm.mday as u8))
    }
}

#[cfg(not(any(windows, unix)))]
fn local_ymd() -> Option<(i32, u8, u8)> {
    None
}

/// Parses strict `YYYY-MM-DD`.
pub fn parse(s: &str) -> Result<Date> {
    let t = s.trim();
    let b = t.as_bytes();
    let digits = |r: std::ops::Range<usize>| -> Option<u32> {
        b.get(r.clone())?
            .iter()
            .all(u8::is_ascii_digit)
            .then(|| t[r].parse().ok())?
    };
    let parsed = (b.len() == 10 && b[4] == b'-' && b[7] == b'-')
        .then(|| Some((digits(0..4)?, digits(5..7)?, digits(8..10)?)))
        .flatten()
        .and_then(|(y, m, d)| Date::from_ymd(y as i32, m as u8, d as u8));
    parsed.ok_or_else(|| error!(trf("'{0}' is not a date (use YYYY-MM-DD)", &[&s])))
}

pub fn fmt(d: Date) -> String {
    d.to_string()
}

/// Adds months, clamping the day to the target month's length (Jan 31 + 1 → Feb 28/29).
pub fn add_months(d: Date, months: i32) -> Date {
    let total = d.year * 12 + (i32::from(d.month) - 1) + months;
    let (year, month) = (total.div_euclid(12), (total.rem_euclid(12) + 1) as u8);
    let day = d.day.min(days_in_month(year, month));
    Date { year, month, day }
}

/// First and last day of the month containing `d`.
pub fn month_bounds(d: Date) -> (Date, Date) {
    let last = days_in_month(d.year, d.month);
    (Date { day: 1, ..d }, Date { day: last, ..d })
}

/// January 1st of `d`'s year.
pub fn year_start(d: Date) -> Date {
    Date {
        month: 1,
        day: 1,
        ..d
    }
}

/// Day numbers for a Monday-first 6×7 calendar grid of `month` (1-12); 0 marks cells outside it.
pub fn month_grid(year: i32, month: u8) -> Vec<i32> {
    let mut cells = vec![0; 42];
    let Some(first) = Date::from_ymd(year, month, 1) else {
        return cells;
    };
    let offset = usize::from(first.weekday_from_monday());
    for day in 1..=days_in_month(year, month) {
        cells[offset + usize::from(day) - 1] = i32::from(day);
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_math() {
        assert_eq!(add_months(ymd(2024, 1, 31), 1), ymd(2024, 2, 29));
        assert_eq!(add_months(ymd(2023, 1, 31), 1), ymd(2023, 2, 28));
        assert_eq!(add_months(ymd(2024, 11, 15), 3), ymd(2025, 2, 15));
        assert_eq!(add_months(ymd(2024, 1, 15), -1), ymd(2023, 12, 15));
        assert_eq!(
            month_bounds(ymd(2024, 2, 10)),
            (ymd(2024, 2, 1), ymd(2024, 2, 29))
        );
        assert_eq!(parse(&fmt(ymd(2026, 12, 18))).unwrap(), ymd(2026, 12, 18));
        assert!(parse("2026-13-01").is_err());
        // December 2026 starts on a Tuesday: one blank Monday cell, 31 days.
        let g = month_grid(2026, 12);
        assert_eq!((g[0], g[1], g[31], g[32]), (0, 1, 31, 0));
        // February 2027 starts on a Monday, 28 days.
        let g = month_grid(2027, 2);
        assert_eq!((g[0], g[27], g[28]), (1, 28, 0));
        assert_eq!(month_grid(2026, 13), vec![0; 42]);
    }

    #[test]
    fn civil_round_trip_and_known_weekdays() {
        // Every day across four centuries survives days -> civil -> days and stays consecutive.
        let mut prev = days_from_civil(1899, 12, 31);
        for days in days_from_civil(1900, 1, 1)..days_from_civil(2300, 1, 1) {
            let (y, m, d) = civil_from_days(days);
            assert!(Date::from_ymd(y, m, d).is_some(), "{y}-{m}-{d}");
            assert_eq!(days_from_civil(y, m, d), days);
            assert_eq!(days, prev + 1);
            prev = days;
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(ymd(2026, 12, 18).weekday_from_monday(), 4); // Friday
        assert_eq!(ymd(2000, 1, 1).weekday_from_monday(), 5); // Saturday
        assert_eq!(ymd(1969, 12, 31).weekday_from_monday(), 2); // Wednesday
        assert_eq!(ymd(2024, 2, 28).plus_days(1), ymd(2024, 2, 29));
        assert_eq!(ymd(2023, 2, 28).plus_days(1), ymd(2023, 3, 1));
        assert_eq!(ymd(2026, 12, 31).plus_days(1), ymd(2027, 1, 1));
        assert_eq!(ymd(2027, 1, 8).days_since(ymd(2026, 12, 18)), 21);
        assert_eq!(ymd(2026, 12, 18).days_since(ymd(2027, 1, 8)), -21);
        assert!(
            is_leap_year(2000) && !is_leap_year(1900) && is_leap_year(2024) && !is_leap_year(2026)
        );
        assert!(ymd(2026, 1, 31) < ymd(2026, 2, 1) && ymd(2025, 12, 31) < ymd(2026, 1, 1));
    }

    #[test]
    fn strict_parsing() {
        assert_eq!(parse(" 2024-02-29 ").unwrap(), ymd(2024, 2, 29));
        for bad in [
            "2023-02-29",
            "2026-04-31",
            "2026-00-10",
            "26-01-01",
            "2026/01/01",
            "2026-1-01",
            "+026-01-01",
            "abcd-ef-gh",
            "",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(fmt(ymd(5, 3, 7)), "0005-03-07");
        assert_eq!(year_start(ymd(2026, 12, 18)), ymd(2026, 1, 1));
        let t = today();
        assert!(t.year() >= 2024, "local date looks wrong: {t:?}");
    }
}
