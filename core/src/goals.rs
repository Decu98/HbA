//! Savings goals and investments (wedding, stocks, savings account, new GPU…): a target amount,
//! an optional target date, and contributions that can also be posted to the ledger.

use crate::dates::Date;
use crate::err::{ensure, Context, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection, OptionalExtension};

/// Goal types, in UI order. Icons/labels are chosen by the UI from these keys.
pub const KINDS: &[&str] = &[
    "savings",
    "investment",
    "purchase",
    "event",
    "travel",
    "home",
    "other",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Goal {
    pub id: i64,
    pub name: String,
    pub kind: String,
    /// Minor units, > 0.
    pub target: i64,
    pub target_date: Option<Date>,
    /// Market value for investments; None = use contributions.
    pub current_value: Option<i64>,
    /// Sum of contributions (deposits − withdrawals).
    pub saved: i64,
    /// Tax-advantaged wrapper ("ike", "ikze", "ppk"), see `tax::WRAPPERS`.
    pub wrapper: Option<String>,
}

impl Goal {
    pub fn value(&self) -> i64 {
        self.current_value.unwrap_or(self.saved)
    }

    /// value / target, clamped to 0..=1.
    pub fn progress(&self) -> f64 {
        (self.value() as f64 / self.target as f64).clamp(0.0, 1.0)
    }

    pub fn remaining(&self) -> i64 {
        (self.target - self.value()).max(0)
    }

    /// Calendar months from today's month to the target month (Dec → Jun = 6), at least 1, so a
    /// target later this month counts as 1. None without a date or once the date has passed.
    pub fn months_left(&self, today: Date) -> Option<i64> {
        let date = self.target_date.filter(|d| *d >= today)?;
        let index = |d: Date| i64::from(d.year()) * 12 + i64::from(d.month());
        Some((index(date) - index(today)).max(1))
    }

    /// What to put aside per month to reach the target in time, rounded up to a whole minor unit.
    /// None without a date, once reached, or once the date has passed.
    pub fn monthly_needed(&self, today: Date) -> Option<i64> {
        let months = self.months_left(today)?;
        let remaining = self.remaining();
        (remaining > 0).then(|| (remaining + months - 1) / months)
    }
}

fn validate(name: &str, kind: &str, target: i64) -> Result<()> {
    ensure!(!name.trim().is_empty(), tr("Name is required."));
    ensure!(KINDS.contains(&kind), tr("Unknown goal type."));
    ensure!(target > 0, tr("Target must be greater than zero."));
    Ok(())
}

pub fn add(
    conn: &Connection,
    name: &str,
    kind: &str,
    target: i64,
    target_date: Option<Date>,
) -> Result<i64> {
    validate(name, kind, target)?;
    conn.execute(
        "INSERT INTO goals (name, kind, target, target_date) VALUES (?1, ?2, ?3, ?4)",
        params![
            name.trim(),
            kind,
            target,
            target_date.map(crate::dates::fmt)
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn update(
    conn: &Connection,
    id: i64,
    name: &str,
    kind: &str,
    target: i64,
    target_date: Option<Date>,
    current_value: Option<i64>,
) -> Result<()> {
    validate(name, kind, target)?;
    ensure!(
        current_value.unwrap_or(0) >= 0,
        tr("Current value can't be negative.")
    );
    let changed = conn.execute(
        "UPDATE goals SET name = ?1, kind = ?2, target = ?3, target_date = ?4, current_value = ?5
         WHERE id = ?6",
        params![
            name.trim(),
            kind,
            target,
            target_date.map(crate::dates::fmt),
            current_value,
            id
        ],
    )?;
    ensure!(changed == 1, tr("This goal no longer exists."));
    Ok(())
}

/// Contributions go with it; ledger postings they created stay (that money really moved).
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM goals WHERE id = ?", [id])?;
    Ok(())
}

/// Unfinished goals first, then by target date (undated last), then by id.
pub fn list(conn: &Connection) -> Result<Vec<Goal>> {
    let mut stmt = conn.prepare(
        "SELECT g.id, g.name, g.kind, g.target, g.target_date, g.current_value,
                COALESCE((SELECT SUM(amount) FROM goal_contributions WHERE goal_id = g.id), 0),
                g.wrapper
         FROM goals g",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                Goal {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    target: r.get(3)?,
                    target_date: None,
                    current_value: r.get(5)?,
                    saved: r.get(6)?,
                    wrapper: r.get(7)?,
                },
                r.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut goals = rows
        .into_iter()
        .map(|(mut g, date)| {
            g.target_date = date.as_deref().map(crate::dates::parse).transpose()?;
            Ok(g)
        })
        .collect::<Result<Vec<_>>>()?;
    goals.sort_by_key(|g| {
        (
            g.remaining() == 0,
            g.target_date.is_none(),
            g.target_date,
            g.id,
        )
    });
    Ok(goals)
}

pub fn set_wrapper(conn: &Connection, id: i64, wrapper: Option<&str>) -> Result<()> {
    crate::tax::check_wrapper(wrapper)?;
    let changed = conn.execute(
        "UPDATE goals SET wrapper = ?1 WHERE id = ?2",
        params![wrapper, id],
    )?;
    ensure!(changed == 1, tr("This goal no longer exists."));
    Ok(())
}

/// Deposits (withdrawals don't give the limit back) into goal `id` during `year`.
pub fn deposited_in_year(conn: &Connection, id: i64, year: i32) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM goal_contributions
         WHERE goal_id = ?1 AND amount > 0 AND substr(date, 1, 4) = ?2",
        params![id, format!("{year:04}")],
        |r| r.get(0),
    )?)
}

