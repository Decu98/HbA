//! Categories: user-defined categories with one level of subcategories.

use crate::err::{ensure, Context, Result};
use crate::i18n::{tr, trf};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

const MAX_NAME_CHARS: usize = 60;

/// Benchmark group keys a top-level EXPENSE category may use: every key in benchmarks::GROUPS plus "savings" (excluded from benchmarks). Income categories always use "income".
pub fn expense_groups() -> Vec<&'static str> {
    crate::benchmarks::GROUPS
        .iter()
        .map(|(key, _)| *key)
        .chain(["savings"])
        .collect()
}

struct Row {
    name: String,
    income: bool,
    group: String,
    parent_id: Option<i64>,
}

fn get(conn: &Connection, id: i64) -> Result<Row> {
    conn.query_row(
        "SELECT name, kind = 'income', grp, parent_id FROM categories WHERE id = ?",
        [id],
        |r| {
            Ok(Row {
                name: r.get(0)?,
                income: r.get(1)?,
                group: r.get(2)?,
                parent_id: r.get(3)?,
            })
        },
    )
    .optional()?
    .with_context(|| tr("This category no longer exists."))
}

fn has_children(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM categories WHERE parent_id = ?)",
        [id],
        |r| r.get(0),
    )?)
}

/// Trimmed, validated name; `except` is the category being renamed (it may keep its own name).
fn valid_name(conn: &Connection, name: &str, income: bool, except: Option<i64>) -> Result<String> {
    let name = name.trim();
    ensure!(!name.is_empty(), tr("Name is required."));
    ensure!(
        name.chars().count() <= MAX_NAME_CHARS,
        trf("A name can be at most {0} characters.", &[&MAX_NAME_CHARS])
    );
    ensure!(!name.contains('›'), tr("A name can't contain ›."));
    // Checked in Rust: SQLite's lower() only folds ASCII.
    let lower = name.to_lowercase();
    let mut stmt = conn.prepare("SELECT id, name FROM categories WHERE kind = ?")?;
    let mut rows = stmt.query([if income { "income" } else { "expense" }])?;
    while let Some(r) = rows.next()? {
        let (id, existing): (i64, String) = (r.get(0)?, r.get(1)?);
        ensure!(
            Some(id) == except || existing.to_lowercase() != lower,
            trf("A category named {0} already exists.", &[&name])
        );
    }
    Ok(name.to_string())
}

fn valid_expense_group(group: &str) -> Result<()> {
    ensure!(
        expense_groups().contains(&group),
        trf("Unknown group {0}.", &[&group])
    );
    Ok(())
}

/// Checks that `parent_id` can take `income`-kind subcategories; returns its group.
fn valid_parent(conn: &Connection, parent_id: i64, income: bool) -> Result<String> {
    let parent = get(conn, parent_id)?;
    ensure!(
        parent.parent_id.is_none(),
        tr("A subcategory can't have subcategories.")
    );
    ensure!(
        parent.income == income,
        tr("A subcategory must be of the same kind as its parent.")
    );
    Ok(parent.group)
}

