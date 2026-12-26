//! SQLite connection setup and schema migrations (tracked with `PRAGMA user_version`).

use std::path::Path;
use std::sync::{Mutex, PoisonError};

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
    // v5: AI answers (keyed by a hash of feature, model and prompt) and a
    // monthly usage counter.
    r#"
    CREATE TABLE ai_cache (
        key        TEXT    PRIMARY KEY,
        book_id    INTEGER REFERENCES books(id) ON DELETE CASCADE,
        feature    TEXT    NOT NULL,
        response   TEXT    NOT NULL,
        model      TEXT    NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE ai_usage (
        month         TEXT    PRIMARY KEY,
        requests      INTEGER NOT NULL DEFAULT 0,
        input_tokens  INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0
    );
    "#,
    // v6: reading sessions, and the days the daily goal was met. Sessions
    // outlive their book: the time was still spent reading.
    r#"
    CREATE TABLE sessions (
        id             INTEGER PRIMARY KEY,
        book_id        INTEGER REFERENCES books(id) ON DELETE SET NULL,
        day            INTEGER NOT NULL,
        started_at     INTEGER NOT NULL,
        ended_at       INTEGER NOT NULL,
        seconds_active INTEGER NOT NULL,
        pages_turned   INTEGER NOT NULL,
        speed_seconds  REAL    NOT NULL,
        speed_fraction REAL    NOT NULL
    );
    CREATE INDEX sessions_day ON sessions(day);
    CREATE INDEX sessions_book ON sessions(book_id);
    CREATE TABLE goal_days (
        day INTEGER PRIMARY KEY
    );
    "#,
    // v7: books taken out of the library. They are kept for a while, so that
    // removing one can be undone; a watched book stays listed as removed for
    // as long as its file is there, or the next scan would add it again.
    r#"
    ALTER TABLE books ADD COLUMN removed_at INTEGER;
    "#,
    // v8: the book's number at Project Gutenberg, if it came from there, and
    // whether a cover was looked for online (1), so that it's asked only once.
    r#"
    ALTER TABLE books ADD COLUMN gutenberg INTEGER;
    ALTER TABLE books ADD COLUMN cover_asked INTEGER NOT NULL DEFAULT 0;
    "#,
    // v9: how this PDF is read: its pages (1), its text (0), or as the
    // settings say (NULL). (`gutenberg` now holds textbooks' numbers too.)
    r#"
    ALTER TABLE books ADD COLUMN as_pages INTEGER;
    "#,
];

/// One connection sets up the database at a time: at startup the window and a
/// background import both open it, and SQLite reports "locked" at once (without
/// waiting) when two of them switch to WAL or upgrade the schema together.
static SETUP: Mutex<()> = Mutex::new(());

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let _setup = SETUP.lock().unwrap_or_else(PoisonError::into_inner);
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
    fn opening_a_new_database_from_many_threads() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| open(&path).unwrap());
                }
            });
        }
    }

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
