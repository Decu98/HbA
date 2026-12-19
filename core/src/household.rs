//! Household (extends Budget/Ledger): members, who paid, shared expenses, splits, who owes whom and settling up.
//!
//! A posting is shared when `transactions.shared = 1`. Its payer is `paid_by`, else the owner of
//! its account, else the first member. It was for the members in its `splits` rows, else for every
//! member weighted by their default `share`. Private postings (`shared = 0`) never enter balances.

use crate::dates::Date;
use crate::err::{ensure, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub id: i64,
    pub name: String,
    /// Default weight when a shared posting is split (1/1 = 50/50, 6/4 = 60/40 by income).
    pub share: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settlement {
    pub id: i64,
    pub date: String,
    pub from: i64,
    pub to: i64,
    pub amount: i64,
    pub note: String,
}

/// One member's spending in a month.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberSpend {
    pub member_id: i64,
    /// Their split share of shared expenses.
    pub shared_share: i64,
    /// Private expenses they paid (`paid_by`) or made on an account they own.
    pub private: i64,
    pub total: i64,
}

/// The payer of a posting `t` joined with its account `a`.
const PAYER_SQL: &str = "COALESCE(t.paid_by, a.owner_id, (SELECT MIN(id) FROM members))";

pub fn list(conn: &Connection) -> Result<Vec<Member>> {
    let mut stmt = conn.prepare("SELECT id, name, share FROM members ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(Member {
            id: r.get(0)?,
            name: r.get(1)?,
            share: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn valid_member(name: &str, share: i64) -> Result<&str> {
    let name = name.trim();
    ensure!(!name.is_empty(), tr("Name is required."));
    ensure!(share >= 0, tr("A share cannot be negative."));
    Ok(name)
}

pub fn add(conn: &Connection, name: &str, share: i64) -> Result<i64> {
    let name = valid_member(name, share)?;
    conn.execute(
        "INSERT INTO members (name, share) VALUES (?1, ?2)",
        params![name, share],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn update(conn: &Connection, id: i64, name: &str, share: i64) -> Result<()> {
    let name = valid_member(name, share)?;
    let changed = conn.execute(
        "UPDATE members SET name = ?1, share = ?2 WHERE id = ?3",
        params![name, share, id],
    )?;
    ensure!(changed == 1, tr("This member no longer exists."));
    Ok(())
}

/// Deletes a member and always succeeds. Returns how many records referred to them, so the UI can
/// warn that balances changed: postings they paid fall back to the account owner / first member
/// (FK SET NULL), their accounts become shared, and their split rows and settlements are deleted
/// (FK CASCADE). Allowing it keeps a mistyped member removable; refusing would need settling first.
pub fn delete(conn: &Connection, id: i64) -> Result<i64> {
    let referenced: i64 = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM transactions WHERE paid_by = ?1)
              + (SELECT COUNT(*) FROM accounts WHERE owner_id = ?1)
              + (SELECT COUNT(*) FROM splits WHERE member_id = ?1)
              + (SELECT COUNT(*) FROM settlements WHERE from_member = ?1 OR to_member = ?1)",
        [id],
        |r| r.get(0),
    )?;
    conn.execute("DELETE FROM members WHERE id = ?", [id])?;
    Ok(referenced)
}

/// Splits `amount` by `weights` (member id, weight) exactly: the parts sum to `amount`, in input
/// order. Leftover minor units go one each to the largest weight first, then the lowest member id.
/// All-zero weights split equally; no weights give nothing.
pub fn split_amount(amount: i64, weights: &[(i64, i64)]) -> Vec<(i64, i64)> {
    if amount < 0 {
        return split_amount(-amount, weights)
            .into_iter()
            .map(|(m, a)| (m, -a))
            .collect();
    }
    let all_zero = weights.iter().all(|&(_, w)| w <= 0);
    let weight = |w: i64| i128::from(if all_zero { 1 } else { w.max(0) });
    let total: i128 = weights.iter().map(|&(_, w)| weight(w)).sum();
    if total == 0 {
        return Vec::new();
    }
    let mut parts: Vec<(i64, i64)> = weights
        .iter()
        .map(|&(m, w)| (m, (i128::from(amount) * weight(w) / total) as i64))
        .collect();
    let mut left = amount - parts.iter().map(|p| p.1).sum::<i64>();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by_key(|&i| (-weight(weights[i].1), weights[i].0));
    // Each part lost less than one unit, so `left` < the number of non-zero weights.
    for &i in order.iter().cycle() {
        if left == 0 {
            break;
        }
        parts[i].1 += 1;
        left -= 1;
    }
    parts
}

/// Who posting `transaction_id` was for: `weights` (member id, weight); empty = back to the
/// members' default shares.
pub fn set_split(conn: &Connection, transaction_id: i64, weights: &[(i64, i64)]) -> Result<()> {
    ensure!(
        weights.iter().all(|&(_, w)| w >= 0),
        tr("A share cannot be negative.")
    );
    ensure!(
        weights.is_empty() || weights.iter().any(|&(_, w)| w > 0),
        tr("At least one person needs a share.")
    );
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM splits WHERE transaction_id = ?",
        [transaction_id],
    )?;
    for &(member, weight) in weights {
        tx.execute(
            "INSERT INTO splits (transaction_id, member_id, weight) VALUES (?1, ?2, ?3)",
            params![transaction_id, member, weight],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Explicit splits of every posting that has some.
fn all_splits(conn: &Connection) -> Result<HashMap<i64, Vec<(i64, i64)>>> {
    let mut map: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
    let mut stmt =
        conn.prepare("SELECT transaction_id, member_id, weight FROM splits ORDER BY member_id")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        map.entry(r.get(0)?)
            .or_default()
            .push((r.get(1)?, r.get(2)?));
    }
    Ok(map)
}

fn default_weights(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    Ok(list(conn)?.into_iter().map(|m| (m.id, m.share)).collect())
}

/// Posting `transaction_id`'s amount split by member: (member id, amount).
pub fn split_of(conn: &Connection, transaction_id: i64) -> Result<Vec<(i64, i64)>> {
    let amount: i64 = conn.query_row(
        "SELECT amount FROM transactions WHERE id = ?",
        [transaction_id],
        |r| r.get(0),
    )?;
    let weights = match all_splits(conn)?.remove(&transaction_id) {
        Some(w) => w,
        None => default_weights(conn)?,
    };
    Ok(split_amount(amount, &weights))
}

/// (payer, amount, income, split by member).
type SharedPosting = (Option<i64>, i64, bool, Vec<(i64, i64)>);

/// Every shared posting in `[from, to]`.
fn shared_postings(conn: &Connection, from: &str, to: &str) -> Result<Vec<SharedPosting>> {
    let splits = all_splits(conn)?;
    let defaults = default_weights(conn)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT t.id, {PAYER_SQL}, t.amount, c.kind = 'income'
         FROM transactions t JOIN categories c ON c.id = t.category_id
              LEFT JOIN accounts a ON a.id = t.account_id
         WHERE t.shared = 1 AND t.date BETWEEN ?1 AND ?2"
    ))?;
    let mut rows = stmt.query([from, to])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let (id, payer, amount, income): (i64, Option<i64>, i64, bool) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let split = split_amount(amount, splits.get(&id).unwrap_or(&defaults));
        out.push((payer, amount, income, split));
    }
    Ok(out)
}

