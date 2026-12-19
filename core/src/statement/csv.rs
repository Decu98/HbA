//! CSV statements: delimiter and header detection, bank presets and a hand-made column mapping.

use super::text::{parse_amount, parse_date};
use super::Row;
use crate::err::{bail, error, Result};
use crate::i18n::{tr, trf};

/// Which CSV column holds what (0-based). `header_row` counts non-blank records from the top
/// (see [`header_row`]); data starts on the record after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mapping {
    pub date: usize,
    /// One signed amount column, or else separate `inflow` / `outflow` columns.
    pub amount: Option<usize>,
    pub inflow: Option<usize>,
    pub outflow: Option<usize>,
    pub payee: Option<usize>,
    /// Joined with spaces; empty and repeated cells are skipped.
    pub description: Vec<usize>,
    pub bank_id: Option<usize>,
    pub header_row: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preset {
    /// Detect the file format and, for CSV, the bank from the header.
    Auto,
    MBank,
    Ing,
    PkoBp,
    Santander,
    Revolut,
    /// Columns chosen by hand, or a layout recognised from common header names (also YNAB,
    /// Pekao, Millennium).
    Generic(Mapping),
}

// Header names (lowercase, '#' and ':' trimmed), most specific first.
const DATE: &[&str] = &[
    "data operacji",
    "data transakcji",
    "completed date",
    "started date",
    "date",
    "data księgowania",
    "data waluty",
    "data",
];
const AMOUNT: &[&str] = &[
    "kwota transakcji (waluta rachunku)",
    "kwota",
    "kwota operacji",
    "kwota transakcji",
    "kwota w walucie rachunku",
    "amount",
    "wartość",
];
const INFLOW: &[&str] = &[
    "inflow",
    "uznania",
    "wpływy",
    "kwota uznania",
    "credit",
    "money in",
];
const OUTFLOW: &[&str] = &[
    "outflow",
    "obciążenia",
    "wydatki",
    "kwota obciążenia",
    "debit",
    "money out",
];
const PAYEE: &[&str] = &[
    "nadawca/odbiorca",
    "odbiorca/nadawca",
    "dane kontrahenta",
    "kontrahent",
    "nazwa kontrahenta",
    "payee",
    "odbiorca",
    "nadawca",
    "counterparty",
];
const DESCRIPTION: &[&str] = &[
    "opis operacji",
    "opis transakcji",
    "opis",
    "tytuł",
    "tytułem",
    "title",
    "szczegóły",
    "memo",
    "description",
];
const BANK_ID: &[&str] = &[
    "nr transakcji",
    "numer transakcji",
    "id transakcji",
    "transaction id",
    "numer referencyjny",
    "nr referencyjny",
    "reference",
    "id",
];
const BALANCE: &[&str] = &[
    "saldo po operacji",
    "saldo po transakcji",
    "saldo",
    "balance",
];
const CURRENCY: &[&str] = &["waluta", "currency", "waluta rachunku"];
/// iPKO "Key: value" cells that are metadata rather than a title.
const NOISE: &[&str] = &[
    "Rachunek",
    "Adres",
    "Data wykonania",
    "Oryginalna kwota",
    "Numer karty",
    "Numer telefonu",
];

fn norm(h: &str) -> String {
    let h = h
        .trim()
        .trim_start_matches('#')
        .trim_end_matches(':')
        .to_lowercase();
    h.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn position(header: &[String], names: &[&str]) -> Option<usize> {
    names
        .iter()
        .find_map(|n| header.iter().position(|h| h == n))
}

/// The delimiter seen most often outside quotes in the first lines (ties go to `;`).
fn delimiter(text: &str) -> char {
    let sample: Vec<&str> = text.lines().take(40).collect();
    let count = |d: char| {
        let mut quoted = false;
        sample
            .iter()
            .flat_map(|l| l.chars())
            .filter(|&c| {
                quoted ^= c == '"';
                !quoted && c == d
            })
            .count()
    };
    ['\t', ',', ';']
        .into_iter()
        .max_by_key(|&d| count(d))
        .unwrap_or(';')
}

/// RFC 4180 records with the 1-based line each starts on; blank records are dropped.
fn records(text: &str) -> Vec<(usize, Vec<String>)> {
    let delim = delimiter(text);
    let (mut out, mut rec, mut field) = (Vec::new(), Vec::new(), String::new());
    let (mut quoted, mut line, mut start) = (false, 1, 1);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if field.trim().is_empty() => {
                field.clear();
                quoted = true;
            }
            _ if quoted => {
                line += usize::from(c == '\n');
                field.push(c);
            }
            '\r' => {}
            '\n' => {
                rec.push(std::mem::take(&mut field));
                out.push((start, std::mem::take(&mut rec)));
                line += 1;
                start = line;
            }
            _ if c == delim => rec.push(std::mem::take(&mut field)),
            _ => field.push(c),
        }
    }
    rec.push(field);
    out.push((start, rec));
    out.retain(|(_, r)| r.iter().any(|f| !f.trim().is_empty()));
    out
}