/// A translated warning if depositing `extra` more into goal `id` in `year` would go over the
/// yearly IKE/IKZE limit; None if it fits or the goal has no limited wrapper. Deposits over the
/// limit are still accepted by [`contribute`]: the UI shows this message instead.
/// shortcut: counts this goal only, so two goals in the same wrapper don't share one limit.
pub fn limit_warning(conn: &Connection, id: i64, year: i32, extra: i64) -> Result<Option<String>> {
    let wrapper: Option<String> = conn
        .query_row("SELECT wrapper FROM goals WHERE id = ?", [id], |r| r.get(0))
        .optional()?
        .flatten();
    let Some((limit, wrapper)) =
        wrapper.and_then(|w| Some((crate::tax::wrapper_limit(year, &w)?, w)))
    else {
        return Ok(None);
    };
    let over = deposited_in_year(conn, id, year)? + extra - limit;
    Ok((over > 0).then(|| crate::tax::over_limit_message(&wrapper, year, limit, over)))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Contribution {
    pub id: i64,
    pub goal_id: i64,
    pub date: Date,
    /// Signed: + deposit, − withdrawal.
    pub amount: i64,
    pub note: String,
    pub transaction_id: Option<i64>,
}

/// Records a deposit (amount > 0) or withdrawal (amount < 0). With `post_to_ledger`, also creates a
/// ledger posting so the account balance reflects it: deposits as an expense in the first category
/// whose group is "savings" (outflow to savings), withdrawals as income in the income category named
/// "Other income" (fallback: first income category). The posting note is the goal name (plus the
/// note if any). Everything happens in one transaction. Returns the contribution id.
pub fn contribute(
    conn: &Connection,
    goal_id: i64,
    date: Date,
    amount: i64,
    note: &str,
    post_to_ledger: bool,
) -> Result<i64> {
    ensure!(amount != 0, tr("Amount can't be zero."));
    let tx = conn.unchecked_transaction()?;
    let (name, saved): (String, i64) = tx
        .query_row(
            "SELECT name, COALESCE((SELECT SUM(amount) FROM goal_contributions WHERE goal_id = g.id), 0)
             FROM goals g WHERE id = ?",
            [goal_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context(tr("This goal no longer exists."))?;
    ensure!(
        amount > 0 || -amount <= saved,
        tr("You can't withdraw more than is saved.")
    );
    let note = note.trim();
    let transaction_id = if post_to_ledger {
        let category: i64 = tx
            .query_row(
                if amount > 0 {
                    "SELECT id FROM categories WHERE kind = 'expense' AND grp = 'savings' ORDER BY id LIMIT 1"
                } else {
                    "SELECT id FROM categories WHERE kind = 'income'
                     ORDER BY name = 'Other income' DESC, id LIMIT 1"
                },
                [],
                |r| r.get(0),
            )
            .optional()?
            .context(tr("No matching category for the ledger posting."))?;
        let posting_note = if note.is_empty() {
            name
        } else {
            format!("{name}: {note}")
        };
        Some(crate::ledger::add(
            &tx,
            date,
            amount.abs(),
            category,
            &posting_note,
        )?)
    } else {
        None
    };
    tx.execute(
        "INSERT INTO goal_contributions (goal_id, date, amount, note, transaction_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            goal_id,
            crate::dates::fmt(date),
            amount,
            note,
            transaction_id
        ],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(id)
}

/// Newest first (date desc, id desc).
pub fn contributions(conn: &Connection, goal_id: i64) -> Result<Vec<Contribution>> {
    let mut stmt = conn.prepare(
        "SELECT id, goal_id, date, amount, note, transaction_id FROM goal_contributions
         WHERE goal_id = ? ORDER BY date DESC, id DESC",
    )?;
    let rows = stmt
        .query_map([goal_id], |r| {
            Ok((
                r.get::<_, String>(2)?,
                Contribution {
                    id: r.get(0)?,
                    goal_id: r.get(1)?,
                    date: Date::MIN,
                    amount: r.get(3)?,
                    note: r.get(4)?,
                    transaction_id: r.get(5)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(date, mut c)| {
            c.date = crate::dates::parse(&date)?;
            Ok(c)
        })
        .collect()
}

/// Deletes the contribution and the ledger posting it created (if any), in one transaction.
pub fn delete_contribution(conn: &Connection, id: i64) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    let transaction_id: Option<i64> = tx
        .query_row(
            "SELECT transaction_id FROM goal_contributions WHERE id = ?",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    tx.execute("DELETE FROM goal_contributions WHERE id = ?", [id])?;
    if let Some(t) = transaction_id {
        crate::ledger::delete(&tx, t)?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    fn goal(target: i64, date: Option<Date>, saved: i64, current_value: Option<i64>) -> Goal {
        Goal {
            id: 1,
            name: "GPU".into(),
            kind: "purchase".into(),
            target,
            target_date: date,
            current_value,
            saved,
            wrapper: None,
        }
    }

    fn balance(conn: &Connection) -> i64 {
        let (income, expense) =
            crate::ledger::totals(conn, ymd(2000, 1, 1), ymd(2100, 1, 1)).unwrap();
        income - expense
    }

    #[test]
    fn add_list_update_delete() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = add(
            &conn,
            " Wedding ",
            "event",
            20_000_00,
            Some(ymd(2027, 6, 30)),
        )
        .unwrap();
        let all = list(&conn).unwrap();
        let expected = Goal {
            id,
            name: "Wedding".into(),
            kind: "event".into(),
            ..goal(20_000_00, Some(ymd(2027, 6, 30)), 0, None)
        };
        assert_eq!(all, vec![expected]);
        update(
            &conn,
            id,
            "Stocks",
            "investment",
            5_000_00,
            None,
            Some(1_200_00),
        )
        .unwrap();
        let g = &list(&conn).unwrap()[0];
        assert_eq!(
            (
                g.name.as_str(),
                g.kind.as_str(),
                g.target,
                g.target_date,
                g.current_value
            ),
            ("Stocks", "investment", 5_000_00, None, Some(1_200_00))
        );
        assert!(add(&conn, " ", "event", 1, None).is_err());
        assert!(add(&conn, "x", "yacht", 1, None).is_err());
        assert!(add(&conn, "x", "event", 0, None).is_err());
        assert!(update(&conn, id, "x", "event", 1, None, Some(-1)).is_err());
        delete(&conn, id).unwrap();
        assert!(list(&conn).unwrap().is_empty());
        let err = update(&conn, id, "x", "event", 1, None, None).unwrap_err();
        assert_eq!(err.to_string(), "This goal no longer exists.");
    }

    #[test]
    fn value_progress_remaining() {
        let g = goal(1_000_00, None, 250_00, None);
        assert_eq!(
            (g.value(), g.progress(), g.remaining()),
            (250_00, 0.25, 750_00)
        );
        // investments use the market value, even if below what was paid in
        let g = goal(1_000_00, None, 250_00, Some(200_00));
        assert_eq!(
            (g.value(), g.progress(), g.remaining()),
            (200_00, 0.2, 800_00)
        );
        let g = goal(1_000_00, None, 250_00, Some(1_500_00));
        assert_eq!((g.progress(), g.remaining()), (1.0, 0));
        assert_eq!(goal(1_000_00, None, -5, None).progress(), 0.0);
    }

    #[test]
    fn months_left_and_monthly_needed() {
        let today = ymd(2026, 12, 18);
        let g = goal(6_000_00, Some(ymd(2027, 6, 30)), 0, None);
        assert_eq!(g.months_left(today), Some(6));
        assert_eq!(g.monthly_needed(today), Some(1_000_00));
        // rounds up to a whole minor unit
        let g = goal(100_00, Some(ymd(2027, 3, 1)), 0, None);
        assert_eq!(g.months_left(today), Some(3));
        assert_eq!(g.monthly_needed(today), Some(33_34));
        // same month (also today itself) = 1
        let g = goal(500_00, Some(ymd(2026, 12, 31)), 100_00, None);
        assert_eq!(
            (g.months_left(today), g.monthly_needed(today)),
            (Some(1), Some(400_00))
        );
        assert_eq!(goal(1, Some(today), 0, None).months_left(today), Some(1));
        // past date, no date, already reached
        let g = goal(500_00, Some(ymd(2026, 12, 17)), 0, None);
        assert_eq!(
            (g.months_left(today), g.monthly_needed(today)),
            (None, None)
        );
        assert_eq!(goal(500_00, None, 0, None).monthly_needed(today), None);
        let g = goal(500_00, Some(ymd(2027, 6, 1)), 500_00, None);
        assert_eq!(
            (g.months_left(today), g.monthly_needed(today)),
            (Some(6), None)
        );
    }

    #[test]
    fn contribute_with_and_without_ledger() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = add(&conn, "New GPU", "purchase", 2_000_00, None).unwrap();
        contribute(&conn, id, ymd(2026, 12, 1), 300_00, "", false).unwrap();
        assert_eq!(balance(&conn), 0);
        assert_eq!(list(&conn).unwrap()[0].saved, 300_00);

        let dep = contribute(&conn, id, ymd(2026, 12, 5), 200_00, " bonus ", true).unwrap();
        let rows = crate::ledger::list(&conn, ymd(2026, 12, 1), ymd(2026, 12, 31)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0].amount,
                rows[0].income,
                rows[0].group.as_str(),
                rows[0].note.as_str()
            ),
            (200_00, false, "savings", "New GPU: bonus")
        );
        assert_eq!(balance(&conn), -200_00);

        let wd = contribute(&conn, id, ymd(2026, 12, 10), -100_00, "", true).unwrap();
        let rows = crate::ledger::list(&conn, ymd(2026, 12, 1), ymd(2026, 12, 31)).unwrap();
        assert_eq!(
            (
                rows[0].amount,
                rows[0].income,
                rows[0].category.as_str(),
                rows[0].note.as_str()
            ),
            (100_00, true, "Other income", "New GPU")
        );
        assert_eq!(balance(&conn), -100_00);
        assert_eq!(list(&conn).unwrap()[0].saved, 400_00);

        let all = contributions(&conn, id).unwrap();
        assert_eq!(
            all.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![wd, dep, all[2].id]
        );
        assert_eq!(
            (all[1].note.as_str(), all[1].date),
            ("bonus", ymd(2026, 12, 5))
        );
        assert!(all[1].transaction_id.is_some() && all[2].transaction_id.is_none());
    }

    #[test]
    fn validation_of_contributions() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = add(&conn, "Savings account", "savings", 1_000_00, None).unwrap();
        contribute(&conn, id, ymd(2026, 12, 1), 50_00, "", false).unwrap();
        let err = contribute(&conn, id, ymd(2026, 12, 2), -50_01, "", true).unwrap_err();
        assert_eq!(err.to_string(), "You can't withdraw more than is saved.");
        assert_eq!(balance(&conn), 0, "failed withdrawal posts nothing");
        contribute(&conn, id, ymd(2026, 12, 2), -50_00, "", false).unwrap();
        assert!(contribute(&conn, id, ymd(2026, 12, 2), 0, "", false).is_err());
        let err = contribute(&conn, 999, ymd(2026, 12, 2), 1, "", true).unwrap_err();
        assert_eq!(err.to_string(), "This goal no longer exists.");
    }

    #[test]
    fn deleting_contribution_removes_posting_but_deleting_goal_keeps_them() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = add(&conn, "Wedding", "event", 10_000_00, None).unwrap();
        let c = contribute(&conn, id, ymd(2026, 12, 1), 100_00, "", true).unwrap();
        contribute(&conn, id, ymd(2026, 12, 2), 200_00, "", true).unwrap();
        delete_contribution(&conn, c).unwrap();
        assert_eq!(balance(&conn), -200_00);
        assert_eq!(contributions(&conn, id).unwrap().len(), 1);
        delete(&conn, id).unwrap();
        assert_eq!(balance(&conn), -200_00, "posting stays");
        assert!(
            contributions(&conn, id).unwrap().is_empty(),
            "contributions cascade"
        );
    }

    #[test]
    fn list_order() {
        let conn = crate::db::open_in_memory().unwrap();
        let undated = add(&conn, "a", "other", 100, None).unwrap();
        let late = add(&conn, "b", "other", 100, Some(ymd(2028, 1, 1))).unwrap();
        let done = add(&conn, "c", "other", 100, Some(ymd(2027, 1, 1))).unwrap();
        let soon = add(&conn, "d", "other", 100, Some(ymd(2027, 1, 1))).unwrap();
        let undated2 = add(&conn, "e", "other", 100, None).unwrap();
        contribute(&conn, done, ymd(2026, 12, 1), 100, "", false).unwrap();
        let ids: Vec<i64> = list(&conn).unwrap().iter().map(|g| g.id).collect();
        assert_eq!(ids, vec![soon, late, undated, undated2, done]);
    }
}
