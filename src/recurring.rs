//! Bills & subscriptions: rent, utilities, streaming… posted to the ledger automatically when due.
//!
//! The n-th due date is always computed from `start_date` (not from the previous due date), so a
//! bill starting on the 31st stays on month-end instead of drifting to the 28th after February.

use crate::i18n::tr;
use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection};
use time::{Date, Duration};

pub const INTERVALS: &[&str] = &["monthly", "weekly", "quarterly", "yearly"];

#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub name: String,
    pub amount: i64,
    pub category_id: i64,
    pub category: String,
    pub group: String,
    pub income: bool,
    pub interval: String,
    pub next_due: Date,
}
pub fn due_date(start: Date, interval: &str, n: i64) -> Result<Date> {
    let n32 = i32::try_from(n)?;
    Ok(match interval {
        "weekly" => start + Duration::weeks(n),
        "monthly" => crate::dates::add_months(start, n32),
        "quarterly" => crate::dates::add_months(start, n32 * 3),
        "yearly" => crate::dates::add_months(start, n32 * 12),
        other => bail!("unknown interval '{other}'"),
    })
}

pub fn add(
    conn: &Connection,
    name: &str,
    amount: i64,
    category_id: i64,
    interval: &str,
    start: Date,
) -> Result<()> {
    ensure!(!name.trim().is_empty(), tr("Name is required."));
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    ensure!(
        INTERVALS.contains(&interval),
        "unknown interval '{interval}'"
    );
    conn.execute(
        "INSERT INTO recurring (name, amount, category_id, interval, start_date) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![name.trim(), amount, category_id, interval, crate::dates::fmt(start)],
    )?;
    Ok(())
}

/// Removes the schedule; already posted ledger entries stay (their link is cleared).
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM recurring WHERE id = ?", [id])?;
    Ok(())
}

/// Changes a schedule. It restarts at `first_due` (already posted ledger entries stay), so pass the
/// item's current `next_due` to change only name, amount, category or interval.
#[allow(clippy::too_many_arguments)]
pub fn update(
    conn: &Connection,
    id: i64,
    name: &str,
    amount: i64,
    category_id: i64,
    interval: &str,
    first_due: Date,
) -> Result<()> {
    ensure!(!name.trim().is_empty(), tr("Name is required."));
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    ensure!(
        INTERVALS.contains(&interval),
        "unknown interval '{interval}'"
    );
    let changed = conn.execute(
        "UPDATE recurring SET name = ?1, amount = ?2, category_id = ?3, interval = ?4, start_date = ?5, posted = 0
         WHERE id = ?6",
        params![name.trim(), amount, category_id, interval, crate::dates::fmt(first_due), id],
    )?;
    ensure!(changed == 1, tr("This payment no longer exists."));
    Ok(())
}

/// What a payment costs per month on average (weekly × 52 / 12, quarterly / 3, yearly / 12).
pub fn monthly_equivalent(amount: i64, interval: &str) -> i64 {
    match interval {
        "weekly" => amount * 52 / 12,
        "quarterly" => amount / 3,
        "yearly" => amount / 12,
        _ => amount,
    }
}

