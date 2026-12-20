//! An opened EPUB: reading order (spine), table of contents and resources.

use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;
use std::sync::Mutex;

use quick_xml::Reader;
use quick_xml::escape::resolve_html5_entity;
use quick_xml::events::{BytesStart, Event};
use zip::ZipArchive;

use crate::metadata::{
    EpubError, Package, attr, parse_opf, read_entry_string, resolve_path, rootfile_path,
};

/// Any seekable byte source an EPUB can be read from.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// One document in reading order.
#[derive(Debug, Clone, PartialEq)]
pub struct SpineItem {
    /// Zip entry name of the content document.
    pub path: String,
    pub media_type: String,
    /// `linear="no"` items (pop-ups, answers) are still readable but optional.
    pub linear: bool,
}

/// One table-of-contents entry, flattened with its nesting depth.
#[derive(Debug, Clone, PartialEq)]
pub struct TocEntry {
    pub title: String,
    /// Zip entry name of the target document.
    pub path: String,
    /// Element id inside the document, if the link had a `#fragment`.
    pub fragment: Option<String>,
    /// 0 for top-level entries.
    pub depth: usize,
}

/// An EPUB opened for reading. Resource reads are serialized internally, so the
/// book can be shared between threads.
pub struct EpubBook {
    zip: Mutex<ZipArchive<Box<dyn ReadSeek>>>,
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub spine: Vec<SpineItem>,
    pub toc: Vec<TocEntry>,
}

impl std::fmt::Debug for EpubBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EpubBook")
            .field("title", &self.title)
            .field("spine", &self.spine.len())
            .field("toc", &self.toc.len())
            .finish()
    }
}

impl EpubBook {
    pub fn open(path: &Path) -> Result<Self, EpubError> {
        Self::from_reader(Box::new(BufReader::new(File::open(path)?)))
    }

    pub fn from_reader(reader: Box<dyn ReadSeek>) -> Result<Self, EpubError> {
        let mut zip = ZipArchive::new(reader)?;
        let container = read_entry_string(&mut zip, "META-INF/container.xml")?;
        let opf_path = rootfile_path(&container)?;
        let opf = read_entry_string(&mut zip, &opf_path)?;
        let pkg = parse_opf(&opf, &opf_path)?;

        let spine = spine_items(&pkg, &opf_path);
        let toc = read_toc(&mut zip, &pkg, &opf_path).unwrap_or_default();

        Ok(Self {
            zip: Mutex::new(zip),
            title: pkg.title,
            authors: pkg.authors,
            language: pkg.language,
            spine,
            toc,
        })
    }

    /// Read a resource by zip entry name.
    pub fn read(&self, path: &str) -> Result<Vec<u8>, EpubError> {
        let mut zip = self.zip.lock().unwrap_or_else(|e| e.into_inner());
        let mut entry = zip.by_name(path)?;
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut data)?;
        Ok(data)
    }

    /// Read a text resource, tolerating a BOM and invalid UTF-8.
    pub fn read_string(&self, path: &str) -> Result<String, EpubError> {
        let bytes = self.read(path)?;
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    /// Spine position of a document, by zip entry name.
    pub fn spine_index(&self, path: &str) -> Option<usize> {
        self.spine.iter().position(|s| s.path == path)
    }
}

fn spine_items(pkg: &Package, opf_path: &str) -> Vec<SpineItem> {
    pkg.spine
        .iter()
        .filter_map(|(idref, linear)| {
            let item = pkg.manifest.iter().find(|i| &i.id == idref)?;
            Some(SpineItem {
                path: resolve_path(opf_path, &item.href),
                media_type: item.media_type.clone(),
                linear: *linear,
            })
        })
        .collect()
}

