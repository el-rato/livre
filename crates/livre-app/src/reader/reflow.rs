//! PDFs read as books: the PDF's text is reflowed (livre-pdf), packed into
//! an EPUB (cached on disk so the next open is instant) and read through
//! [`EpubSource`]: the reader's fonts, sizes, themes and page turns all apply.
//!
//! Positions stay PDF positions (`pdf:<page>:<y>`), so they mean the same in
//! this view and the page view: `y` is how far into that page's text we are.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use livre_core::Locator;
use livre_epub::EpubBook;
use livre_epub::write::{NewBook, NewTocEntry, build_epub};
use livre_layout::{ReadingStyle, Viewport};
use livre_pdf::PdfDocument;
use livre_pdf::figures::reflow_document;
use livre_pdf::reflow::page_anchor;
use livre_render::{Mark, Theme};

use super::epub::EpubSource;
use super::text::PagedText;
use super::{Labels, PageBuf, PageSource, Pos};

/// Bump when reflow output changes, so cached books are rebuilt.
const REFLOW_VERSION: u32 = 10;

pub struct ReflowSource {
    epub: EpubSource,
    /// The chapter (spine index) each PDF page's text starts in.
    page_spine: Vec<usize>,
}

/// Reflow `doc`, or hand it back when it has no usable text (scans) or
/// PDFium isn't there to read it.
pub fn open(
    doc: PdfDocument,
    file: &Path,
    cache_dir: &Path,
    title: &str,
    theme: Theme,
) -> Result<ReflowSource, PdfDocument> {
    let cached = cache_file(file, cache_dir);
    let book = match cached.as_ref().and_then(|p| EpubBook::open(p).ok()) {
        Some(book) => book,
        None => match build(&doc, title, cached.as_deref()) {
            Some(book) => book,
            None => return Err(doc),
        },
    };
    let pages = doc.page_count();
    let page_spine = page_spine(&book, pages);
    Ok(ReflowSource {
        epub: EpubSource::new(book, theme),
        page_spine,
    })
}

/// Where this file's reflowed EPUB is kept: keyed by path, size and mtime.
fn cache_file(file: &Path, cache_dir: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(file).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    file.hash(&mut h);
    meta.len().hash(&mut h);
    meta.modified().ok()?.hash(&mut h);
    Some(cache_dir.join(format!("{:016x}-v{REFLOW_VERSION}.epub", h.finish())))
}

fn build(doc: &PdfDocument, title: &str, cache: Option<&Path>) -> Option<EpubBook> {
    let started = std::time::Instant::now();
    let count = doc.page_count();
    let Some(book) = reflow_document(doc, title) else {
        tracing::info!("PDF has little text: showing pages");
        return None;
    };
    let out = book.text;
    let chapters: Vec<String> = out.chapters.iter().map(|c| c.xhtml.clone()).collect();
    let toc: Vec<NewTocEntry> = out
        .toc
        .iter()
        .map(|e| NewTocEntry {
            title: e.title.clone(),
            depth: e.depth,
            chapter: e.chapter,
            fragment: Some(page_anchor(e.page)),
        })
        .collect();
    let info = doc.info();
    let authors: Vec<String> = info.author.into_iter().collect();
    let bytes = build_epub(&NewBook {
        title,
        authors: &authors,
        language: "en",
        chapters: &chapters,
        toc: &toc,
        resources: &book.images,
    })
    .ok()?;
    tracing::info!(pages = count, chapters = chapters.len(), figures = book.images.len(), total = ?started.elapsed(), "PDF reflowed");
    if let Some(path) = cache {
        let saved = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
                std::fs::write(&tmp, &bytes)?;
                std::fs::rename(&tmp, path)
            });
        if let Err(err) = saved {
            tracing::warn!(%err, "could not cache the reflowed PDF");
        }
    }
    EpubBook::from_reader(Box::new(Cursor::new(bytes))).ok()
}

/// The spine document each page's anchor is in (pages without one follow
/// the page before).
fn page_spine(book: &EpubBook, pages: usize) -> Vec<usize> {
    let mut map: Vec<Option<usize>> = vec![None; pages];
    for (i, item) in book.spine.iter().enumerate() {
        let Ok(html) = book.read_string(&item.path) else {
            continue;
        };
        for part in html.split("id=\"pdf-p").skip(1) {
            if let Some(page) = part.split('"').next().and_then(|n| n.parse::<usize>().ok())
                && let Some(slot) = map.get_mut(page)
            {
                slot.get_or_insert(i);
            }
        }
    }
    let mut last = 0;
    map.into_iter()
        .map(|s| {
            last = s.unwrap_or(last);
            last
        })
        .collect()
}