/// All schedules, soonest due first.
pub fn list(conn: &Connection) -> Result<Vec<Item>> {
    let mut stmt = conn.prepare(
        "SELECT r.id, r.name, r.amount, c.id, c.name, c.grp, c.kind = 'income', r.interval, r.start_date, r.posted
         FROM recurring r JOIN categories c ON c.id = r.category_id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                Item {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    amount: r.get(2)?,
                    category_id: r.get(3)?,
                    category: r.get(4)?,
                    group: r.get(5)?,
                    income: r.get(6)?,
                    interval: r.get(7)?,
                    next_due: Date::MIN,
                },
                r.get::<_, String>(8)?,
                r.get::<_, i64>(9)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut items = rows
        .into_iter()
        .map(|(mut item, start, posted)| {
            item.next_due = due_date(crate::dates::parse(&start)?, &item.interval, posted)?;
            Ok(item)
        })
        .collect::<Result<Vec<_>>>()?;
    items.sort_by_key(|i| i.next_due);
    Ok(items)
}
/// Posts every occurrence due on or before `today` to the ledger. Safe to call repeatedly:
/// the posted counter and the ledger rows are written in one transaction.
pub fn post_due(conn: &Connection, today: Date) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let schedules = {
        let mut stmt = tx.prepare(
            "SELECT id, name, amount, category_id, interval, start_date, posted FROM recurring",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut count = 0;
    for (id, name, amount, category_id, interval, start, mut posted) in schedules {
        let start = crate::dates::parse(&start)?;
        loop {
            let due = due_date(start, &interval, posted)?;
            if due > today {
                break;
            }
            tx.execute(
                "INSERT INTO transactions (date, amount, category_id, note, recurring_id) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![crate::dates::fmt(due), amount, category_id, name, id],
            )?;
            posted += 1;
            count += 1;
        }
        tx.execute(
            "UPDATE recurring SET posted = ?1 WHERE id = ?2",
            params![posted, id],
        )?;
    }
    tx.commit()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn due_dates_do_not_drift() {
        let s = date!(2024 - 01 - 31);
        assert_eq!(due_date(s, "monthly", 1).unwrap(), date!(2024 - 02 - 29));
        assert_eq!(due_date(s, "monthly", 2).unwrap(), date!(2024 - 03 - 31));
        assert_eq!(due_date(s, "quarterly", 1).unwrap(), date!(2024 - 04 - 30));
        assert_eq!(
            due_date(date!(2024 - 02 - 29), "yearly", 1).unwrap(),
            date!(2025 - 02 - 28)
        );
        assert_eq!(due_date(s, "weekly", 1).unwrap(), date!(2024 - 02 - 07));
        assert!(due_date(s, "daily", 1).is_err());
    }

    #[test]
    fn post_due_is_idempotent() {
        let conn = crate::db::open_in_memory().unwrap();
        let cat = crate::db::categories(&conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == "Electricity")
            .unwrap();
        add(
            &conn,
            "Power",
            150_00,
            cat.id,
            "monthly",
            date!(2026 - 01 - 10),
        )
        .unwrap();
        assert_eq!(post_due(&conn, date!(2026 - 03 - 10)).unwrap(), 3);
        assert_eq!(post_due(&conn, date!(2026 - 03 - 10)).unwrap(), 0);
        let items = list(&conn).unwrap();
        assert_eq!(items[0].next_due, date!(2026 - 04 - 10));
        let (_, spent) =
            crate::ledger::totals(&conn, date!(2026 - 01 - 01), date!(2026 - 12 - 31)).unwrap();
        assert_eq!(spent, 450_00);
        delete(&conn, items[0].id).unwrap();
        let (_, spent) =
            crate::ledger::totals(&conn, date!(2026 - 01 - 01), date!(2026 - 12 - 31)).unwrap();
        assert_eq!(spent, 450_00, "deleting a schedule keeps posted entries");
    }

    #[test]
    fn update_restarts_at_next_due_without_reposting() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let power = cats.iter().find(|c| c.name == "Electricity").unwrap().id;
        let gas = cats.iter().find(|c| c.name == "Gas & heating").unwrap().id;
        add(
            &conn,
            "Power",
            100_00,
            power,
            "monthly",
            date!(2026 - 01 - 10),
        )
        .unwrap();
        post_due(&conn, date!(2026 - 03 - 15)).unwrap(); // Jan, Feb, Mar posted
        let item = list(&conn).unwrap().remove(0);
        assert_eq!(item.next_due, date!(2026 - 04 - 10));
        update(
            &conn,
            item.id,
            "Gas",
            150_00,
            gas,
            "quarterly",
            item.next_due,
        )
        .unwrap();
        assert_eq!(
            post_due(&conn, date!(2026 - 03 - 15)).unwrap(),
            0,
            "nothing re-posted"
        );
        let item = list(&conn).unwrap().remove(0);
        assert_eq!(
            (
                item.name.as_str(),
                item.amount,
                item.category_id,
                item.next_due
            ),
            ("Gas", 150_00, gas, date!(2026 - 04 - 10))
        );
        assert_eq!(
            post_due(&conn, date!(2026 - 07 - 10)).unwrap(),
            2,
            "Apr and Jul"
        );
        assert!(update(&conn, 999, "x", 1, gas, "monthly", item.next_due).is_err());
        assert_eq!(monthly_equivalent(1200_00, "yearly"), 100_00);
        assert_eq!(monthly_equivalent(12_00, "weekly"), 52_00);
        assert_eq!(monthly_equivalent(300_00, "quarterly"), 100_00);
    }
}