/// EPUB 3 navigation document first, then the EPUB 2 NCX.
fn read_toc<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    pkg: &Package,
    opf_path: &str,
) -> Option<Vec<TocEntry>> {
    let nav = pkg
        .manifest
        .iter()
        .find(|i| i.properties.split_whitespace().any(|p| p == "nav"));
    if let Some(nav) = nav {
        let path = resolve_path(opf_path, &nav.href);
        if let Ok(doc) = read_entry_string(zip, &path) {
            let toc = parse_nav(&doc, &path);
            if !toc.is_empty() {
                return Some(toc);
            }
        }
    }
    let ncx = pkg
        .ncx_id
        .as_deref()
        .and_then(|id| pkg.manifest.iter().find(|i| i.id == id))
        .or_else(|| {
            pkg.manifest
                .iter()
                .find(|i| i.media_type == "application/x-dtbncx+xml")
        })?;
    let path = resolve_path(opf_path, &ncx.href);
    let doc = read_entry_string(zip, &path).ok()?;
    Some(parse_ncx(&doc, &path))
}

fn split_href(base: &str, href: &str) -> (String, Option<String>) {
    let fragment = href
        .split_once('#')
        .map(|(_, f)| f.to_string())
        .filter(|f| !f.is_empty());
    (resolve_path(base, href), fragment)
}

fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn html_attr(e: &BytesStart<'_>, name: &[u8]) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        (a.key.local_name().as_ref() == name)
            .then(|| {
                a.unescape_value_with(resolve_html5_entity)
                    .ok()
                    .map(|v| v.into_owned())
            })
            .flatten()
    })
}

/// Parse the `<nav epub:type="toc">` list of an EPUB 3 navigation document.
/// Falls back to the first `<nav>` if none is marked as the TOC.
pub(crate) fn parse_nav(doc: &str, doc_path: &str) -> Vec<TocEntry> {
    let typed = parse_nav_with(doc, doc_path, true);
    if typed.is_empty() {
        parse_nav_with(doc, doc_path, false)
    } else {
        typed
    }
}

