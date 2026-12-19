//! Taxes (Poland): PIT deduction tracking by year with limits, document retention, IKE/IKZE/PPK contribution limits.
//!
//! HbA does not file PIT: it sums the postings tagged with a deduction kind (`transactions.tax_tag`)
//! per tax year, caps them by the year's limits, and the user copies the result into Twój e-PIT.

use crate::dates::{ymd, Date};
use crate::err::{ensure, Result};
use crate::i18n::{tr, trf};
use rusqlite::{params, Connection};

/// How a deduction kind is capped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Per taxpayer per year, amount from [`LIMITS`] under the tag's key.
    Yearly,
    /// Per taxpayer over all years together, amount from [`LIMITS`] under the tag's key.
    Cumulative,
    /// Percent of the year's income (darowizny: 6%).
    PercentOfIncome(i64),
    /// No general cap; sub-caps may apply, check them yourself.
    Check,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tag {
    pub key: &'static str,
    /// English source label (translate with `i18n::tr`).
    pub label: &'static str,
    pub rule: Rule,
}

/// Deduction kinds a posting can be tagged with, in UI order. Child relief (ulga na dzieci) is
/// a fixed amount per child, not an expense, so it is no tag: see [`child_relief`].
pub const TAGS: &[Tag] = &[
    Tag {
        key: "internet",
        label: "Internet (ulga internetowa)",
        rule: Rule::Yearly,
    },
    Tag {
        key: "thermo",
        label: "Thermal modernisation (ulga termomodernizacyjna)",
        rule: Rule::Cumulative,
    },
    Tag {
        key: "donation",
        label: "Donations (darowizny)",
        rule: Rule::PercentOfIncome(6),
    },
    // Sub-caps (e.g. 2,280 zł a year for using a car, medicines only above 100 zł a month) are
    // not modelled: the summary shows the full amount.
    Tag {
        key: "rehab",
        label: "Rehabilitation (ulga rehabilitacyjna)",
        rule: Rule::Check,
    },
    // Employee limit; self-employed people have a higher one (`ikze_self_employed`).
    Tag {
        key: "ikze",
        label: "IKZE contributions",
        rule: Rule::Yearly,
    },
    Tag {
        key: "other",
        label: "Other deduction",
        rule: Rule::Check,
    },
];

/// `(year, key, amount in grosze, verified)`. Limits change by ministerial notice every year:
/// add a row per year. `verified: false` marks figures not confirmed by our sources (shown as
/// estimated). Keys: deduction tags, wrappers (`ike`, `ikze`, `ikze_self_employed`), and child
/// relief per year (`child1` = each of the 1st and 2nd child, `child3`, `child4` = 4th and later).
pub const LIMITS: &[(i32, &str, i64, bool)] = &[
    (2024, "internet", 760_00, true),
    (2025, "internet", 760_00, true),
    (2026, "internet", 760_00, true),
    (2024, "thermo", 53_000_00, true),
    (2025, "thermo", 53_000_00, true),
    (2026, "thermo", 53_000_00, true),
    (2024, "ike", 23_472_00, false),
    (2025, "ike", 26_019_00, true),
    (2026, "ike", 28_260_00, true),
    (2024, "ikze", 9_388_80, false),
    (2025, "ikze", 10_407_60, false),
    (2026, "ikze", 11_304_00, true),
    (2024, "ikze_self_employed", 14_083_20, false),
    (2025, "ikze_self_employed", 15_611_40, false),
    (2026, "ikze_self_employed", 16_956_00, true),
    (2024, "child1", 1_112_04, true),
    (2025, "child1", 1_112_04, true),
    (2026, "child1", 1_112_04, true),
    (2024, "child3", 2_000_04, true),
    (2025, "child3", 2_000_04, true),
    (2026, "child3", 2_000_04, true),
    (2024, "child4", 2_700_00, false),
    (2025, "child4", 2_700_00, false),
    (2026, "child4", 2_700_00, false),
];

