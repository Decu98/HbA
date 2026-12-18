//! Reports: built-in and user-defined (saved) aggregations, with CSV export.

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use time::Date;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum GroupBy {
    Day,
    Week,
    Month,
    Category,
}

pub const GROUP_BY: &[GroupBy] = &[
    GroupBy::Month,
    GroupBy::Category,
    GroupBy::Week,
    GroupBy::Day,
];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    All,
    Income,
    Expense,
}

pub const KINDS: &[Kind] = &[Kind::All, Kind::Expense, Kind::Income];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub from: String,
    pub to: String,
    pub kind: Kind,
    /// Empty = all categories.
    pub category_ids: Vec<i64>,
    pub group_by: GroupBy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub income: i64,
    pub expense: i64,
}

pub fn run(conn: &Connection, spec: &Spec) -> Result<Vec<Row>> {
    let from = crate::dates::fmt(crate::dates::parse(&spec.from)?);
    let to = crate::dates::fmt(crate::dates::parse(&spec.to)?);
    // Fixed SQL fragments chosen by enum; all user values go through parameters.
    let key = match spec.group_by {
        GroupBy::Day => "t.date",
        GroupBy::Week => "strftime('%Y-W%W', t.date)",
        GroupBy::Month => "substr(t.date, 1, 7)",
        GroupBy::Category => "c.name",
    };
    let kind = match spec.kind {
        Kind::All => "",
        Kind::Income => "AND c.kind = 'income'",
        Kind::Expense => "AND c.kind = 'expense'",
    };
    let sql = format!(
        "SELECT {key} AS k,
                COALESCE(SUM(CASE WHEN c.kind = 'income' THEN t.amount END), 0),
                COALESCE(SUM(CASE WHEN c.kind = 'expense' THEN t.amount END), 0)
         FROM transactions t JOIN categories c ON c.id = t.category_id
         WHERE t.date BETWEEN ?1 AND ?2 {kind}
           AND (?3 = '[]' OR c.id IN (SELECT value FROM json_each(?3)))
         GROUP BY k ORDER BY {}",
        if spec.group_by == GroupBy::Category {
            "3 DESC, 2 DESC"
        } else {
            "k"
        }
    );
    let ids = serde_json::to_string(&spec.category_ids)?;
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![from, to, ids], |r| {
        Ok(Row {
            key: r.get(0)?,
            income: r.get(1)?,
            expense: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Built-in reports relative to `today`.
pub fn builtin(today: Date) -> Vec<(&'static str, Spec)> {
    let (month_start, month_end) = crate::dates::month_bounds(today);
    let year_start = today.replace_ordinal(1).expect("day 1 exists");
    let last_12 = crate::dates::add_months(month_start, -11);
    let s = |from: Date, to: Date, kind, group_by| Spec {
        from: crate::dates::fmt(from),
        to: crate::dates::fmt(to),
        kind,
        category_ids: vec![],
        group_by,
    };
    vec![
        (
            "This month by category",
            s(month_start, month_end, Kind::All, GroupBy::Category),
        ),
        (
            "Last 12 months: income vs expenses",
            s(last_12, month_end, Kind::All, GroupBy::Month),
        ),
        (
            "Year to date: expenses by category",
            s(year_start, today, Kind::Expense, GroupBy::Category),
        ),
        (
            "This month: daily spending",
            s(month_start, month_end, Kind::Expense, GroupBy::Day),
        ),
    ]
}

pub fn save(conn: &Connection, name: &str, spec: &Spec) -> Result<()> {
    anyhow::ensure!(
        !name.trim().is_empty(),
        crate::i18n::tr("Report name is required.")
    );
    conn.execute(
        "INSERT INTO reports (name, spec) VALUES (?1, ?2) ON CONFLICT(name) DO UPDATE SET spec = excluded.spec",
        params![name.trim(), serde_json::to_string(spec)?],
    )?;
    Ok(())
}

pub fn delete(conn: &Connection, name: &str) -> Result<()> {
    conn.execute("DELETE FROM reports WHERE name = ?", [name])?;
    Ok(())
}

/// Saved reports; entries that no longer parse are skipped rather than failing the list.
pub fn saved(conn: &Connection) -> Result<Vec<(String, Spec)>> {
    let mut stmt = conn.prepare("SELECT name, spec FROM reports ORDER BY name")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (name, json) = row?;
        if let Ok(spec) = serde_json::from_str(&json) {
            out.push((name, spec));
        }
    }
    Ok(out)
}

pub fn export_csv(rows: &[Row], path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut w =
        csv::Writer::from_path(path).with_context(|| format!("writing {}", path.display()))?;
    w.write_record(["group", "income", "expense", "net"])?;
    for r in rows {
        w.write_record([
            r.key.clone(),
            crate::money::format(r.income).replace(' ', ""),
            crate::money::format(r.expense).replace(' ', ""),
            crate::money::format(r.income - r.expense).replace(' ', ""),
        ])?;
    }
    w.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn fixture() -> (Connection, Vec<crate::db::Category>) {
        let conn = crate::db::open_in_memory().unwrap();
        let cats = crate::db::categories(&conn).unwrap();
        let id = |n: &str| cats.iter().find(|c| c.name == n).unwrap().id;
        for (d, amt, cat) in [
            (date!(2026 - 01 - 05), 5000_00, "Salary"),
            (date!(2026 - 01 - 06), 300_00, "Food & groceries"),
            (date!(2026 - 01 - 20), 1500_00, "Rent / mortgage"),
            (date!(2026 - 02 - 05), 5000_00, "Salary"),
            (date!(2026 - 02 - 07), 200_00, "Food & groceries"),
        ] {
            crate::ledger::add(&conn, d, amt, id(cat), "").unwrap();
        }
        (conn, cats)
    }

    fn spec(kind: Kind, ids: Vec<i64>, group_by: GroupBy) -> Spec {
        Spec {
            from: "2026-01-01".into(),
            to: "2026-12-31".into(),
            kind,
            category_ids: ids,
            group_by,
        }
    }

    #[test]
    fn by_month_and_category() {
        let (conn, cats) = fixture();
        let rows = run(&conn, &spec(Kind::All, vec![], GroupBy::Month)).unwrap();
        assert_eq!(
            rows,
            vec![
                Row {
                    key: "2026-01".into(),
                    income: 5000_00,
                    expense: 1800_00
                },
                Row {
                    key: "2026-02".into(),
                    income: 5000_00,
                    expense: 200_00
                },
            ]
        );
        let rows = run(&conn, &spec(Kind::Expense, vec![], GroupBy::Category)).unwrap();
        assert_eq!(
            rows[0],
            Row {
                key: "Rent / mortgage".into(),
                income: 0,
                expense: 1500_00
            }
        );
        assert_eq!(rows.len(), 2);
        let food = cats
            .iter()
            .find(|c| c.name == "Food & groceries")
            .unwrap()
            .id;
        let rows = run(&conn, &spec(Kind::All, vec![food], GroupBy::Category)).unwrap();
        assert_eq!(
            rows,
            vec![Row {
                key: "Food & groceries".into(),
                income: 0,
                expense: 500_00
            }]
        );
    }

    #[test]
    fn save_load_export() {
        let (conn, _) = fixture();
        let s = spec(Kind::All, vec![], GroupBy::Month);
        save(&conn, "Mine", &s).unwrap();
        assert_eq!(saved(&conn).unwrap(), vec![("Mine".to_string(), s.clone())]);
        let path = std::env::temp_dir().join(format!("hba-test-{}.csv", std::process::id()));
        export_csv(&run(&conn, &s).unwrap(), &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert!(text.contains("2026-01,5000.00,1800.00,3200.00"), "{text}");
        delete(&conn, "Mine").unwrap();
        assert!(saved(&conn).unwrap().is_empty());
        assert_eq!(builtin(date!(2026 - 12 - 18)).len(), 4);
    }
}
