//! Dates are stored as ISO `YYYY-MM-DD` text, so SQL string comparison orders them correctly.

use crate::i18n::trf;
use anyhow::{anyhow, Result};
use time::{macros::format_description, Date, Month};

pub fn today() -> Date {
    time::OffsetDateTime::now_local()
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
        .date()
}

pub fn parse(s: &str) -> Result<Date> {
    Date::parse(s.trim(), format_description!("[year]-[month]-[day]"))
        .map_err(|_| anyhow!(trf("'{0}' is not a date (use YYYY-MM-DD)", &[&s])))
}

pub fn fmt(d: Date) -> String {
    d.format(format_description!("[year]-[month]-[day]"))
        .expect("static format")
}

/// Adds months, clamping the day to the target month's length (Jan 31 + 1 → Feb 28/29).
pub fn add_months(d: Date, months: i32) -> Date {
    let total = d.year() * 12 + (d.month() as i32 - 1) + months;
    let (year, month) = (
        total.div_euclid(12),
        Month::try_from((total.rem_euclid(12) + 1) as u8).unwrap(),
    );
    let day = d.day().min(month.length(year));
    Date::from_calendar_date(year, month, day).expect("clamped day is valid")
}

/// First and last day of the month containing `d`.
pub fn month_bounds(d: Date) -> (Date, Date) {
    let first = d.replace_day(1).expect("day 1 exists");
    let last = d
        .replace_day(d.month().length(d.year()))
        .expect("last day exists");
    (first, last)
}

/// Day numbers for a Monday-first 6×7 calendar grid of `month` (1-12); 0 marks cells outside it.
pub fn month_grid(year: i32, month: u8) -> Vec<i32> {
    let mut cells = vec![0; 42];
    let Ok(m) = Month::try_from(month) else {
        return cells;
    };
    let Ok(first) = Date::from_calendar_date(year, m, 1) else {
        return cells;
    };
    let offset = first.weekday().number_days_from_monday() as usize;
    for day in 1..=m.length(year) {
        cells[offset + day as usize - 1] = i32::from(day);
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn month_math() {
        assert_eq!(add_months(date!(2024 - 01 - 31), 1), date!(2024 - 02 - 29));
        assert_eq!(add_months(date!(2023 - 01 - 31), 1), date!(2023 - 02 - 28));
        assert_eq!(add_months(date!(2024 - 11 - 15), 3), date!(2025 - 02 - 15));
        assert_eq!(add_months(date!(2024 - 01 - 15), -1), date!(2023 - 12 - 15));
        assert_eq!(
            month_bounds(date!(2024 - 02 - 10)),
            (date!(2024 - 02 - 01), date!(2024 - 02 - 29))
        );
        assert_eq!(
            parse(&fmt(date!(2026 - 12 - 18))).unwrap(),
            date!(2026 - 12 - 18)
        );
        assert!(parse("2026-13-01").is_err());
        // December 2026 starts on a Tuesday: one blank Monday cell, 31 days.
        let g = month_grid(2026, 12);
        assert_eq!((g[0], g[1], g[31], g[32]), (0, 1, 31, 0));
        // February 2027 starts on a Monday, 28 days.
        let g = month_grid(2027, 2);
        assert_eq!((g[0], g[27], g[28]), (1, 28, 0));
        assert_eq!(month_grid(2026, 13), vec![0; 42]);
    }
}