/// Adds a category. With `parent_id`, it becomes a subcategory: the parent must exist, be top-level and of the same kind; the child inherits the parent's group (the `group` argument is ignored). Top-level income → group "income"; top-level expense → `group` must be one of expense_groups().
pub fn add(
    conn: &Connection,
    name: &str,
    income: bool,
    parent_id: Option<i64>,
    group: &str,
) -> Result<i64> {
    let group = match parent_id {
        Some(pid) => valid_parent(conn, pid, income)?,
        None if income => "income".to_string(),
        None => {
            valid_expense_group(group)?;
            group.to_string()
        }
    };
    let name = valid_name(conn, name, income, None)?;
    conn.execute(
        "INSERT INTO categories (name, kind, grp, parent_id) VALUES (?1, ?2, ?3, ?4)",
        params![
            name,
            if income { "income" } else { "expense" },
            group,
            parent_id
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Renames (same validation as add for the name).
pub fn rename(conn: &Connection, id: i64, name: &str) -> Result<()> {
    let row = get(conn, id)?;
    let name = valid_name(conn, name, row.income, Some(id))?;
    conn.execute(
        "UPDATE categories SET name = ?1 WHERE id = ?2",
        params![name, id],
    )?;
    Ok(())
}

/// Changes a top-level expense category's group and propagates it to its subcategories. Error for income or subcategories.
pub fn set_group(conn: &Connection, id: i64, group: &str) -> Result<()> {
    let row = get(conn, id)?;
    ensure!(
        !row.income && row.parent_id.is_none(),
        tr("Only top-level expense categories have a group.")
    );
    valid_expense_group(group)?;
    conn.execute(
        "UPDATE categories SET grp = ?1 WHERE id = ?2 OR parent_id = ?2",
        params![group, id],
    )?;
    Ok(())
}

/// Moves a category under another top-level parent of the same kind, or to top level with None. A category that has subcategories cannot become a subcategory. A moved subcategory takes the new parent's group; moving to top level keeps its current group.
pub fn set_parent(conn: &Connection, id: i64, parent_id: Option<i64>) -> Result<()> {
    let row = get(conn, id)?;
    match parent_id {
        Some(pid) => {
            ensure!(pid != id, tr("A category can't be its own parent."));
            let group = valid_parent(conn, pid, row.income)?;
            ensure!(
                !has_children(conn, id)?,
                tr("A category with subcategories can't become a subcategory.")
            );
            conn.execute(
                "UPDATE categories SET parent_id = ?1, grp = ?2 WHERE id = ?3",
                params![pid, group, id],
            )?;
        }
        None => {
            conn.execute("UPDATE categories SET parent_id = NULL WHERE id = ?", [id])?;
        }
    }
    Ok(())
}

/// Deletes a category, in one transaction. Subcategory: its postings, recurring payments are reassigned to the parent and its budget plan is ADDED to the parent's plan; returns the number of postings moved. Top-level: refused if it has subcategories ("Delete or move its subcategories first.") or is used by any posting or recurring payment ("{0} is still used by {1} posting(s).") — budget plan row is deleted. Unknown id → "This category no longer exists.".
pub fn delete(conn: &Connection, id: i64) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let row = get(&tx, id)?;
    let moved = match row.parent_id {
        Some(pid) => {
            let moved = tx.execute(
                "UPDATE transactions SET category_id = ?1 WHERE category_id = ?2",
                params![pid, id],
            )?;
            tx.execute(
                "UPDATE recurring SET category_id = ?1 WHERE category_id = ?2",
                params![pid, id],
            )?;
            tx.execute(
                "INSERT INTO budgets (category_id, amount)
                 SELECT ?1, amount FROM budgets WHERE category_id = ?2
                 ON CONFLICT(category_id) DO UPDATE SET amount = budgets.amount + excluded.amount",
                params![pid, id],
            )?;
            moved
        }
        None => {
            ensure!(
                !has_children(&tx, id)?,
                tr("Delete or move its subcategories first.")
            );
            // Recurring payments count too: each one would post to this category.
            let used: i64 = tx.query_row(
                "SELECT (SELECT COUNT(*) FROM transactions WHERE category_id = ?1)
                      + (SELECT COUNT(*) FROM recurring WHERE category_id = ?1)",
                [id],
                |r| r.get(0),
            )?;
            ensure!(
                used == 0,
                trf(
                    "{0} is still used by {1} posting(s).",
                    &[&tr(&row.name), &used]
                )
            );
            0
        }
    };
    tx.execute("DELETE FROM budgets WHERE category_id = ?", [id])?;
    tx.execute("DELETE FROM categories WHERE id = ?", [id])?;
    tx.commit()?;
    Ok(moved)
}

/// Number of postings per category id (categories without postings are absent).
pub fn usage(conn: &Connection) -> Result<HashMap<i64, i64>> {
    let mut stmt =
        conn.prepare("SELECT category_id, COUNT(*) FROM transactions GROUP BY category_id")?;
    let map = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;
    use crate::db::{categories, open_in_memory};

    fn id_of(conn: &Connection, name: &str) -> i64 {
        categories(conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == name)
            .unwrap()
            .id
    }

    fn err(r: Result<impl std::fmt::Debug>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn add_top_level_and_subcategory() {
        let conn = open_in_memory().unwrap();
        let food = id_of(&conn, "Food & groceries");
        let sub = add(&conn, "  Groceries ", false, Some(food), "ignored").unwrap();
        let cats = categories(&conn).unwrap();
        let at = cats.iter().position(|c| c.id == food).unwrap();
        let c = &cats[at + 1];
        assert_eq!(c.id, sub);
        assert_eq!(c.name, "Groceries");
        assert_eq!(c.group, "food");
        assert_eq!(c.parent_id, Some(food));
        assert_eq!(c.path, "Food & groceries › Groceries");

        let pets = add(&conn, "Pets", false, None, "other").unwrap();
        let bonus = add(&conn, "Bonus", true, None, "food").unwrap();
        let cats = categories(&conn).unwrap();
        let get = |id| cats.iter().find(|c| c.id == id).unwrap();
        assert_eq!(
            (get(pets).group.as_str(), get(pets).income),
            ("other", false)
        );
        assert_eq!(
            (get(bonus).group.as_str(), get(bonus).income),
            ("income", true)
        );
        assert!(add(&conn, "Pets 2", false, None, "nope").is_err());
        assert!(add(&conn, "Pets 3", false, None, "savings").is_ok());
    }

    #[test]
    fn add_rejects_bad_parents_and_names() {
        let conn = open_in_memory().unwrap();
        let food = id_of(&conn, "Food & groceries");
        let salary = id_of(&conn, "Salary");
        let sub = add(&conn, "Groceries", false, Some(food), "").unwrap();
        assert!(add(&conn, "Tips", true, Some(food), "").is_err());
        assert!(add(&conn, "Snacks", false, Some(salary), "").is_err());
        assert!(add(&conn, "Snacks", false, Some(sub), "").is_err());
        assert!(add(&conn, "Snacks", false, Some(9999), "").is_err());

        assert_eq!(
            err(add(&conn, "   ", false, None, "food")),
            "Name is required."
        );
        assert_eq!(
            err(add(&conn, "groceries", false, None, "food")),
            "A category named groceries already exists."
        );
        assert!(add(&conn, "a › b", false, None, "food").is_err());
        assert!(add(&conn, &"x".repeat(61), false, None, "food").is_err());
        assert!(add(&conn, &"x".repeat(60), false, None, "food").is_ok());
        // Unique per kind only.
        assert!(add(&conn, "Groceries", true, None, "").is_ok());
    }

    #[test]
    fn rename_and_set_group() {
        let conn = open_in_memory().unwrap();
        let food = id_of(&conn, "Food & groceries");
        let sub = add(&conn, "Groceries", false, Some(food), "").unwrap();
        rename(&conn, sub, "Supermarket").unwrap();
        rename(&conn, sub, "SUPERMARKET").unwrap(); // its own name, other case
        assert!(rename(&conn, sub, "clothing").is_err());
        assert_eq!(id_of(&conn, "SUPERMARKET"), sub);

        set_group(&conn, food, "other").unwrap();
        let cats = categories(&conn).unwrap();
        assert!(cats
            .iter()
            .filter(|c| c.id == food || c.id == sub)
            .all(|c| c.group == "other"));
        assert!(set_group(&conn, sub, "food").is_err());
        assert!(set_group(&conn, id_of(&conn, "Salary"), "food").is_err());
        assert!(set_group(&conn, food, "nope").is_err());
    }

    #[test]
    fn set_parent_both_ways() {
        let conn = open_in_memory().unwrap();
        let food = id_of(&conn, "Food & groceries");
        let rest = id_of(&conn, "Restaurants & takeaway");
        let salary = id_of(&conn, "Salary");
        set_parent(&conn, rest, Some(food)).unwrap();
        let group = |id| {
            categories(&conn)
                .unwrap()
                .into_iter()
                .find(|c| c.id == id)
                .unwrap()
        };
        assert_eq!(
            (group(rest).parent_id, group(rest).group),
            (Some(food), "food".into())
        );
        set_parent(&conn, rest, None).unwrap();
        assert_eq!(
            (group(rest).parent_id, group(rest).group),
            (None, "food".into())
        );

        let sub = add(&conn, "Groceries", false, Some(food), "").unwrap();
        assert!(set_parent(&conn, food, Some(rest)).is_err()); // has children
        assert!(set_parent(&conn, rest, Some(sub)).is_err()); // parent is a subcategory
        assert!(set_parent(&conn, rest, Some(salary)).is_err()); // kind mismatch
        assert!(set_parent(&conn, rest, Some(rest)).is_err());
        set_group(&conn, rest, "restaurants").unwrap();
        set_parent(&conn, sub, Some(rest)).unwrap();
        assert_eq!(group(sub).group, "restaurants");
    }

    #[test]
    fn delete_subcategory_moves_everything_to_parent() {
        let conn = open_in_memory().unwrap();
        let food = id_of(&conn, "Food & groceries");
        let sub = add(&conn, "Groceries", false, Some(food), "").unwrap();
        crate::ledger::add(&conn, ymd(2026, 1, 5), 10_00, sub, "").unwrap();
        crate::ledger::add(&conn, ymd(2026, 1, 6), 20_00, sub, "").unwrap();
        crate::ledger::add(&conn, ymd(2026, 1, 7), 5_00, food, "").unwrap();
        crate::recurring::add(&conn, "Box", 30_00, sub, "monthly", ymd(2026, 1, 1)).unwrap();
        crate::budget::set_plan(&conn, food, 100_00).unwrap();
        crate::budget::set_plan(&conn, sub, 50_00).unwrap();

        assert_eq!(delete(&conn, sub).unwrap(), 2);
        assert_eq!(usage(&conn).unwrap().get(&food), Some(&3));
        let recurring_cat: i64 = conn
            .query_row("SELECT category_id FROM recurring", [], |r| r.get(0))
            .unwrap();
        assert_eq!(recurring_cat, food);
        let plan: i64 = conn
            .query_row(
                "SELECT amount FROM budgets WHERE category_id = ?",
                [food],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plan, 150_00);
        assert!(!categories(&conn).unwrap().iter().any(|c| c.id == sub));
        assert_eq!(err(delete(&conn, sub)), "This category no longer exists.");
    }

    #[test]
    fn delete_top_level_rules() {
        let conn = open_in_memory().unwrap();
        let food = id_of(&conn, "Food & groceries");
        let clothing = id_of(&conn, "Clothing");
        let edu = id_of(&conn, "Education");
        let sub = add(&conn, "Groceries", false, Some(food), "").unwrap();
        assert_eq!(
            err(delete(&conn, food)),
            "Delete or move its subcategories first."
        );

        crate::ledger::add(&conn, ymd(2026, 1, 5), 10_00, clothing, "").unwrap();
        assert_eq!(
            err(delete(&conn, clothing)),
            "Clothing is still used by 1 posting(s)."
        );
        crate::recurring::add(&conn, "Course", 30_00, edu, "monthly", ymd(2026, 1, 1)).unwrap();
        assert!(delete(&conn, edu).is_err());

        delete(&conn, sub).unwrap();
        crate::budget::set_plan(&conn, food, 100_00).unwrap();
        assert_eq!(delete(&conn, food).unwrap(), 0);
        let plans: i64 = conn
            .query_row("SELECT COUNT(*) FROM budgets", [], |r| r.get(0))
            .unwrap();
        assert_eq!(plans, 0);
    }

    #[test]
    fn usage_counts_postings() {
        let conn = open_in_memory().unwrap();
        let food = id_of(&conn, "Food & groceries");
        let salary = id_of(&conn, "Salary");
        assert!(usage(&conn).unwrap().is_empty());
        crate::ledger::add(&conn, ymd(2026, 1, 5), 10_00, food, "").unwrap();
        crate::ledger::add(&conn, ymd(2026, 1, 6), 10_00, food, "").unwrap();
        crate::ledger::add(&conn, ymd(2026, 1, 6), 900_00, salary, "").unwrap();
        let u = usage(&conn).unwrap();
        assert_eq!(u.len(), 2);
        assert_eq!((u[&food], u[&salary]), (2, 1));
    }
}
