//! SQLite connection setup and schema migrations (tracked with `PRAGMA user_version`).

use std::path::Path;

use rusqlite::Connection;

/// Each entry upgrades the schema by one version. Never edit a shipped entry; append.
const MIGRATIONS: &[&str] = &[
    // v1: library
    r#"
    CREATE TABLE books (
        id             INTEGER PRIMARY KEY,
        hash           TEXT    NOT NULL UNIQUE,
        format         TEXT    NOT NULL,
        title          TEXT    NOT NULL,
        author         TEXT    NOT NULL DEFAULT '',
        file_path      TEXT    NOT NULL,
        file_size      INTEGER NOT NULL DEFAULT 0,
        file_mtime     INTEGER NOT NULL DEFAULT 0,
        source         TEXT    NOT NULL,
        cover_path     TEXT,
        added_at       INTEGER NOT NULL,
        last_opened_at INTEGER,
        progress       REAL    NOT NULL DEFAULT 0,
        finished_at    INTEGER
    );
    CREATE INDEX books_file_path ON books(file_path);
    CREATE TABLE watched_folders (
        id   INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE
    );
    "#,
    // v2: reading positions (locators, never page numbers)
    r#"
    CREATE TABLE positions (
        book_id    INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
        locator    TEXT    NOT NULL,
        updated_at INTEGER NOT NULL
    );
    "#,
    // v3: which metadata reader last looked at a book (1 = PDF support), so
    // books without a usable cover aren't re-rendered on every start.
    r#"
    ALTER TABLE books ADD COLUMN meta_version INTEGER NOT NULL DEFAULT 0;
    "#,
    // v4: highlights, notes and bookmarks, anchored by locators. The text and
    // chapter title are kept too: for panels and export, and to find a
    // highlight again if the book's text shifts.
    r#"
    CREATE TABLE annotations (
        id            INTEGER PRIMARY KEY,
        book_id       INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
        kind          TEXT    NOT NULL,
        locator_start TEXT    NOT NULL,
        locator_end   TEXT    NOT NULL,
        color         TEXT,
        text_snapshot TEXT    NOT NULL DEFAULT '',
        note          TEXT    NOT NULL DEFAULT '',
        chapter       TEXT    NOT NULL DEFAULT '',
        created_at    INTEGER NOT NULL,
        updated_at    INTEGER NOT NULL
    );
    CREATE INDEX annotations_book ON annotations(book_id);
    "#,
];

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

pub fn open_in_memory() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // WAL lets the UI read while background workers import.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let current: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i + 1)?;
        tx.commit()?;
        tracing::info!(version = i + 1, "database migrated");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_to_latest_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        drop(open(&path).unwrap());
        let conn = open(&path).unwrap();
        let v: usize = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, MIGRATIONS.len());
    }
}
