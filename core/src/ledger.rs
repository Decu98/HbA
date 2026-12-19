//! Ledger (FI): income and expense postings.

use crate::dates::Date;
use crate::err::{ensure, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection};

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
    pub account_id: i64,
    pub payee: String,
    pub paid_by: Option<i64>,
    pub shared: bool,
    pub tax_tag: Option<String>,
    /// Original amount and currency of a foreign-currency posting (`amount` is converted).
    pub orig: Option<(i64, String)>,
}

/// Every field of a posting, for adding or updating one.
#[derive(Debug, Clone, PartialEq)]
pub struct Posting {
    pub date: Date,
    pub amount: i64,
    pub category_id: i64,
    pub note: String,
    pub account_id: i64,
    pub payee: String,
    /// Bank or synthetic transaction id: a second posting with the same id on the same account
    /// is refused (see `add_posting`), which is what makes re-importing a statement safe.
    pub import_id: Option<String>,
    pub paid_by: Option<i64>,
    pub shared: bool,
    pub tax_tag: Option<String>,
    /// Original amount and currency when entered in a foreign currency; `amount` is then the
    /// converted value (see `currency::to_base`).
    pub orig: Option<(i64, String)>,
}

impl Posting {
    pub fn new(date: Date, amount: i64, category_id: i64, note: &str) -> Self {
        Posting {
            date,
            amount,
            category_id,
            note: note.to_string(),
            account_id: crate::db::DEFAULT_ACCOUNT,
            payee: String::new(),
            import_id: None,
            paid_by: None,
            shared: false,
            tax_tag: None,
            orig: None,
        }
    }
}

/// Adds a posting; `Ok(None)` if its `import_id` is already on that account (a duplicate).
pub fn add_posting(conn: &Connection, p: &Posting) -> Result<Option<i64>> {
    ensure!(p.amount > 0, tr("Amount must be greater than zero."));
    let n = conn.execute(
        "INSERT OR IGNORE INTO transactions
             (date, amount, category_id, note, account_id, payee, import_id, paid_by, shared, tax_tag,
              orig_amount, orig_currency)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            crate::dates::fmt(p.date),
            p.amount,
            p.category_id,
            p.note.trim(),
            p.account_id,
            p.payee.trim(),
            p.import_id,
            p.paid_by,
            p.shared,
            p.tax_tag,
            p.orig.as_ref().map(|o| o.0),
            p.orig.as_ref().map(|o| o.1.as_str())
        ],
    )?;
    Ok((n == 1).then(|| conn.last_insert_rowid()))
}

/// Replaces every field of posting `id` except its import id.
pub fn update_posting(conn: &Connection, id: i64, p: &Posting) -> Result<()> {
    ensure!(p.amount > 0, tr("Amount must be greater than zero."));
    let changed = conn.execute(
        "UPDATE transactions SET date = ?1, amount = ?2, category_id = ?3, note = ?4, account_id = ?5,
             payee = ?6, paid_by = ?7, shared = ?8, tax_tag = ?9, orig_amount = ?10,
             orig_currency = ?11
         WHERE id = ?12",
        params![
            crate::dates::fmt(p.date),
            p.amount,
            p.category_id,
            p.note.trim(),
            p.account_id,
            p.payee.trim(),
            p.paid_by,
            p.shared,
            p.tax_tag,
            p.orig.as_ref().map(|o| o.0),
            p.orig.as_ref().map(|o| o.1.as_str()),
            id
        ],
    )?;
    ensure!(changed == 1, tr("This posting no longer exists."));
    Ok(())
}

