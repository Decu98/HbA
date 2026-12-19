//! Loans & mortgages: amortisation schedules with rate changes and overpayments.
//! Amounts are minor units, rates basis points (725 = 7.25%). Polish mortgages are mostly variable
//! (WIBOR → POLSTR), so rate resets are stored as dated changes; overpayments (nadpłata) either
//! shorten the term or lower the installment.

use crate::dates::{add_months, Date};
use crate::err::{ensure, Context, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Equal installments (raty równe).
    Annuity,
    /// Equal capital parts plus interest (raty malejące).
    Decreasing,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Annuity => "annuity",
            Kind::Decreasing => "decreasing",
        }
    }

    pub fn parse(s: &str) -> Kind {
        if s == "decreasing" {
            Kind::Decreasing
        } else {
            Kind::Annuity
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Keep the installment, end earlier.
    Shorten,
    /// Keep the end date, pay less each month.
    Lower,
}

impl Effect {
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Shorten => "shorten",
            Effect::Lower => "lower",
        }
    }

    pub fn parse(s: &str) -> Effect {
        if s == "lower" {
            Effect::Lower
        } else {
            Effect::Shorten
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Loan {
    pub id: i64,
    pub name: String,
    pub principal: i64,
    /// Initial annual rate.
    pub rate_bp: i64,
    pub start_date: Date,
    pub months: i64,
    pub kind: Kind,
}

/// The annual rate from `from_date` on (until the next change).
#[derive(Debug, Clone, PartialEq)]
pub struct RateChange {
    pub loan_id: i64,
    pub from_date: Date,
    pub rate_bp: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Overpayment {
    pub id: i64,
    pub loan_id: i64,
    pub date: Date,
    pub amount: i64,
    pub effect: Effect,
}

/// One month of the schedule. `installment` = `interest` + `capital`; `overpayment` is extra.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub n: i64,
    pub date: Date,
    pub installment: i64,
    pub interest: i64,
    pub capital: i64,
    pub overpayment: i64,
    /// Principal left after this month's installment and overpayment.
    pub remaining: i64,
    pub rate_bp: i64,
}

fn validate(name: &str, principal: i64, rate_bp: i64, months: i64) -> Result<()> {
    ensure!(!name.trim().is_empty(), tr("Name is required."));
    ensure!(principal > 0, tr("Amount must be greater than zero."));
    ensure!(
        (1..=600).contains(&months),
        tr("The term must be between 1 and 600 months.")
    );
    validate_rate(rate_bp)
}

fn validate_rate(rate_bp: i64) -> Result<()> {
    ensure!(
        (0..=10_000).contains(&rate_bp),
        tr("The interest rate must be between 0% and 100%.")
    );
    Ok(())
}

pub fn add(
    conn: &Connection,
    name: &str,
    principal: i64,
    rate_bp: i64,
    start_date: Date,
    months: i64,
    kind: Kind,
) -> Result<i64> {
    validate(name, principal, rate_bp, months)?;
    conn.execute(
        "INSERT INTO loans (name, principal, rate_bp, start_date, months, kind)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            name.trim(),
            principal,
            rate_bp,
            crate::dates::fmt(start_date),
            months,
            kind.as_str()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Saves every field but `id` of `loan`.
pub fn update(conn: &Connection, loan: &Loan) -> Result<()> {
    validate(&loan.name, loan.principal, loan.rate_bp, loan.months)?;
    let changed = conn.execute(
        "UPDATE loans SET name = ?1, principal = ?2, rate_bp = ?3, start_date = ?4, months = ?5,
                kind = ?6 WHERE id = ?7",
        params![
            loan.name.trim(),
            loan.principal,
            loan.rate_bp,
            crate::dates::fmt(loan.start_date),
            loan.months,
            loan.kind.as_str(),
            loan.id
        ],
    )?;
    ensure!(changed == 1, tr("This loan no longer exists."));
    Ok(())
}

/// Rate changes and overpayments go with it (ON DELETE CASCADE).
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM loans WHERE id = ?", [id])?;
    Ok(())
}

type LoanRow = (i64, String, i64, i64, String, i64, String);

fn to_loan((id, name, principal, rate_bp, start, months, kind): LoanRow) -> Result<Loan> {
    Ok(Loan {
        id,
        name,
        principal,
        rate_bp,
        start_date: crate::dates::parse(&start)?,
        months,
        kind: Kind::parse(&kind),
    })
}

const LOAN_COLUMNS: &str =
    "SELECT id, name, principal, rate_bp, start_date, months, kind FROM loans";

fn loan_row(r: &rusqlite::Row) -> rusqlite::Result<LoanRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    ))
}

