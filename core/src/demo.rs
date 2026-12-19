//! Realistic demo data (6 months of a typical household), for `hba screenshot --sample` and UI
//! previews without touching anyone's real budget. Only ever run on a fresh, throwaway database.

use crate::dates::Date;
use crate::err::{Context, Result};
use crate::{budget, dates, db, ledger, recurring};
use rusqlite::Connection;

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
            let date = month.with_day(*day).unwrap_or(month);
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
    let soon = today.plus_days(4);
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
        today.plus_days(21),
    )?;
    tx.commit()?;
    // Subcategories and goals, so every page has something to show.
    let food = id("Food & groceries")?;
    let groceries = crate::categories::add(conn, "Groceries", false, Some(food), "")?;
    let coffee = crate::categories::add(conn, "Coffee & snacks", false, Some(food), "")?;
    ledger::add(
        conn,
        today.plus_days(-1).max(this_month),
        54_20,
        groceries,
        "Market",
    )?;
    ledger::add(conn, today, 18_50, coffee, "Flat white")?;
    budget::set_plan(conn, groceries, 900_00)?;
    let wedding = crate::goals::add(
        conn,
        "Wedding",
        "event",
        40_000_00,
        Some(dates::add_months(this_month, 18)),
    )?;
    let gpu = crate::goals::add(
        conn,
        "New GPU",
        "purchase",
        3_200_00,
        Some(dates::add_months(this_month, 4)),
    )?;
    let etf = crate::goals::add(conn, "ETF portfolio", "investment", 20_000_00, None)?;
    crate::goals::contribute(conn, wedding, this_month, 12_400_00, "", false)?;
    crate::goals::contribute(conn, gpu, this_month, 2_150_00, "", false)?;
    crate::goals::contribute(conn, etf, this_month, 7_500_00, "", false)?;
    crate::goals::update(
        conn,
        etf,
        "ETF portfolio",
        "investment",
        20_000_00,
        None,
        Some(8_320_00),
    )?;
    seed_accounts(conn, today)?;
    seed_import(conn, today)?;
    seed_household(conn, today)?;
    seed_forecast(conn, today)?;
    seed_loans(conn, today)?;
    seed_taxes(conn, today)?;
    Ok(())
}

/// Sample data for the Accounts & net worth page (screenshots, `--sample`).
fn seed_accounts(_conn: &Connection, _today: Date) -> Result<()> {
    Ok(())
}

/// Sample data for the Import page (screenshots, `--sample`).
fn seed_import(_conn: &Connection, _today: Date) -> Result<()> {
    Ok(())
}

/// Sample data for the Household page (screenshots, `--sample`).
fn seed_household(conn: &Connection, today: Date) -> Result<()> {
    let anna = crate::household::add(conn, "Anna", 1)?;
    let piotr = crate::household::add(conn, "Piotr", 1)?;
    // (note, paid by, shared): who paid each demo expense, in every month.
    for (note, payer, shared) in [
        ("Rent", anna, true),
        ("Lidl weekly shop", piotr, true),
        ("Biedronka", anna, true),
        ("Tauron", piotr, true),
        ("Pizza night", piotr, true),
        ("Winter jacket", anna, false),
        ("Orlen fuel", piotr, false),
    ] {
        conn.execute(
            "UPDATE transactions SET paid_by = ?1, shared = ?2 WHERE note = ?3",
            rusqlite::params![payer, shared, note],
        )?;
    }
    // One custom split: Piotr had two thirds of this month's pizza night (if it has happened).
    let pizza: Option<i64> = conn.query_row(
        "SELECT MAX(id) FROM transactions WHERE note = 'Pizza night'",
        [],
        |r| r.get(0),
    )?;
    if let Some(id) = pizza {
        crate::household::set_split(conn, id, &[(anna, 1), (piotr, 2)])?;
    }
    let last_month = dates::add_months(dates::month_bounds(today).0, -1);
    crate::household::add_settlement(
        conn,
        last_month.with_day(28).unwrap_or(last_month),
        piotr,
        anna,
        4_500_00,
        "Bank transfer",
    )?;
    Ok(())
}

/// Sample data for the Cash-flow forecast page (screenshots, `--sample`).
fn seed_forecast(conn: &Connection, today: Date) -> Result<()> {
    let cats = db::categories(conn)?;
    let id = |name: &str| -> Result<i64> {
        Ok(cats
            .iter()
            .find(|c| c.name == name)
            .with_context(|| format!("category {name}"))?
            .id)
    };
    // Salary and rent continue from next month (this month's are already in the ledger).
    let next_month = dates::add_months(dates::month_bounds(today).0, 1);
    for (name, amount, cat, interval, start, end) in [
        ("Salary", 8_200_00, "Salary", "monthly", next_month, None),
        (
            "Rent",
            2_500_00,
            "Rent / mortgage",
            "monthly",
            next_month.plus_days(2),
            None,
        ),
        // 3 of 10 payments are due by today and get posted below.
        (
            "Laptop 0% (10 raty)",
            499_99,
            "Household & furnishings",
            "monthly",
            dates::add_months(today, -2),
            Some(10),
        ),
        (
            "Home insurance",
            1_480_00,
            "Insurance",
            "yearly",
            today.plus_days(9),
            None,
        ),
    ] {
        recurring::add_full(
            conn,
            name,
            amount,
            id(cat)?,
            interval,
            start,
            end,
            db::DEFAULT_ACCOUNT,
        )?;
    }
    recurring::post_due(conn, today)?;
    Ok(())
}

/// Sample data for the Loans & mortgages page (screenshots, `--sample`).
fn seed_loans(_conn: &Connection, _today: Date) -> Result<()> {
    Ok(())
}

/// Sample data for the Taxes page (screenshots, `--sample`).
fn seed_taxes(_conn: &Connection, _today: Date) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    #[test]
    fn seeds_six_months_without_future_postings() {
        let conn = db::open_in_memory().unwrap();
        let today = ymd(2026, 12, 18);
        seed(&conn, today).unwrap();
        let all = ledger::list(&conn, ymd(2026, 1, 1), ymd(2027, 12, 31)).unwrap();
        assert!(all.iter().all(|e| e.date.as_str() <= "2026-12-18"));
        assert!(all.iter().any(|e| e.date.starts_with("2026-07")));
        let bills = recurring::list(&conn).unwrap();
        let laptop = bills.iter().find(|b| b.end_count.is_some()).unwrap();
        assert_eq!((laptop.posted, laptop.remaining), (3, Some(7)));
        let balances = crate::household::balances(&conn).unwrap();
        assert_eq!(balances.len(), 2);
        assert_eq!(balances.iter().map(|b| b.1).sum::<i64>(), 0);
        assert_eq!(crate::household::list_settlements(&conn).unwrap().len(), 1);
    }
}
