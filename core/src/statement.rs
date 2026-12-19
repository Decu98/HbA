//! Bank statement files (CSV presets for Polish banks, MT940, CAMT.053, other apps' exports)
//! parsed into one row type that the Import module previews, deduplicates and posts.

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
