//! Categorisation rules: payee/note patterns that set a category (and optionally rename the payee).

use crate::err::{ensure, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection};
use std::collections::HashMap;

/// Values of `Rule::field`.
pub const FIELDS: [&str; 2] = ["payee", "note"];
/// Values of `Rule::op`.
pub const OPS: [&str; 3] = ["contains", "equals", "starts"];

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub id: i64,
    pub position: i64,
    /// "payee" or "note" (see FIELDS).
    pub field: String,
    /// "contains", "equals" or "starts" (see OPS).
    pub op: String,
    pub pattern: String,
    pub category_id: Option<i64>,
    pub set_payee: Option<String>,
}

/// Lowercase, Polish letters without diacritics, whitespace collapsed: the form patterns and
/// payees are compared in. Import ids hash this form too, so it must never change.
pub fn fold(s: &str) -> String {
    let folded: String = s
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'ą' => 'a',
            'ć' => 'c',
            'ę' => 'e',
            'ł' => 'l',
            'ń' => 'n',
            'ó' => 'o',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            c => c,
        })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Trimmed copy with an empty `set_payee` turned into None, or an error.
fn validated(r: &Rule) -> Result<Rule> {
    let mut r = r.clone();
    r.pattern = r.pattern.trim().to_string();
    r.set_payee = r
        .set_payee
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    ensure!(!r.pattern.is_empty(), tr("The pattern must not be empty."));
    ensure!(
        r.category_id.is_some() || r.set_payee.is_some(),
        tr("A rule must set a category or a payee.")
    );
    ensure!(
        FIELDS.contains(&r.field.as_str()) && OPS.contains(&r.op.as_str()),
        tr("Unknown rule field or operator.")
    );
    Ok(r)
}