pub fn add(
    conn: &Connection,
    date: Date,
    amount: i64,
    category_id: i64,
    note: &str,
) -> Result<i64> {
    Ok(
        add_posting(conn, &Posting::new(date, amount, category_id, note))?
            .expect("a posting without import id is never a duplicate"),
    )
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
    let mut stmt = conn.prepare(&format!(
        "SELECT * FROM (
             SELECT t.id, t.date, t.amount, c.id, {}, c.grp, c.kind = 'income', t.note,
                    SUM(CASE WHEN c.kind = 'income' THEN t.amount ELSE -t.amount END)
                        OVER (ORDER BY t.date, t.id) AS balance,
                    COALESCE(t.account_id, 1), t.payee, t.paid_by, t.shared, t.tax_tag,
                    t.orig_amount, t.orig_currency
             FROM transactions t JOIN categories c ON c.id = t.category_id
                  LEFT JOIN categories p ON p.id = c.parent_id
         ) WHERE date BETWEEN ?1 AND ?2 ORDER BY date DESC, id DESC",
        crate::db::PATH_SQL
    ))?;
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
                account_id: r.get(9)?,
                payee: r.get(10)?,
                paid_by: r.get(11)?,
                shared: r.get(12)?,
                tax_tag: r.get(13)?,
                orig: match (
                    r.get::<_, Option<i64>>(14)?,
                    r.get::<_, Option<String>>(15)?,
                ) {
                    (Some(a), Some(c)) => Some((a, c)),
                    _ => None,
                },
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
    use crate::dates::ymd;

    #[test]
    fn import_id_is_unique_per_account() {
        let conn = crate::db::open_in_memory().unwrap();
        let food = crate::db::categories(&conn)
            .unwrap()
            .iter()
            .find(|c| c.group == "food")
            .unwrap()
            .id;
        let mut p = Posting::new(ymd(2026, 3, 5), 12_50, food, "");
        p.payee = "Biedronka".into();
        p.import_id = Some("mbank:123".into());
        assert!(add_posting(&conn, &p).unwrap().is_some());
        assert_eq!(
            add_posting(&conn, &p).unwrap(),
            None,
            "same statement imported twice"
        );
        conn.execute(
            "INSERT INTO accounts (id, name, kind) VALUES (2, 'Card', 'credit')",
            [],
        )
        .unwrap();
        p.account_id = 2;
        assert!(
            add_posting(&conn, &p).unwrap().is_some(),
            "same id on another account is fine"
        );
        let e = &list(&conn, ymd(2026, 3, 1), ymd(2026, 3, 31)).unwrap()[0];
        assert_eq!((e.account_id, e.payee.as_str()), (2, "Biedronka"));
    }

    #[test]
    fn add_update_delete() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let food = cats.iter().find(|c| c.group == "food").unwrap().id;
        let salary = cats.iter().find(|c| c.name == "Salary").unwrap().id;
        let id = add(&conn, ymd(2026, 3, 5), 30_00, food, " Lidl ").unwrap();
        update(&conn, id, ymd(2026, 3, 6), 4000_00, salary, "March").unwrap();
        let all = list(&conn, ymd(2026, 3, 1), ymd(2026, 3, 31)).unwrap();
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
        assert!(update(&conn, id, ymd(2026, 3, 6), 0, salary, "").is_err());
        delete(&conn, id).unwrap();
        assert!(
            update(&conn, id, ymd(2026, 3, 6), 1, salary, "").is_err(),
            "updating a deleted row fails"
        );
    }

    #[test]
    fn running_balance_counts_everything_before_in_date_order() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let id = |n: &str| cats.iter().find(|c| c.name == n).unwrap().id;
        add(&conn, ymd(2026, 11, 30), 1000_00, id("Salary"), "").unwrap(); // earlier month
        add(&conn, ymd(2026, 12, 10), 300_00, id("Rent / mortgage"), "").unwrap();
        add(&conn, ymd(2026, 12, 1), 5000_00, id("Salary"), "").unwrap(); // added later, dated earlier
        add(&conn, ymd(2026, 12, 10), 50_00, id("Food & groceries"), "").unwrap();
        let dec = list(&conn, ymd(2026, 12, 1), ymd(2026, 12, 31)).unwrap();
        let balances: Vec<i64> = dec.iter().map(|e| e.balance).collect();
        // newest first: food (after rent, same day, higher id), rent, salary
        assert_eq!(balances, vec![5650_00, 5700_00, 6000_00]);
    }
}
