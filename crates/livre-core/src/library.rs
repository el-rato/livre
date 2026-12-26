//! The book library: importing, indexing watched folders, metadata, covers, queries.
//!
//! One `Library` owns one SQLite connection. It is `Send` but not `Sync`: the UI
//! thread keeps one, and each background worker opens its own (WAL mode).

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::AppPaths;
use crate::db;
use crate::locator::Locator;

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io error on {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("unsupported file type: {0}")]
    Unsupported(PathBuf),
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> LibraryError + '_ {
    move |source| LibraryError::Io {
        path: path.to_path_buf(),
        source,
    }
}

pub type Result<T> = std::result::Result<T, LibraryError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Epub,
    Pdf,
}

impl Format {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "epub" => Some(Self::Epub),
            "pdf" => Some(Self::Pdf),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Epub => "epub",
            Self::Pdf => "pdf",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "pdf" { Self::Pdf } else { Self::Epub }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Copied into Livre's own library folder.
    Import,
    /// Indexed in place inside a watched folder.
    Watch,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Watch => "watch",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Book {
    pub id: i64,
    pub hash: String,
    pub format: Format,
    pub title: String,
    pub author: String,
    pub file_path: PathBuf,
    pub source: Source,
    pub cover_path: Option<PathBuf>,
    pub added_at: i64,
    pub last_opened_at: Option<i64>,
    pub progress: f64,
    /// Read to the end, and not started again since.
    pub finished: bool,
    /// Whether this PDF shows its pages rather than its text; the reader's
    /// settings decide when `None`.
    pub as_pages: Option<bool>,
}

/// How long a removed book can be brought back.
pub const KEEP_REMOVED_DAYS: i64 = 30;

#[derive(Debug, Clone, PartialEq)]
pub enum ImportOutcome {
    Added(Book),
    /// Same content already in the library.
    Duplicate(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// Last opened, else date added; newest first.
    #[default]
    Recent,
    Title,
    Author,
}

/// Books by how far they have been read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shelf {
    #[default]
    All,
    Unread,
    Reading,
    Finished,
}

impl Shelf {
    fn clause(self) -> &'static str {
        match self {
            Self::All => "1",
            Self::Unread => "last_opened_at IS NULL",
            Self::Reading => READING,
            Self::Finished => FINISHED,
        }
    }
}

/// A finished book is being read again once its progress goes back.
const FINISHED: &str = "(finished_at IS NOT NULL AND progress >= 0.97)";
const READING: &str = "(last_opened_at IS NOT NULL AND (finished_at IS NULL OR progress < 0.97))";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub search: String,
    pub sort: Sort,
    pub shelf: Shelf,
    pub format: Option<Format>,
}

const BOOK_COLUMNS: &str = "id, hash, format, title, author, file_path, source, cover_path, \
                            added_at, last_opened_at, progress, \
                            (finished_at IS NOT NULL AND progress >= 0.97), as_pages";

