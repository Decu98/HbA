//! Import (new module): preview a parsed statement against the ledger, flag duplicates, suggest categories and post the chosen rows.

use crate::dates::{fmt, Date};
use crate::err::{ensure, Context, Result};
use crate::i18n::{tr, trf};
use crate::ledger::{add_posting, Posting};
use crate::rules::{self, fold};
use crate::statement::Row;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    New,
    /// The same import id is already posted on this account (or the movement is already
    /// recorded as a transfer).
    Duplicate,
    /// A hand-entered posting (no import id) on this account looks like the same movement.
    Possible(i64),
    /// Another account has the opposite movement: probably a transfer between own accounts.
    Transfer(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreviewRow {
    pub row: Row,
    pub import_id: String,
    pub status: Status,
    /// Suggested category; None means the fallback category is used on commit.
    pub category_id: Option<i64>,
    pub payee: String,
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    pub added: usize,
    pub skipped_duplicates: usize,
}

/// 64-bit FNV-1a. Part of synthetic import ids, so it must never change.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Synthetic id without its occurrence suffix.
fn synthetic_base(row: &Row) -> String {
    let text = format!("{}\u{1f}{}", fold(&row.payee), fold(&row.description));
    format!(
        "syn:{}:{}:{:016x}",
        fmt(row.date),
        row.amount,
        fnv1a(text.as_bytes())
    )
}

fn bank_id(row: &Row) -> Option<&str> {
    row.bank_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// `bank:<id>` when the bank gives one, otherwise `syn:<date>:<amount>:<hash>:<occurrence>`,
/// where `occurrence` (from 1) counts identical rows within the same file. Import ids are unique
/// per account in the database, so the account is not part of the id.
pub fn import_id(_account_id: i64, row: &Row, occurrence: u32) -> String {
    match bank_id(row) {
        Some(id) => format!("bank:{id}"),
        None => format!("{}:{occurrence}", synthetic_base(row)),
    }
}

/// Date bounds `days` around `d`, as stored text.
fn around(d: Date, days: i64) -> (String, String) {
    (fmt(d.plus_days(-days)), fmt(d.plus_days(days)))
}

fn status(conn: &Connection, account_id: i64, row: &Row, import_id: &str) -> Result<Status> {
    let exact: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM transactions WHERE COALESCE(account_id, 1) = ?1 AND import_id = ?2)
             OR EXISTS (SELECT 1 FROM transfers WHERE import_id = ?2 AND ?1 IN (from_account, to_account))",
        params![account_id, import_id],
        |r| r.get(0),
    )?;
    if exact {
        return Ok(Status::Duplicate);
    }
    let income = row.amount > 0;
    let amount = row.amount.abs();
    let (lo, hi) = around(row.date, 2);
    // Already recorded as a transfer from the other account's statement.
    let transfer: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM transfers WHERE amount = ?1 AND date BETWEEN ?2 AND ?3
             AND (CASE WHEN ?4 THEN to_account ELSE from_account END) = ?5)",
        params![amount, lo, hi, income, account_id],
        |r| r.get(0),
    )?;
    if transfer {
        return Ok(Status::Duplicate);
    }
    // The closest posting in date with this amount and direction (`same`) or the opposite one.
    let closest = |same: bool, days: i64, hand_entered_only: bool| {
        let (lo, hi) = around(row.date, days);
        conn.query_row(
            "SELECT t.id FROM transactions t JOIN categories c ON c.id = t.category_id
             WHERE (COALESCE(t.account_id, 1) = ?1) = ?2 AND t.amount = ?3 AND (c.kind = 'income') = ?4
               AND t.date BETWEEN ?5 AND ?6 AND (NOT ?7 OR t.import_id IS NULL)
             ORDER BY abs(julianday(t.date) - julianday(?8)), t.id LIMIT 1",
            params![
                account_id,
                same,
                amount,
                income == same,
                lo,
                hi,
                hand_entered_only,
                fmt(row.date)
            ],
            |r| r.get::<_, i64>(0),
        )
        .optional()
    };
    if let Some(id) = closest(true, 3, true)? {
        return Ok(Status::Possible(id));
    }
    if let Some(id) = closest(false, 2, false)? {
        return Ok(Status::Transfer(id));
    }
    Ok(Status::New)
}

