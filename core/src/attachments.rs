//! Receipts and documents attached to postings, copied into the data folder.
//!
//! Files live flat in one folder (`<data_dir>/attachments/` by default) under a unique stored name
//! `<transaction id>-<timestamp>-<sanitised original name>`. Every function takes that folder
//! explicitly and never reads, writes or deletes anything outside it.

use crate::err::{ensure, error, Context, Result};
use crate::i18n::tr;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const MAX_BYTES: u64 = 25 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub id: i64,
    pub transaction_id: i64,
    /// The original file name, for display.
    pub file_name: String,
    pub stored_name: String,
    /// ISO date the file was attached.
    pub added: String,
}

pub fn default_dir() -> Result<PathBuf> {
    Ok(crate::db::data_dir()?.join("attachments"))
}

/// Keeps letters, digits, `.`, `-` and `_` (others become `_`), drops leading dots and caps the
/// length, keeping the extension. The result is never empty and has no path separators.
pub fn sanitize(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_start_matches('.');
    let (stem, ext) = match clean.rfind('.') {
        Some(i) if i > 0 => (&clean[..i], &clean[i..]),
        _ => (clean, ""),
    };
    let stem: String = stem.chars().take(80).collect();
    let ext: String = ext.chars().take(16).collect();
    if stem.is_empty() {
        format!("file{ext}")
    } else {
        format!("{stem}{ext}")
    }
}

/// A stored name we created: a plain file name, so joining it to the folder stays inside it.
fn is_safe(stored: &str) -> bool {
    !stored.is_empty()
        && !stored.starts_with('.')
        && !stored.contains(['/', '\\', ':', '\0'])
        && Path::new(stored).file_name() == Some(stored.as_ref())
}

fn stored_path(dir: &Path, stored: &str) -> Result<PathBuf> {
    ensure!(is_safe(stored), "unsafe attachment name {stored:?}");
    Ok(dir.join(stored))
}

