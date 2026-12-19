//! Accounts (extends Ledger): bank, cash, credit and investment accounts, transfers between them and net worth.
//!
//! An account's balance is its opening balance plus income minus expenses posted to it, plus
//! transfers in minus transfers out. Savings goals are not accounts: they earmark money that sits in
//! an account, so net worth never adds goal values (that would count the same money twice).

use crate::dates::Date;
use crate::err::{ensure, Context, Result};
use crate::i18n::{tr, trf};
use rusqlite::{params, Connection, OptionalExtension, Row};

pub const KINDS: &[&str] = &[
    "checking",
    "savings",
    "cash",
    "credit",
    "investment",
    "other",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub opening_balance: i64,
    /// None: shared by the household; otherwise the member it belongs to.
    pub owner_id: Option<i64>,
    pub closed: bool,
    /// As of the date the account was read for, in the account's own currency.
    pub balance: i64,
    /// ISO code of a foreign-currency account; empty = the app's currency.
    pub currency: String,
    /// `balance` in the app's currency (NBP rate of that date); None when no rate is available
    /// (offline and not cached).
    pub base_balance: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub id: i64,
    pub date: Date,
    pub from_account: i64,
    pub from_name: String,
    pub to_account: i64,
    pub to_name: String,
    pub amount: i64,
    pub note: String,
    pub import_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetWorth {
    /// Sum of positive balances.
    pub assets: i64,
    /// What is owed, as a positive number: minus the sum of negative balances (credit cards,
    /// overdrafts).
    pub liabilities: i64,
    /// assets − liabilities.
    pub total: i64,
    /// Balance per account kind, in `KINDS` order, kinds without accounts left out.
    pub by_kind: Vec<(String, i64)>,
    /// Balance per owner (None = shared first, then by member id).
    pub by_owner: Vec<(Option<i64>, i64)>,
    /// Foreign accounts left out because no exchange rate was available.
    pub unconverted: Vec<String>,
}

/// Balance of account `a` up to and including `?1`, in the account's own currency: a posting's
/// original amount counts only when it is in that currency (a EUR card payment on a PLN account
/// moves the PLN amount).
const BALANCE_SQL: &str = "a.opening_balance
    + COALESCE((SELECT SUM(CASE WHEN c.kind = 'income' THEN 1 ELSE -1 END
                           * CASE WHEN a.currency != '' AND t.orig_currency = a.currency
                                  THEN t.orig_amount ELSE t.amount END)
                FROM transactions t JOIN categories c ON c.id = t.category_id
                WHERE COALESCE(t.account_id, 1) = a.id AND t.date <= ?1), 0)
    + COALESCE((SELECT SUM(COALESCE(to_amount, amount)) FROM transfers WHERE to_account = a.id AND date <= ?1), 0)
    - COALESCE((SELECT SUM(amount) FROM transfers WHERE from_account = a.id AND date <= ?1), 0)";

fn date_at(r: &Row, i: usize) -> rusqlite::Result<Date> {
    let s: String = r.get(i)?;
    crate::dates::parse(&s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            i,
            rusqlite::types::Type::Text,
            e.to_string().into(),
        )
    })
}

/// All accounts with their balances as of `as_of`: open ones first, then by name.
pub fn list(conn: &Connection, as_of: Date) -> Result<Vec<Account>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT a.id, a.name, a.kind, a.opening_balance, a.owner_id, a.closed, {BALANCE_SQL}, a.currency
         FROM accounts a ORDER BY a.closed, a.name COLLATE NOCASE"
    ))?;
    let rows = stmt.query_map([crate::dates::fmt(as_of)], |r| {
        Ok(Account {
            id: r.get(0)?,
            name: r.get(1)?,
            kind: r.get(2)?,
            opening_balance: r.get(3)?,
            owner_id: r.get(4)?,
            closed: r.get(5)?,
            balance: r.get(6)?,
            currency: r.get(7)?,
            base_balance: None,
        })
    })?;
    let mut accounts: Vec<Account> = rows.collect::<rusqlite::Result<_>>()?;
    for a in &mut accounts {
        a.base_balance = if crate::currency::is_base(conn, &a.currency)? {
            Some(a.balance)
        } else {
            // Offline with no cached rate: unknown rather than wrong.
            crate::currency::to_base(conn, a.balance, &a.currency, as_of).ok()
        };
    }
    Ok(accounts)
}

