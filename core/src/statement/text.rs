//! Text decoding and the number/date formats banks print.

use crate::dates::Date;

/// Windows-1250 bytes 0x80..=0xFF, one row of 16 per line (U+FFFD where the code page has a hole).
const CP1250_HIGH: [&str; 8] = [
    "€\u{FFFD}‚\u{FFFD}„…†‡\u{FFFD}‰Š‹ŚŤŽŹ",
    "\u{FFFD}‘’“”•–—\u{FFFD}™š›śťžź",
    "\u{A0}ˇ˘Ł¤Ą¦§¨©Ş«¬\u{AD}®Ż",
    "°±˛ł´µ¶·¸ąş»Ľ˝ľż",
    "ŔÁÂĂÄĹĆÇČÉĘËĚÍÎĎ",
    "ĐŃŇÓÔŐÖ×ŘŮÚŰÜÝŢß",
    "ŕáâăäĺćçčéęëěíîď",
    "đńňóôőö÷řůúűüýţ˙",
];

/// Bytes where ISO-8859-2 puts a Polish letter that Windows-1250 puts elsewhere.
const ISO_8859_2_POLISH: [(u8, char); 6] = [
    (0xA1, 'Ą'),
    (0xA6, 'Ś'),
    (0xAC, 'Ź'),
    (0xB1, 'ą'),
    (0xB6, 'ś'),
    (0xBC, 'ź'),
];
/// The same six letters' Windows-1250 bytes.
const CP1250_POLISH: [u8; 6] = [0xA5, 0x8C, 0x8F, 0xB9, 0x9C, 0x9F];

/// Decodes a statement file: UTF-8 (BOM stripped) when valid, otherwise Windows-1250, switching
/// the six letters that differ to ISO-8859-2 when those bytes dominate (mBank MT940 uses it).
pub fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let table: Vec<char> = CP1250_HIGH.iter().flat_map(|r| r.chars()).collect();
    let count = |set: &[u8]| bytes.iter().filter(|b| set.contains(b)).count();
    let iso_bytes: Vec<u8> = ISO_8859_2_POLISH.iter().map(|(b, _)| *b).collect();
    let iso = count(&iso_bytes) > count(&CP1250_POLISH);
    bytes
        .iter()
        .map(|&b| match b {
            0..=0x7F => char::from(b),
            _ if iso => ISO_8859_2_POLISH
                .iter()
                .find(|(x, _)| *x == b)
                .map_or(table[usize::from(b - 0x80)], |(_, c)| *c),
            _ => table[usize::from(b - 0x80)],
        })
        .collect()
}

/// Parses amounts as banks print them: `1 230,00`, `-1 230,00`, `1230.00`, `-12,50 PLN`,
/// `1,234.56`, `$12.50`, `12,50-`; spaces (also non-breaking) and currency marks are ignored.
pub fn parse_amount(s: &str) -> Option<i64> {
    let s: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '\u{A0}' | '\u{202F}'))
        .collect();
    let first = s.find(|c: char| c.is_ascii_digit())?;
    let last = s.rfind(|c: char| c.is_ascii_digit())?;
    let (prefix, number, suffix) = (&s[..first], &s[first..=last], &s[last + 1..]);
    let minus = |p: &str| p.contains(['-', '−']);
    let negative = minus(prefix) || suffix.starts_with(['-', '−']);
    if !number
        .chars()
        .all(|c| c.is_ascii_digit() || c == ',' || c == '.')
    {
        return None;
    }
    let (commas, dots) = (number.matches(',').count(), number.matches('.').count());
    // The decimal separator is the last of a mixed pair, or a lone one not followed by 3 digits.
    let decimal = match (commas, dots) {
        (0, 0) => None,
        (_, 0) | (0, _) => {
            let sep = if commas > 0 { ',' } else { '.' };
            let tail = number.len() - number.rfind(sep)? - 1;
            (commas + dots == 1 && tail != 3).then_some(sep)
        }
        _ => number
            .rfind([',', '.'])
            .map(|i| number.as_bytes()[i] as char),
    };
    let (whole, frac) = match decimal {
        Some(sep) => number.rsplit_once(sep).filter(|(w, _)| !w.contains(sep))?,
        None => (number, ""),
    };
    let whole: String = whole.chars().filter(char::is_ascii_digit).collect();
    if frac.contains([',', '.']) || frac.len() > 2 && frac[2..].chars().any(|c| c != '0') {
        return None;
    }
    let cents: i64 = format!("{:0<2}", &frac[..frac.len().min(2)]).parse().ok()?;
    let value = if whole.is_empty() {
        0
    } else {
        whole.parse::<i64>().ok()?
    }
    .checked_mul(100)?
    .checked_add(cents)?;
    Some(if negative { -value } else { value })
}

