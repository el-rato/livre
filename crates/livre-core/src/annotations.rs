//! Highlights, notes and bookmarks. Anchored by locators (never page
//! numbers), with the marked text and chapter title kept alongside.

use std::fmt::Write as _;
use std::str::FromStr;

use rusqlite::{OptionalExtension, Row, params};

use crate::library::{Book, Library, Result, now};
use crate::locator::Locator;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationKind {
    /// Marked text, with an optional note.
    Highlight,
    /// A remembered page (`start` is its first position).
    Bookmark,
}

impl AnnotationKind {
    fn as_str(self) -> &'static str {
        match self {
            AnnotationKind::Highlight => "highlight",
            AnnotationKind::Bookmark => "bookmark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HighlightColor {
    Yellow,
    Green,
    Blue,
    Pink,
    Purple,
    /// Not a tint: a line under the text.
    Underline,
}

impl HighlightColor {
    pub const ALL: [HighlightColor; 6] = [
        HighlightColor::Yellow,
        HighlightColor::Green,
        HighlightColor::Blue,
        HighlightColor::Pink,
        HighlightColor::Purple,
        HighlightColor::Underline,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HighlightColor::Yellow => "yellow",
            HighlightColor::Green => "green",
            HighlightColor::Blue => "blue",
            HighlightColor::Pink => "pink",
            HighlightColor::Purple => "purple",
            HighlightColor::Underline => "underline",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&c| c == self).unwrap_or(0)
    }
}

impl FromStr for HighlightColor {
    type Err = ();
    fn from_str(s: &str) -> std::result::Result<Self, ()> {
        Self::ALL.into_iter().find(|c| c.as_str() == s).ok_or(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub id: i64,
    pub book_id: i64,
    pub kind: AnnotationKind,
    pub start: Locator,
    pub end: Locator,
    /// Highlights only.
    pub color: Option<HighlightColor>,
    /// The marked text (highlights) or the page's first words (bookmarks).
    pub text: String,
    pub note: String,
    pub chapter: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// What [`Library::add_annotation`] needs.
#[derive(Debug, Clone)]
pub struct NewAnnotation {
    pub kind: AnnotationKind,
    pub start: Locator,
    pub end: Locator,
    pub color: Option<HighlightColor>,
    pub text: String,
    pub note: String,
    pub chapter: String,
}

const COLUMNS: &str = "id, book_id, kind, locator_start, locator_end, color, text_snapshot, \
                       note, chapter, created_at, updated_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<Option<Annotation>> {
    let kind = match r.get::<_, String>(2)?.as_str() {
        "highlight" => AnnotationKind::Highlight,
        "bookmark" => AnnotationKind::Bookmark,
        _ => return Ok(None),
    };
    let (Ok(start), Ok(end)) = (
        r.get::<_, String>(3)?.parse::<Locator>(),
        r.get::<_, String>(4)?.parse::<Locator>(),
    ) else {
        return Ok(None);
    };
    let color = r
        .get::<_, Option<String>>(5)?
        .and_then(|c| c.parse::<HighlightColor>().ok());
    Ok(Some(Annotation {
        id: r.get(0)?,
        book_id: r.get(1)?,
        kind,
        start,
        end,
        color,
        text: r.get(6)?,
        note: r.get(7)?,
        chapter: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    }))
}

/// Locators in reading order: chapter (or page), then offset.
fn order_key(l: &Locator) -> (usize, usize) {
    match *l {
        Locator::Epub { spine, offset } => (spine, offset),
        Locator::Pdf { page, y } => (page, y as usize),
    }
}

impl Library {
    pub fn add_annotation(&self, book_id: i64, a: &NewAnnotation) -> Result<i64> {
        let at = now();
        self.conn.execute(
            "INSERT INTO annotations (book_id, kind, locator_start, locator_end, color, \
             text_snapshot, note, chapter, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![
                book_id,
                a.kind.as_str(),
                a.start.to_string(),
                a.end.to_string(),
                a.color.map(HighlightColor::as_str),
                a.text,
                a.note,
                a.chapter,
                at,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// A book's annotations in reading order.
    pub fn annotations(&self, book_id: i64) -> Result<Vec<Annotation>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM annotations WHERE book_id = ?1"
        ))?;
        let mut out: Vec<Annotation> = stmt
            .query_map([book_id], from_row)?
            .filter_map(|r| r.ok().flatten())
            .collect();
        out.sort_by_key(|a| (order_key(&a.start), a.created_at));
        Ok(out)
    }

    /// Every highlighted book with its highlights in reading order, the most
    /// recently marked book first.
    pub fn highlights_by_book(&self) -> Result<Vec<(Book, Vec<Annotation>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT book_id FROM annotations WHERE kind = 'highlight'
             AND book_id IN (SELECT id FROM books WHERE removed_at IS NULL)
             GROUP BY book_id ORDER BY MAX(created_at) DESC, book_id DESC",
        )?;
        let ids: Vec<i64> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for id in ids {
            if let Some(book) = self.get(id)? {
                let mut notes = self.annotations(id)?;
                notes.retain(|a| a.kind == AnnotationKind::Highlight);
                out.push((book, notes));
            }
        }
        Ok(out)
    }

