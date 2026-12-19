//! Multi-currency: foreign accounts and postings, converted to the app's currency with NBP
//! (Narodowy Bank Polski) table A mid rates, cached in `fx_rates`.
//!
//! A posting in a foreign currency keeps its original amount (`orig_amount`, `orig_currency`)
//! while `amount` holds the value in the app's currency on that day. Every total, budget,
//! report and benchmark therefore stays in one currency without any conversion of its own.

use crate::dates::{self, Date};
use crate::err::{bail, ensure, Context, Result};
use crate::i18n::{tr, trf};
use rusqlite::{params, Connection, OptionalExtension};

/// Currencies offered for accounts (NBP table A publishes all of these daily).
pub const COMMON: &[&str] = &[
    "EUR", "USD", "GBP", "CHF", "CZK", "SEK", "NOK", "DKK", "UAH", "JPY", "CAD", "AUD",
];

/// NBP rates are published on business days; look back this far for the last one.
const LOOKBACK_DAYS: i64 = 10;

const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(600);

thread_local! {
    /// Currency → when its last download failed.
    static FAILED: std::cell::RefCell<std::collections::HashMap<String, std::time::Instant>> =
        Default::default();
}

/// The app's own currency (setting `currency`, PLN by default).
pub fn base(conn: &Connection) -> Result<String> {
    Ok(crate::db::get_setting(conn, "currency")?.unwrap_or_else(|| "PLN".into()))
}

/// True when `code` is empty or the app's currency.
pub fn is_base(conn: &Connection, code: &str) -> Result<bool> {
    Ok(code.is_empty() || code.eq_ignore_ascii_case(&base(conn)?))
}

/// PLN per unit of `code` × 1 000 000 on `date`: the last NBP rate published on or before it.
/// Uses the cache, fetching from api.nbp.pl when missing.
pub fn pln_rate(conn: &Connection, code: &str, date: Date) -> Result<i64> {
    let code = code.to_ascii_uppercase();
    if code == "PLN" {
        return Ok(1_000_000);
    }
    if let Some(r) = cached(conn, &code, date)? {
        return Ok(r);
    }
    // Offline: after a failed download, don't try that currency again for a while, so views that
    // refresh after every action don't stall on the network each time.
    let failed = FAILED.with(|f| {
        f.borrow()
            .get(&code)
            .is_some_and(|t| t.elapsed() < RETRY_AFTER)
    });
    if failed {
        bail!(trf(
            "Could not download the {0} exchange rate from NBP.",
            &[&code]
        ));
    }
    let fetched = match fetch(&code, date.plus_days(-LOOKBACK_DAYS), date) {
        Ok(f) => f,
        Err(e) => {
            FAILED.with(|f| {
                f.borrow_mut()
                    .insert(code.clone(), std::time::Instant::now())
            });
            return Err(e);
        }
    };
    store(conn, &code, &fetched)?;
    cached(conn, &code, date)?.context(trf(
        "No NBP exchange rate for {0} around {1}.",
        &[&code, &dates::fmt(date)],
    ))
}

fn cached(conn: &Connection, code: &str, date: Date) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT rate_e6 FROM fx_rates WHERE currency = ?1 AND date <= ?2 AND date >= ?3
             ORDER BY date DESC LIMIT 1",
            params![
                code,
                dates::fmt(date),
                dates::fmt(date.plus_days(-LOOKBACK_DAYS))
            ],
            |r| r.get(0),
        )
        .optional()?)
}

/// Saves rates (e.g. typed in by hand when offline, or fetched).
pub fn store(conn: &Connection, code: &str, rates: &[(Date, i64)]) -> Result<()> {
    for (d, r) in rates {
        ensure!(*r > 0, tr("An exchange rate must be greater than zero."));
        conn.execute(
            "INSERT OR REPLACE INTO fx_rates (currency, date, rate_e6) VALUES (?1, ?2, ?3)",
            params![code.to_ascii_uppercase(), dates::fmt(*d), r],
        )?;
    }
    Ok(())
}

/// Converts `amount` (minor units of `from`) into the app's currency on `date`.
pub fn to_base(conn: &Connection, amount: i64, from: &str, date: Date) -> Result<i64> {
    let base = base(conn)?;
    if from.is_empty() || from.eq_ignore_ascii_case(&base) {
        return Ok(amount);
    }
    Ok(convert(
        amount,
        pln_rate(conn, from, date)?,
        pln_rate(conn, &base, date)?,
    ))
}

