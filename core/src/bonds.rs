//! Polish retail treasury bonds (obligacje skarbowe detaliczne: OTS, ROR, DOR, TOS, COI, EDO, ROS,
//! ROD): value and interest from the series rules and CPI.
//!
//! Rules checked on the obligacjeskarbowe.pl product pages (December 2026):
//! - every bond costs 100 zł; interest periods start on the purchase day;
//! - indexed bonds (COI, EDO, ROS, ROD): year 1 fixed, then margin + 12-month CPI "announced by GUS
//!   in the month before the period starts" (= CPI for the month two months before); negative CPI
//!   counts as zero;
//! - TOS, EDO, ROS, ROD capitalise yearly; COI pays interest yearly; ROR/DOR pay monthly;
//! - early redemption fee per bond: EDO/ROD 2.00 zł (bought until 2024-08-31) or 3.00 zł (from
//!   2024-09-01); COI/ROS 0.70 / 2.00 zł; TOS 0.70 / 1.00 zł; DOR 0.70 zł; ROR 0.50 zł; OTS no fee
//!   but no interest. Capitalising bonds cap the fee at the accrued interest; COI/ROR/DOR cap it
//!   only in the first period (later the full fee is taken, interest was already paid out).
//!
//! Not verified (no readable list emisyjny): exact rounding (we round half-up to grosze per bond
//! per period), the in-period day count (we use actual days / days in the period), ROR/DOR monthly
//! interest as rate / 12, fees of series sold before ~2023, and whether Belka is rounded per bond
//! or to whole złoty (we round the total half-up to grosze). Interest accrues here up to `as_of`;
//! the Ministry accrues until the fifth business day after the redemption order.
//! `fetch_cpi_gus` is left out: the GUS BDL variable for monthly y/y CPI is not confirmed.

use crate::dates::{add_months, Date};
use crate::err::{ensure, error, Result};
use crate::i18n::{tr, trf};
use rusqlite::{params, Connection, OptionalExtension};

/// Price (nominal) of one bond in grosze.
pub const NOMINAL: i64 = 100_00;
/// Belka tax on capital gains, in basis points.
pub const BELKA_BP: i64 = 1900;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    Ots,
    Ror,
    Dor,
    Tos,
    Coi,
    Edo,
    Ros,
    Rod,
}

const PRODUCTS: &[(&str, Product)] = &[
    ("OTS", Product::Ots),
    ("ROR", Product::Ror),
    ("DOR", Product::Dor),
    ("TOS", Product::Tos),
    ("COI", Product::Coi),
    ("EDO", Product::Edo),
    ("ROS", Product::Ros),
    ("ROD", Product::Rod),
];

impl Product {
    pub fn code(self) -> &'static str {
        PRODUCTS
            .iter()
            .find(|(_, p)| *p == self)
            .map_or("", |(c, _)| c)
    }

    /// Lifetime in months.
    pub fn months(self) -> i32 {
        match self {
            Product::Ots => 3,
            Product::Ror => 12,
            Product::Dor => 24,
            Product::Tos => 36,
            Product::Coi => 48,
            Product::Ros => 72,
            Product::Edo => 120,
            Product::Rod => 144,
        }
    }

    fn period_months(self) -> i32 {
        match self {
            Product::Ots => 3,
            Product::Ror | Product::Dor => 1,
            _ => 12,
        }
    }

    /// Years 2+ follow CPI + margin.
    pub fn indexed(self) -> bool {
        matches!(
            self,
            Product::Coi | Product::Edo | Product::Ros | Product::Rod
        )
    }

    /// Interest is paid out every period instead of being added to the base (COI, ROR, DOR).
    pub fn pays_out(self) -> bool {
        matches!(self, Product::Coi | Product::Ror | Product::Dor)
    }

    /// Early redemption fee per bond in grosze; it depends on the purchase date.
    fn fee(self, buy_date: Date) -> i64 {
        let new = buy_date >= crate::dates::ymd(2024, 9, 1);
        match self {
            Product::Ots => 0,
            Product::Ror => 50,
            Product::Dor => 70,
            Product::Tos => {
                if new {
                    100
                } else {
                    70
                }
            }
            Product::Coi | Product::Ros => {
                if new {
                    200
                } else {
                    70
                }
            }
            Product::Edo | Product::Rod => {
                if new {
                    300
                } else {
                    200
                }
            }
        }
    }
}

/// A parsed series code such as EDO1236.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Series {
    pub product: Product,
    /// First day of the maturity month.
    pub maturity: Date,
    /// Lifetime in months.
    pub months: i32,
}