fn parse_nav_with(doc: &str, doc_path: &str, require_toc_type: bool) -> Vec<TocEntry> {
    let mut reader = Reader::from_str(doc);
    reader.config_mut().check_end_names = false;
    let mut entries = Vec::new();
    let mut nav_depth = 0usize; // >0 while inside the chosen <nav>
    let mut done = false;
    let mut ol_depth = 0usize;
    let mut link: Option<(String, String)> = None; // (href, text)

    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if name == b"nav" && !done {
                    if nav_depth > 0 {
                        nav_depth += 1;
                    } else {
                        let ty = html_attr(&e, b"type").unwrap_or_default();
                        if !require_toc_type || ty.split_whitespace().any(|t| t == "toc") {
                            nav_depth = 1;
                        }
                    }
                } else if nav_depth > 0 {
                    match name {
                        b"ol" | b"ul" => ol_depth += 1,
                        b"a" => {
                            link = html_attr(&e, b"href").map(|h| (h, String::new()));
                        }
                        _ => {}
                    }
                }
            }
            Event::Text(t) if link.is_some() => {
                if let (Some((_, text)), Ok(s)) =
                    (link.as_mut(), t.unescape_with(resolve_html5_entity))
                {
                    text.push_str(&s);
                }
            }
            Event::End(e) if nav_depth > 0 => match e.local_name().as_ref() {
                b"nav" => {
                    nav_depth -= 1;
                    if nav_depth == 0 {
                        done = true;
                    }
                }
                b"ol" | b"ul" => ol_depth = ol_depth.saturating_sub(1),
                b"a" => {
                    if let Some((href, text)) = link.take() {
                        let title = tidy(&text);
                        if !title.is_empty() && !href.is_empty() {
                            let (path, fragment) = split_href(doc_path, &href);
                            entries.push(TocEntry {
                                title,
                                path,
                                fragment,
                                depth: ol_depth.saturating_sub(1),
                            });
                        }
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    entries
}

/// Parse an EPUB 2 NCX `navMap`.
pub(crate) fn parse_ncx(doc: &str, doc_path: &str) -> Vec<TocEntry> {
    let mut reader = Reader::from_str(doc);
    reader.config_mut().check_end_names = false;
    let mut entries = Vec::new();
    let mut depth = 0usize;
    let mut in_label_text = false;
    let mut label = String::new();

    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    b"navPoint" if !empty => {
                        depth += 1;
                        label.clear();
                    }
                    b"text" if !empty => in_label_text = true,
                    b"content" => {
                        let title = tidy(&label);
                        if let Some(src) = attr(e, b"src").filter(|_| !title.is_empty()) {
                            let (path, fragment) = split_href(doc_path, &src);
                            entries.push(TocEntry {
                                title,
                                path,
                                fragment,
                                depth: depth.saturating_sub(1),
                            });
                        }
                        label.clear();
                    }
                    _ => {}
                }
            }
            Event::Text(t) if in_label_text => {
                if let Ok(s) = t.unescape_with(resolve_html5_entity) {
                    label.push_str(&s);
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                b"navPoint" => depth = depth.saturating_sub(1),
                b"text" => in_label_text = false,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn epub(files: &[(&str, &[u8])]) -> Box<dyn ReadSeek> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in files {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        let mut cursor = zip.finish().unwrap();
        cursor.set_position(0);
        Box::new(cursor)
    }

    const CONTAINER: &[u8] =
        br#"<container><rootfiles><rootfile full-path="OPS/book.opf"/></rootfiles></container>"#;

    #[test]
    fn spine_toc_and_resources() {
        let opf = br#"<package version="3.0"><metadata xmlns:dc="x"><dc:title>T</dc:title></metadata>
<manifest>
  <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
  <item id="c1" href="text/one.xhtml" media-type="application/xhtml+xml"/>
  <item id="c2" href="text/two%20b.xhtml" media-type="application/xhtml+xml"/>
</manifest>
<spine><itemref idref="c1"/><itemref idref="c2" linear="no"/><itemref idref="missing"/></spine></package>"#;
        let nav = br#"<html xmlns:epub="http://www.idpf.org/2007/ops"><body>
<nav epub:type="landmarks"><ol><li><a href="text/one.xhtml">Start</a></li></ol></nav>
<nav epub:type="toc"><h1>Contents</h1><ol>
  <li><a href="text/one.xhtml">Chapter&nbsp;One</a>
    <ol><li><a href="text/one.xhtml#s2">Part   2</a></li></ol></li>
  <li><a href="text/two%20b.xhtml"><span>Two</span></a></li>
</ol></nav></body></html>"#;
        let book = EpubBook::from_reader(epub(&[
            ("META-INF/container.xml", CONTAINER),
            ("OPS/book.opf", opf),
            ("OPS/nav.xhtml", nav),
            ("OPS/text/one.xhtml", b"<p>one</p>"),
            ("OPS/text/two b.xhtml", b"\xEF\xBB\xBF<p>two</p>"),
        ]))
        .unwrap();

        assert_eq!(book.title.as_deref(), Some("T"));
        let paths: Vec<_> = book.spine.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, ["OPS/text/one.xhtml", "OPS/text/two b.xhtml"]);
        assert!(!book.spine[1].linear);

        let toc: Vec<_> = book
            .toc
            .iter()
            .map(|t| (t.title.as_str(), t.depth, t.fragment.as_deref()))
            .collect();
        assert_eq!(
            toc,
            [
                ("Chapter One", 0, None),
                ("Part 2", 1, Some("s2")),
                ("Two", 0, None)
            ]
        );
        assert_eq!(
            book.read_string("OPS/text/two b.xhtml").unwrap(),
            "<p>two</p>"
        );
        assert_eq!(book.spine_index("OPS/text/two b.xhtml"), Some(1));
    }

    #[test]
    fn ncx_toc() {
        let ncx = r#"<ncx><navMap>
<navPoint id="a"><navLabel><text>Book I</text></navLabel><content src="ch1.html"/>
  <navPoint id="b"><navLabel><text>Chapter 1 &amp; more</text></navLabel><content src="ch1.html#c1"/></navPoint>
</navPoint>
<navPoint id="c"><navLabel><text>Book II</text></navLabel><content src="../x/ch2.html"/></navPoint>
</navMap></ncx>"#;
        let toc = parse_ncx(ncx, "OEBPS/toc.ncx");
        let got: Vec<_> = toc
            .iter()
            .map(|t| (t.title.as_str(), t.path.as_str(), t.depth))
            .collect();
        assert_eq!(
            got,
            [
                ("Book I", "OEBPS/ch1.html", 0),
                ("Chapter 1 & more", "OEBPS/ch1.html", 1),
                ("Book II", "x/ch2.html", 0)
            ]
        );
    }
}
