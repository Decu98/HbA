//! Budget (CO): one monthly plan amount per expense category, compared with actual postings.

use crate::dates::Date;
use crate::err::{ensure, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection};

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub category_id: i64,
    pub category: String,
    pub group: String,
    pub planned: i64,
    pub actual: i64,
}

pub fn set_plan(conn: &Connection, category_id: i64, amount: i64) -> Result<()> {
    ensure!(amount >= 0, tr("Plan cannot be negative."));
    conn.execute(
        "INSERT INTO budgets (category_id, amount) VALUES (?1, ?2)
         ON CONFLICT(category_id) DO UPDATE SET amount = excluded.amount",
        params![category_id, amount],
    )?;
    Ok(())
}

/// Every expense category with its plan and actual spending for the month containing `month`.
pub fn plan_vs_actual(conn: &Connection, month: Date) -> Result<Vec<Line>> {
    let (from, to) = crate::dates::month_bounds(month);
    // Each subcategory has its own plan and actual; rows come parent first, then its subcategories.
    let mut stmt = conn.prepare(&format!(
        "SELECT c.id, {}, c.grp, COALESCE(b.amount, 0),
                (SELECT COALESCE(SUM(t.amount), 0) FROM transactions t
                 WHERE t.category_id = c.id AND t.date BETWEEN ?1 AND ?2)
         FROM categories c LEFT JOIN categories p ON p.id = c.parent_id
              LEFT JOIN budgets b ON b.category_id = c.id
         WHERE c.kind = 'expense'
         ORDER BY COALESCE(c.parent_id, c.id), c.parent_id IS NOT NULL, c.id",
        crate::db::PATH_SQL
    ))?;
    let rows = stmt.query_map(
        params![crate::dates::fmt(from), crate::dates::fmt(to)],
        |r| {
            Ok(Line {
                category_id: r.get(0)?,
                category: r.get(1)?,
                group: r.get(2)?,
                planned: r.get(3)?,
                actual: r.get(4)?,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Average monthly spending of a category over the `months` full months before `month`'s month,
/// rounded to whole units: a sensible starting plan.
pub fn average_spend(conn: &Connection, category_id: i64, month: Date, months: i32) -> Result<i64> {
    let first = crate::dates::month_bounds(month).0;
    let from = crate::dates::add_months(first, -months);
    let to = first.plus_days(-(1));
    let total: i64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM transactions WHERE category_id = ?1 AND date BETWEEN ?2 AND ?3",
        params![category_id, crate::dates::fmt(from), crate::dates::fmt(to)],
        |r| r.get(0),
    )?;
    let average = total / i64::from(months.max(1));
    Ok((average + 50) / 100 * 100) // round to a whole currency unit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    #[test]
    fn plan_vs_actual_counts_only_that_month() {
        let conn = crate::db::open_in_memory().unwrap();
        let food = crate::db::categories(&conn)
            .unwrap()
            .into_iter()
            .find(|c| c.group == "food")
            .unwrap();
        set_plan(&conn, food.id, 100_00).unwrap();
        set_plan(&conn, food.id, 120_00).unwrap();
        crate::ledger::add(&conn, ymd(2026, 3, 5), 30_00, food.id, "").unwrap();
        crate::ledger::add(&conn, ymd(2026, 3, 31), 20_00, food.id, "").unwrap();
        crate::ledger::add(&conn, ymd(2026, 4, 1), 99_00, food.id, "").unwrap();
        let lines = plan_vs_actual(&conn, ymd(2026, 3, 15)).unwrap();
        let line = lines.iter().find(|l| l.category_id == food.id).unwrap();
        assert_eq!(
            (line.planned, line.actual, line.group.as_str()),
            (120_00, 50_00, "food")
        );
    }

    #[test]
    fn average_of_previous_full_months() {
        let conn = crate::db::open_in_memory().unwrap();
        let food = crate::db::categories(&conn)
            .unwrap()
            .into_iter()
            .find(|c| c.group == "food")
            .unwrap();
        for (d, amount) in [
            (ymd(2026, 1, 31), 300_00),
            (ymd(2026, 2, 10), 250_40),
            (ymd(2026, 3, 1), 350_00),
            (ymd(2026, 4, 2), 9_999_00),   // current month: ignored
            (ymd(2025, 12, 31), 9_999_00), // before the window: ignored
        ] {
            crate::ledger::add(&conn, d, amount, food.id, "").unwrap();
        }
        // (300 + 250.40 + 350) / 3 = 300.13 -> 300
        assert_eq!(
            average_spend(&conn, food.id, ymd(2026, 4, 15), 3).unwrap(),
            300_00
        );
    }
}