/// A mapping from common header names, or None when no date or amount column is named.
fn generic(raw: &[String], header_row: usize) -> Option<Mapping> {
    let h: Vec<String> = raw.iter().map(|s| norm(s)).collect();
    let date = position(&h, DATE)?;
    let amount = position(&h, AMOUNT).or_else(|| {
        h.iter()
            .position(|x| x.starts_with("kwota") && !x.contains("blokad"))
    });
    let (inflow, outflow) = (position(&h, INFLOW), position(&h, OUTFLOW));
    if amount.is_none() && inflow.is_none() && outflow.is_none() {
        return None;
    }
    let payee = position(&h, PAYEE);
    let mut description: Vec<usize> = (0..h.len())
        .filter(|&i| Some(i) != payee && DESCRIPTION.contains(&h[i].as_str()))
        .collect();
    // Unnamed columns, also past the header's end: iPKO puts "Tytuł: …", "Nazwa odbiorcy: …" there.
    description.extend((0..h.len() + 8).filter(|&i| h.get(i).is_none_or(String::is_empty)));
    let bank_id = position(&h, BANK_ID);
    Some(Mapping {
        date,
        amount,
        inflow,
        outflow,
        payee,
        description,
        bank_id,
        header_row,
    })
}

/// The bank whose header signature matches this record, else a generic layout.
fn recognise(raw: &[String], row: usize) -> Option<Preset> {
    let h: Vec<String> = raw.iter().map(|s| norm(s)).collect();
    let has = |n: &str| h.iter().any(|x| x == n);
    let hashed = raw.iter().any(|s| s.trim().starts_with("#Data operacji"));
    Some(if hashed && has("opis operacji") {
        Preset::MBank
    } else if has("data transakcji") && has("dane kontrahenta") {
        Preset::Ing
    } else if has("data operacji") && has("typ transakcji") {
        Preset::PkoBp
    } else if has("data operacji") && has("nadawca/odbiorca") {
        Preset::Santander
    } else if (has("started date") || has("completed date")) && has("state") {
        Preset::Revolut
    } else {
        return generic(raw, row).map(Preset::Generic);
    })
}

/// The column mapping a preset gives for this header record.
fn mapping(preset: &Preset, raw: &[String], row: usize) -> Option<Mapping> {
    let mut m = match preset {
        Preset::Generic(m) => return Some(m.clone()),
        _ => generic(raw, row)?,
    };
    if *preset == Preset::Revolut {
        // Revolut's "Description" is the merchant.
        m.payee = raw.iter().position(|s| norm(s) == "description");
    }
    Some(m)
}

/// The preset (resolved, never `Auto`) and its mapping for a file.
fn resolve(recs: &[(usize, Vec<String>)], preset: &Preset) -> Option<(Preset, Mapping)> {
    if let Preset::Generic(m) = preset {
        return Some((preset.clone(), m.clone()));
    }
    recs.iter().take(60).enumerate().find_map(|(i, (_, r))| {
        let p = match preset {
            Preset::Auto => recognise(r, i)?,
            p => p.clone(),
        };
        mapping(&p, r, i).map(|m| (p, m))
    })
}

/// The CSV layout of a file from its header row (`Generic` for unknown banks with common names).
pub fn detect(text: &str) -> Option<Preset> {
    resolve(&records(text), &Preset::Auto).map(|(p, _)| p)
}

/// Index of the header record: a recognised header, else the first record with two or more
/// cells and no date in them.
pub fn header_row(text: &str) -> usize {
    let recs = records(text);
    resolve(&recs, &Preset::Auto).map_or_else(
        || {
            recs.iter()
                .position(|(_, r)| r.len() > 1 && !r.iter().any(|c| parse_date(c).is_some()))
                .unwrap_or(0)
        },
        |(_, m)| m.header_row,
    )
}

