//! Cash-flow forecast: projected balances from today using bills, installments and income schedules.
//!
//! Only recurring schedules are projected; one-off future postings already in the ledger are not
//! (account balances are taken as of today).

use crate::dates::Date;
use crate::err::Result;
use crate::recurring;
use rusqlite::Connection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bill,
    Income,
    /// A bill with a fixed number of payments.
    Installment,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub name: String,
    /// Signed: + income, − bill or installment.
    pub amount: i64,
    pub account_id: i64,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Day {
    pub date: Date,
    /// Projected balance at the end of the day.
    pub balance: i64,
    pub items: Vec<Item>,
}

fn item(r: &recurring::Item) -> Item {
    Item {
        name: r.name.clone(),
        amount: if r.income { r.amount } else { -r.amount },
        account_id: r.account_id,
        kind: match (r.income, r.end_count) {
            (true, _) => Kind::Income,
            (false, Some(_)) => Kind::Installment,
            (false, None) => Kind::Bill,
        },
    }
}

/// Due dates of `r` from payment `n` (counted from its start) up to `to`, stopping at `end_count`.
fn dues(r: &recurring::Item, mut n: i64, to: Date) -> Result<Vec<Date>> {
    let mut out = Vec::new();
    while r.end_count.is_none_or(|end| n < end) {
        let due = recurring::due_date(r.start, &r.interval, n)?;
        if due > to {
            break;
        }
        out.push(due);
        n += 1;
    }
    Ok(out)
}

/// Balances for today and each of the next `days` days (`days + 1` entries), starting from today's
/// balance of all open accounts, or of `account` only. Payments not yet posted that were due before
/// today are counted today.
pub fn project(
    conn: &Connection,
    today: Date,
    days: u32,
    account: Option<i64>,
) -> Result<Vec<Day>> {
    let accounts: Vec<_> = crate::accounts::list(conn, today)?
        .into_iter()
        .filter(|a| !a.closed && account.is_none_or(|id| id == a.id))
        .collect();
    let end = today.plus_days(i64::from(days));
    let mut out: Vec<Day> = (0..=i64::from(days))
        .map(|i| Day {
            date: today.plus_days(i),
            balance: 0,
            items: Vec::new(),
        })
        .collect();
    for r in recurring::list(conn)? {
        if !accounts.iter().any(|a| a.id == r.account_id) {
            continue;
        }
        for due in dues(&r, r.posted, end)? {
            out[due.max(today).days_since(today) as usize]
                .items
                .push(item(&r));
        }
    }
    let mut balance: i64 = accounts.iter().map(|a| a.balance).sum();
    for day in &mut out {
        balance += day.items.iter().map(|i| i.amount).sum::<i64>();
        day.balance = balance;
    }
    Ok(out)
}

/// The day with the lowest projected balance (the first one if several tie).
pub fn lowest(days: &[Day]) -> Option<(Date, i64)> {
    days.iter()
        .min_by_key(|d| d.balance)
        .map(|d| (d.date, d.balance))
}

/// The first day the balance drops below `threshold`, for a "you will run low on …" warning.
pub fn first_below(days: &[Day], threshold: i64) -> Option<Date> {
    days.iter().find(|d| d.balance < threshold).map(|d| d.date)
}

/// Every scheduled payment in the month containing `month`, paid or not, by day (days without
/// payments are left out).
pub fn calendar(conn: &Connection, month: Date) -> Result<Vec<(Date, Vec<Item>)>> {
    let (first, last) = crate::dates::month_bounds(month);
    let mut out: Vec<(Date, Vec<Item>)> = Vec::new();
    for r in recurring::list_all(conn, true)? {
        for due in dues(&r, 0, last)?.into_iter().filter(|d| *d >= first) {
            match out.iter_mut().find(|(d, _)| *d == due) {
                Some((_, items)) => items.push(item(&r)),
                None => out.push((due, vec![item(&r)])),
            }
        }
    }
    out.sort_by_key(|(d, _)| *d);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;
    use crate::db::DEFAULT_ACCOUNT as MAIN;

    fn cat(conn: &Connection, name: &str) -> i64 {
        crate::db::categories(conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == name)
            .unwrap()
            .id
    }

    #[test]
    fn forecast_crosses_payday_and_rent() {
        let conn = crate::db::open_in_memory().unwrap();
        let salary = cat(&conn, "Salary");
        let rent = cat(&conn, "Rent / mortgage");
        let tv = cat(&conn, "Household & furnishings");
        crate::ledger::add(&conn, ymd(2026, 2, 28), 1000_00, salary, "").unwrap();
        recurring::add(&conn, "Rent", 2000_00, rent, "monthly", ymd(2026, 3, 1)).unwrap();
        recurring::add(&conn, "Pay", 5000_00, salary, "monthly", ymd(2026, 3, 10)).unwrap();
        recurring::add_full(
            &conn,
            "TV",
            100_00,
            tv,
            "weekly",
            ymd(2026, 3, 2),
            Some(2),
            MAIN,
        )
        .unwrap();
        // A closed account's balance and bills are ignored.
        let old = crate::accounts::add(&conn, "Old", "savings", 9999_00, None).unwrap();
        crate::accounts::set_closed(&conn, old, true).unwrap();

        let days = project(&conn, ymd(2026, 2, 28), 31, None).unwrap();
        assert_eq!(days.len(), 32);
        assert_eq!(days[0].balance, 1000_00);
        assert_eq!(days[1].date, ymd(2026, 3, 1));
        assert_eq!(days[1].balance, -1000_00, "rent before payday");
        assert_eq!(days[1].items[0].kind, Kind::Bill);
        assert_eq!(days[2].items[0].kind, Kind::Installment);
        assert_eq!(
            days[10].balance, 3800_00,
            "two TV payments, then pay on the 10th"
        );
        assert_eq!(days[10].items[0].kind, Kind::Income);
        assert_eq!(days[31].date, ymd(2026, 3, 31));
        assert_eq!(days[31].balance, 3800_00, "installment ended after 2");
        assert_eq!(lowest(&days), Some((ymd(2026, 3, 9), -1200_00)));
        assert_eq!(first_below(&days, 0), Some(ymd(2026, 3, 1)));
        assert_eq!(first_below(&days, -5000_00), None);

        // Already-posted payments are not projected again.
        recurring::post_due(&conn, ymd(2026, 3, 1)).unwrap();
        let days = project(&conn, ymd(2026, 3, 1), 9, Some(MAIN)).unwrap();
        assert_eq!(days[0].balance, -1000_00);
        assert!(days[0].items.is_empty());
        assert_eq!(days[9].balance, 3800_00);
        assert_eq!(
            project(&conn, ymd(2026, 3, 1), 9, Some(old)).unwrap()[9].balance,
            0
        );

        let cal = calendar(&conn, ymd(2026, 3, 15)).unwrap();
        let dates: Vec<Date> = cal.iter().map(|(d, _)| *d).collect();
        assert_eq!(
            dates,
            vec![
                ymd(2026, 3, 1),
                ymd(2026, 3, 2),
                ymd(2026, 3, 9),
                ymd(2026, 3, 10)
            ]
        );
        assert_eq!(cal[3].1[0].amount, 5000_00);
    }
}