/// Every member's net position, by member id: what they paid for others − what others paid for
/// them + settlements paid − settlements received. Positive = others owe them. Sums to 0.
/// Shared income (a joint refund) works in reverse: whoever received it owes the others their part.
pub fn balances(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut net: Vec<(i64, i64)> = list(conn)?.into_iter().map(|m| (m.id, 0)).collect();
    let mut add = |member: i64, amount: i64| {
        if let Some(n) = net.iter_mut().find(|n| n.0 == member) {
            n.1 += amount;
        }
    };
    for (payer, amount, income, split) in shared_postings(conn, "0000-00-00", "9999-99-99")? {
        let sign = if income { -1 } else { 1 };
        if let Some(payer) = payer {
            add(payer, sign * amount);
        }
        for (member, part) in split {
            add(member, -sign * part);
        }
    }
    for s in list_settlements(conn)? {
        add(s.from, s.amount);
        add(s.to, -s.amount);
    }
    Ok(net)
}

/// The fewest payments that settle `balances` (from `balances`): (from, to, amount). Greedy: the
/// largest debtor pays the largest creditor, ties by member id.
pub fn settle_up_plan(balances: &[(i64, i64)]) -> Vec<(i64, i64, i64)> {
    let mut b: Vec<(i64, i64)> = balances.to_vec();
    let mut plan = Vec::new();
    loop {
        let debtor = b.iter().filter(|x| x.1 < 0).min_by_key(|x| (x.1, x.0));
        let creditor = b.iter().filter(|x| x.1 > 0).min_by_key(|x| (-x.1, x.0));
        let (Some(&(d, owe)), Some(&(c, due))) = (debtor, creditor) else {
            return plan;
        };
        let amount = (-owe).min(due);
        plan.push((d, c, amount));
        for x in b.iter_mut() {
            if x.0 == d {
                x.1 += amount;
            } else if x.0 == c {
                x.1 -= amount;
            }
        }
    }
}