/// The limit for `key` in `year` and whether it is estimated. A year missing from [`LIMITS`] uses
/// the latest known year before it (or the earliest known one) and is estimated.
pub fn limit(year: i32, key: &str) -> Option<(i64, bool)> {
    let rows = || LIMITS.iter().filter(|r| r.1 == key);
    if let Some(r) = rows().find(|r| r.0 == year) {
        return Some((r.2, !r.3));
    }
    let r = rows()
        .filter(|r| r.0 < year)
        .max_by_key(|r| r.0)
        .or_else(|| rows().min_by_key(|r| r.0))?;
    Some((r.2, true))
}

/// Child relief (ulga na dzieci) for a whole year with `children` children, deducted from the tax
/// itself. Check the income conditions (e.g. for a single child, and for adult students).
pub fn child_relief(year: i32, children: u32) -> i64 {
    (1..=children)
        .map(|i| match i {
            1 | 2 => "child1",
            3 => "child3",
            _ => "child4",
        })
        .filter_map(|key| limit(year, key))
        .map(|(amount, _)| amount)
        .sum()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagSummary {
    pub tag: &'static str,
    /// Tagged postings in the year.
    pub spent: i64,
    /// The cap for this year: for cumulative kinds, what is left of it after earlier years;
    /// None if there is no general cap (or, for donations, no income was given).
    pub limit: Option<i64>,
    /// `spent`, capped by `limit`.
    pub deductible: i64,
    /// The limit is a guess (year not in [`LIMITS`], unverified figure, or donations without income).
    pub estimated: bool,
    pub postings: i64,
}

fn spent(conn: &Connection, tag: &str, year_sql: &str, year: i32) -> Result<(i64, i64)> {
    Ok(conn.query_row(
        &format!(
            "SELECT COALESCE(SUM(amount), 0), COUNT(*) FROM transactions
             WHERE tax_tag = ?1 AND substr(date, 1, 4) {year_sql} ?2"
        ),
        params![tag, format!("{year:04}")],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// Every deduction kind for tax `year`. `income_for_donations` (the year's income) caps donations.
pub fn summary(
    conn: &Connection,
    year: i32,
    income_for_donations: Option<i64>,
) -> Result<Vec<TagSummary>> {
    TAGS.iter()
        .map(|t| {
            let (spent_now, postings) = spent(conn, t.key, "=", year)?;
            let (cap, estimated) = match t.rule {
                Rule::Yearly => match limit(year, t.key) {
                    Some((l, e)) => (Some(l), e),
                    None => (None, true),
                },
                Rule::Cumulative => match limit(year, t.key) {
                    Some((l, e)) => {
                        // shortcut: earlier years are capped by this year's limit, fine while it is fixed.
                        let (before, _) = spent(conn, t.key, "<", year)?;
                        (Some((l - before).max(0)), e)
                    }
                    None => (None, true),
                },
                Rule::PercentOfIncome(p) => match income_for_donations {
                    Some(income) => (Some(income.max(0) * p / 100), false),
                    None => (None, true),
                },
                Rule::Check => (None, false),
            };
            Ok(TagSummary {
                tag: t.key,
                spent: spent_now,
                limit: cap,
                deductible: cap.map_or(spent_now, |c| spent_now.min(c)),
                estimated,
                postings,
            })
        })
        .collect()
}

/// Until when documents for tax `year` must be kept. A tax liability expires 5 years after the
/// end of the year in which payment was due (Ordynacja podatkowa, art. 70). PIT for year Y is due
/// by 30 April Y+1, so the documents can be discarded after 31 December Y+6.
pub fn keep_until(year: i32) -> Date {
    ymd(year + 6, 12, 31)
}

/// Tags posting `transaction_id` with a deduction kind from [`TAGS`], or clears it with None.
pub fn set_tag(conn: &Connection, transaction_id: i64, tag: Option<&str>) -> Result<()> {
    ensure!(
        tag.is_none_or(|k| TAGS.iter().any(|t| t.key == k)),
        tr("Unknown deduction type.")
    );
    let changed = conn.execute(
        "UPDATE transactions SET tax_tag = ?1 WHERE id = ?2",
        params![tag, transaction_id],
    )?;
    ensure!(changed == 1, tr("This posting no longer exists."));
    Ok(())
}

/// Yearly contribution limit of a savings wrapper: "ike", "ikze", "ikze_self_employed".
/// PPK has none (contributions are a percentage of salary), so it and unknown keys give None.
pub fn wrapper_limit(year: i32, wrapper: &str) -> Option<i64> {
    match wrapper {
        "ike" | "ikze" | "ikze_self_employed" => limit(year, wrapper).map(|(l, _)| l),
        _ => None,
    }
}

/// Polish tax-advantaged wrappers a goal can be held in (`goals.wrapper`).
pub const WRAPPERS: &[&str] = &["ike", "ikze", "ppk"];

pub fn check_wrapper(wrapper: Option<&str>) -> Result<()> {
    ensure!(
        wrapper.is_none_or(|w| WRAPPERS.contains(&w)),
        tr("Unknown account type.")
    );
    Ok(())
}

/// The translated "over the yearly limit" warning shown by `goals::limit_warning`.
pub fn over_limit_message(wrapper: &str, year: i32, limit: i64, over: i64) -> String {
    trf(
        "This exceeds the {0} limit for {1} ({2}) by {3}.",
        &[
            &wrapper.to_uppercase(),
            &year,
            &crate::money::format(limit),
            &crate::money::format(over),
        ],
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapperProgress {
    pub goal_id: i64,
    pub name: String,
    pub wrapper: String,
    /// Deposits this year (withdrawals don't free up the limit).
    pub contributed: i64,
    pub limit: Option<i64>,
    /// limit − contributed; negative when over the limit.
    pub left: Option<i64>,
    pub estimated: bool,
}

/// Limit usage in `year` for every goal held in a wrapper (IKZE goals use the employee limit).
pub fn wrapper_progress(conn: &Connection, year: i32) -> Result<Vec<WrapperProgress>> {
    let mut stmt =
        conn.prepare("SELECT id, name, wrapper FROM goals WHERE wrapper IS NOT NULL ORDER BY id")?;
    let goals = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    goals
        .into_iter()
        .map(|(goal_id, name, wrapper)| {
            let contributed = crate::goals::deposited_in_year(conn, goal_id, year)?;
            let found = wrapper_limit(year, &wrapper).and(limit(year, &wrapper));
            Ok(WrapperProgress {
                goal_id,
                name,
                contributed,
                limit: found.map(|f| f.0),
                left: found.map(|f| f.0 - contributed),
                estimated: found.is_some_and(|f| f.1),
                wrapper,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(conn: &Connection, date: Date, amount: i64, tag: &str) -> i64 {
        let category: i64 = conn
            .query_row(
                "SELECT id FROM categories WHERE kind = 'expense' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let id = crate::ledger::add(conn, date, amount, category, "").unwrap();
        set_tag(conn, id, Some(tag)).unwrap();
        id
    }

    fn row(conn: &Connection, year: i32, tag: &str, income: Option<i64>) -> TagSummary {
        summary(conn, year, income)
            .unwrap()
            .into_iter()
            .find(|s| s.tag == tag)
            .unwrap()
    }

    #[test]
    fn internet_capped_at_760() {
        let conn = crate::db::open_in_memory().unwrap();
        post(&conn, ymd(2026, 1, 10), 500_00, "internet");
        post(&conn, ymd(2026, 6, 10), 500_00, "internet");
        post(&conn, ymd(2025, 6, 10), 100_00, "internet");
        let s = row(&conn, 2026, "internet", None);
        assert_eq!(
            s,
            TagSummary {
                tag: "internet",
                spent: 1_000_00,
                limit: Some(760_00),
                deductible: 760_00,
                estimated: false,
                postings: 2,
            }
        );
        // unknown year: latest known limit, flagged
        let s = row(&conn, 2030, "internet", None);
        assert_eq!((s.limit, s.estimated, s.postings), (Some(760_00), true, 0));
    }

    #[test]
    fn thermo_cumulative_over_years() {
        let conn = crate::db::open_in_memory().unwrap();
        post(&conn, ymd(2024, 5, 1), 40_000_00, "thermo");
        post(&conn, ymd(2025, 5, 1), 20_000_00, "thermo");
        let s = row(&conn, 2024, "thermo", None);
        assert_eq!((s.limit, s.deductible), (Some(53_000_00), 40_000_00));
        let s = row(&conn, 2025, "thermo", None);
        assert_eq!((s.limit, s.deductible), (Some(13_000_00), 13_000_00));
        let s = row(&conn, 2026, "thermo", None);
        assert_eq!((s.limit, s.deductible), (Some(0), 0));
    }

    #[test]
    fn donations_rehab_and_tags() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = post(&conn, ymd(2026, 3, 1), 5_000_00, "donation");
        post(&conn, ymd(2026, 3, 1), 9_000_00, "rehab");
        let s = row(&conn, 2026, "donation", Some(50_000_00));
        assert_eq!((s.limit, s.deductible), (Some(3_000_00), 3_000_00));
        let s = row(&conn, 2026, "donation", None);
        assert_eq!((s.limit, s.deductible, s.estimated), (None, 5_000_00, true));
        let s = row(&conn, 2026, "rehab", None);
        assert_eq!((s.limit, s.deductible), (None, 9_000_00));
        assert!(set_tag(&conn, id, Some("yacht")).is_err());
        assert!(set_tag(&conn, 999, Some("rehab")).is_err());
        set_tag(&conn, id, None).unwrap();
        assert_eq!(row(&conn, 2026, "donation", None).postings, 0);
    }

    #[test]
    fn retention_and_child_relief() {
        assert_eq!(keep_until(2025), ymd(2031, 12, 31));
        assert_eq!(child_relief(2025, 0), 0);
        assert_eq!(child_relief(2025, 2), 2_224_08);
        assert_eq!(child_relief(2025, 4), 2_224_08 + 2_000_04 + 2_700_00);
    }

    #[test]
    fn wrapper_limits_and_progress() {
        assert_eq!(wrapper_limit(2026, "ike"), Some(28_260_00));
        assert_eq!(wrapper_limit(2026, "ikze"), Some(11_304_00));
        assert_eq!(wrapper_limit(2026, "ikze_self_employed"), Some(16_956_00));
        assert_eq!(wrapper_limit(2025, "ike"), Some(26_019_00));
        assert_eq!(wrapper_limit(2026, "ppk"), None);
        assert_eq!(limit(2025, "ikze").map(|l| l.1), Some(true));

        let conn = crate::db::open_in_memory().unwrap();
        let ike = crate::goals::add(&conn, "IKE", "investment", 100_000_00, None).unwrap();
        crate::goals::add(&conn, "Plain", "savings", 100_00, None).unwrap();
        crate::goals::set_wrapper(&conn, ike, Some("ike")).unwrap();
        assert!(crate::goals::set_wrapper(&conn, ike, Some("isa")).is_err());
        crate::goals::contribute(&conn, ike, ymd(2026, 2, 1), 20_000_00, "", false).unwrap();
        crate::goals::contribute(&conn, ike, ymd(2026, 3, 1), -1_000_00, "", false).unwrap();
        crate::goals::contribute(&conn, ike, ymd(2025, 3, 1), 5_000_00, "", false).unwrap();
        assert_eq!(
            wrapper_progress(&conn, 2026).unwrap(),
            vec![WrapperProgress {
                goal_id: ike,
                name: "IKE".into(),
                wrapper: "ike".into(),
                contributed: 20_000_00,
                limit: Some(28_260_00),
                left: Some(8_260_00),
                estimated: false,
            }]
        );
        assert_eq!(
            crate::goals::list(&conn).unwrap()[0].wrapper.as_deref(),
            Some("ike")
        );

        let warn = |extra| crate::goals::limit_warning(&conn, ike, 2026, extra).unwrap();
        assert_eq!(warn(8_260_00), None);
        let msg = warn(8_260_01).unwrap();
        assert!(msg.contains("IKE") && msg.contains("2026"), "{msg}");
        // over the limit is still accepted
        crate::goals::contribute(&conn, ike, ymd(2026, 4, 1), 9_000_00, "", false).unwrap();
        assert_eq!(
            wrapper_progress(&conn, 2026).unwrap()[0].left,
            Some(-740_00)
        );
        crate::goals::set_wrapper(&conn, ike, None).unwrap();
        assert_eq!(warn(1_000_000_00), None);
        assert!(wrapper_progress(&conn, 2026).unwrap().is_empty());
    }
}
