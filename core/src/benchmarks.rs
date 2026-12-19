//! Benchmarks: compares the user's spending structure with official statistics (GUS, BLS, Eurostat).

use crate::dates::Date;
use crate::err::Result;
use rusqlite::{params, Connection};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
pub struct Region {
    pub name: String,
    pub currency: String,
    pub year: u16,
    pub source: String,
    pub url: String,
    pub note: String,
    pub shares: BTreeMap<String, f64>,
}

/// Display order and labels of benchmark groups (category `grp` values).
pub const GROUPS: &[(&str, &str)] = &[
    ("housing", "Housing & utilities"),
    ("food", "Food & groceries"),
    ("transport", "Transport"),
    ("health", "Health"),
    ("restaurants", "Restaurants"),
    ("recreation", "Recreation & subscriptions"),
    ("communication", "Phone & internet"),
    ("clothing", "Clothing"),
    ("education", "Education"),
    ("insurance", "Insurance"),
    ("other", "Other"),
];

/// Embedded typical household spending structure per region, as % of total consumption
/// expenditure; each region's shares sum to ~100 (rounding). Groups are mapped from COICOP (PL, EU)
/// and BLS CE (US) main groups:
///   housing = housing, water, energy + furnishings/household equipment
///   other   = alcohol, tobacco, personal care, miscellaneous, gifts/contributions
pub fn regions() -> BTreeMap<String, Region> {
    serde_json::from_str(include_str!("../assets/benchmarks.json"))
        .expect("embedded benchmarks.json is valid (checked by tests)")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub group: &'static str,
    pub label: &'static str,
    pub user_pct: f64,
    /// None when the region's statistics fold this group into another one.
    pub bench_pct: Option<f64>,
}

/// User's share of consumption spending per group in `[from, to]` next to the region's share.
/// Savings are not consumption and are excluded. Groups the region does not report count as "other".
pub fn compare(conn: &Connection, region: &Region, from: Date, to: Date) -> Result<Vec<Row>> {
    let mut stmt = conn.prepare(
        "SELECT c.grp, SUM(t.amount) FROM transactions t JOIN categories c ON c.id = t.category_id
         WHERE c.kind = 'expense' AND c.grp != 'savings' AND t.date BETWEEN ?1 AND ?2 GROUP BY c.grp",
    )?;
    let mut spent: BTreeMap<String, i64> = BTreeMap::new();
    for row in stmt.query_map(
        params![crate::dates::fmt(from), crate::dates::fmt(to)],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
    )? {
        let (grp, sum) = row?;
        let key = if region.shares.contains_key(&grp) {
            grp
        } else {
            "other".into()
        };
        *spent.entry(key).or_default() += sum;
    }
    let total: i64 = spent.values().sum();
    Ok(GROUPS
        .iter()
        .map(|(key, label)| Row {
            group: key,
            label,
            user_pct: if total > 0 {
                spent.get(*key).copied().unwrap_or(0) as f64 * 100.0 / total as f64
            } else {
                0.0
            },
            bench_pct: region.shares.get(*key).copied(),
        })
        .filter(|r| r.bench_pct.is_some() || r.user_pct > 0.0)
        .collect())
}

/// The comparison window: the 12 whole calendar months ending with `today`'s month, so postings
/// dated later in the current month (planned bills, end-of-month shopping) are included too.
pub fn window(today: Date) -> (Date, Date) {
    let (first, last) = crate::dates::month_bounds(today);
    (crate::dates::add_months(first, -11), last)
}

/// Average monthly consumption spending in `[from, to]`, over the months that have any; savings are
/// excluded, consistent with the shares. None without data.
pub fn monthly_average(conn: &Connection, from: Date, to: Date) -> Result<Option<i64>> {
    let (total, months): (i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(t.amount), 0), COUNT(DISTINCT substr(t.date, 1, 7))
         FROM transactions t JOIN categories c ON c.id = t.category_id
         WHERE c.kind = 'expense' AND c.grp != 'savings' AND t.date BETWEEN ?1 AND ?2",
        params![crate::dates::fmt(from), crate::dates::fmt(to)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((months > 0).then(|| total / months))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    #[test]
    fn embedded_regions_are_complete() {
        let regions = regions();
        for code in ["PL", "US", "EU"] {
            let r = &regions[code];
            let sum: f64 = r.shares.values().sum();
            assert!((sum - 100.0).abs() < 0.5, "{code} sums to {sum}");
            for key in r.shares.keys() {
                assert!(
                    GROUPS.iter().any(|(g, _)| g == key),
                    "{code}: unknown group {key}"
                );
            }
        }
    }

    #[test]
    fn compare_folds_unreported_groups_into_other() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let id = |grp: &str| cats.iter().find(|c| c.group == grp).unwrap().id;
        let d = ymd(2026, 5, 1);
        crate::ledger::add(&conn, d, 75_00, id("food"), "").unwrap();
        crate::ledger::add(&conn, d, 25_00, id("insurance"), "").unwrap();
        crate::ledger::add(&conn, d, 500_00, id("savings"), "").unwrap();
        let regions = regions();
        let rows = compare(&conn, &regions["PL"], d, d).unwrap(); // PL has no insurance group
        let get = |l: &str| rows.iter().find(|r| r.label == l).unwrap().user_pct;
        assert_eq!(get("Food & groceries"), 75.0);
        assert_eq!(get("Other"), 25.0);
        assert!(rows.iter().all(|r| r.label != "Insurance"));
    }

    /// Regression: a posting dated later in the current month used to be left out (the window ended
    /// "today"), and the monthly average included savings while the shares did not.
    #[test]
    fn window_covers_whole_current_month_and_average_skips_savings() {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let id = |name: &str| cats.iter().find(|c| c.name == name).unwrap().id;
        let today = ymd(2026, 12, 18);
        crate::ledger::add(
            &conn,
            ymd(2026, 12, 1),
            5000_00,
            id("Savings & investments"),
            "",
        )
        .unwrap();
        crate::ledger::add(
            &conn,
            ymd(2026, 12, 31),
            2830_00,
            id("Food & groceries"),
            "",
        )
        .unwrap();
        crate::ledger::add(&conn, ymd(2026, 12, 10), 720_00, id("Rent / mortgage"), "").unwrap();
        crate::ledger::add(&conn, ymd(2025, 12, 31), 999_00, id("Clothing"), "").unwrap(); // outside
        let (from, to) = window(today);
        assert_eq!((from, to), (ymd(2026, 1, 1), ymd(2026, 12, 31)));
        let regions = regions();
        let rows = compare(&conn, &regions["PL"], from, to).unwrap();
        let food = rows.iter().find(|r| r.group == "food").unwrap().user_pct;
        assert!(
            (food - 2830.0 * 100.0 / 3550.0).abs() < 0.01,
            "food share {food}"
        );
        assert_eq!(monthly_average(&conn, from, to).unwrap(), Some(3550_00));
        assert_eq!(
            monthly_average(&conn, ymd(2020, 1, 1), ymd(2020, 12, 31)).unwrap(),
            None
        );
    }
}
