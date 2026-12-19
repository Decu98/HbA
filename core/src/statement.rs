//! Bank statement files (CSV presets for Polish banks, MT940, CAMT.053, other apps' exports)
//! parsed into one row type that the Import module previews, deduplicates and posts.

mod csv;
mod mt940;
mod text;
mod xml;

pub use csv::{csv_columns, detect, header_row, Mapping, Preset};
pub use text::{decode, parse_amount, parse_date};

use crate::err::{bail, Result};
use crate::i18n::tr;

/// One line of a bank statement, as the bank describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub date: crate::dates::Date,
    /// Minor units, signed: positive = money in, negative = money out.
    pub amount: i64,
    /// Counterparty (sender/recipient) as printed by the bank.
    pub payee: String,
    /// Title / description lines joined with spaces.
    pub description: String,
    /// The bank's own transaction id, when the format has one (best for deduplication).
    pub bank_id: Option<String>,
    /// Balance after the operation, when the format has one.
    pub balance: Option<i64>,
    /// ISO 4217 code, when the format states it.
    pub currency: Option<String>,
}

/// Parses a statement file. With `Preset::Auto` the format (CAMT.053, MT940, OFX/QFX, CSV) and
/// the CSV bank layout are detected; any other preset forces CSV with that layout.
pub fn parse(bytes: &[u8], preset: Preset) -> Result<Vec<Row>> {
    let text = decode(bytes);
    if text.trim().is_empty() {
        bail!(tr("The file is empty."));
    }
    if matches!(preset, Preset::Auto) {
        let head = text.trim_start();
        if text.contains("<Document") && text.contains("BkToCstmrStmt") {
            return xml::camt053(&text);
        }
        if head.starts_with("OFXHEADER") || text.contains("<OFX>") {
            return xml::ofx(&text);
        }
        if mt940::looks_like(&text) {
            return mt940::parse(&text);
        }
    }
    csv::parse(&text, preset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    #[test]
    fn format_dispatch_and_errors() {
        assert!(parse(b"", Preset::Auto).is_err());
        let e = parse(b"hello world\nnothing here\n", Preset::Auto).unwrap_err();
        assert_eq!(e.to_string(), "Unrecognised file format");
        // A plain generic CSV with English headers.
        let rows = parse(
            b"Date,Description,Amount\n2024-03-01,Coffee,-4.50\n",
            Preset::Auto,
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].date, rows[0].amount), (ymd(2024, 3, 1), -450));
    }
}
