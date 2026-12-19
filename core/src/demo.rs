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

/// Sample data for the Import page (screenshots, `--sample`): two rules and an mBank-style CSV in
/// `<data dir>/import-samples/` whose rows show every preview status (new, duplicate, possible
/// duplicate, transfer). The file is only written for an on-disk database, never in tests.
fn seed_import(conn: &Connection, today: Date) -> Result<()> {
    use crate::{import, rules, statement};
    let cats = db::categories(conn)?;
    let id = |name: &str| cats.iter().find(|c| c.name == name).map(|c| c.id);
    let rule = |pattern: &str, cat: &str, rename: Option<&str>| rules::Rule {
        id: 0,
        position: 0,
        field: "payee".into(),
        op: "contains".into(),
        pattern: pattern.into(),
        category_id: id(cat),
        set_payee: rename.map(Into::into),
    };
    rules::add(
        conn,
        &rule("biedronka", "Food & groceries", Some("Biedronka")),
    )?;
    rules::add(conn, &rule("orlen", "Transport & fuel", Some("Orlen")))?;

    let csv = import_sample_csv(today);
    let rows = statement::parse(csv.as_bytes(), statement::Preset::Auto)?;

    // Rossmann was imported before (duplicate); the pharmacy was typed in by hand (possible).
    let other = id("Other expenses").context("category Other expenses")?;
    let health = id("Health & pharmacy").unwrap_or(other);
    let rossmann = rows.iter().find(|r| r.payee.contains("ROSSMANN"));
    if let Some(r) = rossmann {
        let posting = ledger::Posting {
            payee: "Rossmann".into(),
            import_id: Some(import::import_id(db::DEFAULT_ACCOUNT, r, 1)),
            ..ledger::Posting::new(r.date, -r.amount, other, &r.description)
        };
        ledger::add_posting(conn, &posting)?;
    }
    ledger::add(conn, today.plus_days(-5), 38_50, health, "Pharmacy")?;
    // The other side of the own transfer, on a savings account.
    let savings: Option<i64> = conn
        .query_row(
            "SELECT id FROM accounts WHERE id != ?1 ORDER BY id LIMIT 1",
            [db::DEFAULT_ACCOUNT],
            |r| r.get(0),
        )
        .ok();
    let savings = match savings {
        Some(s) => s,
        None => crate::accounts::add(conn, "Savings account", "savings", 0, None)?,
    };
    if let Some(income) = id("Other income") {
        let posting = ledger::Posting {
            account_id: savings,
            ..ledger::Posting::new(today.plus_days(-3), 1_500_00, income, "Own transfer")
        };
        ledger::add_posting(conn, &posting)?;
    }

    if let Some(dir) = conn.path().filter(|p| !p.is_empty()).and_then(|p| {
        std::path::Path::new(p)
            .parent()
            .map(|d| d.join("import-samples"))
    }) {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("mbank-statement.csv"), csv)?;
    }
    Ok(())
}

/// An mBank-style statement of the last nine days (see `seed_import`).
fn import_sample_csv(today: Date) -> String {
    let day = |back: i64| dates::fmt(today.plus_days(-back));
    let lines = [
        (
            1,
            "ZAKUP PRZY UŻYCIU KARTY",
            "",
            "JMP S.A. BIEDRONKA 4127",
            "-87,42",
        ),
        (
            2,
            "ZAKUP PRZY UŻYCIU KARTY",
            "",
            "PKN ORLEN STACJA 812",
            "-251,30",
        ),
        (3, "PRZELEW WŁASNY", "Oszczędności", "", "-1 500,00"),
        (4, "ZAKUP PRZY UŻYCIU KARTY", "", "ROSSMANN 233", "-64,99"),
        (
            5,
            "PRZELEW ZEWNĘTRZNY PRZYCHODZĄCY",
            "Zwrot za bilety",
            "ANNA NOWAK",
            "120,00",
        ),
        (6, "ZAKUP PRZY UŻYCIU KARTY", "", "APTEKA GEMINI", "-38,50"),
        (7, "PŁATNOŚĆ BLIK", "Zamówienie 5521", "ALLEGRO", "-149,00"),
        (
            8,
            "ZAKUP PRZY UŻYCIU KARTY",
            "",
            "JMP S.A. BIEDRONKA 4127",
            "-212,15",
        ),
        (
            9,
            "ZAKUP PRZY UŻYCIU KARTY",
            "",
            "KAWIARNIA SAMO DOBRO",
            "-21,00",
        ),
    ];
    let mut csv = String::from(
        "mBank S.A. Bankowość Detaliczna;\n;\n#Data operacji;#Data waluty;#Opis operacji;#Tytuł;#Nadawca/Odbiorca;#Numer konta;#Kwota;#Saldo po operacji;\n",
    );
    for (back, kind, title, payee, amount) in lines {
        let d = day(back);
        csv += &format!("{d};{d};\"{kind}\";\"{title}\";\"{payee}\";'';{amount};;\n");
    }
    csv
}

/// Sample data for the Household page (screenshots, `--sample`).
fn seed_household(_conn: &Connection, _today: Date) -> Result<()> {
    Ok(())
}

/// Sample data for the Cash-flow forecast page (screenshots, `--sample`).
fn seed_forecast(_conn: &Connection, _today: Date) -> Result<()> {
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
        assert_eq!(recurring::list(&conn).unwrap().len(), 2);
    }

    #[test]
    fn import_sample_shows_every_status() {
        use crate::import::{preview, Status};
        let conn = db::open_in_memory().unwrap();
        let today = ymd(2026, 12, 18);
        seed(&conn, today).unwrap();
        let rows = crate::statement::parse(
            import_sample_csv(today).as_bytes(),
            crate::statement::Preset::Auto,
        )
        .unwrap();
        let p = preview(&conn, db::DEFAULT_ACCOUNT, rows).unwrap();
        let has = |f: fn(&Status) -> bool| p.iter().any(|r| f(&r.status));
        assert!(has(|s| *s == Status::New));
        assert!(has(|s| *s == Status::Duplicate));
        assert!(has(|s| matches!(s, Status::Possible(_))));
        assert!(has(|s| matches!(s, Status::Transfer(_))));
        assert_eq!(p[0].payee, "Biedronka", "rule renames the payee");
    }
}