fn book_from_row(r: &Row<'_>) -> rusqlite::Result<Book> {
    Ok(Book {
        id: r.get(0)?,
        hash: r.get(1)?,
        format: Format::parse(&r.get::<_, String>(2)?),
        title: r.get(3)?,
        author: r.get(4)?,
        file_path: PathBuf::from(r.get::<_, String>(5)?),
        source: if r.get::<_, String>(6)? == "watch" {
            Source::Watch
        } else {
            Source::Import
        },
        cover_path: r.get::<_, Option<String>>(7)?.map(PathBuf::from),
        added_at: r.get(8)?,
        last_opened_at: r.get(9)?,
        progress: r.get(10)?,
        finished: r.get(11)?,
        as_pages: r.get(12)?,
    })
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub struct Library {
    pub(crate) conn: Connection,
    paths: AppPaths,
}

impl Library {
    pub fn open(paths: &AppPaths) -> Result<Self> {
        Ok(Self {
            conn: db::open(&paths.database_file())?,
            paths: paths.clone(),
        })
    }

    /// Copy a book into the library folder and add it.
    pub fn import(&self, src: &Path) -> Result<ImportOutcome> {
        self.add(src, Source::Import, None)
    }

    /// The same, for a file that doesn't say (well) what it is.
    pub fn import_as(&self, src: &Path, title: &str, author: &str) -> Result<ImportOutcome> {
        self.add(src, Source::Import, Some((title, author)))
    }

    /// Add a book that lives in a watched folder, leaving it where it is.
    /// Cheap when the file is already indexed and unchanged.
    pub fn index_in_place(&self, src: &Path) -> Result<ImportOutcome> {
        self.add(src, Source::Watch, None)
    }

    fn add(
        &self,
        src: &Path,
        source: Source,
        named: Option<(&str, &str)>,
    ) -> Result<ImportOutcome> {
        let format = Format::from_path(src).ok_or_else(|| LibraryError::Unsupported(src.into()))?;
        let (size, mtime) = file_stamp(src)?;
        let src_str = src.to_string_lossy();

        if source == Source::Watch {
            let known: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM books WHERE file_path = ?1 AND file_size = ?2 AND file_mtime = ?3",
                    params![src_str, size, mtime],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = known {
                return Ok(ImportOutcome::Duplicate(id));
            }
        }

        let hash = hash_file(src)?;
        let existing: Option<(i64, String, String, String, String)> = self
            .conn
            .query_row(
                "SELECT id, source, file_path, title, author FROM books WHERE hash = ?1",
                [&hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        if let Some((id, existing_source, existing_path, title, author)) = existing {
            // Added again after being removed: it comes back as it was.
            let restored = source == Source::Import && self.restore(id)?;
            let outcome = |lib: &Self| -> Result<ImportOutcome> {
                match lib.get(id)? {
                    Some(book) if restored => Ok(ImportOutcome::Added(book)),
                    _ => Ok(ImportOutcome::Duplicate(id)),
                }
            };
            // Its file went missing and it's being added again: take this
            // copy, keeping the book's place, notes and progress.
            if source == Source::Import && !Path::new(&existing_path).exists() {
                let file_path = self.copy_into_library(src, &title, &author, format)?;
                let (size, mtime) = file_stamp(&file_path)?;
                self.conn.execute(
                    "UPDATE books SET file_path = ?2, file_size = ?3, file_mtime = ?4, \
                     source = 'import' WHERE id = ?1",
                    params![id, file_path.to_string_lossy(), size, mtime],
                )?;
                tracing::info!(id, %title, "missing book file restored");
                return outcome(self);
            }
            // A watched file that moved or was touched: follow it.
            if source == Source::Watch
                && existing_source == "watch"
                && (existing_path != src_str || !Path::new(&existing_path).exists())
            {
                self.conn.execute(
                    "UPDATE books SET file_path = ?2, file_size = ?3, file_mtime = ?4 WHERE id = ?1",
                    params![id, src_str, size, mtime],
                )?;
            }
            return outcome(self);
        }

        let mut meta = extract_metadata(format, src);
        if let Some((title, author)) = named {
            meta.title = Some(title.to_string());
            meta.authors = vec![author.to_string()];
        }
        let title = meta
            .title
            .clone()
            .unwrap_or_else(|| title_from_file_name(src));
        let author = meta.authors.join(", ");

        let file_path = match source {
            Source::Import => self.copy_into_library(src, &title, &author, format)?,
            Source::Watch => src.to_path_buf(),
        };
        let cover_path = meta.cover.and_then(|bytes| self.save_cover(&hash, &bytes));
        let added_at = now();

        self.conn.execute(
            "INSERT INTO books (hash, format, title, author, file_path, file_size, file_mtime, \
             source, cover_path, added_at, meta_version) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1)",
            params![
                hash,
                format.as_str(),
                title,
                author,
                file_path.to_string_lossy(),
                size,
                mtime,
                source.as_str(),
                cover_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                added_at,
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        tracing::info!(id, %title, ?source, "book added");

        Ok(ImportOutcome::Added(Book {
            id,
            hash,
            format,
            title,
            author,
            file_path,
            source,
            cover_path,
            added_at,
            last_opened_at: None,
            progress: 0.0,
            finished: false,
            as_pages: None,
        }))
    }

    /// Give PDFs added before PDF support their first-page cover, and their
    /// embedded title and author where they still carry the file-name ones.
    /// Returns how many books changed.
    pub fn backfill_pdfs(&self) -> Result<usize> {
        let rows: Vec<(i64, String, String, String, String)> = self
            .conn
            .prepare(
                "SELECT id, hash, title, author, file_path FROM books \
                 WHERE format = 'pdf' AND cover_path IS NULL AND meta_version < 1",
            )?
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut changed = 0;
        for (id, hash, title, author, file) in rows {
            let path = Path::new(&file);
            if !path.exists() {
                continue; // maybe a drive that isn't plugged in: try again later
            }
            let meta = extract_metadata(Format::Pdf, path);
            self.conn
                .execute("UPDATE books SET meta_version = 1 WHERE id = ?1", [id])?;
            let Some(cover) = meta.cover.and_then(|bytes| self.save_cover(&hash, &bytes)) else {
                continue;
            };
            let named_after_file = title == title_from_file_name(path);
            let title = match meta.title {
                Some(t) if named_after_file => t,
                _ => title,
            };
            let author = if author.is_empty() {
                meta.authors.join(", ")
            } else {
                author
            };
            self.conn.execute(
                "UPDATE books SET cover_path = ?2, title = ?3, author = ?4 WHERE id = ?1",
                params![id, cover.to_string_lossy(), title, author],
            )?;
            changed += 1;
        }
        if changed > 0 {
            tracing::info!(changed, "PDF covers and titles filled in");
        }
        Ok(changed)
    }

    fn copy_into_library(
        &self,
        src: &Path,
        title: &str,
        author: &str,
        format: Format,
    ) -> Result<PathBuf> {
        let author_dir = sanitize_component(if author.is_empty() {
            "Unknown Author"
        } else {
            author
        });
        let dir = self.paths.library().join(author_dir);
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;

        let stem = sanitize_component(title);
        let ext = format.as_str();
        let mut dest = dir.join(format!("{stem}.{ext}"));
        let mut n = 2;
        while dest.exists() {
            dest = dir.join(format!("{stem} ({n}).{ext}"));
            n += 1;
        }
        fs::copy(src, &dest).map_err(io_err(&dest))?;
        Ok(dest)
    }

    /// Decode, shrink and store a cover thumbnail. Failures are logged, not fatal.
    fn save_cover(&self, hash: &str, bytes: &[u8]) -> Option<PathBuf> {
        let result = (|| -> std::result::Result<PathBuf, Box<dyn std::error::Error>> {
            let img = image::load_from_memory(bytes)?;
            let thumb = img.thumbnail(480, 720).to_rgb8();
            let path = self.paths.covers().join(format!("{hash}.jpg"));
            let file = fs::File::create(&path)?;
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(file, 88);
            encoder.encode_image(&thumb)?;
            Ok(path)
        })();
        result
            .inspect_err(|err| tracing::warn!(%err, hash, "could not save cover"))
            .ok()
    }

    /// Books without a cover, for which none was looked for yet.
    pub fn wanting_cover(&self) -> Result<Vec<Book>> {
        self.select_where("cover_path IS NULL AND cover_asked = 0", 10_000)
    }

    /// A cover was looked for: don't ask again on our own.
    pub fn cover_asked(&self, id: i64) -> Result<()> {
        self.conn
            .execute("UPDATE books SET cover_asked = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Give a book another cover. `name` tells this picture from others, as
    /// covers are remembered by their file. False if it isn't a picture.
    pub fn set_cover(&self, id: i64, name: &str, picture: &[u8]) -> Result<bool> {
        let Some(book) = self.get(id)? else {
            return Ok(false);
        };
        let file = format!("{}-{name}", book.hash);
        let Some(path) = self.save_cover(&file, picture) else {
            return Ok(false);
        };
        self.replace_cover(&book, Some(&path))?;
        Ok(true)
    }

    /// Back to the cover in the book's own file, or none if it has none.
    pub fn reset_cover(&self, id: i64) -> Result<()> {
        let Some(book) = self.get(id)? else {
            return Ok(());
        };
        let own = self.own_cover(&book);
        let path = own.and_then(|bytes| self.save_cover(&book.hash, &bytes));
        self.replace_cover(&book, path.as_deref())
    }

    /// The cover it came with is no cover: as if it had none.
    pub fn drop_cover(&self, id: i64) -> Result<()> {
        let Some(book) = self.get(id)? else {
            return Ok(());
        };
        self.replace_cover(&book, None)?;
        self.conn
            .execute("UPDATE books SET cover_asked = 0 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The cover in the book's own file.
    pub fn own_cover(&self, book: &Book) -> Option<Vec<u8>> {
        extract_metadata(book.format, &book.file_path).cover
    }

    fn replace_cover(&self, book: &Book, path: Option<&Path>) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET cover_path = ?2, cover_asked = 1 WHERE id = ?1",
            params![book.id, path.map(|p| p.to_string_lossy().into_owned())],
        )?;
        if let Some(old) = &book.cover_path
            && Some(old.as_path()) != path
            && old.starts_with(self.paths.covers())
        {
            let _ = fs::remove_file(old);
        }
        Ok(())
    }

    /// Read this PDF as pages, or as text, whatever the settings say.
    pub fn set_as_pages(&self, id: i64, pages: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET as_pages = ?2 WHERE id = ?1",
            params![id, pages],
        )?;
        Ok(())
    }

    /// This is free book number `number`: Project Gutenberg's, or a textbook
    /// (`Textbook::is`).
    pub fn set_free_number(&self, id: i64, number: u32) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET gutenberg = ?2 WHERE id = ?1",
            params![id, number],
        )?;
        Ok(())
    }

    /// The free books in the library, by number.
    pub fn free_numbers(&self) -> Result<HashMap<u32, i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT gutenberg, id FROM books WHERE gutenberg IS NOT NULL AND removed_at IS NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get(&self, id: i64) -> Result<Option<Book>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {BOOK_COLUMNS} FROM books WHERE id = ?1"),
                [id],
                book_from_row,
            )
            .optional()?)
    }

    pub fn list(&self, query: &Query) -> Result<Vec<Book>> {
        let order = match query.sort {
            Sort::Recent => "COALESCE(last_opened_at, added_at) DESC, id DESC",
            Sort::Title => "title COLLATE NOCASE, author COLLATE NOCASE",
            Sort::Author => "author = '', author COLLATE NOCASE, title COLLATE NOCASE",
        };
        let pattern = format!("%{}%", escape_like(query.search.trim()));
        let format = query.format.map(Format::as_str);
        let shelf = query.shelf.clause();
        let sql = format!(
            "SELECT {BOOK_COLUMNS} FROM books \
             WHERE removed_at IS NULL AND {shelf} \
               AND (?1 IS NULL OR format = ?1) \
               AND (title LIKE ?2 ESCAPE '\\' OR author LIKE ?2 ESCAPE '\\') \
             ORDER BY {order}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![format, pattern], book_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn recently_added(&self, limit: usize) -> Result<Vec<Book>> {
        self.select_where("1 ORDER BY added_at DESC, id DESC", limit)
    }

    pub fn continue_reading(&self, limit: usize) -> Result<Vec<Book>> {
        self.select_where(&format!("{READING} ORDER BY last_opened_at DESC"), limit)
    }

    pub(crate) fn select_where(&self, clause: &str, limit: usize) -> Result<Vec<Book>> {
        let sql = format!(
            "SELECT {BOOK_COLUMNS} FROM books WHERE removed_at IS NULL AND {clause} LIMIT ?1"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([limit as i64], book_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn count(&self) -> Result<usize> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM books WHERE removed_at IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize)
    }

    pub fn mark_opened(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET last_opened_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    /// Put a book on the finished shelf without reading it here.
    pub fn set_finished(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET finished_at = ?2, progress = 1, \
             last_opened_at = COALESCE(last_opened_at, ?2) WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    /// As if it had never been opened: from the first page. Highlights stay.
    pub fn set_unread(&self, id: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM positions WHERE book_id = ?1", [id])?;
        tx.execute(
            "UPDATE books SET finished_at = NULL, progress = 0, last_opened_at = NULL \
             WHERE id = ?1",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Take a book out of the library. Its file, place and highlights are
    /// kept until `purge_removed`, so `restore` brings back all of it.
    pub fn remove(&self, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE books SET removed_at = ?2 WHERE id = ?1 AND removed_at IS NULL",
            params![id, now()],
        )?;
        Ok(n > 0)
    }

    /// Undo `remove`; false if the book wasn't removed.
    pub fn restore(&self, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE books SET removed_at = NULL WHERE id = ?1 AND removed_at IS NOT NULL",
            [id],
        )?;
        Ok(n > 0)
    }

    /// Removed books that can still be brought back, latest first, with the
    /// time they were removed.
    pub fn removed(&self) -> Result<Vec<(Book, i64)>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {BOOK_COLUMNS}, removed_at FROM books \
             WHERE removed_at IS NOT NULL ORDER BY removed_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map([], |r| Ok((book_from_row(r)?, r.get("removed_at")?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Delete a removed book for good, with Livre's own copy of its file.
    /// Files in watched folders are never touched, and those books only stay
    /// hidden. False if there was nothing to delete.
    pub fn delete_removed(&self, id: i64) -> Result<bool> {
        let file: Option<String> = self
            .conn
            .query_row(
                "SELECT file_path FROM books \
                 WHERE id = ?1 AND removed_at IS NOT NULL AND source = 'import'",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(file) = file.map(PathBuf::from) else {
            return Ok(false);
        };
        // Only ever inside Livre's own folder.
        if file.starts_with(self.paths.library()) {
            match fs::remove_file(&file) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => {
                    return Err(io_err(&file)(err));
                }
                _ => {}
            }
            // The author's folder, if that was the last book in it.
            if let Some(dir) = file.parent().filter(|d| *d != self.paths.library()) {
                let _ = fs::remove_dir(dir);
            }
        }
        self.delete_row(id)?;
        Ok(true)
    }

    /// Delete the books removed more than `KEEP_REMOVED_DAYS` ago.
    pub fn purge_removed(&self) -> Result<usize> {
        let before = now() - KEEP_REMOVED_DAYS * 24 * 3600;
        let mut n = 0;
        for (book, removed_at) in self.removed()? {
            if removed_at < before && self.delete_removed(book.id)? {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Remember where the reader is in a book. `progress` is 0..=1 through the whole book.
    pub fn save_position(&self, id: i64, locator: &Locator, progress: f64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO positions (book_id, locator, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(book_id) DO UPDATE SET locator = ?2, updated_at = ?3",
            params![id, locator.to_string(), now()],
        )?;
        tx.execute(
            "UPDATE books SET progress = ?2 WHERE id = ?1",
            params![id, progress.clamp(0.0, 1.0)],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The saved reading position, if any (an unparsable one counts as none).
    pub fn position(&self, id: i64) -> Result<Option<Locator>> {
        let text: Option<String> = self
            .conn
            .query_row(
                "SELECT locator FROM positions WHERE book_id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text.and_then(|t| t.parse().ok()))
    }

    /// Forget watched books whose file is gone. Returns how many were removed.
    pub fn prune_missing(&self) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, file_path FROM books WHERE source = 'watch'")?;
        let gone: Vec<i64> = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(|r| r.ok())
            .filter(|(_, path)| !Path::new(path).exists())
            .map(|(id, _)| id)
            .collect();
        for id in &gone {
            self.delete_row(*id)?;
        }
        Ok(gone.len())
    }

    fn delete_row(&self, id: i64) -> Result<()> {
        let cover: Option<Option<String>> = self
            .conn
            .query_row("SELECT cover_path FROM books WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        self.conn.execute("DELETE FROM books WHERE id = ?1", [id])?;
        if let Some(Some(cover)) = cover {
            let _ = fs::remove_file(cover);
        }
        Ok(())
    }

    pub fn watched_folders(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM watched_folders ORDER BY path COLLATE NOCASE")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(PathBuf::from)
            .collect())
    }

    /// Returns false if the folder was already watched.
    pub fn add_watched_folder(&self, path: &Path) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO watched_folders (path) VALUES (?1)",
            [path.to_string_lossy()],
        )?;
        Ok(n > 0)
    }

    /// Stop watching a folder and forget the books that were indexed from it.
    pub fn remove_watched_folder(&self, path: &Path) -> Result<usize> {
        self.conn.execute(
            "DELETE FROM watched_folders WHERE path = ?1",
            [path.to_string_lossy()],
        )?;
        let mut stmt = self
            .conn
            .prepare("SELECT id, file_path FROM books WHERE source = 'watch'")?;
        let inside: Vec<i64> = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(|r| r.ok())
            .filter(|(_, p)| Path::new(p).starts_with(path))
            .map(|(id, _)| id)
            .collect();
        for id in &inside {
            self.delete_row(*id)?;
        }
        Ok(inside.len())
    }
}

/// All EPUB and PDF files under `dir`, recursively (hidden folders skipped).
pub fn scan_folder(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            if ft.is_dir() && !hidden {
                stack.push(path);
            } else if ft.is_file() && Format::from_path(&path).is_some() {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[derive(Default)]
struct Extracted {
    title: Option<String>,
    authors: Vec<String>,
    cover: Option<Vec<u8>>,
}

fn extract_metadata(format: Format, path: &Path) -> Extracted {
    match format {
        Format::Epub => match livre_epub::read_metadata(path) {
            Ok(m) => Extracted {
                title: m.title,
                authors: m.authors,
                cover: m.cover.map(|c| c.data),
            },
            Err(err) => {
                tracing::warn!(?path, %err, "could not read EPUB metadata");
                Extracted::default()
            }
        },
        Format::Pdf => match livre_pdf::read_metadata(path) {
            Ok(m) => Extracted {
                title: m.title.filter(|t| plausible_pdf_title(t)),
                authors: m.authors,
                cover: m.cover_png,
            },
            Err(err) => {
                tracing::warn!(?path, %err, "could not read PDF metadata");
                Extracted::default()
            }
        },
    }
}

/// Many PDFs carry junk titles from the tool that made them ("Microsoft
/// Word - draft3.docx", "untitled", a bare file name); the file name does better.
fn plausible_pdf_title(title: &str) -> bool {
    let lower = title.trim().to_lowercase();
    let junk = [
        "untitled",
        "title",
        "document",
        "microsoft word",
        "untitled document",
    ];
    !(lower.len() < 2
        || junk.contains(&lower.as_str())
        || lower.starts_with("microsoft word - ")
        || [
            ".doc", ".docx", ".pdf", ".tex", ".dvi", ".indd", ".odt", ".pages", ".rtf",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext)))
}

fn file_stamp(path: &Path) -> Result<(i64, i64)> {
    let meta = fs::metadata(path).map_err(io_err(path))?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok((meta.len() as i64, mtime))
}

fn hash_file(path: &Path) -> Result<String> {
    let file = fs::File::open(path).map_err(io_err(path))?;
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(BufReader::new(file))
        .map_err(io_err(path))?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// "the_great-gatsby" → "The Great Gatsby"
fn title_from_file_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let words: Vec<String> = stem
        .split(['_', '-', ' ', '.'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Untitled".into()
    } else {
        words.join(" ")
    }
}

/// Make a string safe as one path component on Windows (the strictest of our
/// platforms, so a library folder can move between OSes), and keep it short.
fn sanitize_component(name: &str) -> String {
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let mut s: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect();
    s = s.trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        s = "Untitled".into();
    }
    if RESERVED.contains(&s.to_ascii_uppercase().as_str()) {
        s.push('_');
    }
    s
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn library() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path().join("data")).unwrap();
        let lib = Library::open(&paths).unwrap();
        (dir, lib)
    }

    fn png_bytes() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(20, 30, image::Rgb([200, 80, 40]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn write_epub(path: &Path, title: &str, author: &str, with_cover: bool) {
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
        )
        .unwrap();
        let cover_item = if with_cover {
            r#"<item id="c" href="cover.png" media-type="image/png" properties="cover-image"/>"#
        } else {
            ""
        };
        zip.start_file("content.opf", opts).unwrap();
        write!(
            zip,
            r#"<package xmlns:dc="http://purl.org/dc/elements/1.1/"><metadata><dc:title>{title}</dc:title><dc:creator>{author}</dc:creator></metadata><manifest>{cover_item}</manifest></package>"#
        )
        .unwrap();
        if with_cover {
            zip.start_file("cover.png", opts).unwrap();
            zip.write_all(&png_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn import_copies_extracts_metadata_and_cover() {
        let (dir, lib) = library();
        let src = dir.path().join("whatever.epub");
        write_epub(&src, "Emma", "Jane Austen", true);

        let ImportOutcome::Added(book) = lib.import(&src).unwrap() else {
            panic!("expected Added")
        };
        assert_eq!(book.title, "Emma");
        assert_eq!(book.author, "Jane Austen");
        assert_eq!(book.source, Source::Import);
        assert!(book.file_path.ends_with("Jane Austen/Emma.epub"));
        assert!(book.file_path.exists());
        assert!(book.cover_path.as_ref().unwrap().exists());
        assert_eq!(lib.count().unwrap(), 1);
    }

    #[test]
    fn reading_position_round_trip_updates_progress() {
        let (dir, lib) = library();
        let src = dir.path().join("p.epub");
        write_epub(&src, "Persuasion", "Jane Austen", false);
        let ImportOutcome::Added(book) = lib.import(&src).unwrap() else {
            panic!("expected Added")
        };
        assert_eq!(lib.position(book.id).unwrap(), None);
        let loc = Locator::Epub {
            spine: 2,
            offset: 512,
        };
        lib.save_position(book.id, &loc, 0.25).unwrap();
        lib.save_position(book.id, &loc, 0.4).unwrap();
        assert_eq!(lib.position(book.id).unwrap(), Some(loc));
        assert!((lib.get(book.id).unwrap().unwrap().progress - 0.4).abs() < 1e-9);
    }

    #[test]
    fn adding_a_book_again_restores_its_missing_file() {
        let (dir, lib) = library();
        let src = dir.path().join("m.epub");
        write_epub(&src, "Mansfield Park", "Jane Austen", false);
        let ImportOutcome::Added(book) = lib.import(&src).unwrap() else {
            panic!("expected Added")
        };
        let loc = Locator::Epub {
            spine: 3,
            offset: 40,
        };
        lib.save_position(book.id, &loc, 0.3).unwrap();
        fs::remove_file(&book.file_path).unwrap();

        assert_eq!(lib.import(&src).unwrap(), ImportOutcome::Duplicate(book.id));
        let again = lib.get(book.id).unwrap().unwrap();
        assert!(again.file_path.exists(), "the copy is back");
        assert_eq!(
            lib.position(book.id).unwrap(),
            Some(loc),
            "the place is kept"
        );
        assert_eq!(lib.count().unwrap(), 1);
    }

    #[test]
    fn same_content_is_a_duplicate() {
        let (dir, lib) = library();
        let a = dir.path().join("a.epub");
        write_epub(&a, "Emma", "Jane Austen", false);
        let b = dir.path().join("copy of a.epub");
        fs::copy(&a, &b).unwrap();

        let ImportOutcome::Added(book) = lib.import(&a).unwrap() else {
            panic!()
        };
        assert_eq!(lib.import(&b).unwrap(), ImportOutcome::Duplicate(book.id));
        assert_eq!(lib.count().unwrap(), 1);
    }

    #[test]
    fn same_title_gets_a_numbered_file_name() {
        let (dir, lib) = library();
        let a = dir.path().join("a.epub");
        let b = dir.path().join("b.epub");
        write_epub(&a, "Emma", "Jane Austen", false);
        write_epub(&b, "Emma", "Jane Austen", true); // different bytes
        lib.import(&a).unwrap();
        let ImportOutcome::Added(second) = lib.import(&b).unwrap() else {
            panic!()
        };
        assert!(second.file_path.ends_with("Jane Austen/Emma (2).epub"));
    }

    #[test]
    fn covers_can_be_changed_and_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = Library::open(&AppPaths::at(tmp.path().join("data")).unwrap()).unwrap();
        let mut ids = Vec::new();
        for (name, with_cover) in [("Plain", false), ("Fancy", true)] {
            let src = tmp.path().join(format!("{name}.epub"));
            write_epub(&src, name, "Ann Author", with_cover);
            let ImportOutcome::Added(book) = lib.import(&src).unwrap() else {
                panic!("not added");
            };
            ids.push(book.id);
        }
        let cover = |id: i64| lib.get(id).unwrap().unwrap().cover_path;
        let wanting = |lib: &Library| lib.wanting_cover().unwrap().len();
        assert_eq!(wanting(&lib), 1, "only the plain one");

        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(20, 30, image::Rgb([200, 10, 10]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let own = cover(ids[1]).unwrap();
        for id in &ids {
            assert!(lib.set_cover(*id, "ol42", &png).unwrap());
            assert!(cover(*id).unwrap().is_file());
        }
        assert_eq!(wanting(&lib), 0);
        assert!(!own.exists(), "the old picture is gone");
        assert!(!lib.set_cover(ids[0], "ol43", b"<html>").unwrap());
        assert!(
            cover(ids[0]).unwrap().is_file(),
            "kept when the new one is bad"
        );

        for id in &ids {
            lib.reset_cover(*id).unwrap();
        }
        assert_eq!(cover(ids[0]), None);
        assert_eq!(cover(ids[1]), Some(own.clone()));
        assert!(own.is_file());
        assert_eq!(wanting(&lib), 0, "asked for already");
    }

    #[test]
    fn remembers_free_books() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = Library::open(&AppPaths::at(tmp.path().join("data")).unwrap()).unwrap();
        let src = tmp.path().join("a.epub");
        write_epub(&src, "Emma", "Jane Austen", true);
        let ImportOutcome::Added(book) = lib.import(&src).unwrap() else {
            panic!("not added");
        };
        lib.set_free_number(book.id, 158).unwrap();
        assert_eq!(lib.free_numbers().unwrap().get(&158), Some(&book.id));
        lib.remove(book.id).unwrap();
        assert!(lib.free_numbers().unwrap().is_empty());
    }

    #[test]
    fn a_pdf_can_have_its_own_name_and_way_of_reading() {
        let (dir, lib) = library();
        let pdf = dir.path().join("1000000415.pdf");
        fs::write(&pdf, livre_pdf::testing::sample_pdf(2)).unwrap();
        let ImportOutcome::Added(b) = lib.import_as(&pdf, "Physics", "Ann Roe").unwrap() else {
            panic!()
        };
        assert_eq!((&*b.title, &*b.author), ("Physics", "Ann Roe"));
        assert!(b.cover_path.is_some());
        assert_eq!(b.as_pages, None);
        for pages in [true, false] {
            lib.set_as_pages(b.id, pages).unwrap();
            assert_eq!(lib.get(b.id).unwrap().unwrap().as_pages, Some(pages));
        }
    }

    #[test]
    fn pdf_gets_title_author_and_first_page_cover() {
        let (dir, lib) = library();
        let pdf = dir.path().join("scan_0001.pdf");
        fs::write(&pdf, livre_pdf::testing::sample_pdf(2)).unwrap();
        let ImportOutcome::Added(b) = lib.import(&pdf).unwrap() else {
            panic!()
        };
        assert_eq!(b.title, "Café Notes");
        assert!(
            b.author.contains("Ada Writer") && b.author.contains("Ben Writer"),
            "{}",
            b.author
        );
        let cover = b.cover_path.expect("a cover rendered from page 1");
        assert!(cover.exists());
    }

    #[test]
    fn backfill_gives_old_pdfs_covers_and_titles() {
        let (dir, lib) = library();
        let pdf = dir.path().join("cafe_notes.pdf");
        fs::write(&pdf, livre_pdf::testing::sample_pdf(1)).unwrap();
        lib.import(&pdf).unwrap();
        // As M1 stored it: no cover, title from the file name.
        lib.conn
            .execute(
                "UPDATE books SET cover_path = NULL, title = 'x', author = '', meta_version = 0",
                [],
            )
            .unwrap();
        let file: String = lib
            .conn
            .query_row("SELECT file_path FROM books", [], |r| r.get(0))
            .unwrap();
        let file_title = title_from_file_name(Path::new(&file));
        lib.conn
            .execute("UPDATE books SET title = ?1", [&file_title])
            .unwrap();

        assert_eq!(lib.backfill_pdfs().unwrap(), 1);
        let (title, author, cover): (String, String, Option<String>) = lib
            .conn
            .query_row("SELECT title, author, cover_path FROM books", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(title, "Café Notes");
        assert_eq!(author, "Ada Writer, Ben Writer");
        assert!(cover.is_some());
        assert_eq!(lib.backfill_pdfs().unwrap(), 0, "done once");
    }

    #[test]
    fn junk_pdf_titles_are_ignored() {
        for junk in [
            "Microsoft Word - draft3.docx",
            "untitled",
            "thesis.pdf",
            "x",
        ] {
            assert!(!plausible_pdf_title(junk), "{junk}");
        }
        assert!(plausible_pdf_title("Designing Data-Intensive Applications"));
    }

    #[test]
    fn pdf_and_broken_epub_fall_back_to_file_name() {
        let (dir, lib) = library();
        let pdf = dir.path().join("the_art-of_war.pdf");
        fs::write(&pdf, b"%PDF-1.4 fake").unwrap();
        let broken = dir.path().join("broken book.epub");
        fs::write(&broken, b"not a zip").unwrap();

        let ImportOutcome::Added(p) = lib.import(&pdf).unwrap() else {
            panic!()
        };
        assert_eq!(
            (p.title.as_str(), p.format),
            ("The Art Of War", Format::Pdf)
        );
        let ImportOutcome::Added(e) = lib.import(&broken).unwrap() else {
            panic!()
        };
        assert_eq!(e.title, "Broken Book");
        assert!(e.cover_path.is_none());
    }

    #[test]
    fn unsupported_extension_is_rejected() {
        let (dir, lib) = library();
        let txt = dir.path().join("notes.txt");
        fs::write(&txt, b"hi").unwrap();
        assert!(matches!(
            lib.import(&txt),
            Err(LibraryError::Unsupported(_))
        ));
    }

    #[test]
    fn watched_files_are_indexed_in_place_and_pruned() {
        let (dir, lib) = library();
        let folder = dir.path().join("Books");
        fs::create_dir_all(folder.join("sub")).unwrap();
        let f = folder.join("sub/Dune.epub");
        write_epub(&f, "Dune", "Frank Herbert", false);
        fs::write(folder.join("readme.txt"), b"x").unwrap();

        lib.add_watched_folder(&folder).unwrap();
        assert!(!lib.add_watched_folder(&folder).unwrap());
        let files = scan_folder(&folder);
        assert_eq!(files, vec![f.clone()]);

        let ImportOutcome::Added(book) = lib.index_in_place(&f).unwrap() else {
            panic!()
        };
        assert_eq!(book.file_path, f);
        // Unchanged file: fast path, no rehash.
        assert_eq!(
            lib.index_in_place(&f).unwrap(),
            ImportOutcome::Duplicate(book.id)
        );

        // Moved: path follows.
        let moved = folder.join("Dune moved.epub");
        fs::rename(&f, &moved).unwrap();
        lib.index_in_place(&moved).unwrap();
        assert_eq!(lib.get(book.id).unwrap().unwrap().file_path, moved);

        fs::remove_file(&moved).unwrap();
        assert_eq!(lib.prune_missing().unwrap(), 1);
        assert_eq!(lib.count().unwrap(), 0);
    }

    #[test]
    fn removing_a_watched_folder_forgets_its_books() {
        let (dir, lib) = library();
        let folder = dir.path().join("W");
        fs::create_dir_all(&folder).unwrap();
        let f = folder.join("x.epub");
        write_epub(&f, "X", "Y", false);
        lib.add_watched_folder(&folder).unwrap();
        lib.index_in_place(&f).unwrap();
        assert_eq!(lib.remove_watched_folder(&folder).unwrap(), 1);
        assert!(lib.watched_folders().unwrap().is_empty());
        assert!(f.exists(), "the user's file must never be deleted");
    }

    #[test]
    fn list_filters_sorts_and_searches() {
        let (dir, lib) = library();
        for (file, title, author) in [
            ("1.epub", "Middlemarch", "George Eliot"),
            ("2.epub", "Anna Karenina", "Leo Tolstoy"),
            ("3.epub", "Bleak House", "Charles Dickens"),
        ] {
            let p = dir.path().join(file);
            write_epub(&p, title, author, false);
            lib.import(&p).unwrap();
        }
        let pdf = dir.path().join("manual_100%.pdf");
        fs::write(&pdf, b"%PDF").unwrap();
        lib.import(&pdf).unwrap();

        let titles = |q: Query| -> Vec<String> {
            lib.list(&q).unwrap().into_iter().map(|b| b.title).collect()
        };
        assert_eq!(
            titles(Query {
                sort: Sort::Title,
                ..Default::default()
            }),
            ["Anna Karenina", "Bleak House", "Manual 100%", "Middlemarch"]
        );
        assert_eq!(
            titles(Query {
                sort: Sort::Author,
                format: Some(Format::Epub),
                ..Default::default()
            }),
            ["Bleak House", "Middlemarch", "Anna Karenina"]
        );
        assert_eq!(
            titles(Query {
                search: "tolst".into(),
                ..Default::default()
            }),
            ["Anna Karenina"]
        );
        // LIKE wildcards in the search box are literal.
        assert_eq!(
            titles(Query {
                search: "100%".into(),
                ..Default::default()
            }),
            ["Manual 100%"]
        );
        assert!(
            titles(Query {
                search: "%".into(),
                format: Some(Format::Epub),
                ..Default::default()
            })
            .is_empty()
        );
    }

    #[test]
    fn opening_moves_a_book_to_continue_reading() {
        let (dir, lib) = library();
        let p = dir.path().join("a.epub");
        write_epub(&p, "A", "B", false);
        let ImportOutcome::Added(book) = lib.import(&p).unwrap() else {
            panic!()
        };
        assert!(lib.continue_reading(10).unwrap().is_empty());
        lib.mark_opened(book.id).unwrap();
        assert_eq!(lib.continue_reading(10).unwrap()[0].id, book.id);
        assert_eq!(lib.recently_added(10).unwrap().len(), 1);
    }

    #[test]
    fn a_removed_book_can_come_back_as_it_was() {
        let (dir, lib) = library();
        let p = dir.path().join("a.epub");
        write_epub(&p, "A", "B", true);
        let ImportOutcome::Added(book) = lib.import(&p).unwrap() else {
            panic!()
        };
        let place: Locator = "epub:0:42".parse().unwrap();
        lib.mark_opened(book.id).unwrap();
        lib.save_position(book.id, &place, 0.4).unwrap();

        assert!(lib.remove(book.id).unwrap());
        assert!(!lib.remove(book.id).unwrap());
        assert_eq!(lib.count().unwrap(), 0);
        assert!(lib.list(&Query::default()).unwrap().is_empty());
        assert!(lib.continue_reading(9).unwrap().is_empty());
        assert!(lib.recently_added(9).unwrap().is_empty());
        assert_eq!(lib.removed().unwrap()[0].0.id, book.id);
        assert!(book.file_path.exists());

        // Undone, or added again: the same book with the same place.
        assert!(lib.restore(book.id).unwrap());
        assert_eq!(lib.count().unwrap(), 1);
        lib.remove(book.id).unwrap();
        let ImportOutcome::Added(again) = lib.import(&p).unwrap() else {
            panic!("not restored")
        };
        assert_eq!((again.id, again.progress), (book.id, 0.4));
        assert_eq!(lib.position(book.id).unwrap(), Some(place));
    }

    #[test]
    fn deleting_a_removed_book_deletes_only_our_copy() {
        let (dir, lib) = library();
        let p = dir.path().join("a.epub");
        write_epub(&p, "A", "B", true);
        let ImportOutcome::Added(book) = lib.import(&p).unwrap() else {
            panic!()
        };
        // Not while it's in the library.
        assert!(!lib.delete_removed(book.id).unwrap());
        assert!(book.file_path.exists());
        lib.remove(book.id).unwrap();
        assert_eq!(lib.purge_removed().unwrap(), 0); // too early
        lib.conn
            .execute("UPDATE books SET removed_at = removed_at - 31 * 86400", [])
            .unwrap();
        assert_eq!(lib.purge_removed().unwrap(), 1);
        assert!(!book.file_path.exists());
        assert!(!book.cover_path.unwrap().exists());
        assert!(p.exists());
        assert!(lib.removed().unwrap().is_empty());
    }

    #[test]
    fn a_removed_watched_book_stays_away_and_keeps_its_file() {
        let (dir, lib) = library();
        let p = dir.path().join("a.epub");
        write_epub(&p, "A", "B", false);
        let ImportOutcome::Added(book) = lib.index_in_place(&p).unwrap() else {
            panic!()
        };
        lib.remove(book.id).unwrap();
        assert!(!lib.delete_removed(book.id).unwrap());
        // The next scan finds the file, but the book was sent away.
        assert_eq!(
            lib.index_in_place(&p).unwrap(),
            ImportOutcome::Duplicate(book.id)
        );
        assert_eq!(lib.count().unwrap(), 0);
        assert!(p.exists());
        assert!(lib.restore(book.id).unwrap());
        assert_eq!(lib.count().unwrap(), 1);
    }

    #[test]
    fn shelves() {
        let (dir, lib) = library();
        let ids: Vec<i64> = ["A", "B", "C"]
            .iter()
            .map(|t| {
                let p = dir.path().join(format!("{t}.epub"));
                write_epub(&p, t, "X", false);
                match lib.import(&p).unwrap() {
                    ImportOutcome::Added(b) => b.id,
                    ImportOutcome::Duplicate(_) => panic!(),
                }
            })
            .collect();
        let on = |shelf| -> Vec<i64> {
            let q = Query {
                shelf,
                sort: Sort::Title,
                ..Default::default()
            };
            lib.list(&q).unwrap().iter().map(|b| b.id).collect()
        };
        lib.mark_opened(ids[1]).unwrap();
        lib.set_finished(ids[2]).unwrap();
        assert_eq!(on(Shelf::All), ids);
        assert_eq!(on(Shelf::Unread), [ids[0]]);
        assert_eq!(on(Shelf::Reading), [ids[1]]);
        assert_eq!(on(Shelf::Finished), [ids[2]]);
        assert!(lib.get(ids[2]).unwrap().unwrap().finished);
        lib.set_unread(ids[2]).unwrap();
        assert_eq!(on(Shelf::Unread), [ids[0], ids[2]]);
        assert!(!lib.get(ids[2]).unwrap().unwrap().finished);
    }

    #[test]
    fn sanitizes_windows_names() {
        assert_eq!(
            sanitize_component("What? A: \"Story\"."),
            "What_ A_ _Story_"
        );
        assert_eq!(sanitize_component("con"), "con_");
        assert_eq!(sanitize_component("   "), "Untitled");
        assert_eq!(sanitize_component(&"x".repeat(200)).len(), 80);
    }

    #[test]
    fn titles_from_file_names() {
        assert_eq!(
            title_from_file_name(Path::new("the_great-gatsby.epub")),
            "The Great Gatsby"
        );
        assert_eq!(title_from_file_name(Path::new("___.pdf")), "Untitled");
    }
}