/// Checks every row against the ledger of `account_id` and suggests a category and payee.
/// Only `New` rows start selected; nothing is merged automatically.
pub fn preview(conn: &Connection, account_id: i64, rows: Vec<Row>) -> Result<Vec<PreviewRow>> {
    let rules = rules::list(conn)?;
    let history = rules::history(conn)?;
    let is_income: HashMap<i64, bool> = crate::db::categories(conn)?
        .into_iter()
        .map(|c| (c.id, c.income))
        .collect();
    let mut occurrences: HashMap<String, u32> = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let occurrence = if bank_id(&row).is_some() {
            1
        } else {
            let n = occurrences.entry(synthetic_base(&row)).or_default();
            *n += 1;
            *n
        };
        let import_id = import_id(account_id, &row, occurrence);
        let status = status(conn, account_id, &row, &import_id)?;
        let (rule_cat, rule_payee) = rules::apply(&rules, &row.payee, &row.description);
        // A category of the wrong kind would flip the sign (e.g. a refund into an expense).
        let fits = |c: &i64| is_income.get(c) == Some(&(row.amount > 0));
        let category_id = rule_cat.filter(fits).or_else(|| {
            history
                .get(&fold(&row.payee))
                .and_then(|c| rules::pick(c))
                .filter(fits)
        });
        let payee = rule_payee.unwrap_or_else(|| match row.payee.trim() {
            "" => row.description.trim().chars().take(60).collect(),
            p => p.to_string(),
        });
        out.push(PreviewRow {
            selected: status == Status::New && row.amount != 0,
            row,
            import_id,
            status,
            category_id,
            payee,
        });
    }
    Ok(out)
}

fn category_by_name(conn: &Connection, name: &str, income: bool) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM categories WHERE name = ?1 AND (kind = 'income') = ?2 ORDER BY id LIMIT 1",
            params![name, income],
            |r| r.get(0),
        )
        .optional()?)
}

