//! Realistic demo data (6 months of a typical household), for `hba screenshot --sample` and UI
//! previews without touching anyone's real budget. Only ever run on a fresh, throwaway database.

use crate::{budget, dates, db, ledger, recurring};
use anyhow::{Context, Result};
use rusqlite::Connection;
use time::{Date, Duration};

pub fn seed(conn: &Connection, today: Date) -> Result<()> {
    let cats = db::categories(conn)?;
    let id = |name: &str| -> Result<i64> {
        Ok(cats
            .iter()
            .find(|c| c.name == name)
            .with_context(|| format!("category {name}"))?
            .id)
    };
    let tx = conn.unchecked_transaction()?;
    let this_month = dates::month_bounds(today).0;
    for back in (0..6).rev() {
        let month = dates::add_months(this_month, -back);
        let wobble = (back * 37 % 11) as i64 - 5; // deterministic month-to-month variation
        let entries: &[(u8, i64, &str, &str)] = &[
            (1, 8_200_00, "Salary", "Monthly salary"),
            (3, 2_500_00, "Rent / mortgage", "Rent"),
            (
                5,
                412_30 + wobble * 900,
                "Food & groceries",
                "Lidl weekly shop",
            ),
            (9, 318_00 + wobble * 400, "Electricity", "Tauron"),
            (10, 176_50, "Gas & heating", "PGNiG"),
            (12, 89_99, "Phone & internet", "Orange fibre"),
            (12, 386_75 + wobble * 1200, "Food & groceries", "Biedronka"),
            (14, 260_00 + wobble * 800, "Transport & fuel", "Orlen fuel"),
            (16, 43_00, "Subscriptions & streaming", "Netflix"),
            (
                18,
                142_00 + wobble * 600,
                "Restaurants & takeaway",
                "Pizza night",
            ),
            (19, 351_10, "Food & groceries", "Weekend shopping"),
            (20, 1_000_00, "Savings & investments", "Savings account"),
            (22, 95_00, "Health & pharmacy", "Pharmacy"),
            (24, 199_00, "Clothing", "Winter jacket"),
            (26, 650_00, "Freelance / business", "Logo design"),
        ];
        for (day, amount, cat, note) in entries {
            let date = month.replace_day(*day).unwrap_or(month);
            if date <= today {
                ledger::add(&tx, date, *amount, id(cat)?, note)?;
            }
        }
    }
    for (cat, plan) in [
        ("Food & groceries", 1_300_00),
        ("Restaurants & takeaway", 250_00),
        ("Transport & fuel", 400_00),
        ("Clothing", 150_00),
    ] {
        budget::set_plan(&tx, id(cat)?, plan)?;
    }
    let soon = today + Duration::days(4);
    recurring::add(
        &tx,
        "Spotify",
        23_99,
        id("Subscriptions & streaming")?,
        "monthly",
        soon,
    )?;
    recurring::add(
        &tx,
        "Car insurance",
        1_240_00,
        id("Insurance")?,
        "yearly",
        today + Duration::days(21),
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn seeds_six_months_without_future_postings() {
        let conn = db::open_in_memory().unwrap();
        let today = date!(2026 - 12 - 18);
        seed(&conn, today).unwrap();
        let all = ledger::list(&conn, date!(2026 - 01 - 01), date!(2027 - 12 - 31)).unwrap();
        assert!(all.iter().all(|e| e.date.as_str() <= "2026-12-18"));
        assert!(all.iter().any(|e| e.date.starts_with("2026-07")));
        assert_eq!(recurring::list(&conn).unwrap().len(), 2);
    }
}