    pub fn annotation(&self, id: i64) -> Result<Option<Annotation>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM annotations WHERE id = ?1"),
                [id],
                from_row,
            )
            .optional()?
            .flatten())
    }

    pub fn set_annotation_color(&self, id: i64, color: HighlightColor) -> Result<()> {
        self.conn.execute(
            "UPDATE annotations SET color = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, color.as_str(), now()],
        )?;
        Ok(())
    }

    pub fn set_annotation_note(&self, id: i64, note: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE annotations SET note = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, note, now()],
        )?;
        Ok(())
    }

    /// Move a highlight (after finding its text again).
    pub fn set_annotation_range(&self, id: i64, start: &Locator, end: &Locator) -> Result<()> {
        self.conn.execute(
            "UPDATE annotations SET locator_start = ?2, locator_end = ?3 WHERE id = ?1",
            params![id, start.to_string(), end.to_string()],
        )?;
        Ok(())
    }

    pub fn delete_annotation(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM annotations WHERE id = ?1", [id])?;
        Ok(())
    }

    /// A book's highlights and notes as Markdown, grouped by chapter.
    pub fn export_markdown(&self, book_id: i64) -> Result<String> {
        let book = self.get(book_id)?;
        let mut out = String::new();
        if let Some(book) = &book {
            let _ = writeln!(out, "# {}", book.title);
            if !book.author.is_empty() {
                let _ = writeln!(out, "\n*{}*", book.author);
            }
        }
        let mut chapter: Option<&str> = None;
        let notes = self.annotations(book_id)?;
        for a in notes.iter().filter(|a| a.kind == AnnotationKind::Highlight) {
            if chapter != Some(a.chapter.as_str()) {
                chapter = Some(&a.chapter);
                if !a.chapter.is_empty() {
                    let _ = writeln!(out, "\n## {}", a.chapter);
                }
            }
            out.push('\n');
            for line in a.text.lines().filter(|l| !l.trim().is_empty()) {
                let _ = writeln!(out, "> {}", line.trim());
            }
            if !a.note.trim().is_empty() {
                let _ = writeln!(out, "\n{}", a.note.trim());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppPaths, ImportOutcome};

    fn library_with_book() -> (tempfile::TempDir, Library, i64) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path().join("data")).unwrap();
        let lib = Library::open(&paths).unwrap();
        let src = dir.path().join("b.pdf");
        std::fs::write(&src, b"%PDF-1.4 not really").unwrap();
        let ImportOutcome::Added(book) = lib.import(&src).unwrap() else {
            panic!("expected Added")
        };
        (dir, lib, book.id)
    }

    fn highlight(spine: usize, offset: usize, text: &str, chapter: &str) -> NewAnnotation {
        NewAnnotation {
            kind: AnnotationKind::Highlight,
            start: Locator::Epub { spine, offset },
            end: Locator::Epub {
                spine,
                offset: offset + text.len(),
            },
            color: Some(HighlightColor::Yellow),
            text: text.into(),
            note: String::new(),
            chapter: chapter.into(),
        }
    }

    #[test]
    fn stores_edits_orders_and_deletes() {
        let (_dir, lib, book) = library_with_book();
        let later = lib
            .add_annotation(book, &highlight(3, 10, "Call me Ishmael.", "Loomings"))
            .unwrap();
        let earlier = lib
            .add_annotation(book, &highlight(1, 500, "It was the best", "One"))
            .unwrap();
        let all = lib.annotations(book).unwrap();
        assert_eq!(
            all.iter().map(|a| a.id).collect::<Vec<_>>(),
            [earlier, later]
        );

        lib.set_annotation_color(later, HighlightColor::Pink)
            .unwrap();
        lib.set_annotation_note(later, "Famous opening").unwrap();
        let a = lib.annotation(later).unwrap().unwrap();
        assert_eq!(a.color, Some(HighlightColor::Pink));
        assert_eq!(a.note, "Famous opening");
        assert_eq!(
            a.start,
            Locator::Epub {
                spine: 3,
                offset: 10
            }
        );

        lib.delete_annotation(earlier).unwrap();
        assert_eq!(lib.annotations(book).unwrap().len(), 1);
    }

    #[test]
    fn exports_markdown_by_chapter() {
        let (_dir, lib, book) = library_with_book();
        let id = lib
            .add_annotation(book, &highlight(1, 0, "First words.", "Chapter One"))
            .unwrap();
        lib.set_annotation_note(id, "A note.").unwrap();
        lib.add_annotation(book, &highlight(2, 0, "Second.", "Chapter Two"))
            .unwrap();
        lib.add_annotation(
            book,
            &NewAnnotation {
                kind: AnnotationKind::Bookmark,
                ..highlight(2, 50, "page text", "Chapter Two")
            },
        )
        .unwrap();
        let md = lib.export_markdown(book).unwrap();
        assert!(md.starts_with("# B\n"), "{md}");
        assert!(md.contains("> Second."), "{md}");
        let one = md.find("## Chapter One").unwrap();
        let first = md.find("> First words.").unwrap();
        let note = md.find("A note.").unwrap();
        let two = md.find("## Chapter Two").unwrap();
        assert!(one < first && first < note && note < two, "{md}");
        assert!(
            !md.contains("page text"),
            "bookmarks aren't highlights: {md}"
        );
    }
}
