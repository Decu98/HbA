//! SWIFT MT940 statements, including the Polish structured `:86:` subfields (`~20`… or `<20`…).

use super::text::parse_amount;
use super::Row;
use crate::dates::Date;
use crate::err::{error, Error, Result};
use crate::i18n::trf;

pub(super) fn looks_like(text: &str) -> bool {
    let has = |tag: &str| text.lines().any(|l| l.trim_start().starts_with(tag));
    text.trim_start().starts_with("{1:") || has(":20:") && (has(":61:") || has(":60F:"))
}

/// `(tag, value)` pairs; continuation lines are appended to the value after a newline.
fn fields(text: &str) -> Vec<(&str, String)> {
    let mut out: Vec<(&str, String)> = Vec::new();
    for line in text.lines() {
        let tag = line
            .strip_prefix(':')
            .and_then(|r| r.split_once(':'))
            .filter(|(t, _)| {
                (2..=3).contains(&t.len()) && t.chars().all(|c| c.is_ascii_alphanumeric())
            });
        if let Some((tag, value)) = tag {
            out.push((tag, value.to_string()));
        } else if line.starts_with('{') || matches!(line.trim(), "-}" | "-" | "}" | "") {
            // SWIFT block markers.
        } else if let Some((_, value)) = out.last_mut() {
            value.push('\n');
            value.push_str(line);
        }
    }
    out
}

fn yymmdd(s: &str) -> Option<Date> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u8>().ok();
    let yy = i32::from(n(0..2)?);
    Date::from_ymd(
        if yy > 79 { 1900 + yy } else { 2000 + yy },
        n(2..4)?,
        n(4..6)?,
    )
}

/// `:60F:` / `:62F:` balance, e.g. `C240101PLN1000,00` → (100000, "PLN").
fn balance(v: &str) -> Result<(i64, String)> {
    let bad = || error!(trf("Invalid MT940 balance '{0}'", &[&v]));
    let sign = match v.get(..1) {
        Some("C") => 1,
        Some("D") => -1,
        _ => return Err(bad()),
    };
    let currency = v.get(7..10).ok_or_else(bad)?.to_string();
    let amount = v.get(10..).and_then(parse_amount).ok_or_else(bad)?;
    Ok((sign * amount, currency))
}