/// Sets a foreign currency for an account (`""` = the app's currency). Postings already on the
/// account keep the amounts they were converted at.
pub fn set_currency(conn: &Connection, id: i64, code: &str) -> Result<()> {
    let code = code.trim().to_ascii_uppercase();
    ensure!(
        code.is_empty() || (code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic())),
        trf("'{0}' is not a currency code.", &[&code])
    );
    let code = if crate::currency::is_base(conn, &code)? {
        String::new()
    } else {
        code
    };
    let changed = conn.execute(
        "UPDATE accounts SET currency = ?1 WHERE id = ?2",
        params![code, id],
    )?;
    ensure!(changed == 1, tr("This account no longer exists."));
    Ok(())
}

pub fn balance(conn: &Connection, id: i64, as_of: Date) -> Result<i64> {
    conn.query_row(
        &format!("SELECT {BALANCE_SQL} FROM accounts a WHERE a.id = ?2"),
        params![crate::dates::fmt(as_of), id],
        |r| r.get(0),
    )
    .optional()?
    .context(tr("This account no longer exists."))
}

fn validate(conn: &Connection, id: i64, name: &str, kind: &str) -> Result<()> {
    ensure!(!name.trim().is_empty(), tr("Name is required."));
    ensure!(KINDS.contains(&kind), tr("Unknown account type."));
    let taken: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE name = ?1 AND id != ?2)",
        params![name.trim(), id],
        |r| r.get(0),
    )?;
    ensure!(!taken, tr("An account with this name already exists."));
    Ok(())
}

pub fn add(
    conn: &Connection,
    name: &str,
    kind: &str,
    opening_balance: i64,
    owner_id: Option<i64>,
) -> Result<i64> {
    validate(conn, 0, name, kind)?;
    conn.execute(
        "INSERT INTO accounts (name, kind, opening_balance, owner_id) VALUES (?1, ?2, ?3, ?4)",
        params![name.trim(), kind, opening_balance, owner_id],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn update(
    conn: &Connection,
    id: i64,
    name: &str,
    kind: &str,
    opening_balance: i64,
    owner_id: Option<i64>,
) -> Result<()> {
    validate(conn, id, name, kind)?;
    let changed = conn.execute(
        "UPDATE accounts SET name = ?1, kind = ?2, opening_balance = ?3, owner_id = ?4 WHERE id = ?5",
        params![name.trim(), kind, opening_balance, owner_id, id],
    )?;
    ensure!(changed == 1, tr("This account no longer exists."));
    Ok(())
}

/// A closed account keeps its history but is left out of forecasts and pickers.
pub fn set_closed(conn: &Connection, id: i64, closed: bool) -> Result<()> {
    let changed = conn.execute(
        "UPDATE accounts SET closed = ?1 WHERE id = ?2",
        params![closed, id],
    )?;
    ensure!(changed == 1, tr("This account no longer exists."));
    Ok(())
}

/// Deletes an unused account. Refuses while postings, transfers or bills use it, and for the main
/// account, which new postings default to (so there is always at least one account).
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    ensure!(
        id != crate::db::DEFAULT_ACCOUNT,
        tr("The main account can't be deleted. Rename or close it instead.")
    );
    let (postings, transfers, bills): (i64, i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM transactions WHERE account_id = ?1),
                (SELECT COUNT(*) FROM transfers WHERE from_account = ?1 OR to_account = ?1),
                (SELECT COUNT(*) FROM recurring WHERE account_id = ?1)",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        postings + transfers + bills == 0,
        trf(
            "This account is used by {0} postings, {1} transfers and {2} bills. Move or delete them first, or close the account instead.",
            &[&postings, &transfers, &bills]
        )
    );
    conn.execute("DELETE FROM accounts WHERE id = ?", [id])?;
    Ok(())
}