/// Parses `YYYY-MM-DD`, `DD-MM-YYYY`, `DD.MM.YYYY`, `DD/MM/YYYY` (also `YYYY.MM.DD`, `YYYYMMDD`);
/// a time after the date (`2024-01-05 10:22`, `2024-01-05T10:22`) is ignored.
pub fn parse_date(s: &str) -> Option<Date> {
    let s = s.trim().trim_matches(['"', '\'']);
    let s = s.split([' ', 'T']).next()?;
    let num = |p: &str| p.parse::<u32>().ok();
    let (y, m, d) = if s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit()) {
        (num(&s[..4])?, num(&s[4..6])?, num(&s[6..])?)
    } else {
        let parts: Vec<&str> = s.split(['-', '.', '/']).collect();
        let [a, b, c] = parts[..] else { return None };
        if ![a, b, c]
            .iter()
            .all(|p| p.bytes().all(|x| x.is_ascii_digit()))
        {
            return None;
        }
        match (a.len(), c.len()) {
            (4, 1..=2) if b.len() <= 2 => (num(a)?, num(b)?, num(c)?),
            (1..=2, 4) if b.len() <= 2 => (num(c)?, num(b)?, num(a)?),
            _ => return None,
        }
    };
    Date::from_ymd(y as i32, u8::try_from(m).ok()?, u8::try_from(d).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    #[test]
    fn decoding() {
        let table: Vec<char> = CP1250_HIGH.iter().flat_map(|r| r.chars()).collect();
        assert_eq!(table.len(), 128);
        assert_eq!(
            decode(b"\xEF\xBB\xBFza\xC5\xBC\xC3\xB3\xC5\x82\xC4\x87"),
            "zażółć"
        );
        // "ą ę ł ó ś ź ż ń ć" and capitals in Windows-1250.
        let cp =
            b"\xB9 \xEA \xB3 \xF3 \x9C \x9F \xBF \xF1 \xE6 \xA5\xCA\xA3\xD3\x8C\x8F\xAF\xD1\xC6";
        assert_eq!(decode(cp), "ą ę ł ó ś ź ż ń ć ĄĘŁÓŚŹŻŃĆ");
        assert_eq!(decode(b"Op\xB3ata \x80 5"), "Opłata € 5");
        // The same letters in ISO-8859-2 (mBank MT940).
        let iso = b"\xB1 \xEA \xB3 \xF3 \xB6 \xBC \xBF \xF1 \xE6 \xA1\xA6\xAC";
        assert_eq!(decode(iso), "ą ę ł ó ś ź ż ń ć ĄŚŹ");
    }

    #[test]
    fn amounts() {
        for (s, v) in [
            ("1 230,00", 1230_00),
            ("-1 230,00", -1230_00),
            ("1230.00", 1230_00),
            ("\"-12,50 PLN\"", -12_50),
            ("-12,50PLN", -12_50),
            ("1\u{A0}234,5", 1234_50),
            ("1\u{202F}000 000,01 zł", 1_000_000_01),
            ("1,234.56", 1234_56),
            ("1.234,56", 1234_56),
            ("1,230", 1230_00),
            ("$12.50", 12_50),
            ("-$12.50", -12_50),
            ("12,50-", -12_50),
            ("+7", 7_00),
            ("0,1", 10),
            ("1234,", 1234_00),
            ("-12.5000", -12_50),
            ("−3,00", -3_00),
        ] {
            assert_eq!(parse_amount(s), Some(v), "{s}");
        }
        assert_eq!(parse_amount("1.234"), Some(1234_00)); // a lone separator before 3 digits groups
        for bad in ["", "abc", "PLN", "2024-01-05", "1,2,3.4.5", "1.2.3,4.5"] {
            assert_eq!(parse_amount(bad), None, "{bad}");
        }
    }

    #[test]
    fn dates() {
        for s in [
            "2024-01-05",
            "05-01-2024",
            "05.01.2024",
            "05/01/2024",
            "5.1.2024",
            "2024.01.05",
            "20240105",
            "2024-01-05 10:22:11",
            "2024-01-05T10:22:11",
            "'2024-01-05'",
        ] {
            assert_eq!(parse_date(s), Some(ymd(2024, 1, 5)), "{s}");
        }
        for bad in [
            "",
            "Saldo",
            "2024-13-01",
            "31.02.2024",
            "24-01-05",
            "1/2",
            "x5.01.2024",
        ] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
    }
}
