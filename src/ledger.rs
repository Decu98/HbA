//! Ledger (FI): income and expense postings.

use crate::i18n::tr;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use time::Date;

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: i64,
    pub date: String,
    pub amount: i64,
    pub category_id: i64,
    pub category: String,
    pub group: String,
    pub income: bool,
    pub note: String,
    /// Running balance after this entry.
    pub balance: i64,
}

pub fn add(
    conn: &Connection,
    date: Date,
    amount: i64,
    category_id: i64,
    note: &str,
) -> Result<i64> {
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    conn.execute(
        "INSERT INTO transactions (date, amount, category_id, note) VALUES (?1, ?2, ?3, ?4)",
        params![crate::dates::fmt(date), amount, category_id, note.trim()],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn update(
    conn: &Connection,
    id: i64,
    date: Date,
    amount: i64,
    category_id: i64,
    note: &str,
) -> Result<()> {
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    let changed = conn.execute(
        "UPDATE transactions SET date = ?1, amount = ?2, category_id = ?3, note = ?4 WHERE id = ?5",
        params![
            crate::dates::fmt(date),
            amount,
            category_id,
            note.trim(),
            id
        ],
    )?;
    ensure!(changed == 1, tr("This posting no longer exists."));
    Ok(())
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM transactions WHERE id = ?", [id])?;
    Ok(())
}

/// Entries in `[from, to]`, newest first, each with the running balance (all income minus all
/// expenses, savings included as outflow) right after it, counted over the whole ledger.
pub fn list(conn: &Connection, from: Date, to: Date) -> Result<Vec<Entry>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM (
             SELECT t.id, t.date, t.amount, c.id, c.name, c.grp, c.kind = 'income', t.note,
                    SUM(CASE WHEN c.kind = 'income' THEN t.amount ELSE -t.amount END)
                        OVER (ORDER BY t.date, t.id) AS balance
             FROM transactions t JOIN categories c ON c.id = t.category_id
         ) WHERE date BETWEEN ?1 AND ?2 ORDER BY date DESC, id DESC",
    )?;
    let rows = stmt.query_map(
        params![crate::dates::fmt(from), crate::dates::fmt(to)],
        |r| {
            Ok(Entry {
                id: r.get(0)?,
                date: r.get(1)?,
                amount: r.get(2)?,
                category_id: r.get(3)?,
                category: r.get(4)?,
                group: r.get(5)?,
                income: r.get(6)?,
                note: r.get(7)?,
                balance: r.get(8)?,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
/// (income, expense) totals in `[from, to]`.
pub fn totals(conn: &Connection, from: Date, to: Date) -> Result<(i64, i64)> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN c.kind = 'income' THEN t.amount END), 0),
                COALESCE(SUM(CASE WHEN c.kind = 'expense' THEN t.amount END), 0)
         FROM transactions t JOIN categories c ON c.id = t.category_id
         WHERE t.date BETWEEN ?1 AND ?2",
        params![crate::dates::fmt(from), crate::dates::fmt(to)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn add_update_delete() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let food = cats.iter().find(|c| c.group == "food").unwrap().id;
        let salary = cats.iter().find(|c| c.name == "Salary").unwrap().id;
        let id = add(&conn, date!(2026 - 03 - 05), 30_00, food, " Lidl ").unwrap();
        update(&conn, id, date!(2026 - 03 - 06), 4000_00, salary, "March").unwrap();
        let all = list(&conn, date!(2026 - 03 - 01), date!(2026 - 03 - 31)).unwrap();
        assert_eq!(all.len(), 1);
        let e = &all[0];
        assert_eq!(
            (
                e.date.as_str(),
                e.amount,
                e.category_id,
                e.income,
                e.note.as_str()
            ),
            ("2026-03-06", 4000_00, salary, true, "March")
        );
        assert!(update(&conn, id, date!(2026 - 03 - 06), 0, salary, "").is_err());
        delete(&conn, id).unwrap();
        assert!(
            update(&conn, id, date!(2026 - 03 - 06), 1, salary, "").is_err(),
            "updating a deleted row fails"
        );
    }

    #[test]
    fn running_balance_counts_everything_before_in_date_order() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let id = |n: &str| cats.iter().find(|c| c.name == n).unwrap().id;
        add(&conn, date!(2026 - 11 - 30), 1000_00, id("Salary"), "").unwrap(); // earlier month
        add(
            &conn,
            date!(2026 - 12 - 10),
            300_00,
            id("Rent / mortgage"),
            "",
        )
        .unwrap();
        add(&conn, date!(2026 - 12 - 01), 5000_00, id("Salary"), "").unwrap(); // added later, dated earlier
        add(
            &conn,
            date!(2026 - 12 - 10),
            50_00,
            id("Food & groceries"),
            "",
        )
        .unwrap();
        let dec = list(&conn, date!(2026 - 12 - 01), date!(2026 - 12 - 31)).unwrap();
        let balances: Vec<i64> = dec.iter().map(|e| e.balance).collect();
        // newest first: food (after rent, same day, higher id), rent, salary
        assert_eq!(balances, vec![5650_00, 5700_00, 6000_00]);
    }
}
