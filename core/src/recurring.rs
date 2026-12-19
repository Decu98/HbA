//! Bills & subscriptions: rent, utilities, streaming… posted to the ledger automatically when due.
//!
//! The n-th due date is always computed from `start_date` (not from the previous due date), so a
//! bill starting on the 31st stays on month-end instead of drifting to the 28th after February.

use crate::dates::Date;
use crate::err::{bail, ensure, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection};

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
    /// First due date of the schedule (it moves when the schedule is updated).
    pub start: Date,
    /// Payments posted since `start`.
    pub posted: i64,
    /// Payments in total since `start` (installments); None = until deleted.
    pub end_count: Option<i64>,
    /// Payments still to post; None = until deleted.
    pub remaining: Option<i64>,
    pub account_id: i64,
}

impl Item {
    /// All `end_count` payments are posted.
    pub fn finished(&self) -> bool {
        self.remaining == Some(0)
    }
}

pub fn due_date(start: Date, interval: &str, n: i64) -> Result<Date> {
    let n32 = i32::try_from(n)?;
    Ok(match interval {
        "weekly" => start.plus_days(7 * n),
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
    add_full(
        conn,
        name,
        amount,
        category_id,
        interval,
        start,
        None,
        crate::db::DEFAULT_ACCOUNT,
    )
    .map(|_| ())
}

fn validate(name: &str, amount: i64, interval: &str, end_count: Option<i64>) -> Result<()> {
    ensure!(!name.trim().is_empty(), tr("Name is required."));
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    ensure!(
        INTERVALS.contains(&interval),
        "unknown interval '{interval}'"
    );
    ensure!(
        end_count.is_none_or(|n| n > 0),
        "the number of payments must be at least 1"
    );
    Ok(())
}

/// Adds a schedule paid from (or into) `account_id`, ending after `end_count` payments (None =
/// until deleted). Returns its id.
#[allow(clippy::too_many_arguments)]
pub fn add_full(
    conn: &Connection,
    name: &str,
    amount: i64,
    category_id: i64,
    interval: &str,
    start: Date,
    end_count: Option<i64>,
    account_id: i64,
) -> Result<i64> {
    validate(name, amount, interval, end_count)?;
    conn.execute(
        "INSERT INTO recurring (name, amount, category_id, interval, start_date, end_count, account_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            name.trim(),
            amount,
            category_id,
            interval,
            crate::dates::fmt(start),
            end_count,
            account_id
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Removes the schedule; already posted ledger entries stay (their link is cleared).
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM recurring WHERE id = ?", [id])?;
    Ok(())
}

/// Changes a schedule. It restarts at `first_due` (already posted ledger entries stay), so pass the
/// item's current `next_due` to change only name, amount, category or interval.
/// Keeps the item's end and account; see `update_full`.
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
    let item = list_all(conn, true)?.into_iter().find(|i| i.id == id);
    let Some(item) = item else {
        bail!(tr("This payment no longer exists."));
    };
    update_full(
        conn,
        id,
        name,
        amount,
        category_id,
        interval,
        first_due,
        item.remaining,
        item.account_id,
    )
}

/// Like `update`, also setting the account and the end. The schedule restarts at `first_due`, so
/// `end_count` counts payments from `first_due` on: pass the item's `remaining` to keep its end.
#[allow(clippy::too_many_arguments)]
pub fn update_full(
    conn: &Connection,
    id: i64,
    name: &str,
    amount: i64,
    category_id: i64,
    interval: &str,
    first_due: Date,
    end_count: Option<i64>,
    account_id: i64,
) -> Result<()> {
    validate(name, amount, interval, end_count)?;
    let changed = conn.execute(
        "UPDATE recurring SET name = ?1, amount = ?2, category_id = ?3, interval = ?4, start_date = ?5,
             posted = 0, end_count = ?6, account_id = ?7
         WHERE id = ?8",
        params![
            name.trim(),
            amount,
            category_id,
            interval,
            crate::dates::fmt(first_due),
            end_count,
            account_id,
            id
        ],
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

/// Active schedules, soonest due first (finished installments are hidden; see `list_all`).
pub fn list(conn: &Connection) -> Result<Vec<Item>> {
    list_all(conn, false)
}

/// All schedules, soonest due first; finished installments only with `include_finished`.
pub fn list_all(conn: &Connection, include_finished: bool) -> Result<Vec<Item>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT r.id, r.name, r.amount, c.id, {}, c.grp, c.kind = 'income', r.interval, r.start_date,
                r.posted, r.end_count, COALESCE(r.account_id, {})
         FROM recurring r JOIN categories c ON c.id = r.category_id
              LEFT JOIN categories p ON p.id = c.parent_id",
        crate::db::PATH_SQL,
        crate::db::DEFAULT_ACCOUNT
    ))?;
    let rows = stmt
        .query_map([], |r| {
            let posted: i64 = r.get(9)?;
            let end_count: Option<i64> = r.get(10)?;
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
                    start: Date::MIN,
                    posted,
                    end_count,
                    remaining: end_count.map(|n| (n - posted).max(0)),
                    account_id: r.get(11)?,
                },
                r.get::<_, String>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut items = rows
        .into_iter()
        .filter(|(item, _)| include_finished || !item.finished())
        .map(|(mut item, start)| {
            item.start = crate::dates::parse(&start)?;
            item.next_due = due_date(item.start, &item.interval, item.posted)?;
            Ok(item)
        })
        .collect::<Result<Vec<_>>>()?;
    items.sort_by_key(|i| i.next_due);
    Ok(items)
}
/// Posts every occurrence due on or before `today` to the item's account, stopping after
/// `end_count` payments. Safe to call repeatedly: the posted counter and the ledger rows are
/// written in one transaction.
pub fn post_due(conn: &Connection, today: Date) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let mut count = 0;
    for item in list_all(&tx, false)? {
        let mut posted = item.posted;
        while item.end_count.is_none_or(|n| posted < n) {
            let due = due_date(item.start, &item.interval, posted)?;
            if due > today {
                break;
            }
            let p = crate::ledger::Posting {
                account_id: item.account_id,
                ..crate::ledger::Posting::new(due, item.amount, item.category_id, &item.name)
            };
            let tid = crate::ledger::add_posting(&tx, &p)?
                .expect("a posting without import id is never a duplicate");
            tx.execute(
                "UPDATE transactions SET recurring_id = ?1 WHERE id = ?2",
                params![item.id, tid],
            )?;
            posted += 1;
            count += 1;
        }
        if posted != item.posted {
            tx.execute(
                "UPDATE recurring SET posted = ?1 WHERE id = ?2",
                params![posted, item.id],
            )?;
        }
    }
    tx.commit()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    #[test]
    fn due_dates_do_not_drift() {
        let s = ymd(2024, 1, 31);
        assert_eq!(due_date(s, "monthly", 1).unwrap(), ymd(2024, 2, 29));
        assert_eq!(due_date(s, "monthly", 2).unwrap(), ymd(2024, 3, 31));
        assert_eq!(due_date(s, "quarterly", 1).unwrap(), ymd(2024, 4, 30));
        assert_eq!(
            due_date(ymd(2024, 2, 29), "yearly", 1).unwrap(),
            ymd(2025, 2, 28)
        );
        assert_eq!(due_date(s, "weekly", 1).unwrap(), ymd(2024, 2, 7));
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
        add(&conn, "Power", 150_00, cat.id, "monthly", ymd(2026, 1, 10)).unwrap();
        assert_eq!(post_due(&conn, ymd(2026, 3, 10)).unwrap(), 3);
        assert_eq!(post_due(&conn, ymd(2026, 3, 10)).unwrap(), 0);
        let items = list(&conn).unwrap();
        assert_eq!(items[0].next_due, ymd(2026, 4, 10));
        let (_, spent) = crate::ledger::totals(&conn, ymd(2026, 1, 1), ymd(2026, 12, 31)).unwrap();
        assert_eq!(spent, 450_00);
        delete(&conn, items[0].id).unwrap();
        let (_, spent) = crate::ledger::totals(&conn, ymd(2026, 1, 1), ymd(2026, 12, 31)).unwrap();
        assert_eq!(spent, 450_00, "deleting a schedule keeps posted entries");
    }

    #[test]
    fn update_restarts_at_next_due_without_reposting() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let power = cats.iter().find(|c| c.name == "Electricity").unwrap().id;
        let gas = cats.iter().find(|c| c.name == "Gas & heating").unwrap().id;
        add(&conn, "Power", 100_00, power, "monthly", ymd(2026, 1, 10)).unwrap();
        post_due(&conn, ymd(2026, 3, 15)).unwrap(); // Jan, Feb, Mar posted
        let item = list(&conn).unwrap().remove(0);
        assert_eq!(item.next_due, ymd(2026, 4, 10));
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
            post_due(&conn, ymd(2026, 3, 15)).unwrap(),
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
            ("Gas", 150_00, gas, ymd(2026, 4, 10))
        );
        assert_eq!(post_due(&conn, ymd(2026, 7, 10)).unwrap(), 2, "Apr and Jul");
        assert!(update(&conn, 999, "x", 1, gas, "monthly", item.next_due).is_err());
        assert_eq!(monthly_equivalent(1200_00, "yearly"), 100_00);
        assert_eq!(monthly_equivalent(12_00, "weekly"), 52_00);
        assert_eq!(monthly_equivalent(300_00, "quarterly"), 100_00);
    }

    #[test]
    fn installment_stops_after_end_count_and_posts_to_its_account() {
        let conn = crate::db::open_in_memory().unwrap();
        let cat = crate::db::categories(&conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == "Household & furnishings")
            .unwrap()
            .id;
        let card = crate::accounts::add(&conn, "Card", "credit", 0, None).unwrap();
        let id = add_full(
            &conn,
            "TV 3x",
            100_00,
            cat,
            "monthly",
            ymd(2026, 1, 5),
            Some(3),
            card,
        )
        .unwrap();
        assert_eq!(post_due(&conn, ymd(2026, 2, 5)).unwrap(), 2);
        let item = list(&conn).unwrap().remove(0);
        assert_eq!((item.remaining, item.account_id), (Some(1), card));
        assert_eq!(post_due(&conn, ymd(2027, 1, 1)).unwrap(), 1, "only the 3rd");
        assert_eq!(post_due(&conn, ymd(2027, 1, 1)).unwrap(), 0);
        assert!(list(&conn).unwrap().is_empty(), "finished items are hidden");
        let all = list_all(&conn, true).unwrap();
        assert_eq!((all[0].id, all[0].remaining), (id, Some(0)));
        let on_card: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM transactions WHERE account_id = ?1 AND recurring_id = ?2",
                params![card, id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(on_card, 3);
        assert!(add_full(
            &conn,
            "x",
            1,
            cat,
            "monthly",
            ymd(2026, 1, 1),
            Some(0),
            card
        )
        .is_err());
    }
}
