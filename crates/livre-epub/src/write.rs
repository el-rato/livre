//! Writing a minimal EPUB 3: used to turn reflowed PDFs into books the
//! EPUB reader opens like any other.

use std::fmt::Write as _;
use std::io::{Cursor, Write};

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

pub struct NewBook<'a> {
    pub title: &'a str,
    pub authors: &'a [String],
    pub language: &'a str,
    /// XHTML documents, in reading order.
    pub chapters: &'a [String],
    pub toc: &'a [NewTocEntry],
    /// Other files (images), by path from the book root (`OEBPS/images/…`).
    pub resources: &'a [(String, Vec<u8>)],
}

pub struct NewTocEntry {
    pub title: String,
    pub depth: usize,
    pub chapter: usize,
    pub fragment: Option<String>,
}

/// Chapter `i`'s path inside the book.
pub fn chapter_path(i: usize) -> String {
    format!("OEBPS/c{i:04}.xhtml")
}

/// Build the book; returns the .epub bytes.
pub fn build_epub(book: &NewBook) -> std::io::Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    // The mimetype comes first, uncompressed (OCF).
    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/epub+zip")?;
    zip.start_file("META-INF/container.xml", deflated)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>
"#,
    )?;
    zip.start_file("OEBPS/content.opf", deflated)?;
    zip.write_all(opf(book).as_bytes())?;
    zip.start_file("OEBPS/nav.xhtml", deflated)?;
    zip.write_all(nav(book).as_bytes())?;
    for (i, xhtml) in book.chapters.iter().enumerate() {
        zip.start_file(chapter_path(i), deflated)?;
        zip.write_all(xhtml.as_bytes())?;
    }
    for (path, bytes) in book.resources {
        // Images are compressed already.
        zip.start_file(path.as_str(), stored)?;
        zip.write_all(bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn opf(book: &NewBook) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"id\">\n\
         <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n",
    );
    let _ = writeln!(s, "<dc:identifier id=\"id\">livre-reflow</dc:identifier>");
    let _ = writeln!(s, "<dc:title>{}</dc:title>", esc(book.title));
    for a in book.authors {
        let _ = writeln!(s, "<dc:creator>{}</dc:creator>", esc(a));
    }
    let _ = writeln!(s, "<dc:language>{}</dc:language>", esc(book.language));
    s.push_str("</metadata>\n<manifest>\n");
    s.push_str("<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n");
    for i in 0..book.chapters.len() {
        let _ = writeln!(
            s,
            "<item id=\"c{i}\" href=\"c{i:04}.xhtml\" media-type=\"application/xhtml+xml\"/>"
        );
    }
    for (k, (path, _)) in book.resources.iter().enumerate() {
        let href = path.strip_prefix("OEBPS/").unwrap_or(path);
        let media = if href.ends_with(".png") {
            "image/png"
        } else {
            "image/jpeg"
        };
        let _ = writeln!(
            s,
            "<item id=\"r{k}\" href=\"{}\" media-type=\"{media}\"/>",
            esc(href)
        );
    }
    s.push_str("</manifest>\n<spine>\n");
    for i in 0..book.chapters.len() {
        let _ = writeln!(s, "<itemref idref=\"c{i}\"/>");
    }
    s.push_str("</spine>\n</package>\n");
    s
}

fn nav(book: &NewBook) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html>\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\">\n\
         <head><title>Contents</title></head><body>\n<nav epub:type=\"toc\"><ol>\n",
    );
    // Nested lists; depths may jump, so close and open one level at a time.
    let mut depth = 0usize;
    let mut open_li = false;
    for e in book.toc {
        let d = e.depth.min(depth + usize::from(open_li));
        if d > depth {
            s.push_str("<ol>\n");
            depth = d;
            open_li = false;
        }
        while d < depth {
            s.push_str("</li></ol>\n");
            depth -= 1;
        }
        if open_li {
            s.push_str("</li>\n");
        }
        let href = match &e.fragment {
            Some(f) => format!("c{:04}.xhtml#{f}", e.chapter),
            None => format!("c{:04}.xhtml", e.chapter),
        };
        let _ = write!(s, "<li><a href=\"{}\">{}</a>", esc(&href), esc(&e.title));
        open_li = true;
    }
    if open_li {
        s.push_str("</li>\n");
    }
    while depth > 0 {
        s.push_str("</ol></li>\n");
        depth -= 1;
    }
    s.push_str("</ol></nav>\n</body></html>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EpubBook;

    #[test]
    fn writes_a_book_the_reader_opens() {
        let chapter = |t: &str| {
            format!(
                "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>{t}</title></head>\
                 <body><h1>{t}</h1><p><span id=\"pdf-p1\"></span>Text &amp; more.</p></body></html>"
            )
        };
        let chapters = [chapter("One"), chapter("Two")];
        let toc = [
            NewTocEntry {
                title: "One".into(),
                depth: 0,
                chapter: 0,
                fragment: None,
            },
            NewTocEntry {
                title: "Inner".into(),
                depth: 1,
                chapter: 0,
                fragment: Some("pdf-p1".into()),
            },
            NewTocEntry {
                title: "Two".into(),
                depth: 0,
                chapter: 1,
                fragment: None,
            },
        ];
        let authors = ["Ada".to_string()];
        let bytes = build_epub(&NewBook {
            title: "Café & Co",
            authors: &authors,
            language: "en",
            chapters: &chapters,
            toc: &toc,
            resources: &[("OEBPS/images/a.png".into(), vec![1, 2, 3])],
        })
        .unwrap();
        let book = EpubBook::from_reader(Box::new(Cursor::new(bytes))).unwrap();
        assert_eq!(book.title.as_deref(), Some("Café & Co"));
        assert_eq!(book.authors, ["Ada"]);
        assert_eq!(book.spine.len(), 2);
        assert_eq!(book.spine[1].path, chapter_path(1));
        let toc: Vec<(&str, usize, Option<&str>)> = book
            .toc
            .iter()
            .map(|e| (e.title.as_str(), e.depth, e.fragment.as_deref()))
            .collect();
        assert_eq!(
            toc,
            [
                ("One", 0, None),
                ("Inner", 1, Some("pdf-p1")),
                ("Two", 0, None)
            ]
        );
        assert!(
            book.read_string(&chapter_path(0))
                .unwrap()
                .contains("Text &amp; more.")
        );
        assert_eq!(book.read("OEBPS/images/a.png").unwrap(), [1, 2, 3]);
    }
}
