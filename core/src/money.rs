//! Money is stored as i64 minor units (grosze, cents) so sums never drift.

use crate::err::{bail, Result};
use crate::i18n::{tr, trf};

/// Parses user input like `12`, `12.5`, `1 234,56` into minor units. Rejects negatives and >2 decimals.
pub fn parse(input: &str) -> Result<i64> {
    let s: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    let s = s.replace(',', ".");
    let (whole, frac) = s.split_once('.').unwrap_or((&s, ""));
    if whole.is_empty() && frac.is_empty()
        || !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 2
    {
        bail!(trf(
            "'{0}' is not a valid amount (use e.g. 1234.56)",
            &[&input]
        ));
    }
    let whole: i64 = if whole.is_empty() { 0 } else { whole.parse()? };
    let frac: i64 = format!("{frac:0<2}").parse()?;
    whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(|| crate::error!(tr("Amount is too large.")))
}

/// Formats minor units as `1 234.56` (thin grouping for readability).
pub fn format(minor: i64) -> String {
    let sign = if minor < 0 { "-" } else { "" };
    let abs = minor.unsigned_abs();
    let whole = (abs / 100).to_string();
    let mut grouped = String::new();
    for (i, ch) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            grouped.push(' ');
        }
        grouped.push(ch);
    }
    format!("{sign}{grouped}.{:02}", abs % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format() {
        assert_eq!(parse("12").unwrap(), 1200);
        assert_eq!(parse("12.5").unwrap(), 1250);
        assert_eq!(parse("1 234,56").unwrap(), 123456);
        assert_eq!(parse(".99").unwrap(), 99);
        for bad in ["", "-5", "1.234", "abc", "1.2.3", "."] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(format(123456), "1 234.56");
        assert_eq!(format(-5), "-0.05");
        assert_eq!(format(100_000_000), "1 000 000.00");
        assert_eq!(
            parse(&format(987654321).replace(' ', "")).unwrap(),
            987654321
        );
    }
}
