//! SQLite storage in the per-user OS data folder (survives removing the app binary).

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::PathBuf;

/// Append-only: each entry upgrades the schema by one `user_version`. Never edit a shipped entry.
const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE categories (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('income', 'expense')),
    grp TEXT NOT NULL,
    UNIQUE (name, kind)
);
CREATE TABLE recurring (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    amount INTEGER NOT NULL CHECK (amount > 0),
    category_id INTEGER NOT NULL REFERENCES categories(id),
    interval TEXT NOT NULL CHECK (interval IN ('weekly', 'monthly', 'quarterly', 'yearly')),
    start_date TEXT NOT NULL,
    posted INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE transactions (
    id INTEGER PRIMARY KEY,
    date TEXT NOT NULL,
    amount INTEGER NOT NULL CHECK (amount > 0),
    category_id INTEGER NOT NULL REFERENCES categories(id),
    note TEXT NOT NULL DEFAULT '',
    recurring_id INTEGER REFERENCES recurring(id) ON DELETE SET NULL
);
CREATE INDEX ix_transactions_date ON transactions(date);
CREATE TABLE budgets (
    category_id INTEGER PRIMARY KEY REFERENCES categories(id),
    amount INTEGER NOT NULL CHECK (amount >= 0)
);
CREATE TABLE reports (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, spec TEXT NOT NULL);

INSERT INTO categories (name, kind, grp) VALUES
    ('Salary', 'income', 'income'),
    ('Freelance / business', 'income', 'income'),
    ('Benefits', 'income', 'income'),
    ('Other income', 'income', 'income'),
    ('Food & groceries', 'expense', 'food'),
    ('Rent / mortgage', 'expense', 'housing'),
    ('Electricity', 'expense', 'housing'),
    ('Gas & heating', 'expense', 'housing'),
    ('Water & waste', 'expense', 'housing'),
    ('Household & furnishings', 'expense', 'housing'),
    ('Phone & internet', 'expense', 'communication'),
    ('Transport & fuel', 'expense', 'transport'),
    ('Health & pharmacy', 'expense', 'health'),
    ('Clothing', 'expense', 'clothing'),
    ('Subscriptions & streaming', 'expense', 'recreation'),
    ('Recreation & culture', 'expense', 'recreation'),
    ('Restaurants & takeaway', 'expense', 'restaurants'),
    ('Education', 'expense', 'education'),
    ('Insurance', 'expense', 'insurance'),
    ('Other expenses', 'expense', 'other'),
    ('Savings & investments', 'expense', 'savings');
"#];

/// `HBA_DATA_DIR` overrides the location (portable installs, testing without touching real data).
pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("HBA_DATA_DIR") {
        return Ok(dir.into());
    }
    let dirs = directories::ProjectDirs::from("", "", "HbA")
        .context("cannot determine the user data folder")?;
    Ok(dirs.data_dir().to_path_buf())
}

/// Opens (creating if needed) the user's database and brings its schema up to date.
pub fn open_default() -> Result<Connection> {
    let dir = data_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    init(Connection::open(dir.join("hba.sqlite3"))?)
}

pub fn open_in_memory() -> Result<Connection> {
    init(Connection::open_in_memory()?)
}

fn init(mut conn: Connection) -> Result<Connection> {
    // The GUI and a background `hba mcp` process may write at the same time: wait, don't fail.
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        // One transaction per step: a failed upgrade leaves the previous version intact.
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(conn)
}

pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM settings WHERE key = ?", [key], |r| {
            r.get(0)
        })
        .optional()?)
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Category {
    pub id: i64,
    pub name: String,
    pub income: bool,
    pub group: String,
}

pub fn categories(conn: &Connection) -> Result<Vec<Category>> {
    let mut stmt = conn
        .prepare("SELECT id, name, kind = 'income', grp FROM categories ORDER BY kind DESC, id")?;
    let rows = stmt.query_map([], |r| {
        Ok(Category {
            id: r.get(0)?,
            name: r.get(1)?,
            income: r.get(2)?,
            group: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_seeds_and_reopens() {
        let conn = open_in_memory().unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
        let cats = categories(&conn).unwrap();
        assert!(cats.iter().any(|c| c.income && c.name == "Salary"));
        assert!(cats.iter().any(|c| !c.income && c.name == "Electricity"));
        // Re-running init on a migrated DB is a no-op.
        let conn = init(conn).unwrap();
        assert_eq!(categories(&conn).unwrap().len(), cats.len());
        set_setting(&conn, "k", "a").unwrap();
        set_setting(&conn, "k", "b").unwrap();
        assert_eq!(get_setting(&conn, "k").unwrap().as_deref(), Some("b"));
    }
}