/// Parses `PPPMMYY`: product prefix + maturity month and year (EDO1236 = EDO maturing Dec 2036).
pub fn parse_series(code: &str) -> Result<Series> {
    let code = code.trim().to_uppercase();
    let bad = || error!(trf("'{0}' is not a bond series (e.g. EDO1236).", &[&code]));
    if code.len() != 7
        || !code.is_char_boundary(3)
        || !code[3..].bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let product = PRODUCTS
        .iter()
        .find(|(c, _)| *c == &code[..3])
        .map(|(_, p)| *p)
        .ok_or_else(|| error!(trf("Unknown bond type '{0}'.", &[&&code[..3]])))?;
    let month: u8 = code[3..5].parse().map_err(|_| bad())?;
    let year: i32 = code[5..7].parse().map_err(|_| bad())?;
    let maturity = Date::from_ymd(2000 + year, month, 1).ok_or_else(bad)?;
    Ok(Series {
        product,
        maturity,
        months: product.months(),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bond {
    pub id: i64,
    pub goal_id: Option<i64>,
    /// Series code, upper case (EDO1236).
    pub series: String,
    pub buy_date: Date,
    pub units: i64,
    /// Year-1 rate (ROR/DOR/OTS/TOS: the rate used for every period).
    pub first_rate_bp: i64,
    /// Added to CPI from year 2 (indexed bonds only).
    pub margin_bp: i64,
}

pub fn add(
    conn: &Connection,
    goal_id: Option<i64>,
    series: &str,
    buy_date: Date,
    units: i64,
    first_rate_bp: i64,
    margin_bp: i64,
) -> Result<i64> {
    let s = parse_series(series)?;
    ensure!(units > 0, tr("Number of bonds must be greater than zero."));
    ensure!(
        first_rate_bp >= 0 && margin_bp >= 0,
        tr("Interest rates can't be negative.")
    );
    ensure!(
        buy_date < s.maturity,
        tr("The purchase date must be before the bond matures.")
    );
    // The code names the maturity month, which is the purchase month + the bond's lifetime.
    let due = add_months(buy_date, s.months);
    ensure!(
        (due.year(), due.month()) == (s.maturity.year(), s.maturity.month()),
        trf(
            "A {0} bought on {1} matures in {2}: check the series code.",
            &[
                &s.product.code(),
                &buy_date,
                &format!("{:02}/{}", due.month(), due.year())
            ]
        )
    );
    conn.execute(
        "INSERT INTO bonds (goal_id, series, buy_date, units, first_rate_bp, margin_bp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            goal_id,
            series.trim().to_uppercase(),
            crate::dates::fmt(buy_date),
            units,
            first_rate_bp,
            margin_bp
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM bonds WHERE id = ?", [id])?;
    Ok(())
}

/// Oldest purchase first.
pub fn list(conn: &Connection) -> Result<Vec<Bond>> {
    let mut stmt = conn.prepare(
        "SELECT id, goal_id, series, buy_date, units, first_rate_bp, margin_bp
         FROM bonds ORDER BY buy_date, id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(3)?,
                Bond {
                    id: r.get(0)?,
                    goal_id: r.get(1)?,
                    series: r.get(2)?,
                    buy_date: Date::MIN,
                    units: r.get(4)?,
                    first_rate_bp: r.get(5)?,
                    margin_bp: r.get(6)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(date, mut b)| {
            b.buy_date = crate::dates::parse(&date)?;
            Ok(b)
        })
        .collect()
}

/// All amounts in grosze, for all units of a lot (or all lots in [`total`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Valuation {
    /// Nominal + capitalised interest + interest accrued in the current period.
    pub gross_value: i64,
    /// Interest already paid out (COI, ROR, DOR), before the 19% withheld at payout.
    pub interest_paid_out: i64,
    /// Interest accrued in the current period.
    pub accrued: i64,
    /// Belka due if redeemed now: 19% of (gross value − price − fee), never negative.
    pub tax_belka: i64,
    /// What redeeming now would pay: gross value − fee − tax.
    pub net_value_if_redeemed_now: i64,
    /// 0 once matured. For OTS this is the forfeited interest (OTS has no fee).
    pub early_redemption_fee: i64,
    /// A CPI was missing (latest known used) or a ROR/DOR rate after month 1 is assumed.
    pub estimated: bool,
}

/// Values one lot as of `as_of`. Before the purchase date it is worth its price.
pub fn value(conn: &Connection, bond: &Bond, as_of: Date) -> Result<Valuation> {
    let s = parse_series(&bond.series)?;
    let p = s.product;
    let maturity = add_months(bond.buy_date, s.months);
    let end = as_of.clamp(bond.buy_date, maturity);
    let (mut base, mut paid, mut accrued, mut estimated) = (NOMINAL, 0, 0, false);
    let mut period = 0;
    let len = p.period_months();
    while period * len < s.months {
        let start = add_months(bond.buy_date, period * len);
        let stop = add_months(bond.buy_date, (period + 1) * len);
        if start >= end {
            break;
        }
        let rate = if period == 0 || !p.indexed() {
            // shortcut: ROR/DOR follow the NBP rate after month 1; we keep the first rate, upgrade
            // when an NBP reference-rate table exists.
            estimated |= period > 0 && matches!(p, Product::Ror | Product::Dor);
            bond.first_rate_bp
        } else {
            let (cpi, exact) = cpi_for_period(conn, start)?;
            estimated |= !exact;
            cpi.max(0) + bond.margin_bp
        };
        // Interest for a part of the period: base × rate × (len/12) × days / days in period.
        let days = end.days_since(start).min(stop.days_since(start));
        let interest = div_half_up(
            i128::from(base) * i128::from(rate) * i128::from(len) * i128::from(days),
            12 * 10_000 * i128::from(stop.days_since(start)),
        );
        if stop > end {
            accrued = interest;
            break;
        }
        if p.pays_out() {
            paid += interest;
        } else {
            base += interest;
        }
        period += 1;
    }
    let fee = if end >= maturity {
        0
    } else if p == Product::Ots {
        accrued
    } else if p.pays_out() && period > 0 {
        p.fee(bond.buy_date)
    } else {
        p.fee(bond.buy_date).min(base - NOMINAL + accrued)
    };
    let gross = base + accrued;
    let n = bond.units;
    let tax = div_half_up(
        i128::from(((gross - NOMINAL - fee) * n).max(0)) * i128::from(BELKA_BP),
        10_000,
    );
    Ok(Valuation {
        gross_value: gross * n,
        interest_paid_out: paid * n,
        accrued: accrued * n,
        tax_belka: tax,
        net_value_if_redeemed_now: (gross - fee) * n - tax,
        early_redemption_fee: fee * n,
        estimated,
    })
}

/// Sum over all lots, for net worth and the goals page.
pub fn total(conn: &Connection, as_of: Date) -> Result<Valuation> {
    let mut t = Valuation::default();
    for bond in list(conn)? {
        let v = value(conn, &bond, as_of)?;
        t.gross_value += v.gross_value;
        t.interest_paid_out += v.interest_paid_out;
        t.accrued += v.accrued;
        t.tax_belka += v.tax_belka;
        t.net_value_if_redeemed_now += v.net_value_if_redeemed_now;
        t.early_redemption_fee += v.early_redemption_fee;
        t.estimated |= v.estimated;
    }
    Ok(t)
}

/// n / d rounded half up, for n >= 0, d > 0.
fn div_half_up(n: i128, d: i128) -> i64 {
    ((n + d / 2) / d) as i64
}

/// CPI y/y for the month two months before `start`, and whether it was exact. Missing: the
/// latest month before it, else the latest known; none at all counts as 0.
fn cpi_for_period(conn: &Connection, start: Date) -> Result<(i64, bool)> {
    let want = add_months(start, -2);
    let want = format!("{:04}-{:02}", want.year(), want.month());
    let found: Option<(String, i64)> = conn
        .query_row(
            "SELECT month, yoy_bp FROM cpi ORDER BY month <= ?1 DESC, month DESC LIMIT 1",
            [&want],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(found.map_or((0, false), |(m, bp)| (bp, m == want)))
}

/// Records the year-on-year CPI for `month` ("YYYY-MM") in basis points (4.7% = 470).
pub fn set_cpi(conn: &Connection, month: &str, yoy_bp: i64) -> Result<()> {
    let month = month.trim();
    ensure!(
        month.len() == 7 && crate::dates::parse(&format!("{month}-01")).is_ok(),
        trf("'{0}' is not a month (use YYYY-MM).", &[&month])
    );
    conn.execute(
        "INSERT INTO cpi (month, yoy_bp) VALUES (?1, ?2)
         ON CONFLICT(month) DO UPDATE SET yoy_bp = excluded.yoy_bp",
        params![month, yoy_bp],
    )?;
    Ok(())
}

pub fn delete_cpi(conn: &Connection, month: &str) -> Result<()> {
    conn.execute("DELETE FROM cpi WHERE month = ?", [month])?;
    Ok(())
}

/// (month, yoy_bp), oldest first.
pub fn cpi_list(conn: &Connection) -> Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare("SELECT month, yoy_bp FROM cpi ORDER BY month")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn latest_cpi(conn: &Connection) -> Result<Option<(String, i64)>> {
    Ok(conn
        .query_row(
            "SELECT month, yoy_bp FROM cpi ORDER BY month DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;
    use crate::db::open_in_memory;

    fn lot(conn: &Connection, series: &str, buy: Date, units: i64, rate: i64, margin: i64) -> Bond {
        let id = add(conn, None, series, buy, units, rate, margin).unwrap();
        list(conn)
            .unwrap()
            .into_iter()
            .find(|b| b.id == id)
            .unwrap()
    }

    #[test]
    fn edo_capitalises_with_cpi() {
        let conn = open_in_memory().unwrap();
        let b = lot(&conn, "edo0134", ymd(2024, 1, 10), 10, 680, 150);
        assert_eq!(b.series, "EDO0134");
        set_cpi(&conn, "2024-11", 470).unwrap();

        // Mid year 1: 6.80% × 182/366 days on 100 zł = 3.3814 → 3.38 zł per bond.
        let v = value(&conn, &b, ymd(2024, 7, 10)).unwrap();
        assert_eq!((v.accrued, v.gross_value), (33_80, 1033_80));

        // After 1 year: 106.80 per bond; fee 2.00 (bought before 2024-09); tax 19% of 4.80 × 10.
        let v = value(&conn, &b, ymd(2025, 1, 10)).unwrap();
        assert_eq!(
            v,
            Valuation {
                gross_value: 1068_00,
                interest_paid_out: 0,
                accrued: 0,
                tax_belka: 9_12,
                net_value_if_redeemed_now: 1038_88,
                early_redemption_fee: 20_00,
                estimated: false,
            }
        );

        // Year 2 at CPI(Nov 2024) 4.70% + 1.50% = 6.20% on 106.80 = 6.6216 → 6.62: 113.42 per bond.
        let v = value(&conn, &b, ymd(2026, 1, 10)).unwrap();
        assert_eq!(v.gross_value, 1134_20);
        assert_eq!(v.early_redemption_fee, 20_00);
        assert_eq!(v.tax_belka, 21_70); // 19% of 114.20 = 21.698
        assert_eq!(v.net_value_if_redeemed_now, 1134_20 - 20_00 - 21_70);
        assert!(!v.estimated);
        assert_eq!(total(&conn, ymd(2026, 1, 10)).unwrap(), v);
    }

    #[test]
    fn coi_pays_interest_out() {
        let conn = open_in_memory().unwrap();
        let b = lot(&conn, "COI0328", ymd(2024, 3, 1), 5, 700, 125);
        set_cpi(&conn, "2025-01", 490).unwrap();
        let v = value(&conn, &b, ymd(2026, 3, 1)).unwrap();
        // 7.00 + (4.90% + 1.25%) 6.15 per bond, paid out; the value stays at 100 zł.
        assert_eq!(v.interest_paid_out, (7_00 + 6_15) * 5);
        assert_eq!((v.gross_value, v.accrued), (500_00, 0));
        // After year 1 the full 0.70 zł fee is taken even with nothing accrued; no tax on a loss.
        assert_eq!((v.early_redemption_fee, v.tax_belka), (3_50, 0));
        assert_eq!(v.net_value_if_redeemed_now, 496_50);
    }

    #[test]
    fn tos_fixed_rate_capitalised() {
        let conn = open_in_memory().unwrap();
        let b = lot(&conn, "TOS0927", ymd(2024, 9, 5), 3, 665, 0);
        let v = value(&conn, &b, ymd(2026, 9, 5)).unwrap();
        // 100 → 106.65 → 106.65 × 1.0665 = 113.7422… (6.65 + 7.09 rounded per year) = 113.74.
        assert_eq!(v.gross_value, 113_74 * 3);
        assert_eq!(v.early_redemption_fee, 3_00); // 1.00 zł, bought from 2024-09
        assert_eq!(v.tax_belka, 7_26); // 19% of (41.22 − 3.00) = 7.2618
        assert_eq!(v.net_value_if_redeemed_now, 341_22 - 3_00 - 7_26);
        assert!(!v.estimated);
        // At maturity no fee.
        let v = value(&conn, &b, ymd(2030, 1, 1)).unwrap();
        assert_eq!(v.early_redemption_fee, 0);
        assert!(v.gross_value > 113_74 * 3);
    }

    #[test]
    fn fee_capped_at_accrued_interest() {
        let conn = open_in_memory().unwrap();
        let b = lot(&conn, "EDO0934", ymd(2024, 9, 2), 1, 655, 200);
        // 10 days: 6.55% × 10/365 = 0.1795 → 0.18; fee 3.00 capped to 0.18.
        let v = value(&conn, &b, ymd(2024, 9, 12)).unwrap();
        assert_eq!(
            (v.accrued, v.early_redemption_fee, v.tax_belka),
            (18, 18, 0)
        );
        assert_eq!(v.net_value_if_redeemed_now, NOMINAL);
        // OTS early: no fee, but the interest is forfeited.
        let o = lot(&conn, "OTS0325", ymd(2024, 12, 20), 2, 300, 0);
        let v = value(&conn, &o, ymd(2025, 2, 1)).unwrap();
        assert_eq!(v.net_value_if_redeemed_now, 2 * NOMINAL);
        assert_eq!(
            value(&conn, &o, ymd(2025, 3, 20)).unwrap().gross_value,
            2 * 100_75
        );
    }

    #[test]
    fn missing_cpi_is_estimated() {
        let conn = open_in_memory().unwrap();
        let b = lot(&conn, "EDO0134", ymd(2024, 1, 10), 1, 680, 150);
        // No CPI at all: margin only, estimated.
        assert!(value(&conn, &b, ymd(2025, 6, 10)).unwrap().estimated);
        // Nov 2024 missing: Oct 2024 (5.00%) is used; 106.80 × 6.50% × 151/365 = 2.8719 → 2.87.
        set_cpi(&conn, "2024-10", 500).unwrap();
        let v = value(&conn, &b, ymd(2025, 6, 10)).unwrap();
        assert!(v.estimated);
        assert_eq!(v.accrued, 2_87);
        set_cpi(&conn, "2024-11", 500).unwrap();
        assert!(!value(&conn, &b, ymd(2025, 6, 10)).unwrap().estimated);
        // Year 1 needs no CPI; ROR after month 1 is approximate.
        assert!(!value(&conn, &b, ymd(2024, 6, 1)).unwrap().estimated);
        let r = lot(&conn, "ROR0126", ymd(2025, 1, 15), 1, 575, 0);
        assert!(!value(&conn, &r, ymd(2025, 2, 1)).unwrap().estimated);
        let v = value(&conn, &r, ymd(2025, 4, 15)).unwrap();
        assert!(v.estimated);
        assert_eq!(v.interest_paid_out, 3 * 48); // 5.75% / 12 = 0.479 → 0.48 a month
    }

    #[test]
    fn cpi_table() {
        let conn = open_in_memory().unwrap();
        assert_eq!(latest_cpi(&conn).unwrap(), None);
        set_cpi(&conn, "2025-02", 490).unwrap();
        set_cpi(&conn, "2025-01", -30).unwrap();
        set_cpi(&conn, "2025-02", 480).unwrap();
        assert!(set_cpi(&conn, "2025-13", 1).is_err());
        assert!(set_cpi(&conn, "2025-1", 1).is_err());
        assert_eq!(
            cpi_list(&conn).unwrap(),
            vec![("2025-01".into(), -30), ("2025-02".into(), 480)]
        );
        assert_eq!(latest_cpi(&conn).unwrap(), Some(("2025-02".into(), 480)));
    }

    #[test]
    fn series_parsing_and_validation() {
        let s = parse_series(" EDO1236 ").unwrap();
        assert_eq!(
            (s.product, s.maturity, s.months),
            (Product::Edo, ymd(2036, 12, 1), 120)
        );
        assert_eq!(parse_series("rod1238").unwrap().product, Product::Rod);
        assert_eq!(Product::Coi.code(), "COI");
        for bad in [
            "", "EDO", "EDO12366", "XYZ1236", "EDO1336", "EDO0036", "EDO12a6", "ŁDO1236",
        ] {
            assert!(parse_series(bad).is_err(), "{bad}");
        }
        let conn = open_in_memory().unwrap();
        let d = ymd(2026, 12, 5);
        assert!(add(&conn, None, "EDO1236", d, 0, 535, 200).is_err());
        assert!(add(&conn, None, "EDO1236", d, 1, -1, 200).is_err());
        assert!(add(&conn, None, "EDO1235", d, 1, 535, 200).is_err()); // wrong maturity month
        assert!(add(&conn, None, "OTS0127", ymd(2027, 2, 1), 1, 200, 0).is_err()); // after maturity
        let id = add(&conn, None, "EDO1236", d, 1, 535, 200).unwrap();
        assert_eq!(list(&conn).unwrap().len(), 1);
        delete(&conn, id).unwrap();
        assert!(list(&conn).unwrap().is_empty());
    }
}