/// All rules in the order they are applied.
pub fn list(conn: &Connection) -> Result<Vec<Rule>> {
    let mut stmt = conn.prepare(
        "SELECT id, position, field, op, pattern, category_id, set_payee
         FROM rules ORDER BY position, id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Rule {
            id: r.get(0)?,
            position: r.get(1)?,
            field: r.get(2)?,
            op: r.get(3)?,
            pattern: r.get(4)?,
            category_id: r.get(5)?,
            set_payee: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Adds a rule at the end of the list (its `id` and `position` are ignored); returns its id.
pub fn add(conn: &Connection, rule: &Rule) -> Result<i64> {
    let r = validated(rule)?;
    conn.execute(
        "INSERT INTO rules (position, field, op, pattern, category_id, set_payee)
         VALUES ((SELECT COALESCE(MAX(position), -1) + 1 FROM rules), ?1, ?2, ?3, ?4, ?5)",
        params![r.field, r.op, r.pattern, r.category_id, r.set_payee],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Replaces rule `rule.id` (its position is kept; use move_up/move_down).
pub fn update(conn: &Connection, rule: &Rule) -> Result<()> {
    let r = validated(rule)?;
    let changed = conn.execute(
        "UPDATE rules SET field = ?1, op = ?2, pattern = ?3, category_id = ?4, set_payee = ?5
         WHERE id = ?6",
        params![r.field, r.op, r.pattern, r.category_id, r.set_payee, r.id],
    )?;
    ensure!(changed == 1, tr("This rule no longer exists."));
    Ok(())
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM rules WHERE id = ?", [id])?;
    Ok(())
}

/// Swaps rule `id` with its neighbour `step` places away and renumbers every position, so ties
/// (equal positions) cannot make a move a no-op. Moving past either end does nothing.
fn shift(conn: &Connection, id: i64, step: isize) -> Result<()> {
    let mut ids: Vec<i64> = list(conn)?.into_iter().map(|r| r.id).collect();
    let i = ids
        .iter()
        .position(|&x| x == id)
        .ok_or_else(|| crate::error!(tr("This rule no longer exists.")))?;
    let Some(j) = i.checked_add_signed(step).filter(|&j| j < ids.len()) else {
        return Ok(());
    };
    ids.swap(i, j);
    let tx = conn.unchecked_transaction()?;
    for (pos, id) in ids.iter().enumerate() {
        tx.execute(
            "UPDATE rules SET position = ?1 WHERE id = ?2",
            params![pos as i64, id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn move_up(conn: &Connection, id: i64) -> Result<()> {
    shift(conn, id, -1)
}

pub fn move_down(conn: &Connection, id: i64) -> Result<()> {
    shift(conn, id, 1)
}

fn matches(rule: &Rule, payee: &str, note: &str) -> bool {
    let text = fold(if rule.field == "note" { note } else { payee });
    let pattern = fold(&rule.pattern);
    match rule.op.as_str() {
        "equals" => text == pattern,
        "starts" => text.starts_with(&pattern),
        _ => text.contains(&pattern),
    }
}

/// (category, new payee) from the first matching rule that sets each, case- and
/// diacritics-insensitively. `rules` must be in list order.
pub fn apply(rules: &[Rule], payee: &str, note: &str) -> (Option<i64>, Option<String>) {
    let mut category = None;
    let mut new_payee = None;
    for r in rules.iter().filter(|r| matches(r, payee, note)) {
        category = category.or(r.category_id);
        new_payee = new_payee.or_else(|| r.set_payee.clone());
        if category.is_some() && new_payee.is_some() {
            break;
        }
    }
    (category, new_payee)
}

/// Folded payee -> category ids of its postings, oldest first.
pub(crate) fn history(conn: &Connection) -> Result<HashMap<String, Vec<i64>>> {
    let mut stmt = conn.prepare(
        "SELECT payee, category_id FROM transactions WHERE payee != '' ORDER BY date, id",
    )?;
    let mut map: HashMap<String, Vec<i64>> = HashMap::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (payee, cat) = row?;
        map.entry(fold(&payee)).or_default().push(cat);
    }
    Ok(map)
}

/// The most frequent category, ties going to the most recently used; with only single uses
/// that is simply the last one.
pub(crate) fn pick(cats: &[i64]) -> Option<i64> {
    let mut stats: HashMap<i64, (usize, usize)> = HashMap::new(); // (count, last index)
    for (i, &c) in cats.iter().enumerate() {
        let s = stats.entry(c).or_default();
        *s = (s.0 + 1, i);
    }
    stats.into_iter().max_by_key(|&(_, s)| s).map(|(c, _)| c)
}

/// The category most past postings with the same (folded) payee used, if any.
pub fn suggest_from_history(conn: &Connection, payee: &str) -> Result<Option<i64>> {
    Ok(history(conn)?.get(&fold(payee)).and_then(|c| pick(c)))
}

/// Adds the rule "payee contains `payee` → `category_id`" at the end; returns its id.
pub fn create_from_posting(conn: &Connection, payee: &str, category_id: i64) -> Result<i64> {
    add(
        conn,
        &Rule {
            id: 0,
            position: 0,
            field: "payee".into(),
            op: "contains".into(),
            pattern: payee.into(),
            category_id: Some(category_id),
            set_payee: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;
    use crate::db::open_in_memory;
    use crate::ledger::{add_posting, Posting};

    fn cat(conn: &Connection, name: &str) -> i64 {
        crate::db::categories(conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == name)
            .unwrap()
            .id
    }

    fn rule(field: &str, op: &str, pattern: &str, cat: Option<i64>, payee: Option<&str>) -> Rule {
        Rule {
            id: 0,
            position: 0,
            field: field.into(),
            op: op.into(),
            pattern: pattern.into(),
            category_id: cat,
            set_payee: payee.map(String::from),
        }
    }

    #[test]
    fn polish_diacritics_fold() {
        assert_eq!(fold("  ŻABKA   Łódź  "), "zabka lodz");
        assert_eq!(fold("ĄĆĘŁŃÓŚŹŻ ąćęłńóśźż"), "acelnoszz acelnoszz");
        let r = [rule("payee", "contains", "zabka", Some(1), None)];
        assert_eq!(apply(&r, "Żabka Polska Sp. z o.o.", "").0, Some(1));
        let r = [rule("note", "starts", "Opłata", Some(2), None)];
        assert_eq!(apply(&r, "", "OPLATA za kartę").0, Some(2));
        assert_eq!(apply(&r, "", "Za opłatę").0, None);
    }

    #[test]
    fn first_match_wins_separately_for_category_and_payee() {
        let r = [
            rule("payee", "contains", "orlen", None, Some("Orlen")),
            rule("payee", "contains", "orl", Some(7), Some("Ignored")),
            rule("payee", "equals", "pkn orlen sa", Some(8), None),
        ];
        assert_eq!(
            apply(&r, "PKN ORLEN SA", ""),
            (Some(7), Some("Orlen".to_string()))
        );
        assert_eq!(apply(&r, "Lidl", ""), (None, None));
    }

    #[test]
    fn crud_validation_and_ordering() {
        let conn = open_in_memory().unwrap();
        let food = cat(&conn, "Food & groceries");
        let e = add(&conn, &rule("payee", "contains", "  ", Some(food), None)).unwrap_err();
        assert_eq!(e.to_string(), "The pattern must not be empty.");
        let e = add(&conn, &rule("payee", "contains", "x", None, Some(" "))).unwrap_err();
        assert_eq!(e.to_string(), "A rule must set a category or a payee.");
        assert!(add(&conn, &rule("amount", "contains", "x", Some(food), None)).is_err());

        let a = add(
            &conn,
            &rule("payee", "contains", " lidl ", Some(food), None),
        )
        .unwrap();
        let b = add(&conn, &rule("note", "equals", "x", None, Some("X"))).unwrap();
        let c = create_from_posting(&conn, "Biedronka", food).unwrap();
        let ids = |conn: &Connection| list(conn).unwrap().iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids(&conn), [a, b, c]);
        assert_eq!(list(&conn).unwrap()[0].pattern, "lidl");

        move_up(&conn, c).unwrap();
        assert_eq!(ids(&conn), [a, c, b]);
        move_up(&conn, a).unwrap(); // already first
        move_down(&conn, a).unwrap();
        assert_eq!(ids(&conn), [c, a, b]);
        move_down(&conn, b).unwrap(); // already last
        assert_eq!(ids(&conn), [c, a, b]);

        let mut r = list(&conn).unwrap()[1].clone();
        r.op = "starts".into();
        r.set_payee = Some("Lidl".into());
        update(&conn, &r).unwrap();
        assert_eq!(list(&conn).unwrap()[1], r);
        delete(&conn, a).unwrap();
        assert_eq!(ids(&conn), [c, b]);
        assert!(update(&conn, &r).is_err());
        assert!(move_up(&conn, a).is_err());
    }

    #[test]
    fn history_suggestion() {
        let conn = open_in_memory().unwrap();
        let food = cat(&conn, "Food & groceries");
        let home = cat(&conn, "Household & furnishings");
        let post = |day, cat, payee: &str| {
            let mut p = Posting::new(ymd(2026, 3, day), 10_00, cat, "");
            p.payee = payee.into();
            add_posting(&conn, &p).unwrap();
        };
        assert_eq!(suggest_from_history(&conn, "Biedronka").unwrap(), None);
        post(1, home, "Biedronka");
        assert_eq!(
            suggest_from_history(&conn, "biedronka").unwrap(),
            Some(home)
        );
        post(2, food, "BIEDRONKA");
        assert_eq!(
            suggest_from_history(&conn, "Biedronka").unwrap(),
            Some(food),
            "only single uses: the last one"
        );
        post(3, home, "Biedronka");
        post(4, food, "Biedronka");
        post(5, home, "Biedronka ");
        assert_eq!(
            suggest_from_history(&conn, "Biedronka").unwrap(),
            Some(home)
        );
    }
}