impl ReflowSource {
    /// Text offsets where `page`'s text starts and the next page's does.
    fn page_span(&mut self, page: usize) -> Option<(usize, usize, usize)> {
        let spine = *self.page_spine.get(page)?;
        let chapter = self.epub.laid_out(spine);
        let start = chapter.anchor(&page_anchor(page))?;
        let end = chapter
            .anchors
            .iter()
            .filter(|(id, at)| id.starts_with("pdf-p") && *at > start)
            .map(|(_, at)| *at)
            .min()
            .unwrap_or(chapter.text.len());
        Some((spine, start, end))
    }
}

impl PageSource for ReflowSource {
    fn configure(&mut self, viewport: Viewport, scale: f32, style: &ReadingStyle) -> bool {
        self.epub.configure(viewport, scale, style)
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.epub.set_theme(theme);
    }

    fn locate(&mut self, loc: Locator) -> Pos {
        let Locator::Pdf { page, y } = loc else {
            return self.epub.locate(loc);
        };
        let page = page.min(self.page_spine.len().saturating_sub(1));
        match self.page_span(page) {
            Some((spine, start, end)) => {
                let offset = start + (end - start) * usize::from(y.min(1000)) / 1000;
                self.epub.locate(Locator::Epub { spine, offset })
            }
            None => {
                let spine = self.page_spine.get(page).copied().unwrap_or(0);
                self.epub.locate(Locator::Epub { spine, offset: 0 })
            }
        }
    }

    fn locator(&self, pos: Pos) -> Option<Locator> {
        let Some(Locator::Epub { spine, offset }) = self.epub.locator(pos) else {
            return None;
        };
        self.text_locator(spine, offset)
    }

    fn text_locator(&self, spine: usize, offset: usize) -> Option<Locator> {
        let chapter = self.epub.chapter_if_laid_out(spine)?;
        let mut marks: Vec<(usize, usize)> = chapter
            .anchors
            .iter()
            .filter_map(|(id, at)| Some((id.strip_prefix("pdf-p")?.parse().ok()?, *at)))
            .collect();
        marks.sort_by_key(|&(_, at)| at);
        let here = marks.iter().rposition(|&(_, at)| at <= offset);
        let Some(i) = here else {
            // Before this chapter's first page mark: the first page mapped here.
            let page = self.page_spine.iter().position(|&s| s == spine)?;
            return Some(Locator::Pdf { page, y: 0 });
        };
        let (page, start) = marks[i];
        let end = marks.get(i + 1).map_or(chapter.text.len(), |m| m.1);
        let y = if end > start {
            ((offset - start) * 1000 / (end - start)).min(1000) as u16
        } else {
            0
        };
        Some(Locator::Pdf { page, y })
    }

    fn next(&mut self, pos: Pos) -> Option<Pos> {
        self.epub.next(pos)
    }

    fn prev(&mut self, pos: Pos) -> Option<Pos> {
        self.epub.prev(pos)
    }

    fn render(&mut self, pos: Pos) -> PageBuf {
        self.epub.render(pos)
    }

    fn render_marked(&mut self, pos: Pos, marks: &[Mark]) -> PageBuf {
        self.epub.render_marked(pos, marks)
    }

    fn text_chapter(&mut self, section: usize) -> Option<&dyn PagedText> {
        self.epub.text_chapter(section)
    }

    fn chapter_ready(&self, section: usize) -> Option<&dyn PagedText> {
        self.epub.chapter_ready(section)
    }

    fn text_point(&mut self, loc: Locator) -> Option<(usize, usize)> {
        let Locator::Pdf { page, y } = loc else {
            return None;
        };
        let (spine, start, end) = self.page_span(page)?;
        Some((
            spine,
            start + (end - start) * usize::from(y.min(1000)) / 1000,
        ))
    }

    fn section_of(&self, loc: &Locator) -> Option<usize> {
        match *loc {
            Locator::Pdf { page, .. } => self.page_spine.get(page).copied(),
            Locator::Epub { .. } => None,
        }
    }

    fn progress(&self, pos: Pos) -> f32 {
        self.epub.progress(pos)
    }

    fn labels(&self, pos: Pos) -> Labels {
        self.epub.labels(pos)
    }

    fn toc_target(&mut self, index: usize) -> Option<Pos> {
        self.epub.toc_target(index)
    }

    fn scrub(&mut self, fraction: f32) -> Pos {
        self.epub.scrub(fraction)
    }

    fn page_size(&self) -> (f32, f32) {
        self.epub.page_size()
    }

    fn has_background_work(&self) -> bool {
        self.epub.has_background_work()
    }

    fn background_step(&mut self, here: Pos) -> bool {
        self.epub.background_step(here)
    }
}

impl ReflowSource {
    pub fn toc(&self) -> Vec<(String, usize)> {
        self.epub.toc()
    }

    pub fn title(&self) -> Option<String> {
        self.epub.title()
    }
}
