//! OpenStax's list of free textbooks: PDFs under Creative Commons licences.
//! The list is short, so all of it is kept in memory and in a small file.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::FreeBook;

/// Free books are told apart by number: Project Gutenberg's are their own,
/// OpenStax's come after this one.
pub const FIRST_TEXTBOOK: u32 = 1_000_000_000;

/// Where all their files are.
const FILES: &str = "https://assets.openstax.org/";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Textbook {
    /// `FIRST_TEXTBOOK` and their own number.
    pub id: u32,
    pub title: String,
    pub author: String,
    /// "Science", "Computer Science"; more than one with spaces between.
    pub subject: String,
    /// "en" or "es".
    pub language: String,
    /// Addresses of the cover (SVG) and the book (PDF).
    pub cover: String,
    pub pdf: String,
    /// Size of the PDF; 0 when not known.
    #[serde(default)]
    pub bytes: u64,
}

impl Textbook {
    pub fn is(id: u32) -> bool {
        id >= FIRST_TEXTBOOK
    }

    pub fn to_free(&self) -> FreeBook {
        FreeBook {
            id: self.id,
            title: self.title.clone(),
            author: self.author.clone(),
            language: self.language.clone(),
        }
    }

    fn matches(&self, text: &str) -> bool {
        let all = format!("{} {} {}", self.title, self.author, self.subject);
        has_words(&all, text)
    }
}

/// Whether each word of `text` starts a word of `all`.
pub fn has_words(all: &str, text: &str) -> bool {
    let all = all.to_lowercase();
    let has: Vec<&str> = all.split(|c: char| !c.is_alphanumeric()).collect();
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .all(|w| has.iter().any(|h| h.starts_with(w)))
}

/// The textbooks that `text` finds, or all of them; English first.
pub fn search<'a>(books: &'a [Textbook], text: &str) -> Vec<&'a Textbook> {
    let mut found: Vec<&Textbook> = books.iter().filter(|b| b.matches(text)).collect();
    found.sort_by_key(|b| b.language != "en");
    found
}

/// Read the list as their site gives it. Books that were replaced by a newer
/// edition, or have no PDF, are left out.
pub fn parse(json: &str) -> Option<Vec<Textbook>> {
    let list: Value = serde_json::from_str(json).ok()?;
    let mut books: Vec<Textbook> = list["items"].as_array()?.iter().filter_map(book).collect();
    books.sort_by(|a, b| a.title.cmp(&b.title));
    (!books.is_empty()).then_some(books)
}

fn book(item: &Value) -> Option<Textbook> {
    if item["book_state"] != "live" {
        return None;
    }
    let file = |name: &str| item[name].as_str().filter(|u| u.starts_with(FILES));
    let subjects = item["book_subjects"].as_array();
    let subjects = subjects.into_iter().flatten();
    Some(Textbook {
        id: FIRST_TEXTBOOK + u32::try_from(item["id"].as_u64()?).ok()?.min(1_000_000_000),
        title: without_edition(item["title"].as_str()?.trim()).to_string(),
        author: authors(&item["authors"]),
        subject: subjects
            .filter_map(|s| s["subject_name"].as_str())
            .collect::<Vec<_>>()
            .join(" "),
        language: item["meta"]["locale"].as_str().unwrap_or("en").to_string(),
        cover: file("cover_url").unwrap_or_default().to_string(),
        pdf: file("high_resolution_pdf_url")?.to_string(),
        bytes: 0,
    })
}

/// "Psychology 2e" → "Psychology": only the newest edition is offered.
fn without_edition(title: &str) -> &str {
    match title.rsplit_once(' ') {
        Some((name, last))
            if last.starts_with(|c: char| c.is_ascii_digit())
                && matches!(
                    last.trim_start_matches(|c: char| c.is_ascii_digit()),
                    "e" | "ed"
                ) =>
        {
            name
        }
        _ => title,
    }
}

/// The main authors, short: "Ann Roe", "Ann Roe and Bo Doe", "Ann Roe and others".
fn authors(list: &Value) -> String {
    let names: Vec<&str> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| &a["value"])
        .filter(|a| a["senior_author"] == true)
        .filter_map(|a| a["name"].as_str())
        // "Dr. Ann Roe, PhD"
        .map(|n| n.split(',').next().unwrap_or(n).trim())
        .map(|n| n.trim_start_matches("Dr. "))
        .filter(|n| !n.is_empty())
        .collect();
    match names[..] {
        [] => "OpenStax".into(),
        [one] => one.into(),
        [one, two] => format!("{one} and {two}"),
        [one, ..] => format!("{one} and others"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{"items": [
        {"id": 7, "title": "Psychology 2e", "book_state": "live", "meta": {"locale": "en"},
         "book_subjects": [{"subject_name": "Social Sciences"}],
         "cover_url": "https://assets.openstax.org/p.svg",
         "high_resolution_pdf_url": "https://assets.openstax.org/p.pdf",
         "authors": [{"value": {"name": "Dr. Ann Roe, PhD", "senior_author": true}},
                     {"value": {"name": "Helper", "senior_author": false}},
                     {"value": {"name": "Bo Doe", "senior_author": true}}]},
        {"id": 8, "title": "Cálculo", "book_state": "live", "meta": {"locale": "es"},
         "high_resolution_pdf_url": "https://assets.openstax.org/c.pdf", "authors": []},
        {"id": 9, "title": "Old", "book_state": "retired", "meta": {"locale": "en"},
         "high_resolution_pdf_url": "https://assets.openstax.org/o.pdf"},
        {"id": 10, "title": "Elsewhere", "book_state": "live", "meta": {"locale": "en"},
         "high_resolution_pdf_url": "https://example.com/e.pdf"}
    ]}"#;

    #[test]
    fn reads_their_list() {
        let books = parse(LIST).unwrap();
        assert_eq!(books.len(), 2);
        let book = books.iter().find(|b| b.id == FIRST_TEXTBOOK + 7).unwrap();
        assert_eq!(book.title, "Psychology");
        assert_eq!(book.author, "Ann Roe and Bo Doe");
        assert_eq!(book.subject, "Social Sciences");
        assert!(Textbook::is(book.id) && !Textbook::is(78_572));
        assert!(parse("<html>busy</html>").is_none());
        assert!(parse(r#"{"items": []}"#).is_none());
    }

    #[test]
    fn finds_by_title_author_and_subject() {
        let books = parse(LIST).unwrap();
        let titles = |text: &str| -> Vec<&str> {
            search(&books, text)
                .iter()
                .map(|b| b.title.as_str())
                .collect()
        };
        assert_eq!(titles(""), ["Psychology", "Cálculo"]);
        assert_eq!(titles("psych"), ["Psychology"]);
        assert_eq!(titles("roe social"), ["Psychology"]);
        assert!(titles("ology").is_empty());
    }

    #[test]
    fn only_editions_are_cut() {
        assert_eq!(without_edition("Economics 3e"), "Economics");
        assert_eq!(without_edition("Química 2ed"), "Química");
        assert_eq!(without_edition("Algebra 1"), "Algebra 1");
        assert_eq!(
            without_edition("World History, Volume 2: from 1400"),
            "World History, Volume 2: from 1400"
        );
    }
}
