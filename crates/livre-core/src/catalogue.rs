//! Project Gutenberg's list of books, kept on this computer so that searching
//! is instant and works offline. The list is a CSV file they publish for apps
//! (its contents are public domain); here it becomes a small SQLite database.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, Row, params};

/// A free book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeBook {
    /// Its number at Project Gutenberg.
    pub id: u32,
    pub title: String,
    pub author: String,
    /// "en", "fr"…
    pub language: String,
}

/// What a book is about. The words Project Gutenberg files them under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Subject {
    #[default]
    All,
    Mystery,
    Adventure,
    ScienceFiction,
    Romance,
    Philosophy,
}

impl Subject {
    fn shelf(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Mystery => "Crime, Thrillers and Mystery",
            Self::Adventure => "Adventure",
            Self::ScienceFiction => "Science-Fiction & Fantasy",
            Self::Romance => "Romance",
            Self::Philosophy => "Philosophy & Ethics",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogueError {
    #[error("catalogue database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("catalogue file: {0}")]
    Io(#[from] std::io::Error),
    #[error("this isn't Project Gutenberg's list of books")]
    Unexpected,
}

type Result<T> = std::result::Result<T, CatalogueError>;

pub struct Catalogue {
    conn: Connection,
}

const SCHEMA: &str = "
    CREATE TABLE works (
        id       INTEGER PRIMARY KEY,
        title    TEXT NOT NULL,
        author   TEXT NOT NULL,
        language TEXT NOT NULL,
        shelves  TEXT NOT NULL,
        known    INTEGER NOT NULL
    );
    CREATE VIRTUAL TABLE words USING fts5(
        title, author, content = '', tokenize = 'unicode61 remove_diacritics 2'
    );";

/// Shelves people filed the well-known books on.
const KNOWN: [&str; 4] = [
    "Best Books Ever Listings",
    "Harvard Classics",
    "Category: Classics of Literature",
    "Banned Books from Anne Haight's list",
];

impl Catalogue {
    /// Read the list (CSV) and put its database at `file`, replacing an older
    /// one only when all went well. Returns how many books it has.
    pub fn build(csv: impl Read, file: &Path) -> Result<usize> {
        let part = part_of(file);
        let _ = std::fs::remove_file(&part);
        let count = Self::fill(csv, &part).inspect_err(|_| {
            let _ = std::fs::remove_file(&part);
        })?;
        std::fs::rename(&part, file)?;
        Ok(count)
    }

    fn fill(csv: impl Read, file: &Path) -> Result<usize> {
        let mut conn = Connection::open(file)?;
        // Made anew if anything goes wrong: no need to be careful.
        conn.pragma_update(None, "journal_mode", "OFF")?;
        conn.pragma_update(None, "synchronous", "OFF")?;
        conn.execute_batch(SCHEMA)?;
        let mut rows = CsvRows::new(csv);
        let head = rows.next_row()?.ok_or(CatalogueError::Unexpected)?;
        let column = |name: &str| {
            head.iter()
                .position(|c| c.trim_start_matches('\u{feff}') == name)
                .ok_or(CatalogueError::Unexpected)
        };
        let (id, kind, title) = (column("Text#")?, column("Type")?, column("Title")?);
        let (language, authors) = (column("Language")?, column("Authors")?);
        let shelves = column("Bookshelves")?;
        let mut count = 0;
        let tx = conn.transaction()?;
        {
            let mut work = tx.prepare("INSERT OR IGNORE INTO works VALUES (?1,?2,?3,?4,?5,?6)")?;
            let mut words =
                tx.prepare("INSERT INTO words (rowid, title, author) VALUES (?1,?2,?3)")?;
            while let Some(row) = rows.next_row()? {
                let cell = |i: usize| row.get(i).map_or("", String::as_str);
                let Ok(number) = cell(id).parse::<u32>() else {
                    continue;
                };
                let name = tidy_title(cell(title));
                if cell(kind) != "Text" || name.is_empty() {
                    continue;
                }
                let author = main_author(cell(authors));
                let shelf = cell(shelves);
                let known = KNOWN.iter().filter(|k| shelf.contains(*k)).count();
                let new =
                    work.execute(params![number, name, author, cell(language), shelf, known])?;
                if new == 0 {
                    continue;
                }
                // The whole title and everyone who worked on it can be found.
                words.execute(params![number, cell(title), cell(authors)])?;
                count += 1;
            }
        }
        tx.commit()?;
        if count == 0 {
            return Err(CatalogueError::Unexpected);
        }
        Ok(count)
    }

    pub fn open(file: &Path) -> Result<Self> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
        let conn = Connection::open_with_flags(file, flags)?;
        Ok(Self { conn })
    }

    pub fn count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM works", [], |r| r.get(0))?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    pub fn get(&self, id: u32) -> Result<Option<FreeBook>> {
        let sql = "SELECT id, title, author, language FROM works WHERE id = ?1";
        Ok(self.conn.query_row(sql, [id], from_row).optional()?)
    }

    /// Books whose title or author has all the words of `text`; the last word
    /// may be half typed. The well-known ones come first, then English.
    pub fn search(&self, text: &str, subject: Subject, limit: usize) -> Result<Vec<FreeBook>> {
        let words: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| format!("\"{w}\"*"))
            .collect();
        let shelf = format!("%{}%", subject.shelf());
        if words.is_empty() {
            if subject == Subject::All || !text.trim().is_empty() {
                return Ok(Vec::new());
            }
            // Low numbers were typed in first: the books people asked for.
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, title, author, language FROM works
                 WHERE shelves LIKE ?1 AND language LIKE 'en%'
                 ORDER BY known DESC, id LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![shelf, limit as i64], from_row)?;
            return Ok(rows.collect::<rusqlite::Result<_>>()?);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT w.id, w.title, w.author, w.language
             FROM words JOIN works w ON w.id = words.rowid
             WHERE words MATCH ?1 AND w.shelves LIKE ?2
             ORDER BY (w.title LIKE ?3) DESC, (w.language LIKE 'en%') DESC, w.known DESC,
                      bm25(words, 3.0, 1.0), w.id
             LIMIT ?4",
        )?;
        let start = format!(
            "{}%",
            text.trim().trim_start_matches(['%', '_']).replace('%', "")
        );
        let rows = stmt.query_map(
            params![words.join(" "), shelf, start, limit as i64],
            from_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn from_row(r: &Row<'_>) -> rusqlite::Result<FreeBook> {
    Ok(FreeBook {
        id: r.get(0)?,
        title: r.get(1)?,
        author: r.get(2)?,
        language: r.get(3)?,
    })
}

fn part_of(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    file.with_file_name(name)
}

/// The first line; the rest is a subtitle or a note about the edition.
fn tidy_title(title: &str) -> String {
    let line = title.lines().next().unwrap_or_default();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    line.trim_end_matches([':', ';', ',', '/', ' ']).to_string()
}

/// "Wells, H. G. (Herbert George), 1866-1946; Someone [Translator]" → "H. G. Wells".
fn main_author(authors: &str) -> String {
    let first = authors
        .split(';')
        .map(str::trim)
        .find(|a| !a.is_empty() && !a.ends_with(']'))
        .unwrap_or_default();
    let mut plain = String::new();
    let mut depth = 0;
    for c in first.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let parts: Vec<&str> = plain
        .split(',')
        .map(str::trim)
        // Years of birth and death: "1866-1946", "751? BCE-651? BCE", "active 1880".
        .filter(|p| !p.is_empty() && !p.chars().any(|c| c.is_ascii_digit()))
        .collect();
    match parts[..] {
        [] => String::new(),
        [name] => name.to_string(),
        // "Marcus Aurelius, Emperor of Rome": a title, not a first name.
        [name, title] if title.contains(" of ") => name.to_string(),
        [last, first, ..] => format!("{first} {last}"),
    }
}

/// The rows of a CSV file. Cells in quotes may hold commas and line ends.
struct CsvRows<R: Read> {
    bytes: std::io::Bytes<BufReader<R>>,
}

impl<R: Read> CsvRows<R> {
    fn new(csv: R) -> Self {
        Self {
            bytes: BufReader::with_capacity(64 * 1024, csv).bytes(),
        }
    }

    fn next_row(&mut self) -> std::io::Result<Option<Vec<String>>> {
        let mut row = Vec::new();
        let mut cell = Vec::new();
        let (mut quoted, mut any) = (false, false);
        let done = |cell: &mut Vec<u8>| String::from_utf8_lossy(&std::mem::take(cell)).into_owned();
        while let Some(b) = self.bytes.next().transpose()? {
            any = true;
            match b {
                // Two quotes in a row are one: leaving and entering again
                // must not lose it.
                b'"' if !quoted && cell.last() == Some(&0) => {
                    cell.pop();
                    cell.push(b'"');
                    quoted = true;
                }
                b'"' => {
                    if quoted {
                        cell.push(0); // maybe the first of two
                    }
                    quoted = !quoted;
                }
                b',' if !quoted => {
                    strip_mark(&mut cell);
                    row.push(done(&mut cell));
                }
                b'\n' if !quoted => {
                    strip_mark(&mut cell);
                    row.push(done(&mut cell));
                    return Ok(Some(row));
                }
                b'\r' => {}
                b => cell.push(b),
            }
        }
        if !any {
            return Ok(None);
        }
        strip_mark(&mut cell);
        row.push(done(&mut cell));
        Ok(Some(row))
    }
}

fn strip_mark(cell: &mut Vec<u8>) {
    if cell.last() == Some(&0) {
        cell.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "Text#,Type,Issued,Title,Language,Authors,Subjects,LoCC,Bookshelves\r\n\
        36,Text,2004-10-01,The war of the worlds,en,\"Wells, H. G. (Herbert George), 1866-1946\",x,PR,Science Fiction; Category: Science-Fiction & Fantasy\r\n\
        1342,Text,1998-06-01,Pride and Prejudice,en,\"Austen, Jane, 1775-1817\",x,PR,Best Books Ever Listings; Category: Romance\r\n\
        5000,Text,1998-06-01,\"The \"\"Real\"\" Pride:\r\nA story, in two parts\",en,\"Doe, Ann [Translator]; Roe, Bo\",x,PR,Category: Romance\r\n\
        6000,Sound,1998-06-01,Pride and Prejudice,en,\"Austen, Jane, 1775-1817\",x,PR,\r\n\
        7000,Text,1998-06-01,Les Misérables,fr,\"Hugo, Victor, 1802-1885\",x,PQ,";

    fn catalogue(dir: &Path) -> Catalogue {
        let file = dir.join("list.db");
        assert_eq!(Catalogue::build(LIST.as_bytes(), &file).unwrap(), 4);
        Catalogue::open(&file).unwrap()
    }

    fn ids(books: &[FreeBook]) -> Vec<u32> {
        books.iter().map(|b| b.id).collect()
    }

    #[test]
    fn reads_the_list() {
        let tmp = tempfile::tempdir().unwrap();
        let c = catalogue(tmp.path());
        let b = c.get(5000).unwrap().unwrap();
        assert_eq!(
            (b.title.as_str(), b.author.as_str()),
            ("The \"Real\" Pride", "Bo Roe")
        );
        assert_eq!(c.get(36).unwrap().unwrap().author, "H. G. Wells");
        assert!(c.get(6000).unwrap().is_none(), "not a text");
    }

    #[test]
    fn searches_titles_and_authors() {
        let tmp = tempfile::tempdir().unwrap();
        let c = catalogue(tmp.path());
        let find = |text: &str| ids(&c.search(text, Subject::All, 10).unwrap());
        assert_eq!(find("pride"), [1342, 5000]);
        assert_eq!(find("austen prej"), [1342]);
        assert_eq!(find("miserables"), [7000]);
        assert_eq!(find("two parts"), [5000]);
        assert_eq!(find("\"; DROP"), Vec::<u32>::new());
        assert_eq!(find("..."), Vec::<u32>::new());
        assert_eq!(find(""), Vec::<u32>::new());
    }

    #[test]
    fn browses_a_subject() {
        let tmp = tempfile::tempdir().unwrap();
        let c = catalogue(tmp.path());
        let romance = c.search("", Subject::Romance, 10).unwrap();
        assert_eq!(ids(&romance), [1342, 5000]);
        let found = c.search("war", Subject::Romance, 10).unwrap();
        assert!(found.is_empty());
    }

    #[test]
    fn a_bad_list_leaves_the_old_one() {
        let tmp = tempfile::tempdir().unwrap();
        let c = catalogue(tmp.path());
        let file = tmp.path().join("list.db");
        assert!(Catalogue::build("<html>Busy</html>".as_bytes(), &file).is_err());
        assert_eq!(c.count().unwrap(), 4);
        assert!(!tmp.path().join("list.db.part").exists());
    }

    #[test]
    fn names_people() {
        assert_eq!(
            main_author("Homer, 751? BCE-651? BCE; Butler, Samuel [Translator]"),
            "Homer"
        );
        assert_eq!(
            main_author("Marcus Aurelius, Emperor of Rome, 121-180"),
            "Marcus Aurelius"
        );
        assert_eq!(main_author("Tolstoy, Leo, graf, 1828-1910"), "Leo Tolstoy");
        assert_eq!(main_author(""), "");
    }
}