/// Records that `from` paid `to` back.
pub fn add_settlement(
    conn: &Connection,
    date: Date,
    from: i64,
    to: i64,
    amount: i64,
    note: &str,
) -> Result<i64> {
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    ensure!(from != to, tr("Choose two different people."));
    conn.execute(
        "INSERT INTO settlements (date, from_member, to_member, amount, note)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![crate::dates::fmt(date), from, to, amount, note.trim()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Newest first.
pub fn list_settlements(conn: &Connection) -> Result<Vec<Settlement>> {
    let mut stmt = conn.prepare(
        "SELECT id, date, from_member, to_member, amount, note FROM settlements
         ORDER BY date DESC, id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Settlement {
            id: r.get(0)?,
            date: r.get(1)?,
            from: r.get(2)?,
            to: r.get(3)?,
            amount: r.get(4)?,
            note: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_settlement(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM settlements WHERE id = ?", [id])?;
    Ok(())
}

/// Each member's expenses in `month`'s month: their split share of shared expenses plus private
/// expenses they paid (`paid_by`, else the account owner). Private postings with neither are
/// household money and belong to nobody.
pub fn spending_by_member(conn: &Connection, month: Date) -> Result<Vec<MemberSpend>> {
    let (from, to) = crate::dates::month_bounds(month);
    let (from, to) = (crate::dates::fmt(from), crate::dates::fmt(to));
    let mut spend: Vec<MemberSpend> = list(conn)?
        .into_iter()
        .map(|m| MemberSpend {
            member_id: m.id,
            shared_share: 0,
            private: 0,
            total: 0,
        })
        .collect();
    for (_, _, income, split) in shared_postings(conn, &from, &to)? {
        for (member, part) in split.into_iter().filter(|_| !income) {
            if let Some(s) = spend.iter_mut().find(|s| s.member_id == member) {
                s.shared_share += part;
            }
        }
    }
    let mut stmt = conn.prepare(
        "SELECT COALESCE(t.paid_by, a.owner_id), SUM(t.amount)
         FROM transactions t JOIN categories c ON c.id = t.category_id
              LEFT JOIN accounts a ON a.id = t.account_id
         WHERE t.shared = 0 AND c.kind = 'expense' AND t.date BETWEEN ?1 AND ?2
         GROUP BY 1",
    )?;
    let mut rows = stmt.query([&from, &to])?;
    while let Some(r) = rows.next()? {
        let (member, amount): (Option<i64>, i64) = (r.get(0)?, r.get(1)?);
        if let Some(s) = spend.iter_mut().find(|s| Some(s.member_id) == member) {
            s.private += amount;
        }
    }
    for s in &mut spend {
        s.total = s.shared_share + s.private;
    }
    Ok(spend)
}

/// The whole monthly plan (every expense category's plan; plans are not per month) split by the
/// members' default shares: (member id, planned).
pub fn budget_by_member(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let planned: i64 = conn.query_row(
        "SELECT COALESCE(SUM(b.amount), 0) FROM budgets b
         JOIN categories c ON c.id = b.category_id WHERE c.kind = 'expense'",
        [],
        |r| r.get(0),
    )?;
    Ok(split_amount(planned, &default_weights(conn)?))
}

/// Account ids `member` may see: shared accounts (no owner) plus their own; None = every account.
pub fn visible_to(conn: &Connection, member: Option<i64>) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM accounts WHERE ?1 IS NULL OR owner_id IS NULL OR owner_id = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([member], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;
    use crate::ledger::{add_posting, Posting};

    fn category(conn: &Connection, name: &str) -> i64 {
        crate::db::categories(conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == name)
            .unwrap()
            .id
    }

    fn post(conn: &Connection, amount: i64, cat: &str, paid_by: Option<i64>, shared: bool) -> i64 {
        let mut p = Posting::new(ymd(2026, 3, 5), amount, category(conn, cat), "");
        p.paid_by = paid_by;
        p.shared = shared;
        add_posting(conn, &p).unwrap().unwrap()
    }

    fn sum(b: &[(i64, i64)]) -> i64 {
        b.iter().map(|x| x.1).sum()
    }

    #[test]
    fn split_100_by_3_gives_the_extra_grosz_to_the_lowest_id() {
        assert_eq!(
            split_amount(100_00, &[(3, 1), (1, 1), (2, 1)]),
            vec![(3, 33_33), (1, 33_34), (2, 33_33)]
        );
        // 0.02 over three: the two lowest ids get one grosz each
        assert_eq!(
            split_amount(2, &[(1, 1), (2, 1), (3, 1)]),
            vec![(1, 1), (2, 1), (3, 0)]
        );
    }

    #[test]
    fn split_remainder_goes_to_the_largest_weight_first() {
        // 1.00 at 1:2 = 33.33… / 66.66…; the extra grosz goes to weight 2
        assert_eq!(
            split_amount(1_00, &[(1, 1), (2, 2)]),
            vec![(1, 33), (2, 67)]
        );
        assert_eq!(
            split_amount(10_00, &[(1, 6), (2, 4)]),
            vec![(1, 6_00), (2, 4_00)]
        );
    }

    #[test]
    fn split_edge_cases() {
        assert_eq!(split_amount(100_00, &[(7, 3)]), vec![(7, 100_00)]);
        assert_eq!(split_amount(100_00, &[]), vec![]);
        // a zero weight gets nothing, even a remainder
        assert_eq!(
            split_amount(1, &[(1, 0), (2, 1), (3, 1)]),
            vec![(1, 0), (2, 1), (3, 0)]
        );
        // all zero: equal split rather than losing the money
        assert_eq!(split_amount(3, &[(1, 0), (2, 0)]), vec![(1, 2), (2, 1)]);
        assert_eq!(split_amount(0, &[(1, 1), (2, 1)]), vec![(1, 0), (2, 0)]);
        assert_eq!(
            split_amount(-100_00, &[(1, 1), (2, 1), (3, 1)])[0],
            (1, -33_34)
        );
        assert_eq!(
            split_amount(i64::MAX, &[(1, i64::MAX), (2, i64::MAX)]),
            vec![(1, i64::MAX / 2 + 1), (2, i64::MAX / 2)]
        );
        for amount in [1, 7, 99, 100_01, 123_456_789] {
            for w in [&[(1, 1), (2, 2), (3, 3)][..], &[(5, 7), (2, 7)], &[(1, 13)]] {
                assert_eq!(sum(&split_amount(amount, w)), amount);
            }
        }
    }

    #[test]
    fn members_crud_and_validation() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = add(&conn, " Ala ", 1).unwrap();
        assert!(add(&conn, "  ", 1).is_err());
        assert!(add(&conn, "Bob", -1).is_err());
        assert!(add(&conn, "Ala", 1).is_err(), "names are unique");
        update(&conn, a, "Ala K.", 6).unwrap();
        assert_eq!(
            list(&conn).unwrap(),
            vec![Member {
                id: a,
                name: "Ala K.".into(),
                share: 6
            }]
        );
        assert!(update(&conn, 999, "X", 1).is_err());
    }

    #[test]
    fn default_shares_vs_explicit_split() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = add(&conn, "Ala", 6).unwrap();
        let b = add(&conn, "Bob", 4).unwrap();
        let t = post(&conn, 100_00, "Food & groceries", Some(a), true);
        assert_eq!(split_of(&conn, t).unwrap(), vec![(a, 60_00), (b, 40_00)]);
        set_split(&conn, t, &[(b, 1)]).unwrap();
        assert_eq!(split_of(&conn, t).unwrap(), vec![(b, 100_00)]);
        assert_eq!(balances(&conn).unwrap(), vec![(a, 100_00), (b, -100_00)]);
        assert!(set_split(&conn, t, &[(a, 0)]).is_err());
        assert!(set_split(&conn, t, &[(a, -1)]).is_err());
        set_split(&conn, t, &[]).unwrap();
        assert_eq!(balances(&conn).unwrap(), vec![(a, 40_00), (b, -40_00)]);
    }

    #[test]
    fn balances_sum_to_zero_and_private_postings_are_excluded() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = add(&conn, "Ala", 1).unwrap();
        let b = add(&conn, "Bob", 1).unwrap();
        let c = add(&conn, "Cyd", 1).unwrap();
        post(&conn, 100_00, "Food & groceries", Some(a), true);
        post(&conn, 500_00, "Food & groceries", Some(b), false); // private
                                                                 // no payer, no account owner: the first member paid
        post(&conn, 30_00, "Food & groceries", None, true);
        // a joint refund received by Cyd: Cyd owes the others their part
        post(&conn, 9_00, "Salary", Some(c), true);
        let bal = balances(&conn).unwrap();
        assert_eq!(sum(&bal), 0);
        // Ala: +130 − 33.34 − 10 + 3 = 89.66; Bob: −33.33 − 10 + 3; Cyd: −33.33 − 10 − 9 + 3
        assert_eq!(bal, vec![(a, 89_66), (b, -40_33), (c, -49_33)]);

        add_settlement(&conn, ymd(2026, 3, 9), c, a, 49_33, "BLIK").unwrap();
        assert!(add_settlement(&conn, ymd(2026, 3, 9), a, a, 1, "").is_err());
        assert!(add_settlement(&conn, ymd(2026, 3, 9), a, b, 0, "").is_err());
        assert_eq!(
            balances(&conn).unwrap(),
            vec![(a, 40_33), (b, -40_33), (c, 0)]
        );
        let s = &list_settlements(&conn).unwrap()[0];
        assert_eq!(
            (s.from, s.to, s.amount, s.note.as_str()),
            (c, a, 49_33, "BLIK")
        );
        delete_settlement(&conn, s.id).unwrap();
        assert_eq!(balances(&conn).unwrap(), bal);
    }

    #[test]
    fn payer_falls_back_to_the_account_owner() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = add(&conn, "Ala", 1).unwrap();
        let b = add(&conn, "Bob", 1).unwrap();
        conn.execute(
            "INSERT INTO accounts (id, name, kind, owner_id) VALUES (2, 'Bob card', 'credit', ?)",
            [b],
        )
        .unwrap();
        let mut p = Posting::new(
            ymd(2026, 3, 5),
            10_00,
            category(&conn, "Food & groceries"),
            "",
        );
        p.account_id = 2;
        p.shared = true;
        add_posting(&conn, &p).unwrap();
        assert_eq!(balances(&conn).unwrap(), vec![(a, -5_00), (b, 5_00)]);
        assert_eq!(visible_to(&conn, Some(a)).unwrap(), vec![1]);
        assert_eq!(visible_to(&conn, Some(b)).unwrap(), vec![1, 2]);
        assert_eq!(visible_to(&conn, None).unwrap(), vec![1, 2]);
    }

    #[test]
    fn settle_up_plan_for_three() {
        let plan = settle_up_plan(&[(1, 90_00), (2, -30_00), (3, -60_00)]);
        assert_eq!(plan, vec![(3, 1, 60_00), (2, 1, 30_00)]);
        let plan = settle_up_plan(&[(1, -90_00), (2, 50_00), (3, 40_00)]);
        assert_eq!(plan, vec![(1, 2, 50_00), (1, 3, 40_00)]);
        assert!(settle_up_plan(&[(1, 0), (2, 0)]).is_empty());
        // applying the plan as settlements brings every balance to 0
        let conn = crate::db::open_in_memory().unwrap();
        let ids: Vec<i64> = ["A", "B", "C"]
            .iter()
            .map(|n| add(&conn, n, 1).unwrap())
            .collect();
        post(&conn, 100_00, "Food & groceries", Some(ids[0]), true);
        post(&conn, 20_00, "Food & groceries", Some(ids[1]), true);
        for (from, to, amount) in settle_up_plan(&balances(&conn).unwrap()) {
            add_settlement(&conn, ymd(2026, 3, 9), from, to, amount, "").unwrap();
        }
        assert!(balances(&conn).unwrap().iter().all(|b| b.1 == 0));
    }

    #[test]
    fn deleting_a_member_reports_references_and_keeps_balances_consistent() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = add(&conn, "Ala", 1).unwrap();
        let b = add(&conn, "Bob", 1).unwrap();
        let c = add(&conn, "Cyd", 1).unwrap();
        let t = post(&conn, 90_00, "Food & groceries", Some(c), true);
        set_split(&conn, t, &[(a, 1), (c, 1)]).unwrap();
        add_settlement(&conn, ymd(2026, 3, 9), a, c, 10_00, "").unwrap();
        // paid_by + split + settlement
        assert_eq!(delete(&conn, c).unwrap(), 3);
        // the payer falls back to Ala, the split to Ala only
        assert_eq!(split_of(&conn, t).unwrap(), vec![(a, 90_00)]);
        assert_eq!(balances(&conn).unwrap(), vec![(a, 0), (b, 0)]);
        assert_eq!(delete(&conn, 999).unwrap(), 0);
    }

    #[test]
    fn spending_and_budget_by_member() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = add(&conn, "Ala", 1).unwrap();
        let b = add(&conn, "Bob", 1).unwrap();
        post(&conn, 100_01, "Food & groceries", Some(a), true);
        post(&conn, 20_00, "Food & groceries", Some(b), false);
        post(&conn, 7_00, "Food & groceries", None, false); // household money: nobody's
        post(&conn, 50_00, "Salary", Some(a), true); // income is not spending
        let mut late = Posting::new(
            ymd(2026, 4, 1),
            1_00,
            category(&conn, "Food & groceries"),
            "",
        );
        late.paid_by = Some(b);
        add_posting(&conn, &late).unwrap(); // next month
        let spend = spending_by_member(&conn, ymd(2026, 3, 15)).unwrap();
        assert_eq!(
            spend,
            vec![
                MemberSpend {
                    member_id: a,
                    shared_share: 50_01,
                    private: 0,
                    total: 50_01
                },
                MemberSpend {
                    member_id: b,
                    shared_share: 50_00,
                    private: 20_00,
                    total: 70_00
                },
            ]
        );
        crate::budget::set_plan(&conn, category(&conn, "Food & groceries"), 301_00).unwrap();
        assert_eq!(
            budget_by_member(&conn).unwrap(),
            vec![(a, 150_50), (b, 150_50)]
        );
    }
}