/// Posts the selected rows to `account_id` in one transaction: money in as income, money out as
/// expenses, uncategorised rows under the fallbacks ("Other income" / "Other expenses" when
/// None). Rows whose import id is already posted are skipped, so re-importing is safe.
pub fn commit(
    conn: &Connection,
    account_id: i64,
    rows: &[PreviewRow],
    fallback_income_cat: Option<i64>,
    fallback_expense_cat: Option<i64>,
) -> Result<Summary> {
    let fallback_income = match fallback_income_cat {
        Some(id) => Some(id),
        None => category_by_name(conn, "Other income", true)?,
    };
    let fallback_expense = match fallback_expense_cat {
        Some(id) => Some(id),
        None => category_by_name(conn, "Other expenses", false)?,
    };
    let is_income: HashMap<i64, bool> = crate::db::categories(conn)?
        .into_iter()
        .map(|c| (c.id, c.income))
        .collect();
    let account_currency: String = conn
        .query_row(
            "SELECT currency FROM accounts WHERE id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let tx = conn.unchecked_transaction()?;
    let mut summary = Summary::default();
    for p in rows.iter().filter(|p| p.selected) {
        let income = p.row.amount > 0;
        // A statement line in a foreign currency (or on a foreign account) is stored converted
        // at the NBP rate of its date, keeping the original amount.
        let currency = p
            .row
            .currency
            .clone()
            .unwrap_or_else(|| account_currency.clone());
        let (amount, orig) = if crate::currency::is_base(&tx, &currency)? {
            (p.row.amount.abs(), None)
        } else {
            let native = p.row.amount.abs();
            let base = crate::currency::to_base(&tx, native, &currency, p.row.date)?;
            (base, Some((native, currency.to_ascii_uppercase())))
        };
        let category_id = p
            .category_id
            .or(if income {
                fallback_income
            } else {
                fallback_expense
            })
            .with_context(|| tr("Choose a fallback category for uncategorised rows."))?;
        ensure!(
            is_income.get(&category_id) == Some(&income),
            trf(
                "{0} {1}: the category does not match the direction (income or expense).",
                &[&p.row.date, &p.payee]
            )
        );
        let posting = Posting {
            payee: p.payee.clone(),
            account_id,
            import_id: Some(p.import_id.clone()),
            orig,
            ..Posting::new(p.row.date, amount, category_id, &p.row.description)
        };
        match add_posting(&tx, &posting)? {
            Some(_) => summary.added += 1,
            None => summary.skipped_duplicates += 1,
        }
    }
    tx.commit()?;
    Ok(summary)
}

/// Records the row as a transfer between `account_id` (the statement's account) and
/// `other_account`; returns the transfer id, or None if this import id is already a transfer.
pub fn commit_as_transfer(
    conn: &Connection,
    account_id: i64,
    row: &PreviewRow,
    other_account: i64,
) -> Result<Option<i64>> {
    ensure!(row.row.amount != 0, tr("Amount must be greater than zero."));
    ensure!(
        other_account != account_id,
        tr("Choose a different account for the transfer.")
    );
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM transfers WHERE import_id = ?1 AND ?2 IN (from_account, to_account))",
        params![row.import_id, account_id],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(None);
    }
    let (from, to) = if row.row.amount > 0 {
        (other_account, account_id)
    } else {
        (account_id, other_account)
    };
    conn.execute(
        "INSERT INTO transfers (date, from_account, to_account, amount, note, import_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            fmt(row.row.date),
            from,
            to,
            row.row.amount.abs(),
            row.row.description.trim(),
            row.import_id
        ],
    )?;
    Ok(Some(conn.last_insert_rowid()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;
    use crate::db::open_in_memory;

    fn cat(conn: &Connection, name: &str) -> i64 {
        crate::db::categories(conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == name)
            .unwrap()
            .id
    }

    fn row(day: u8, amount: i64, payee: &str, description: &str) -> Row {
        Row {
            date: ymd(2026, 3, day),
            amount,
            payee: payee.into(),
            description: description.into(),
            bank_id: None,
            balance: None,
            currency: None,
        }
    }

    fn add_account(conn: &Connection, id: i64) {
        conn.execute(
            "INSERT INTO accounts (id, name, kind) VALUES (?1, 'Savings ' || ?1, 'savings')",
            [id],
        )
        .unwrap();
    }

    fn count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM transactions", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn import_ids_are_stable() {
        assert_eq!(fnv1a(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a(b"a"), 0xaf63dc4c8601ec8c);
        let r = row(5, -12_50, " Żabka ", "Kawa");
        let id = import_id(1, &r, 2);
        assert!(
            id.starts_with("syn:2026-03-05:-1250:") && id.ends_with(":2"),
            "{id}"
        );
        assert_eq!(id, import_id(1, &row(5, -12_50, "ZABKA", "kawa"), 2));
        assert_ne!(id, import_id(1, &row(5, -12_50, "Zabka", "Herbata"), 2));
        let banked = Row {
            bank_id: Some(" 42 ".into()),
            ..r
        };
        assert_eq!(import_id(1, &banked, 3), "bank:42");
    }

    #[test]
    fn foreign_rows_are_converted_keeping_the_original() {
        let conn = open_in_memory().unwrap();
        crate::currency::store(&conn, "EUR", &[(ymd(2026, 3, 5), 4_300_000)]).unwrap();
        let mut r = row(5, -10_00, "Cafe Paris", "Card");
        r.currency = Some("EUR".into());
        let p = preview(&conn, 1, vec![r]).unwrap();
        commit(&conn, 1, &p, None, None).unwrap();
        let e = &crate::ledger::list(&conn, ymd(2026, 3, 1), ymd(2026, 3, 31)).unwrap()[0];
        assert_eq!(
            (e.amount, e.orig.clone()),
            (43_00, Some((10_00, "EUR".into())))
        );
    }

    #[test]
    fn reimport_adds_nothing_and_identical_rows_both_import() {
        let conn = open_in_memory().unwrap();
        let rows = vec![
            row(5, -12_50, "Coffee bar", "Card payment"),
            row(5, -12_50, "Coffee bar", "Card payment"),
            row(6, 3000_00, "ACME", "Salary March"),
        ];
        let p = preview(&conn, 1, rows.clone()).unwrap();
        assert_ne!(p[0].import_id, p[1].import_id);
        assert!(p.iter().all(|r| r.status == Status::New && r.selected));
        let s = commit(&conn, 1, &p, None, None).unwrap();
        assert_eq!(
            s,
            Summary {
                added: 3,
                skipped_duplicates: 0
            }
        );

        let e = crate::ledger::list(&conn, ymd(2026, 3, 1), ymd(2026, 3, 31)).unwrap();
        let salary = e.iter().find(|e| e.payee == "ACME").unwrap();
        assert!(salary.income && salary.amount == 3000_00 && salary.category == "Other income");
        assert_eq!(salary.note, "Salary March");
        let coffee = e.iter().find(|e| e.payee == "Coffee bar").unwrap();
        assert!(!coffee.income && coffee.amount == 12_50 && coffee.category == "Other expenses");

        let again = preview(&conn, 1, rows).unwrap();
        assert!(again
            .iter()
            .all(|r| r.status == Status::Duplicate && !r.selected));
        assert_eq!(commit(&conn, 1, &again, None, None).unwrap().added, 0);
        // Even if the user selects them, nothing is posted twice.
        let forced: Vec<_> = p
            .into_iter()
            .map(|r| PreviewRow {
                selected: true,
                ..r
            })
            .collect();
        assert_eq!(
            commit(&conn, 1, &forced, None, None).unwrap(),
            Summary {
                added: 0,
                skipped_duplicates: 3
            }
        );
        assert_eq!(count(&conn), 3);
    }

    #[test]
    fn hand_entered_posting_is_possible_not_merged() {
        let conn = open_in_memory().unwrap();
        let food = cat(&conn, "Food & groceries");
        let hand = crate::ledger::add(&conn, ymd(2026, 3, 3), 45_00, food, "groceries").unwrap();
        let p = preview(
            &conn,
            1,
            vec![
                row(5, -45_00, "Lidl", ""),  // 2 days later: possible
                row(5, 45_00, "Refund", ""), // other direction
                row(9, -45_00, "Lidl", ""),  // 6 days later
            ],
        )
        .unwrap();
        assert_eq!(p[0].status, Status::Possible(hand));
        assert!(!p[0].selected);
        assert_eq!(p[1].status, Status::New);
        assert_eq!(p[2].status, Status::New);
        commit(&conn, 1, &p, None, None).unwrap();
        assert_eq!(count(&conn), 3, "the possible duplicate was left alone");
        let note: String = conn
            .query_row("SELECT note FROM transactions WHERE id = ?", [hand], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(note, "groceries");
    }

    #[test]
    fn rules_beat_history_and_kinds_must_fit() {
        let conn = open_in_memory().unwrap();
        let food = cat(&conn, "Food & groceries");
        let home = cat(&conn, "Household & furnishings");
        for day in 1..=3 {
            let mut p = Posting::new(ymd(2026, 2, day), 10_00, home, "");
            p.payee = "Castorama".into();
            p.import_id = Some(format!("old{day}"));
            add_posting(&conn, &p).unwrap();
        }
        let p = preview(&conn, 1, vec![row(5, -20_00, "CASTORAMA", "")]).unwrap();
        assert_eq!(p[0].category_id, Some(home), "from history");
        assert_eq!(p[0].payee, "CASTORAMA");

        rules::add(
            &conn,
            &rules::Rule {
                id: 0,
                position: 0,
                field: "payee".into(),
                op: "contains".into(),
                pattern: "castorama".into(),
                category_id: Some(food),
                set_payee: Some("Castorama".into()),
            },
        )
        .unwrap();
        let p = preview(
            &conn,
            1,
            vec![
                row(5, -20_00, "CASTORAMA", ""),
                row(6, 20_00, "Castorama", "zwrot"),
            ],
        )
        .unwrap();
        assert_eq!(
            (p[0].category_id, p[0].payee.as_str()),
            (Some(food), "Castorama")
        );
        assert_eq!(
            p[1].category_id, None,
            "an expense category never takes a refund"
        );

        let mut bad = p[1].clone();
        bad.category_id = Some(food);
        assert!(commit(&conn, 1, &[bad], None, None).is_err());
        let p = preview(
            &conn,
            1,
            vec![row(7, -1_00, "", "  BLIK  payment to someone ")],
        )
        .unwrap();
        assert_eq!(p[0].payee, "BLIK  payment to someone");
    }

    #[test]
    fn transfers_between_accounts() {
        let conn = open_in_memory().unwrap();
        add_account(&conn, 2);
        // Account 1's statement already imported: 500 out on the 10th.
        let out = preview(&conn, 1, vec![row(10, -500_00, "Me", "To savings")]).unwrap();
        commit(&conn, 1, &out, None, None).unwrap();
        let out_id: i64 = conn
            .query_row("SELECT id FROM transactions", [], |r| r.get(0))
            .unwrap();

        let p = preview(
            &conn,
            2,
            vec![
                row(11, 500_00, "Me", "From checking"), // within 2 days
                row(15, 500_00, "Me", "Later"),         // too late
                row(11, -500_00, "Me", "Same direction"),
            ],
        )
        .unwrap();
        assert_eq!(p[0].status, Status::Transfer(out_id));
        assert!(!p[0].selected);
        assert_eq!(p[1].status, Status::New);
        assert_eq!(p[2].status, Status::New);

        // Recorded as a transfer, it is a duplicate on both statements from then on.
        let t = commit_as_transfer(&conn, 2, &p[0], 1).unwrap().unwrap();
        let (from, to, amount): (i64, i64, i64) = conn
            .query_row(
                "SELECT from_account, to_account, amount FROM transfers WHERE id = ?",
                [t],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((from, to, amount), (1, 2, 500_00));
        assert_eq!(commit_as_transfer(&conn, 2, &p[0], 1).unwrap(), None);
        let again = preview(&conn, 2, vec![row(11, 500_00, "Me", "From checking")]).unwrap();
        assert_eq!(again[0].status, Status::Duplicate);
        assert!(commit_as_transfer(&conn, 2, &p[0], 2).is_err());
    }
}