/// `amount` × from_rate / to_rate, rounded half away from zero (rates are PLN per unit × 1e6).
pub fn convert(amount: i64, from_rate_e6: i64, to_rate_e6: i64) -> i64 {
    let num = amount as i128 * from_rate_e6 as i128;
    let den = to_rate_e6 as i128;
    let q = (2 * num.abs() + den) / (2 * den);
    (if num < 0 { -q } else { q }) as i64
}

/// Fetches NBP table A mid rates for `code` in `[from, to]`.
fn fetch(code: &str, from: Date, to: Date) -> Result<Vec<(Date, i64)>> {
    ensure!(
        code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic()),
        trf("'{0}' is not a currency code.", &[&code])
    );
    let url = format!(
        "https://api.nbp.pl/api/exchangerates/rates/a/{}/{}/{}/?format=json",
        code.to_ascii_lowercase(),
        dates::fmt(from),
        dates::fmt(to)
    );
    let body = crate::update::run_curl(&[
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--max-time",
        "15",
        &url,
    ])
    .context(trf(
        "Could not download the {0} exchange rate from NBP.",
        &[&code],
    ))?;
    parse_nbp(&body)
}

/// `{"rates":[{"effectiveDate":"2026-12-17","mid":4.2512}, ...]}` → (date, rate × 1e6).
fn parse_nbp(body: &[u8]) -> Result<Vec<(Date, i64)>> {
    let v: serde_json::Value = serde_json::from_slice(body)?;
    let Some(rates) = v["rates"].as_array() else {
        bail!(tr("Unexpected answer from NBP."));
    };
    rates
        .iter()
        .map(|r| {
            let date = dates::parse(r["effectiveDate"].as_str().unwrap_or_default())?;
            // Parse the decimal text, not f64, so 4.2512 is exactly 4 251 200.
            let mid = r["mid"].to_string();
            Ok((
                date,
                decimal_e6(&mid).context(tr("Unexpected answer from NBP."))?,
            ))
        })
        .collect()
}

fn decimal_e6(s: &str) -> Option<i64> {
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if frac.len() > 6 || int.is_empty() {
        return None;
    }
    let frac = format!("{frac:0<6}");
    Some(int.parse::<i64>().ok()? * 1_000_000 + frac.parse::<i64>().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    #[test]
    fn parses_nbp_answers_exactly() {
        let body = br#"{"table":"A","currency":"euro","code":"EUR","rates":[
            {"no":"244/A/NBP/2026","effectiveDate":"2026-12-16","mid":4.2512},
            {"no":"245/A/NBP/2026","effectiveDate":"2026-12-17","mid":4.25}]}"#;
        let r = parse_nbp(body).unwrap();
        assert_eq!(
            r,
            vec![
                (ymd(2026, 12, 16), 4_251_200),
                (ymd(2026, 12, 17), 4_250_000)
            ]
        );
        assert!(parse_nbp(b"{}").is_err());
    }

    #[test]
    fn converts_with_rounding() {
        // 10.00 EUR at 4.2512 PLN = 42.51 PLN; and back across a non-PLN base.
        assert_eq!(convert(10_00, 4_251_200, 1_000_000), 42_51);
        assert_eq!(convert(-10_00, 4_251_200, 1_000_000), -42_51);
        assert_eq!(convert(100_00, 4_251_200, 3_900_000), 109_01); // EUR → USD via PLN
    }

    #[test]
    fn uses_last_published_rate_from_cache() {
        let conn = crate::db::open_in_memory().unwrap();
        store(&conn, "eur", &[(ymd(2026, 12, 18), 4_250_000)]).unwrap();
        // Sunday 20th uses Friday 18th, without touching the network.
        assert_eq!(
            pln_rate(&conn, "EUR", ymd(2026, 12, 20)).unwrap(),
            4_250_000
        );
        assert_eq!(
            to_base(&conn, 10_00, "EUR", ymd(2026, 12, 20)).unwrap(),
            42_50
        );
        assert_eq!(to_base(&conn, 10_00, "", ymd(2026, 12, 20)).unwrap(), 10_00);
        assert_eq!(
            to_base(&conn, 10_00, "PLN", ymd(2026, 12, 20)).unwrap(),
            10_00
        );
    }
}