/// Copies `source` into `dir` and attaches it to posting `transaction_id`. Returns the new id.
pub fn add(conn: &Connection, dir: &Path, transaction_id: i64, source: &Path) -> Result<i64> {
    let meta = fs::metadata(source).map_err(|_| error!(tr("File not found.")))?;
    ensure!(meta.is_file(), tr("Only files can be attached."));
    ensure!(
        meta.len() <= MAX_BYTES,
        tr("The file is too large (max 25 MB).")
    );
    let file_name = source
        .file_name()
        .context(tr("File not found."))?
        .to_string_lossy()
        .into_owned();
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let clean = sanitize(&file_name);
    let mut counter = 0u32;
    let (stored, mut out) = loop {
        let stored = if counter == 0 {
            format!("{transaction_id}-{stamp}-{clean}")
        } else {
            format!("{transaction_id}-{stamp}{counter}-{clean}")
        };
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(&stored))
        {
            Ok(f) => break (stored, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && counter < 1000 => counter += 1,
            Err(e) => return Err(error!(e).context(format!("creating {stored}"))),
        }
    };
    let path = dir.join(&stored);
    let copied = fs::File::open(source)
        .and_then(|mut f| io::copy(&mut f, &mut out))
        .map_err(|e| error!(e).context(format!("copying {}", source.display())));
    drop(out);
    let inserted = copied.and_then(|_| {
        conn.execute(
            "INSERT INTO attachments (transaction_id, file_name, stored_name) VALUES (?1, ?2, ?3)",
            params![transaction_id, file_name, stored],
        )
        .map_err(|e| error!(e).context(tr("This posting no longer exists.")))
    });
    if let Err(e) = inserted {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(conn.last_insert_rowid())
}

/// Attachments of a posting, oldest first.
pub fn list(conn: &Connection, transaction_id: i64) -> Result<Vec<Attachment>> {
    let mut stmt = conn.prepare(
        "SELECT id, transaction_id, file_name, stored_name, added FROM attachments
         WHERE transaction_id = ? ORDER BY id",
    )?;
    let rows = stmt
        .query_map([transaction_id], |r| {
            Ok(Attachment {
                id: r.get(0)?,
                transaction_id: r.get(1)?,
                file_name: r.get(2)?,
                stored_name: r.get(3)?,
                added: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Number of attachments per posting id (postings without any are absent), for ledger icons.
pub fn counts(conn: &Connection) -> Result<HashMap<i64, i64>> {
    let mut stmt =
        conn.prepare("SELECT transaction_id, COUNT(*) FROM attachments GROUP BY transaction_id")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

fn stored_name(conn: &Connection, id: i64) -> Result<String> {
    conn.query_row(
        "SELECT stored_name FROM attachments WHERE id = ?",
        [id],
        |r| r.get(0),
    )
    .optional()?
    .context(tr("This attachment no longer exists."))
}

/// Where attachment `id`'s file is (it may have been removed by hand).
pub fn path_of(conn: &Connection, dir: &Path, id: i64) -> Result<PathBuf> {
    stored_path(dir, &stored_name(conn, id)?)
}

/// Removes the attachment row and its file. If the file can't be removed (e.g. open elsewhere),
/// the row is still gone and [`cleanup_orphans`] removes the file later.
pub fn delete(conn: &Connection, dir: &Path, id: i64) -> Result<()> {
    let path = path_of(conn, dir, id)?;
    conn.execute("DELETE FROM attachments WHERE id = ?", [id])?;
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(error!(e).context(format!("removing {}", path.display())))
        }
        _ => Ok(()),
    }
}

/// Deletes rows whose posting is gone and files in `dir` without a row (files of deleted
/// postings: the rows cascade, the files stay). Returns how many rows and files were removed.
/// shortcut: a file being attached right now by another process (copied, row not yet inserted)
/// would be removed too; only run this at startup or on demand.
pub fn cleanup_orphans(conn: &Connection, dir: &Path) -> Result<usize> {
    let mut removed = conn.execute(
        "DELETE FROM attachments WHERE transaction_id NOT IN (SELECT id FROM transactions)",
        [],
    )?;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(removed),
        Err(e) => return Err(error!(e).context(format!("reading {}", dir.display()))),
    };
    let known: std::collections::HashSet<String> = conn
        .prepare("SELECT stored_name FROM attachments")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for entry in entries {
        let entry = entry?;
        // DirEntry::file_type doesn't follow symlinks: only plain files directly in `dir`.
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !known.contains(&name) {
            fs::remove_file(entry.path())
                .with_context(|| format!("removing {}", entry.path().display()))?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dates::ymd;

    /// A fresh folder per test (tests run in parallel).
    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hba-att-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn posting(conn: &Connection) -> i64 {
        crate::ledger::add(conn, ymd(2026, 1, 1), 100, 5, "").unwrap()
    }

    #[test]
    fn sanitises_names() {
        assert_eq!(sanitize("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize("..\\..\\boot.ini"), "_.._boot.ini");
        assert_eq!(sanitize(".."), "file");
        assert_eq!(sanitize(".hidden"), "hidden");
        assert_eq!(sanitize("faktura łódź 1/2.PDF"), "faktura_łódź_1_2.PDF");
        assert_eq!(sanitize(""), "file");
        assert_eq!(sanitize(&format!("{}.jpg", "a".repeat(300))).len(), 84);
        assert!(!is_safe("../x") && !is_safe("a\\b") && !is_safe(".x") && !is_safe(""));
        assert!(is_safe("1-2-a.pdf"));
    }

    #[test]
    fn add_list_delete() {
        let root = temp("add");
        let dir = root.join("attachments");
        let src = root.join("receipt (1).pdf");
        fs::write(&src, b"%PDF").unwrap();
        let conn = crate::db::open_in_memory().unwrap();
        let tx = posting(&conn);

        let a = add(&conn, &dir, tx, &src).unwrap();
        let b = add(&conn, &dir, tx, &src).unwrap();
        let all = list(&conn, tx).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].file_name, "receipt (1).pdf");
        assert!(all[0].stored_name.starts_with(&format!("{tx}-")));
        assert!(all[0].stored_name.ends_with("-receipt__1_.pdf"));
        assert_ne!(all[0].stored_name, all[1].stored_name);
        assert_eq!(counts(&conn).unwrap(), HashMap::from([(tx, 2)]));
        let path = path_of(&conn, &dir, a).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"%PDF");

        delete(&conn, &dir, a).unwrap();
        assert!(!path.exists());
        assert_eq!(list(&conn, tx).unwrap().len(), 1);
        assert!(path_of(&conn, &dir, a).is_err());

        // refused: missing file, folder, unknown posting (copy removed again)
        assert!(add(&conn, &dir, tx, &root.join("nope.pdf")).is_err());
        assert!(add(&conn, &dir, tx, &dir).is_err());
        assert!(add(&conn, &dir, 999, &src).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        // a tampered stored name can't point outside the folder
        conn.execute(
            "UPDATE attachments SET stored_name = '../receipt (1).pdf' WHERE id = ?",
            [b],
        )
        .unwrap();
        assert!(path_of(&conn, &dir, b).is_err());
        assert!(delete(&conn, &dir, b).is_err());
        assert!(src.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn too_large_file_refused() {
        let root = temp("big");
        let src = root.join("big.bin");
        fs::File::create(&src)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        let conn = crate::db::open_in_memory().unwrap();
        let tx = posting(&conn);
        let err = add(&conn, &root.join("attachments"), tx, &src).unwrap_err();
        assert_eq!(err.to_string(), "The file is too large (max 25 MB).");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn orphan_cleanup() {
        let root = temp("orphans");
        let dir = root.join("attachments");
        let src = root.join("a.jpg");
        fs::write(&src, b"x").unwrap();
        let conn = crate::db::open_in_memory().unwrap();
        assert_eq!(cleanup_orphans(&conn, &dir).unwrap(), 0, "no folder yet");
        let keep = posting(&conn);
        let gone = posting(&conn);
        let kept = add(&conn, &dir, keep, &src).unwrap();
        add(&conn, &dir, gone, &src).unwrap();
        fs::write(dir.join("stray.txt"), b"x").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();

        crate::ledger::delete(&conn, gone).unwrap(); // row cascades, file stays
        assert_eq!(cleanup_orphans(&conn, &dir).unwrap(), 2);
        let left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap()).collect();
        assert_eq!(left.len(), 2, "kept file and the subfolder");
        assert!(path_of(&conn, &dir, kept).unwrap().exists());
        assert!(src.exists(), "nothing outside the folder is touched");
        assert_eq!(cleanup_orphans(&conn, &dir).unwrap(), 0);
        fs::remove_dir_all(&root).unwrap();
    }
}