pub fn list(conn: &Connection) -> Result<Vec<Loan>> {
    conn.prepare(&format!("{LOAN_COLUMNS} ORDER BY id"))?
        .query_map([], loan_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(to_loan)
        .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Loan> {
    let row = conn
        .query_row(&format!("{LOAN_COLUMNS} WHERE id = ?"), [id], loan_row)
        .context(tr("This loan no longer exists."))?;
    to_loan(row)
}

/// Sets the rate from `from_date` on; a second change on the same date replaces the first.
pub fn add_rate_change(
    conn: &Connection,
    loan_id: i64,
    from_date: Date,
    rate_bp: i64,
) -> Result<()> {
    validate_rate(rate_bp)?;
    conn.execute(
        "INSERT OR REPLACE INTO loan_rates (loan_id, from_date, rate_bp) VALUES (?1, ?2, ?3)",
        params![loan_id, crate::dates::fmt(from_date), rate_bp],
    )
    .context(tr("This loan no longer exists."))?;
    Ok(())
}

/// Oldest first.
pub fn rate_changes(conn: &Connection, loan_id: i64) -> Result<Vec<RateChange>> {
    conn.prepare("SELECT from_date, rate_bp FROM loan_rates WHERE loan_id = ? ORDER BY from_date")?
        .query_map([loan_id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(d, rate_bp)| {
            Ok(RateChange {
                loan_id,
                from_date: crate::dates::parse(&d)?,
                rate_bp,
            })
        })
        .collect()
}

pub fn delete_rate_change(conn: &Connection, loan_id: i64, from_date: Date) -> Result<()> {
    conn.execute(
        "DELETE FROM loan_rates WHERE loan_id = ?1 AND from_date = ?2",
        params![loan_id, crate::dates::fmt(from_date)],
    )?;
    Ok(())
}

pub fn add_overpayment(
    conn: &Connection,
    loan_id: i64,
    date: Date,
    amount: i64,
    effect: Effect,
) -> Result<i64> {
    ensure!(amount > 0, tr("Amount must be greater than zero."));
    conn.execute(
        "INSERT INTO loan_overpayments (loan_id, date, amount, effect) VALUES (?1, ?2, ?3, ?4)",
        params![loan_id, crate::dates::fmt(date), amount, effect.as_str()],
    )
    .context(tr("This loan no longer exists."))?;
    Ok(conn.last_insert_rowid())
}

/// Oldest first.
pub fn overpayments(conn: &Connection, loan_id: i64) -> Result<Vec<Overpayment>> {
    conn.prepare(
        "SELECT id, date, amount, effect FROM loan_overpayments WHERE loan_id = ?
         ORDER BY date, id",
    )?
    .query_map([loan_id], |r| {
        Ok((
            r.get(0)?,
            r.get::<_, String>(1)?,
            r.get(2)?,
            r.get::<_, String>(3)?,
        ))
    })?
    .collect::<rusqlite::Result<Vec<_>>>()?
    .into_iter()
    .map(|(id, d, amount, effect)| {
        Ok(Overpayment {
            id,
            loan_id,
            date: crate::dates::parse(&d)?,
            amount,
            effect: Effect::parse(&effect),
        })
    })
    .collect()
}

pub fn delete_overpayment(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM loan_overpayments WHERE id = ?", [id])?;
    Ok(())
}

/// One month's interest, remaining × rate / 12, rounded half-up to a minor unit.
fn monthly_interest(remaining: i64, rate_bp: i64) -> i64 {
    ((2 * i128::from(remaining) * i128::from(rate_bp) + 120_000) / 240_000) as i64
}

/// The equal installment that repays `principal` over `months` (rounded to a minor unit).
fn annuity(principal: i64, rate_bp: i64, months: i64) -> i64 {
    let months = months.max(1);
    if rate_bp == 0 {
        return (principal + months / 2) / months;
    }
    let i = rate_bp as f64 / 120_000.0;
    (principal as f64 * i / (1.0 - (1.0 + i).powi(-(months as i32)))).round() as i64
}

/// Months needed to repay `principal` at `installment` per month.
fn months_needed(principal: i64, rate_bp: i64, installment: i64) -> i64 {
    if rate_bp == 0 {
        return (principal + installment - 1) / installment;
    }
    let i = rate_bp as f64 / 120_000.0;
    let x = 1.0 - principal as f64 * i / installment as f64;
    if x <= 0.0 {
        return i64::MAX; // installment no longer covers interest; the caller keeps the old term
    }
    // The tolerance stops a rounded installment from adding a phantom month.
    (-x.ln() / (1.0 + i).ln() - 1e-6).ceil().max(1.0) as i64
}

fn month_index(d: Date) -> i64 {
    i64::from(d.year()) * 12 + i64::from(d.month())
}

/// The monthly schedule: installment n is due n months after `start_date`. Overpayments apply after
/// the installment of their calendar month (earlier ones after the first installment).
pub fn schedule(loan: &Loan, rates: &[RateChange], overpayments: &[Overpayment]) -> Vec<Line> {
    let mut rates: Vec<&RateChange> = rates.iter().collect();
    rates.sort_by_key(|r| r.from_date);
    let mut ops: Vec<&Overpayment> = overpayments.iter().collect();
    ops.sort_by_key(|o| (o.date, o.id));
    let mut ops = ops.into_iter().peekable();

    let mut remaining = loan.principal;
    let mut term_end = loan.months; // number of the last installment
    let mut rate_used = -1; // forces the first annuity computation
    let mut installment = 0;
    let mut capital_part = (loan.principal + loan.months / 2) / loan.months;
    let mut lines = Vec::new();
    for n in 1.. {
        let date = add_months(loan.start_date, n as i32);
        let rate_bp = rates
            .iter()
            .rev()
            .find(|r| r.from_date <= date)
            .map_or(loan.rate_bp, |r| r.rate_bp);
        let interest = monthly_interest(remaining, rate_bp);
        if loan.kind == Kind::Annuity && rate_bp != rate_used {
            installment = annuity(remaining, rate_bp, term_end - n + 1);
            rate_used = rate_bp;
        }
        let mut capital = match loan.kind {
            Kind::Annuity => (installment - interest).max(0),
            Kind::Decreasing => capital_part,
        };
        if n >= term_end || capital >= remaining {
            capital = remaining;
        }
        remaining -= capital;

        let mut overpayment = 0;
        while let Some(op) = ops.next_if(|o| month_index(o.date) <= month_index(date)) {
            let amount = op.amount.min(remaining);
            if amount == 0 {
                continue;
            }
            remaining -= amount;
            overpayment += amount;
            match (op.effect, loan.kind) {
                (Effect::Lower, Kind::Annuity) => rate_used = -1,
                (Effect::Lower, Kind::Decreasing) => {
                    let left = (term_end - n).max(1);
                    capital_part = (remaining + left / 2) / left;
                }
                (Effect::Shorten, Kind::Annuity) => {
                    let needed = months_needed(remaining, rate_bp, installment);
                    term_end = term_end.min(n.saturating_add(needed));
                }
                (Effect::Shorten, Kind::Decreasing) => {
                    let needed = (remaining + capital_part - 1) / capital_part.max(1);
                    term_end = term_end.min(n + needed);
                }
            }
        }

        lines.push(Line {
            n,
            date,
            installment: interest + capital,
            interest,
            capital,
            overpayment,
            remaining,
            rate_bp,
        });
        if remaining == 0 {
            break;
        }
    }
    lines
}

#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// None once everything is paid.
    pub next_date: Option<Date>,
    /// 0 once everything is paid.
    pub next_installment: i64,
    pub remaining_principal: i64,
    /// Installments and overpayments due on or before today.
    pub paid_so_far: i64,
    pub interest_total: i64,
    pub interest_remaining: i64,
    pub end_date: Date,
    pub months_left: i64,
}

/// Where the loan stands on `today`: installments dated on or before it count as paid.
pub fn summary(conn: &Connection, loan_id: i64, today: Date) -> Result<Summary> {
    let loan = get(conn, loan_id)?;
    let lines = schedule(
        &loan,
        &rate_changes(conn, loan_id)?,
        &overpayments(conn, loan_id)?,
    );
    let (paid, unpaid) = lines.split_at(lines.partition_point(|l| l.date <= today));
    let next = unpaid.first();
    Ok(Summary {
        next_date: next.map(|l| l.date),
        next_installment: next.map_or(0, |l| l.installment),
        remaining_principal: paid.last().map_or(loan.principal, |l| l.remaining),
        paid_so_far: paid.iter().map(|l| l.installment + l.overpayment).sum(),
        interest_total: lines.iter().map(|l| l.interest).sum(),
        interest_remaining: unpaid.iter().map(|l| l.interest).sum(),
        end_date: lines.last().map_or(loan.start_date, |l| l.date),
        months_left: unpaid.len() as i64,
    })
}

/// What one extra overpayment would do, without saving it:
/// (interest saved, months saved, installment after it; 0 if the loan is paid off by it).
pub fn overpayment_effect(
    loan: &Loan,
    rates: &[RateChange],
    overpays: &[Overpayment],
    extra_amount: i64,
    date: Date,
    effect: Effect,
) -> (i64, i64, i64) {
    let before = schedule(loan, rates, overpays);
    let mut with: Vec<Overpayment> = overpays.to_vec();
    with.push(Overpayment {
        id: i64::MAX, // after any saved overpayment on the same date
        loan_id: loan.id,
        date,
        amount: extra_amount,
        effect,
    });
    let after = schedule(loan, rates, &with);
    let interest = |lines: &[Line]| lines.iter().map(|l| l.interest).sum::<i64>();
    let new_installment = after
        .iter()
        .find(|l| month_index(l.date) > month_index(date))
        .map_or(0, |l| l.installment);
    (
        interest(&before) - interest(&after),
        before.len() as i64 - after.len() as i64,
        new_installment,
    )
}

/// Name and first installment, so the UI can offer a matching Bills (recurring) item.
pub fn as_recurring_hint(loan: &Loan) -> (String, i64) {
    let first = schedule(loan, &[], &[])
        .first()
        .map_or(0, |l| l.installment);
    (loan.name.clone(), first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    fn loan(principal: i64, rate_bp: i64, months: i64, kind: Kind) -> Loan {
        Loan {
            id: 1,
            name: "Mortgage".into(),
            principal,
            rate_bp,
            start_date: ymd(2025, 1, 15),
            months,
            kind,
        }
    }

    /// Each line adds up and the principal is repaid to the grosz.
    fn check(l: &Loan, lines: &[Line]) {
        let mut remaining = l.principal;
        for line in lines {
            assert_eq!(line.installment, line.interest + line.capital);
            remaining -= line.capital + line.overpayment;
            assert_eq!(line.remaining, remaining, "line {}", line.n);
            assert!(line.capital >= 0 && line.interest >= 0);
        }
        assert_eq!(remaining, 0);
    }

    #[test]
    fn annuity_known_value() {
        let l = loan(300_000_00, 700, 360, Kind::Annuity);
        let s = schedule(&l, &[], &[]);
        assert_eq!(s.len(), 360);
        assert_eq!(s[0].installment, 1_995_91);
        assert_eq!(s[0].interest, 1_750_00);
        assert_eq!(s[0].date, ymd(2025, 2, 15));
        assert!(s[1..359].iter().all(|x| x.installment == 1_995_91));
        // The last installment absorbs the rounding of 1995.9075 up to 1995.91.
        assert_eq!(s[359].installment, 1_992_36);
        check(&l, &s);
        assert_eq!(as_recurring_hint(&l), ("Mortgage".into(), 1_995_91));
    }

    #[test]
    fn decreasing_first_and_last() {
        let l = loan(120_000_00, 600, 120, Kind::Decreasing);
        let s = schedule(&l, &[], &[]);
        assert_eq!(s.len(), 120);
        assert_eq!(
            (s[0].capital, s[0].interest, s[0].installment),
            (1_000_00, 600_00, 1_600_00)
        );
        assert_eq!(
            (s[119].capital, s[119].interest, s[119].installment),
            (1_000_00, 5_00, 1_005_00)
        );
        check(&l, &s);
    }

    #[test]
    fn rate_change_recalculates() {
        let l = loan(300_000_00, 700, 360, Kind::Annuity);
        let rates = [RateChange {
            loan_id: 1,
            from_date: ymd(2026, 2, 1),
            rate_bp: 800,
        }];
        let s = schedule(&l, &rates, &[]);
        assert_eq!(s[11].rate_bp, 700);
        assert_eq!(s[12].rate_bp, 800); // 2026-02-15
        assert_eq!(s[11].installment, 1_995_91);
        assert_eq!(s[12].installment, annuity(s[11].remaining, 800, 348));
        assert!(s[12].installment > s[11].installment);
        assert_eq!(s.len(), 360);
        check(&l, &s);
    }

    #[test]
    fn shorten_saves_more_than_lower() {
        let l = loan(300_000_00, 700, 360, Kind::Annuity);
        let (saved_s, months_s, inst_s) =
            overpayment_effect(&l, &[], &[], 50_000_00, ymd(2027, 1, 20), Effect::Shorten);
        let (saved_l, months_l, inst_l) =
            overpayment_effect(&l, &[], &[], 50_000_00, ymd(2027, 1, 20), Effect::Lower);
        assert!(saved_s > saved_l && saved_l > 0, "{saved_s} vs {saved_l}");
        assert!(months_s > 0 && months_l == 0);
        assert_eq!(inst_s, 1_995_91);
        assert!(inst_l < 1_995_91);

        for effect in [Effect::Shorten, Effect::Lower] {
            let op = [Overpayment {
                id: 1,
                loan_id: 1,
                date: ymd(2027, 1, 20),
                amount: 50_000_00,
                effect,
            }];
            let s = schedule(&l, &[], &op);
            assert_eq!(s[23].overpayment, 50_000_00); // the 2027-01-15 line
            check(&l, &s);
        }

        // Decreasing too.
        let d = loan(120_000_00, 600, 120, Kind::Decreasing);
        let (s, ms, _) =
            overpayment_effect(&d, &[], &[], 20_000_00, ymd(2026, 1, 1), Effect::Shorten);
        let (lo, ml, inst) =
            overpayment_effect(&d, &[], &[], 20_000_00, ymd(2026, 1, 1), Effect::Lower);
        assert!(s > lo && ms == 20 && ml == 0 && inst < 1_600_00);
    }

    #[test]
    fn overpaying_everything_ends_the_loan() {
        let l = loan(10_000_00, 500, 24, Kind::Annuity);
        let op = [Overpayment {
            id: 1,
            loan_id: 1,
            date: ymd(2025, 3, 1),
            amount: 1_000_000_00,
            effect: Effect::Lower,
        }];
        let s = schedule(&l, &[], &op);
        assert_eq!(s.len(), 2);
        check(&l, &s);
    }

    #[test]
    fn zero_percent() {
        let l = loan(1_000_00, 0, 3, Kind::Annuity);
        let s = schedule(&l, &[], &[]);
        assert_eq!(
            s.iter().map(|x| x.installment).collect::<Vec<_>>(),
            [333_33, 333_33, 333_34]
        );
        assert!(s.iter().all(|x| x.interest == 0));
        check(&l, &s);
        let d = loan(1_000_00, 0, 3, Kind::Decreasing);
        check(&d, &schedule(&d, &[], &[]));
        let (saved, months, _) =
            overpayment_effect(&l, &[], &[], 400_00, ymd(2025, 2, 1), Effect::Shorten);
        assert_eq!((saved, months), (0, 1));
    }

    #[test]
    fn crud_and_summary() {
        let conn = crate::db::open_in_memory().unwrap();
        assert!(add(&conn, "X", 0, 700, ymd(2025, 1, 15), 360, Kind::Annuity).is_err());
        assert!(add(&conn, "X", 1, 700, ymd(2025, 1, 15), 601, Kind::Annuity).is_err());
        assert!(add(&conn, "X", 1, 10_001, ymd(2025, 1, 15), 12, Kind::Annuity).is_err());
        let id = add(
            &conn,
            " Home ",
            300_000_00,
            700,
            ymd(2025, 1, 15),
            360,
            Kind::Annuity,
        )
        .unwrap();
        let mut l = list(&conn).unwrap().remove(0);
        assert_eq!((l.id, l.name.as_str(), l.kind), (id, "Home", Kind::Annuity));

        let s = summary(&conn, id, ymd(2025, 4, 20)).unwrap();
        assert_eq!(s.next_date, Some(ymd(2025, 5, 15)));
        assert_eq!(s.next_installment, 1_995_91);
        assert_eq!(s.paid_so_far, 3 * 1_995_91);
        assert_eq!(s.months_left, 357);
        assert_eq!(s.end_date, ymd(2055, 1, 15));
        assert!(s.interest_remaining < s.interest_total);

        add_rate_change(&conn, id, ymd(2026, 2, 1), 800).unwrap();
        add_rate_change(&conn, id, ymd(2026, 2, 1), 650).unwrap(); // replaces
        assert!(add_rate_change(&conn, id, ymd(2026, 2, 1), -1).is_err());
        assert!(add_rate_change(&conn, 999, ymd(2026, 2, 1), 500).is_err());
        assert_eq!(rate_changes(&conn, id).unwrap()[0].rate_bp, 650);
        let op = add_overpayment(&conn, id, ymd(2027, 1, 20), 50_000_00, Effect::Shorten).unwrap();
        assert!(add_overpayment(&conn, id, ymd(2027, 1, 20), 0, Effect::Shorten).is_err());
        assert_eq!(overpayments(&conn, id).unwrap()[0].effect, Effect::Shorten);
        let s = summary(&conn, id, ymd(2028, 1, 1)).unwrap();
        assert!(s.end_date < ymd(2055, 1, 15));

        l.months = 240;
        l.kind = Kind::Decreasing;
        update(&conn, &l).unwrap();
        assert_eq!(get(&conn, id).unwrap().kind, Kind::Decreasing);
        delete_overpayment(&conn, op).unwrap();
        delete_rate_change(&conn, id, ymd(2026, 2, 1)).unwrap();
        assert!(
            overpayments(&conn, id).unwrap().is_empty()
                && rate_changes(&conn, id).unwrap().is_empty()
        );
        add_overpayment(&conn, id, ymd(2027, 1, 20), 1_00, Effect::Lower).unwrap();
        delete(&conn, id).unwrap();
        assert!(list(&conn).unwrap().is_empty());
        assert!(update(&conn, &l).is_err());
        assert!(summary(&conn, id, ymd(2028, 1, 1)).is_err());
    }
}