/// Moves `amount` from one account to another. Not income or spending: budgets and reports ignore it.
pub fn add_transfer(
    conn: &Connection,
    date: Date,
    from: i64,
    to: i64,
    amount: i64,
    note: &str,
) -> Result<i64> {
    ensure!(from != to, tr("Pick two different accounts."));
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    conn.execute(
        "INSERT INTO transfers (date, from_account, to_account, amount, note) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![crate::dates::fmt(date), from, to, amount, note.trim()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Transfers in `[from_date, to_date]`, newest first.
pub fn list_transfers(conn: &Connection, from_date: Date, to_date: Date) -> Result<Vec<Transfer>> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.date, t.from_account, f.name, t.to_account, o.name, t.amount, t.note, t.import_id
         FROM transfers t JOIN accounts f ON f.id = t.from_account JOIN accounts o ON o.id = t.to_account
         WHERE t.date BETWEEN ?1 AND ?2 ORDER BY t.date DESC, t.id DESC",
    )?;
    let rows = stmt.query_map(
        params![crate::dates::fmt(from_date), crate::dates::fmt(to_date)],
        |r| {
            Ok(Transfer {
                id: r.get(0)?,
                date: date_at(r, 1)?,
                from_account: r.get(2)?,
                from_name: r.get(3)?,
                to_account: r.get(4)?,
                to_name: r.get(5)?,
                amount: r.get(6)?,
                note: r.get(7)?,
                import_id: r.get(8)?,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_transfer(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM transfers WHERE id = ?", [id])?;
    Ok(())
}

/// Turns a posting (typically imported, e.g. "card repayment") into a transfer with
/// `other_account_id`: an expense becomes money out to the other account, income money in from it.
/// The import id moves to the transfer and the posting is deleted, in one transaction.
/// Returns the transfer id.
pub fn posting_to_transfer(
    conn: &Connection,
    transaction_id: i64,
    other_account_id: i64,
) -> Result<i64> {
    let tx = conn.unchecked_transaction()?;
    let (date, amount, account, income, note, payee, import_id, attachments): (
        String,
        i64,
        i64,
        bool,
        String,
        String,
        Option<String>,
        i64,
    ) = tx
        .query_row(
            "SELECT t.date, t.amount, COALESCE(t.account_id, 1), c.kind = 'income', t.note, t.payee,
                    t.import_id, (SELECT COUNT(*) FROM attachments WHERE transaction_id = t.id)
             FROM transactions t JOIN categories c ON c.id = t.category_id WHERE t.id = ?",
            [transaction_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?
        .context(tr("This posting no longer exists."))?;
    ensure!(
        account != other_account_id,
        tr("Pick two different accounts.")
    );
    // Deleting the posting would drop its attachment rows and orphan the stored files.
    ensure!(
        attachments == 0,
        tr("Remove this posting's attachments first.")
    );
    let (from, to) = if income {
        (other_account_id, account)
    } else {
        (account, other_account_id)
    };
    let note = if note.is_empty() { payee } else { note };
    tx.execute(
        "INSERT INTO transfers (date, from_account, to_account, amount, note, import_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![date, from, to, amount, note, import_id],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute("DELETE FROM transactions WHERE id = ?", [transaction_id])?;
    tx.commit()?;
    Ok(id)
}

/// Assets, liabilities and their split by account kind and owner, as of `as_of`. Goals are not
/// included: they earmark money already in these accounts.
pub fn net_worth(conn: &Connection, as_of: Date) -> Result<NetWorth> {
    let mut nw = NetWorth::default();
    let mut accounts = list(conn, as_of)?;
    for a in &mut accounts {
        match a.base_balance {
            Some(b) => a.balance = b,
            None => {
                nw.unconverted.push(a.name.clone());
                a.balance = 0;
            }
        }
    }
    for a in &accounts {
        if a.balance >= 0 {
            nw.assets += a.balance;
        } else {
            nw.liabilities -= a.balance;
        }
        match nw.by_owner.iter_mut().find(|(o, _)| *o == a.owner_id) {
            Some((_, sum)) => *sum += a.balance,
            None => nw.by_owner.push((a.owner_id, a.balance)),
        }
    }
    nw.total = nw.assets - nw.liabilities;
    nw.by_owner.sort_by_key(|(o, _)| *o);
    nw.by_kind = KINDS
        .iter()
        .filter(|k| accounts.iter().any(|a| a.kind == **k))
        .map(|k| {
            let sum = accounts
                .iter()
                .filter(|a| a.kind == *k)
                .map(|a| a.balance)
                .sum();
            (k.to_string(), sum)
        })
        .collect();
    Ok(nw)
}

/// Net worth at the end of each of the last `months` months, oldest first. The current month is
/// valued at `today`, so future-dated postings are not counted yet.
pub fn net_worth_history(conn: &Connection, months: u32, today: Date) -> Result<Vec<(Date, i64)>> {
    (0..months as i32)
        .rev()
        .map(|back| {
            let (_, end) = crate::dates::month_bounds(crate::dates::add_months(today, -back));
            let end = end.min(today);
            Ok((end, net_worth(conn, end)?.total))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;
    use crate::db::DEFAULT_ACCOUNT as MAIN;
    use crate::ledger::{add_posting, Posting};

    fn cat(conn: &Connection, name: &str) -> i64 {
        crate::db::categories(conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == name)
            .unwrap()
            .id
    }

    #[test]
    fn foreign_account_balance_and_net_worth() {
        let conn = crate::db::open_in_memory().unwrap();
        let eur = add(&conn, "Euro account", "checking", 100_00, None).unwrap();
        set_currency(&conn, eur, "eur").unwrap();
        // 10.00 EUR spent, stored as 42.50 PLN with the original amount kept.
        let mut p = Posting::new(ymd(2026, 12, 18), 42_50, cat(&conn, "Food & groceries"), "");
        p.account_id = eur;
        p.orig = Some((10_00, "EUR".into()));
        add_posting(&conn, &p).unwrap();
        crate::currency::store(&conn, "EUR", &[(ymd(2026, 12, 18), 4_250_000)]).unwrap();
        let a = list(&conn, ymd(2026, 12, 18))
            .unwrap()
            .into_iter()
            .find(|a| a.id == eur)
            .unwrap();
        assert_eq!(
            (a.balance, a.currency.as_str(), a.base_balance),
            (90_00, "EUR", Some(382_50))
        );
        assert_eq!(net_worth(&conn, ymd(2026, 12, 18)).unwrap().total, 382_50);
        set_currency(&conn, eur, "PLN").unwrap();
        assert!(list(&conn, ymd(2026, 12, 18))
            .unwrap()
            .iter()
            .all(|a| a.currency.is_empty()));
        assert!(set_currency(&conn, eur, "EURO").is_err());
    }

    #[test]
    fn balances_with_transfers() {
        let conn = crate::db::open_in_memory().unwrap();
        let savings = add(&conn, "Savings", "savings", 1000_00, None).unwrap();
        crate::ledger::add(&conn, ymd(2026, 1, 1), 5000_00, cat(&conn, "Salary"), "").unwrap();
        crate::ledger::add(
            &conn,
            ymd(2026, 1, 2),
            300_00,
            cat(&conn, "Food & groceries"),
            "",
        )
        .unwrap();
        add_transfer(
            &conn,
            ymd(2026, 1, 3),
            MAIN,
            savings,
            1500_00,
            "monthly saving",
        )
        .unwrap();
        let t = add_transfer(&conn, ymd(2026, 2, 1), savings, MAIN, 100_00, "").unwrap();

        assert_eq!(balance(&conn, MAIN, ymd(2026, 1, 31)).unwrap(), 3200_00);
        assert_eq!(balance(&conn, savings, ymd(2026, 1, 31)).unwrap(), 2500_00);
        assert_eq!(balance(&conn, savings, ymd(2026, 2, 1)).unwrap(), 2400_00);
        assert_eq!(
            balance(&conn, MAIN, ymd(2026, 1, 2)).unwrap(),
            4700_00,
            "date cut-off"
        );
        let accounts = list(&conn, ymd(2026, 2, 1)).unwrap();
        assert_eq!(accounts.iter().map(|a| a.balance).sum::<i64>(), 5700_00);
        let transfers = list_transfers(&conn, ymd(2026, 1, 1), ymd(2026, 12, 31)).unwrap();
        assert_eq!(transfers.len(), 2);
        assert_eq!(
            (
                transfers[1].from_name.as_str(),
                transfers[1].to_name.as_str()
            ),
            ("Main account", "Savings")
        );
        assert!(add_transfer(&conn, ymd(2026, 1, 3), MAIN, MAIN, 1, "").is_err());
        assert!(add_transfer(&conn, ymd(2026, 1, 3), MAIN, savings, 0, "").is_err());

        // Delete is refused while used, and always for the main account.
        let err = delete(&conn, savings).unwrap_err().to_string();
        assert!(err.contains("0 postings, 2 transfers"), "{err}");
        assert!(delete(&conn, MAIN).is_err());
        delete_transfer(&conn, t).unwrap();
        delete_transfer(&conn, transfers[1].id).unwrap();
        delete(&conn, savings).unwrap();
        assert_eq!(list(&conn, ymd(2026, 2, 1)).unwrap().len(), 1);
        assert!(
            add(&conn, "Main account", "cash", 0, None).is_err(),
            "unique name"
        );
        assert!(add(&conn, "X", "gold", 0, None).is_err(), "known kind");
    }

    #[test]
    fn credit_card_is_a_liability() {
        let conn = crate::db::open_in_memory().unwrap();
        let card = add(&conn, "Visa", "credit", 0, None).unwrap();
        crate::ledger::add(&conn, ymd(2026, 1, 1), 2000_00, cat(&conn, "Salary"), "").unwrap();
        let p = Posting {
            account_id: card,
            ..Posting::new(ymd(2026, 1, 10), 800_00, cat(&conn, "Clothing"), "")
        };
        add_posting(&conn, &p).unwrap();
        add_transfer(&conn, ymd(2026, 2, 5), MAIN, card, 300_00, "repayment").unwrap();

        let nw = net_worth(&conn, ymd(2026, 1, 31)).unwrap();
        assert_eq!(
            (nw.assets, nw.liabilities, nw.total),
            (2000_00, 800_00, 1200_00)
        );
        assert_eq!(
            nw.by_kind,
            vec![
                ("checking".to_string(), 2000_00),
                ("credit".to_string(), -800_00)
            ]
        );
        assert_eq!(nw.by_owner, vec![(None, 1200_00)]);
        let nw = net_worth(&conn, ymd(2026, 2, 28)).unwrap();
        assert_eq!(
            (nw.assets, nw.liabilities, nw.total),
            (1700_00, 500_00, 1200_00)
        );

        let history = net_worth_history(&conn, 3, ymd(2026, 2, 15)).unwrap();
        assert_eq!(
            history,
            vec![
                (ymd(2025, 12, 31), 0),
                (ymd(2026, 1, 31), 1200_00),
                (ymd(2026, 2, 15), 1200_00)
            ]
        );
    }

    #[test]
    fn posting_to_transfer_keeps_the_import_id() {
        let conn = crate::db::open_in_memory().unwrap();
        let card = add(&conn, "Visa", "credit", -500_00, None).unwrap();
        let p = Posting {
            import_id: Some("BANK-42".into()),
            payee: "VISA REPAYMENT".into(),
            ..Posting::new(ymd(2026, 3, 1), 500_00, cat(&conn, "Other expenses"), "")
        };
        let posting = add_posting(&conn, &p).unwrap().unwrap();
        assert!(
            posting_to_transfer(&conn, posting, MAIN).is_err(),
            "same account"
        );
        let id = posting_to_transfer(&conn, posting, card).unwrap();

        let t = list_transfers(&conn, ymd(2026, 3, 1), ymd(2026, 3, 1)).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(
            (t[0].id, t[0].from_account, t[0].to_account, t[0].amount),
            (id, MAIN, card, 500_00)
        );
        assert_eq!(t[0].import_id.as_deref(), Some("BANK-42"));
        assert_eq!(t[0].note, "VISA REPAYMENT");
        assert_eq!(
            crate::ledger::totals(&conn, ymd(2026, 1, 1), ymd(2026, 12, 31)).unwrap(),
            (0, 0)
        );
        assert_eq!(balance(&conn, card, ymd(2026, 3, 1)).unwrap(), 0);
        assert!(
            posting_to_transfer(&conn, posting, card).is_err(),
            "posting is gone"
        );

        // Income becomes money in from the other account.
        let p = Posting::new(ymd(2026, 3, 2), 50_00, cat(&conn, "Other income"), "refund");
        let posting = add_posting(&conn, &p).unwrap().unwrap();
        posting_to_transfer(&conn, posting, card).unwrap();
        let t = list_transfers(&conn, ymd(2026, 3, 2), ymd(2026, 3, 2)).unwrap();
        assert_eq!((t[0].from_account, t[0].to_account), (card, MAIN));
    }
}