/// The header cells and up to five sample records after it, for a column-mapping screen.
pub fn csv_columns(text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let recs = records(text);
    let row = header_row(text);
    let trim = |r: &Vec<String>| r.iter().map(|c| c.trim().to_string()).collect::<Vec<_>>();
    let header = recs.get(row).map(|(_, r)| trim(r)).unwrap_or_default();
    let samples = recs
        .iter()
        .skip(row + 1)
        .take(5)
        .map(|(_, r)| trim(r))
        .collect();
    (header, samples)
}

fn clean(s: &str) -> String {
    s.trim()
        .trim_matches('\'')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A trailing ISO 4217 code: `PLN`, `-12,50 PLN`.
fn currency_code(s: &str) -> Option<String> {
    let code: String = s
        .trim()
        .chars()
        .rev()
        .take_while(char::is_ascii_alphabetic)
        .collect();
    (code.len() == 3 && code.chars().all(|c| c.is_ascii_uppercase()))
        .then(|| code.chars().rev().collect())
}

pub(super) fn parse(text: &str, preset: Preset) -> Result<Vec<Row>> {
    let recs = records(text);
    let Some((preset, m)) = resolve(&recs, &preset) else {
        bail!(tr("Unrecognised file format"));
    };
    let header: Vec<String> = recs
        .get(m.header_row)
        .map(|(_, r)| r.iter().map(|s| norm(s)).collect())
        .unwrap_or_default();
    let balance = position(&header, BALANCE);
    let currency = position(&header, CURRENCY);
    let revolut = preset == Preset::Revolut;
    let (fee, state) = (position(&header, &["fee"]), position(&header, &["state"]));
    let mut rows = Vec::new();
    for (line, r) in recs.iter().skip(m.header_row + 1) {
        let cell = |i: usize| r.get(i).map_or("", |s| s.trim());
        let date = cell(m.date);
        // Summary and footer lines have no date.
        if !date.chars().any(|c| c.is_ascii_digit()) {
            continue;
        }
        if revolut && state.is_some_and(|i| !matches!(cell(i), "" | "COMPLETED")) {
            continue;
        }
        let date = parse_date(date)
            .ok_or_else(|| error!(trf("Row {0}: invalid date '{1}'", &[line, &date])))?;
        let amount_of = |i: Option<usize>| -> Result<Option<i64>> {
            let s = i.map_or("", cell);
            if s.is_empty() {
                return Ok(None);
            }
            parse_amount(s)
                .map(Some)
                .ok_or_else(|| error!(trf("Row {0}: invalid amount '{1}'", &[line, &s])))
        };
        let amount = match m.amount {
            Some(_) => amount_of(m.amount)?,
            None => match (amount_of(m.inflow)?, amount_of(m.outflow)?) {
                (None, None) => None,
                (i, o) => Some(i.unwrap_or(0).abs() - o.unwrap_or(0).abs()),
            },
        };
        // No amount: a card hold (ING "Blokada") or a summary line.
        let Some(mut amount) = amount else { continue };
        if revolut {
            amount -= amount_of(fee)?.unwrap_or(0).abs();
        }
        let mut payee = m.payee.map_or(String::new(), |i| clean(cell(i)));
        let mut parts: Vec<String> = Vec::new();
        for v in m.description.iter().map(|&i| clean(cell(i))) {
            match v.split_once(": ") {
                Some((k, name))
                    if k.starts_with("Nazwa odbiorcy") || k.starts_with("Nazwa nadawcy") =>
                {
                    if payee.is_empty() {
                        payee = name.to_string();
                    }
                }
                Some(("Lokalizacja", place)) => {
                    let place = place.strip_prefix("Adres: ").unwrap_or(place);
                    if payee.is_empty() {
                        payee = place.split(" Miasto: ").next().unwrap_or(place).to_string();
                    }
                }
                Some(("Tytuł", title)) => parts.push(title.to_string()),
                Some((k, _)) if NOISE.iter().any(|n| k.starts_with(n)) => {}
                _ => parts.push(v),
            }
        }
        parts.retain(|p| !p.is_empty());
        parts.dedup();
        rows.push(Row {
            date,
            amount,
            payee,
            description: parts.join(" "),
            bank_id: m.bank_id.map(|i| clean(cell(i))).filter(|s| !s.is_empty()),
            balance: balance.and_then(|i| parse_amount(cell(i))),
            currency: currency
                .and_then(|i| currency_code(cell(i)))
                .or_else(|| m.amount.and_then(|i| currency_code(cell(i)))),
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    fn rows(text: &str) -> Vec<Row> {
        crate::statement::parse(text.as_bytes(), Preset::Auto).unwrap()
    }

    const MBANK: &str = "mBank S.A. Bankowość Detaliczna;\r
Skrytka Pocztowa 2108;\r
90-959 Łódź 2;\r
;\r
#Klient;\r
JAN KOWALSKI;\r
;\r
#Za okres:;\r
01.01.2024;31.01.2024;\r
;\r
#Waluta;#Wpływy;#Wydatki;\r
PLN;5 000,00;-12,50;\r
;\r
#Data operacji;#Data waluty;#Opis operacji;#Tytuł;#Nadawca/Odbiorca;#Numer konta;#Kwota;#Saldo po operacji;\r
2024-01-03;2024-01-03;\"ZAKUP PRZY UŻYCIU KARTY\";\"ŻABKA Z1234 K.1   WARSZAWA\";\"  \";'';-12,50;4 987,50;\r
2024-01-02;2024-01-02;\"PRZELEW ZEWNĘTRZNY PRZYCHODZĄCY\";\"WYNAGRODZENIE 01/2024\";\"FIRMA SP. Z O.O.  UL. PROSTA 1\";'12114020040000300201355387';5 000,00;5 000,00;\r
;\r
;;;;;;#Saldo końcowe;4 987,50;\r
";

    #[test]
    fn mbank_with_preamble() {
        assert_eq!(detect(MBANK), Some(Preset::MBank));
        assert_eq!(header_row(MBANK), 9);
        let r = rows(MBANK);
        assert_eq!(r.len(), 2);
        assert_eq!(
            r[0],
            Row {
                date: ymd(2024, 1, 3),
                amount: -12_50,
                payee: String::new(),
                description: "ZAKUP PRZY UŻYCIU KARTY ŻABKA Z1234 K.1 WARSZAWA".into(),
                bank_id: None,
                balance: Some(4987_50),
                currency: None,
            }
        );
        assert_eq!(
            (r[1].amount, r[1].payee.as_str()),
            (5000_00, "FIRMA SP. Z O.O. UL. PROSTA 1")
        );
        // The same file as Windows-1250 bytes, the way mBank sends it.
        let cp: Vec<u8> = MBANK
            .chars()
            .map(|c| match c {
                'ł' => 0xB3,
                'Ł' => 0xA3,
                'ó' => 0xF3,
                'ś' => 0x9C,
                'ć' => 0xE6,
                'ę' => 0xEA,
                'ź' => 0x9F,
                'ń' => 0xF1,
                'Ż' => 0xAF,
                'Ę' => 0xCA,
                'Ą' => 0xA5,
                'Ć' => 0xC6,
                c if c.is_ascii() => c as u8,
                c => panic!("add {c} to the test table"),
            })
            .collect();
        assert_eq!(crate::statement::parse(&cp, Preset::Auto).unwrap(), r);
    }

    #[test]
    fn mbank_new_layout_with_currency_in_amount() {
        let text = "#Data operacji;#Opis operacji;#Rachunek;#Kategoria;#Kwota;\n\
                    2024-02-01;\"BIEDRONKA  KRAKÓW\";\"eKonto 1234\";\"Żywność\";\"-12,50 PLN\";\n";
        let r = rows(text);
        assert_eq!(
            (r[0].amount, r[0].currency.as_deref()),
            (-12_50, Some("PLN"))
        );
        assert_eq!(r[0].description, "BIEDRONKA KRAKÓW");
    }

    #[test]
    fn ing_with_transaction_numbers_and_holds() {
        let text = "\"Lista transakcji\"
\"Dokument nr 0123456/2024\"
\"Wygenerowany dnia: 2024-02-01\"

\"Data transakcji\";\"Data księgowania\";\"Dane kontrahenta\";\"Tytuł\";\"Nr rachunku\";\"Nazwa banku\";\"Szczegóły\";\"Nr transakcji\";\"Kwota transakcji (waluta rachunku)\";\"Waluta\";\"Kwota blokady/zwolnienie blokady\";\"Waluta\";\"Kwota płatności w walucie\";\"Waluta\";\"Konto\";\"Saldo po transakcji\";\"Waluta\";;;
2024-01-31;2024-01-31;\"BIEDRONKA 1234  KRAKOW PL\";\"Płatność kartą 30.01.2024 Nr karty 4246xx1234\";;;\"\";\"202403100123456789\";-45,99;PLN;;;;;\"Konto Direct\";1 954,01;PLN;;;
2024-01-30;;\"ALLEGRO SP. Z O.O.\";\"Blokada\";;;\"\";\"\";;;-120,00;PLN;;;\"Konto Direct\";;;;;
2024-01-29;2024-01-29;\"JAN NOWAK UL. DŁUGA 5\";\"Zwrot za obiad\";\"'12105010001000000123456789'\";\"ING Bank Śląski\";\"\";\"202402900987654321\";100,00;PLN;;;;;\"Konto Direct\";2 000,00;PLN;;;
\"Dokument ma charakter informacyjny\"
";
        assert_eq!(detect(text), Some(Preset::Ing));
        let r = rows(text);
        assert_eq!(r.len(), 2, "the card hold has no booked amount");
        assert_eq!(r[0].payee, "BIEDRONKA 1234 KRAKOW PL");
        assert_eq!(
            r[0].description,
            "Płatność kartą 30.01.2024 Nr karty 4246xx1234"
        );
        assert_eq!(r[0].bank_id.as_deref(), Some("202403100123456789"));
        assert_eq!((r[0].amount, r[0].balance), (-45_99, Some(1954_01)));
        assert_eq!(r[0].currency.as_deref(), Some("PLN"));
        assert_eq!((r[1].date, r[1].amount), (ymd(2024, 1, 29), 100_00));
    }

    #[test]
    fn pko_key_value_columns() {
        let text = "\"Data operacji\",\"Data waluty\",\"Typ transakcji\",\"Kwota\",\"Waluta\",\"Saldo po transakcji\",\"Opis transakcji\",\"\",\"\",\"\",\"\"
\"2024-01-15\",\"2024-01-15\",\"Płatność kartą\",\"-23.50\",\"PLN\",\"+1976.50\",\"Tytuł: 000498849 74230784015350156834224\",\"Lokalizacja: Adres: LIDL WARSZAWSKA Miasto: KRAKOW Kraj: POLSKA\",\"Data wykonania operacji: 2024-01-14\",\"Oryginalna kwota operacji: 23.50 PLN\",\"Numer karty: 425125******1234\"
\"2024-01-10\",\"2024-01-10\",\"Przelew na konto\",\"+2000.00\",\"PLN\",\"+2000.00\",\"Rachunek nadawcy: 12 1020 1026 0000 0402 0123 4567\",\"Nazwa nadawcy: ANNA KOWALSKA\",\"Adres nadawcy: UL. ZIELONA 7\",\"Tytuł: Zwrot za bilety\",\"\",\"Extra: past the header\"
";
        assert_eq!(detect(text), Some(Preset::PkoBp));
        let r = rows(text);
        assert_eq!(
            (r[0].amount, r[0].payee.as_str()),
            (-23_50, "LIDL WARSZAWSKA")
        );
        assert_eq!(r[0].description, "000498849 74230784015350156834224");
        assert_eq!(r[0].balance, Some(1976_50));
        assert_eq!(r[1].payee, "ANNA KOWALSKA");
        assert_eq!(r[1].description, "Zwrot za bilety Extra: past the header");
    }

    #[test]
    fn santander_day_first_dates() {
        let text = "Data operacji;Data waluty;Tytuł;Nadawca/Odbiorca;Rachunek nadawcy/odbiorcy;Kwota;Saldo po operacji;
05-01-2024;05-01-2024;\"Opłata za kartę\";\"Santander Bank Polska S.A.\";;-7,00;993,00;
03-01-2024;03-01-2024;\"Przelew środków\";\"Kowalski Jan\";\"PL61109010140000071219812874\";1 000,00;1 000,00;
";
        assert_eq!(detect(text), Some(Preset::Santander));
        let r = rows(text);
        assert_eq!((r[0].date, r[0].amount), (ymd(2024, 1, 5), -7_00));
        assert_eq!(
            (r[1].payee.as_str(), r[1].amount),
            ("Kowalski Jan", 1000_00)
        );
    }

    #[test]
    fn revolut_states_and_fees() {
        let text =
            "Type,Product,Started Date,Completed Date,Description,Amount,Fee,Currency,State,Balance
CARD_PAYMENT,Current,2024-01-04 18:22:01,2024-01-05 09:10:44,Uber,-25.40,0.00,PLN,COMPLETED,474.60
EXCHANGE,Current,2024-01-06 12:00:00,,Exchanged to EUR,-100.00,1.00,PLN,PENDING,
CARD_PAYMENT,Current,2024-01-06 12:00:00,2024-01-06 12:00:00,Zara,-50.00,0.00,PLN,REVERTED,
TRANSFER,Current,2024-01-07 12:00:00,2024-01-07 12:00:01,To Jan,-10.00,0.50,PLN,COMPLETED,464.10
";
        assert_eq!(detect(text), Some(Preset::Revolut));
        let r = rows(text);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].date, r[0].payee.as_str()), (ymd(2024, 1, 5), "Uber"));
        assert_eq!(
            (r[1].amount, r[1].currency.as_deref()),
            (-10_50, Some("PLN"))
        );
    }

    #[test]
    fn ynab_register_and_generic_names() {
        let text = "\u{FEFF}\"Account\",\"Flag\",\"Date\",\"Payee\",\"Category Group/Category\",\"Category Group\",\"Category\",\"Memo\",\"Outflow\",\"Inflow\",\"Cleared\"
\"Konto\",\"\",\"05.01.2024\",\"Biedronka\",\"Codzienne: Jedzenie\",\"Codzienne\",\"Jedzenie\",\"zakupy\",\"45,99zł\",\"0,00zł\",\"Cleared\"
\"Konto\",\"\",\"04.01.2024\",\"Pracodawca\",\"Inflow: Ready to Assign\",\"Inflow\",\"Ready to Assign\",\"\",\"0,00zł\",\"5 000,00zł\",\"Cleared\"
";
        let Some(Preset::Generic(m)) = detect(text) else {
            panic!("not generic")
        };
        assert_eq!(
            (m.date, m.payee, m.outflow, m.inflow),
            (2, Some(3), Some(8), Some(9))
        );
        let r = rows(text);
        assert_eq!((r[0].amount, r[0].description.as_str()), (-45_99, "zakupy"));
        assert_eq!((r[1].amount, r[1].payee.as_str()), (5000_00, "Pracodawca"));
        // Pekao/Millennium-style names with debit and credit columns, tab-separated.
        let tabbed = "Data księgowania\tOpis\tObciążenia\tUznania\tSaldo\n02/01/2024\tCzynsz\t1 200,00\t\t300,00\n";
        let r = rows(tabbed);
        assert_eq!(
            (r[0].date, r[0].amount, r[0].balance),
            (ymd(2024, 1, 2), -1200_00, Some(300_00))
        );
    }

    #[test]
    fn hand_mapping_quoted_newlines_and_errors() {
        let text = "Exported by My Bank\nwhen,what,value,ref\n2024-03-01,\"Line one\nline \"\"two\"\"\",-4.50,A1\n2024-03-02,Tea,-3.00,A2\n";
        let (header, samples) = csv_columns(text);
        assert_eq!(header, ["when", "what", "value", "ref"]);
        assert_eq!(samples[0][1], "Line one\nline \"two\"");
        assert_eq!(header_row(text), 1);
        let m = Mapping {
            date: 0,
            amount: Some(2),
            description: vec![1],
            bank_id: Some(3),
            header_row: 1,
            ..Mapping::default()
        };
        let r = crate::statement::parse(text.as_bytes(), Preset::Generic(m.clone())).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(
            (r[0].description.as_str(), r[0].amount),
            ("Line one line \"two\"", -4_50)
        );
        assert_eq!(r[1].bank_id.as_deref(), Some("A2"));
        // Row numbers are file lines; the quoted newline makes the bad record start on line 5.
        let bad = text.replace("2024-03-02", "2024-02-30");
        let e = crate::statement::parse(bad.as_bytes(), Preset::Generic(m.clone())).unwrap_err();
        assert_eq!(e.to_string(), "Row 5: invalid date '2024-02-30'");
        let bad = text.replace("-3.00", "1x2");
        let e = crate::statement::parse(bad.as_bytes(), Preset::Generic(m)).unwrap_err();
        assert_eq!(e.to_string(), "Row 5: invalid amount '1x2'");
        // A forced preset still finds its header below a preamble.
        let r = crate::statement::parse(MBANK.as_bytes(), Preset::Santander).unwrap();
        assert_eq!(r.len(), 2);
    }
}