/// `:61:` statement line: date, optional entry date, C/D/RC/RD, amount, type code, references.
fn statement_line(v: &str) -> Result<Row> {
    let first = v.lines().next().unwrap_or("").trim();
    let bad = || -> Error { error!(trf("Invalid MT940 statement line '{0}'", &[&first])) };
    let date = yymmdd(first).ok_or_else(bad)?;
    let b = first.as_bytes();
    let mut i = 6;
    if b.get(6..10)
        .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    {
        i = 10;
    }
    let rest = &first[i..];
    let (sign, mark) = [("RC", -1), ("RD", 1), ("C", 1), ("D", -1)]
        .into_iter()
        .find(|(m, _)| rest.starts_with(m))
        .map(|(m, s)| (s, m.len()))
        .ok_or_else(bad)?;
    i += mark;
    // Optional funds code: the third letter of the currency.
    if b.get(i).is_some_and(u8::is_ascii_alphabetic) {
        i += 1;
    }
    let end = first[i..]
        .find(|c: char| !(c.is_ascii_digit() || c == ','))
        .map_or(first.len(), |e| i + e);
    let amount = parse_amount(&first[i..end]).ok_or_else(bad)?;
    // After the amount: a 4-character type code (N073, NTRF…), then `customer ref//bank ref`.
    let refs = first.get(end + 4..).unwrap_or("");
    let (customer, bank) = refs.split_once("//").unwrap_or((refs, ""));
    let bank_id = [bank, customer]
        .into_iter()
        .map(str::trim)
        .find(|s| !s.is_empty() && *s != "NONREF")
        .map(String::from);
    Ok(Row {
        date,
        amount: sign * amount,
        payee: String::new(),
        description: String::new(),
        bank_id,
        balance: None,
        currency: None,
    })
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fills payee and description from `:86:`: structured `~NN` / `<NN` subfields when present.
fn describe(row: &mut Row, v: &str) {
    let b = v.as_bytes();
    let sep = (0..b.len()).find(|&i| {
        matches!(b[i], b'~' | b'<')
            && b.get(i + 1..i + 3)
                .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    });
    let Some(sep) = sep.map(|i| b[i] as char) else {
        row.description = squash(v);
        return;
    };
    // Subfields wrap at a fixed width, often mid-word, so lines join without a space.
    let joined: String = v.lines().collect();
    let (mut title, mut name, mut kind, mut iban) = (String::new(), String::new(), "", "");
    for part in joined.split(sep).skip(1) {
        let value = part.get(2..).unwrap_or("");
        match part.get(..2).and_then(|c| c.parse::<u8>().ok()) {
            Some(20..=25) => title.push_str(value),
            Some(32 | 33) => name.push_str(value),
            Some(38) => iban = value,
            Some(0) => kind = value,
            _ => {}
        }
    }
    row.payee = squash(if name.trim().is_empty() { iban } else { &name });
    row.description = squash(if title.trim().is_empty() {
        kind
    } else {
        &title
    });
}

pub(super) fn parse(text: &str) -> Result<Vec<Row>> {
    let (mut rows, mut running, mut currency) = (Vec::<Row>::new(), None, None);
    let mut previous = "";
    for (tag, value) in fields(text) {
        match tag {
            "60F" | "60M" => {
                let (opening, code) = balance(value.trim())?;
                running = Some(opening);
                currency = Some(code);
            }
            "61" => {
                let mut row = statement_line(&value)?;
                if let Some(b) = running.as_mut() {
                    *b += row.amount;
                    row.balance = Some(*b);
                }
                row.currency = currency.clone();
                rows.push(row);
            }
            "86" if previous == "61" => {
                if let Some(row) = rows.last_mut() {
                    describe(row, &value);
                }
            }
            _ => {}
        }
        previous = tag;
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use crate::dates::ymd;
    use crate::statement::{parse, Preset};

    const MT940: &str = "{1:F01BREXPLPWAXXX0000000000}{2:I940BREXPLPWXXXXN}{4:
:20:MT940
:25:/PL61114020040000300201355387
:28C:00001/001
:60F:C240101PLN1000,00
:61:2401030103D12,50NTRFNONREF//24010312345678
:86:073~00PŁATNOŚĆ KARTĄ~20ŻABKA Z1234 K.1 ~21WARSZAWA~32ŻABKA POLSKA SP. Z O
.O.~38PL61109010140000071219812874
:61:240105C5000,00N051NONREF//24010598765432
:86:051<00PRZELEW PRZYCHODZĄCY<20WYNAGRODZENIE 01/<212024<32FIRMA SP. Z O.O.<33 WARSZAWA
:61:2401060106RD1,00NTRFREF123
:86:Zwrot prowizji
za grudzień
:61:240107D7,00NTRFNONREF
:86:~00OPŁATA~38PL27114020040000300201355387
:62F:C240107PLN5981,50
:86:Saldo końcowe
-}";

    #[test]
    fn statement_with_polish_subfields() {
        let r = parse(MT940.as_bytes(), Preset::Auto).unwrap();
        assert_eq!(r.len(), 4);
        assert_eq!((r[0].date, r[0].amount), (ymd(2024, 1, 3), -12_50));
        assert_eq!(r[0].payee, "ŻABKA POLSKA SP. Z O.O.");
        assert_eq!(r[0].description, "ŻABKA Z1234 K.1 WARSZAWA");
        assert_eq!(r[0].bank_id.as_deref(), Some("24010312345678"));
        assert_eq!(
            (r[0].balance, r[0].currency.as_deref()),
            (Some(987_50), Some("PLN"))
        );
        assert_eq!(r[1].description, "WYNAGRODZENIE 01/2024");
        assert_eq!(
            (r[1].payee.as_str(), r[1].amount),
            ("FIRMA SP. Z O.O. WARSZAWA", 5000_00)
        );
        // RD = reversed debit: money back in; unstructured text keeps its words apart.
        assert_eq!(
            (r[2].amount, r[2].bank_id.as_deref()),
            (1_00, Some("REF123"))
        );
        assert_eq!(r[2].description, "Zwrot prowizji za grudzień");
        // No title or name: the type text and the IBAN stand in; the closing :86: is ignored.
        assert_eq!(
            (r[3].description.as_str(), r[3].payee.as_str()),
            ("OPŁATA", "PL27114020040000300201355387")
        );
        assert_eq!(
            (r[3].bank_id.as_deref(), r[3].balance),
            (None, Some(5981_50))
        );
    }

    #[test]
    fn iso_8859_2_bytes_and_errors() {
        let bytes = b":20:X\r\n:25:/PL1\r\n:60F:C240101PLN0,00\r\n:61:240103D1,00NTRFNONREF\r\n:86:~20Op\xB3ata za \xB6mieci\r\n";
        let r = parse(bytes, Preset::Auto).unwrap();
        assert_eq!(
            (r[0].description.as_str(), r[0].amount),
            ("Opłata za śmieci", -1_00)
        );
        let e = parse(b":20:X\n:61:240103X1,00NTRF\n", Preset::Auto).unwrap_err();
        assert_eq!(
            e.to_string(),
            "Invalid MT940 statement line '240103X1,00NTRF'"
        );
    }
}
