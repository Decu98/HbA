//! SQLite storage in the per-user OS data folder (survives removing the app binary).

use crate::err::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::PathBuf;

/// Append-only: each entry upgrades the schema by one `user_version`. Never edit a shipped entry.
const MIGRATIONS: &[&str] = &[
    r#"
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
"#,
    // v2: subcategories (one level, `parent_id`), savings goals / investments and their contributions.
    r#"
ALTER TABLE categories ADD COLUMN parent_id INTEGER REFERENCES categories(id);
CREATE INDEX ix_categories_parent ON categories(parent_id);
CREATE TABLE goals (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    target INTEGER NOT NULL CHECK (target > 0),
    target_date TEXT,
    current_value INTEGER CHECK (current_value IS NULL OR current_value >= 0),
    created TEXT NOT NULL DEFAULT (date('now'))
);
CREATE TABLE goal_contributions (
    id INTEGER PRIMARY KEY,
    goal_id INTEGER NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    date TEXT NOT NULL,
    amount INTEGER NOT NULL CHECK (amount != 0),
    note TEXT NOT NULL DEFAULT '',
    transaction_id INTEGER REFERENCES transactions(id) ON DELETE SET NULL
);
CREATE INDEX ix_goal_contributions_goal ON goal_contributions(goal_id);
"#,
];

/// `HBA_DATA_DIR` overrides the location (portable installs, testing without touching real data).
pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("HBA_DATA_DIR") {
        return Ok(dir.into());
    }
    platform_data_dir().context("cannot determine the user data folder")
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Same locations the `directories` crate used, so existing data is found:
/// Windows `%APPDATA%\HbA\data`, macOS `~/Library/Application Support/HbA`,
/// Linux `$XDG_DATA_HOME/hba` or `~/.local/share/hba`.
fn platform_data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(env_dir("APPDATA")?.join("HbA").join("data"))
    } else if cfg!(target_os = "macos") {
        Some(env_dir("HOME")?.join("Library/Application Support/HbA"))
    } else {
        let base =
            env_dir("XDG_DATA_HOME").or_else(|| Some(env_dir("HOME")?.join(".local/share")))?;
        Some(base.join("hba"))
    }
}

/// Where CSV exports go: `<Documents>/HbA`, falling back to the data folder.
/// shortcut: Windows uses `%USERPROFILE%\Documents` and Linux reads `XDG_DOCUMENTS_DIR` from the
/// environment only, so a relocated Documents folder (e.g. OneDrive) is not followed; the status
/// bar always shows the full path. Use SHGetKnownFolderPath / user-dirs.dirs if that matters.
pub fn exports_dir() -> Result<PathBuf> {
    let documents = if cfg!(windows) {
        env_dir("USERPROFILE").map(|h| h.join("Documents"))
    } else {
        env_dir("XDG_DOCUMENTS_DIR").or_else(|| env_dir("HOME").map(|h| h.join("Documents")))
    };
    match documents.filter(|d| d.is_dir()) {
        Some(d) => Ok(d.join("HbA")),
        None => Ok(data_dir()?.join("exports")),
    }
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
    /// Set for subcategories (one level deep).
    pub parent_id: Option<i64>,
    /// "Parent › Child" for subcategories, otherwise the name (English source names; translate
    /// each part with `i18n::tr_path`).
    pub path: String,
}

/// Separator between a category and its subcategory in display paths.
pub const PATH_SEPARATOR: &str = " › ";

/// SQL expression for a category's display path; needs `c` (category) and `p` (LEFT JOINed parent).
pub const PATH_SQL: &str = "CASE WHEN p.id IS NULL THEN c.name ELSE p.name || ' › ' || c.name END";

/// All categories: income first, each parent followed by its subcategories.
pub fn categories(conn: &Connection) -> Result<Vec<Category>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT c.id, c.name, c.kind = 'income', c.grp, c.parent_id, {PATH_SQL}
         FROM categories c LEFT JOIN categories p ON p.id = c.parent_id
         ORDER BY c.kind DESC, COALESCE(c.parent_id, c.id), c.parent_id IS NOT NULL, c.id"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok(Category {
            id: r.get(0)?,
            name: r.get(1)?,
            income: r.get(2)?,
            group: r.get(3)?,
            parent_id: r.get(4)?,
            path: r.get(5)?,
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
