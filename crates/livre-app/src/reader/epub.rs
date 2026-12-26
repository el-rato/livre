//! EPUB pages for the reader: our layout engine paginates chapters (the
//! current one first, the rest in the background) and the page renderer
//! draws them.

use livre_core::Locator;
use livre_epub::{EpubBook, resolve_path};
use livre_layout::{Chapter, LayoutEngine, ReadingStyle, Resources, Viewport};
use livre_render::{Mark, PageRenderer, RenderedPage, Theme};

use super::text::PagedText;
use super::{Labels, PageBuf, PageSource, Place, Pos};

struct EpubResources<'a>(&'a EpubBook);

impl Resources for EpubResources<'_> {
    fn resolve(&self, base: &str, href: &str) -> String {
        resolve_path(base, href)
    }
    fn stylesheet(&self, path: &str) -> Option<String> {
        self.0.read_string(path).ok()
    }
    fn image_size(&self, path: &str) -> Option<(u32, u32)> {
        let bytes = self.0.read(path).ok()?;
        let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?;
        reader.into_dimensions().ok()
    }
}

pub struct EpubSource {
    book: EpubBook,
    engine: LayoutEngine,
    renderer: PageRenderer,
    chapters: Vec<Option<Chapter>>,
    viewport: Viewport,
    scale: f32,
    style: ReadingStyle,
    theme: Theme,
}

impl EpubSource {
    pub fn new(book: EpubBook, theme: Theme) -> Self {
        let chapters = (0..book.spine.len()).map(|_| None).collect();
        Self {
            book,
            engine: LayoutEngine::new(),
            renderer: PageRenderer::new(),
            chapters,
            viewport: Viewport {
                width: 0.0,
                height: 0.0,
            },
            scale: 0.0,
            style: ReadingStyle::default(),
            theme,
        }
    }

    pub fn toc(&self) -> Vec<(String, usize)> {
        self.book
            .toc
            .iter()
            .map(|e| (e.title.clone(), e.depth))
            .collect()
    }

    pub fn title(&self) -> Option<String> {
        self.book.title.clone()
    }

    /// Chapter `i`, laid out now if it wasn't.
    pub fn laid_out(&mut self, i: usize) -> &Chapter {
        self.chapter(i)
    }

    pub fn chapter_if_laid_out(&self, i: usize) -> Option<&Chapter> {
        self.chapters.get(i)?.as_ref()
    }

    fn chapter(&mut self, i: usize) -> &Chapter {
        if self.chapters[i].is_none() {
            let path = self.book.spine[i].path.clone();
            let html = self.book.read_string(&path).unwrap_or_default();
            let started = std::time::Instant::now();
            let chapter = self.engine.layout_chapter(
                &html,
                &path,
                &EpubResources(&self.book),
                &self.style,
                self.viewport,
            );
            tracing::debug!(chapter = i, pages = chapter.pages.len(), elapsed = ?started.elapsed(), "laid out");
            self.chapters[i] = Some(chapter);
        }
        self.chapters[i].as_ref().expect("just laid out")
    }

    fn page_counts(&self) -> Option<Vec<usize>> {
        self.chapters
            .iter()
            .map(|c| c.as_ref().map(|c| c.pages.len()))
            .collect()
    }

    /// Index of the TOC entry the page at `pos` belongs to.
    fn toc_current(&self, (c, p): Pos) -> Option<usize> {
        let chapter = self.chapters[c].as_ref()?;
        let page_end = chapter.pages.get(p + 1).map_or(usize::MAX, |pg| pg.start);
        let mut current = None;
        for (i, entry) in self.book.toc.iter().enumerate() {
            let Some(spine) = self.book.spine_index(&entry.path) else {
                continue;
            };
            let offset = match (&entry.fragment, &self.chapters[spine]) {
                (Some(f), Some(ch)) => ch.anchor(f).unwrap_or(0),
                _ => 0,
            };
            if (spine, offset) < (c, page_end) {
                current = Some(i);
            }
        }
        current
    }
}

impl PageSource for EpubSource {
    fn configure(&mut self, viewport: Viewport, scale: f32, style: &ReadingStyle) -> bool {
        let mut style = style.clone();
        style.language = self.book.language.clone().unwrap_or_else(|| "en".into());
        if viewport == self.viewport && scale == self.scale && style == self.style {
            return false;
        }
        self.viewport = viewport;
        self.scale = scale;
        self.style = style;
        self.chapters.iter_mut().for_each(|c| *c = None);
        true
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
    }

    fn locate(&mut self, loc: Locator) -> Pos {
        let (spine, offset) = match loc {
            Locator::Epub { spine, offset } => (spine, offset),
            Locator::Pdf { .. } => (0, 0),
        };
        let spine = spine.min(self.book.spine.len().saturating_sub(1));
        let page = self.chapter(spine).page_for_offset(offset);
        (spine, page)
    }

    fn locator(&self, (c, p): Pos) -> Option<Locator> {
        let chapter = self.chapters.get(c)?.as_ref()?;
        Some(Locator::Epub {
            spine: c,
            offset: chapter.pages.get(p).map_or(0, |pg| pg.start),
        })
    }

    fn next(&mut self, (c, p): Pos) -> Option<Pos> {
        if p + 1 < self.chapter(c).pages.len() {
            return Some((c, p + 1));
        }
        (c + 1 < self.book.spine.len()).then_some((c + 1, 0))
    }

    fn prev(&mut self, (c, p): Pos) -> Option<Pos> {
        if p > 0 {
            return Some((c, p - 1));
        }
        if c == 0 {
            return None;
        }
        let last = self.chapter(c - 1).pages.len().saturating_sub(1);
        Some((c - 1, last))
    }

    fn render(&mut self, pos: Pos) -> PageBuf {
        self.render_marked(pos, &[])
    }

    fn render_marked(&mut self, pos: Pos, marks: &[Mark]) -> PageBuf {
        // Pages of the next or previous chapter can be asked for before the
        // background layout reaches them (e.g. preloading across a chapter
        // boundary), so lay the chapter out here if needed.
        self.chapter(pos.0);
        let book = &self.book;
        let chapter = self.chapters[pos.0].as_ref().expect("laid out just above");
        let page: RenderedPage = self.renderer.render_marked(
            chapter,
            pos.1,
            self.scale,
            &self.theme,
            &|p| book.read(p).ok(),
            marks,
        );
        PageBuf::clone_from_slice(&page.rgba, page.width, page.height)
    }

    fn progress(&self, (c, p): Pos) -> f32 {
        match self.page_counts() {
            Some(counts) => {
                let total: usize = counts.iter().sum();
                let before: usize = counts[..c].iter().sum();
                (before + p) as f32 / (total.max(2) - 1) as f32
            }
            None => {
                let pages = self.chapters[c]
                    .as_ref()
                    .map_or(1, |ch| ch.pages.len().max(1));
                (c as f32 + p as f32 / pages as f32) / self.book.spine.len().max(1) as f32
            }
        }
    }

    fn labels(&self, pos: Pos) -> Labels {
        let pages_in_chapter = self.chapters[pos.0].as_ref().map_or(1, |c| c.pages.len());
        let left = pages_in_chapter.saturating_sub(pos.1 + 1);
        let page_hint = match left {
            0 => "Last page in chapter".to_string(),
            1 => "1 page left in chapter".to_string(),
            n => format!("{n} pages left in chapter"),
        };
        let place = self.page_counts().map(|counts| {
            let total: usize = counts.iter().sum();
            let page = counts[..pos.0].iter().sum::<usize>() + pos.1;
            Place {
                page,
                total,
                chapter_left: Some(left),
                last: page + 1 >= total,
            }
        });
        let page_label = place.map_or_else(String::new, |p| {
            format!("Page {} of {}", p.page + 1, p.total)
        });
        let toc_current = self.toc_current(pos);
        let chapter_title = toc_current
            .and_then(|i| self.book.toc.get(i))
            .map(|e| e.title.clone())
            .or_else(|| self.book.title.clone())
            .unwrap_or_default();
        Labels {
            chapter_title,
            page_label,
            page_hint,
            toc_current,
            place,
        }
    }

    fn toc_target(&mut self, index: usize) -> Option<Pos> {
        let entry = self.book.toc.get(index).cloned()?;
        let spine = self.book.spine_index(&entry.path)?;
        let chapter = self.chapter(spine);
        let offset = entry
            .fragment
            .as_deref()
            .and_then(|f| chapter.anchor(f))
            .unwrap_or(0);
        Some((spine, chapter.page_for_offset(offset)))
    }

    fn scrub(&mut self, fraction: f32) -> Pos {
        let pos = match self.page_counts() {
            Some(counts) => {
                let total: usize = counts.iter().sum();
                let mut target = ((total.max(1) - 1) as f32 * fraction).round() as usize;
                let mut found = (0, 0);
                for (c, n) in counts.iter().enumerate() {
                    if target < *n {
                        found = (c, target);
                        break;
                    }
                    target -= n;
                    found = (c, n.saturating_sub(1));
                }
                found
            }
            None => {
                let n = self.book.spine.len().max(1);
                (((n - 1) as f32 * fraction).round() as usize, 0)
            }
        };
        self.chapter(pos.0);
        pos
    }

    fn has_background_work(&self) -> bool {
        self.chapters.iter().any(Option::is_none)
    }

    /// Lay out the not-yet-laid-out chapter closest to the reader.
    fn background_step(&mut self, here: Pos) -> bool {
        let next = (0..self.chapters.len())
            .filter(|&i| self.chapters[i].is_none())
            .min_by_key(|&i| i.abs_diff(here.0));
        if let Some(i) = next {
            self.chapter(i);
            // Page totals are known now: the labels need refreshing.
            return self.chapters.iter().all(Option::is_some);
        }
        false
    }

    fn page_size(&self) -> (f32, f32) {
        (self.viewport.width, self.viewport.height)
    }

    fn text_chapter(&mut self, section: usize) -> Option<&dyn PagedText> {
        (section < self.chapters.len()).then(|| self.chapter(section) as &dyn PagedText)
    }

    fn chapter_ready(&self, section: usize) -> Option<&dyn PagedText> {
        self.chapter_if_laid_out(section)
            .map(|c| c as &dyn PagedText)
    }

    fn text_locator(&self, section: usize, offset: usize) -> Option<Locator> {
        Some(Locator::Epub {
            spine: section,
            offset,
        })
    }

    fn text_point(&mut self, loc: Locator) -> Option<(usize, usize)> {
        match loc {
            Locator::Epub { spine, offset } if spine < self.chapters.len() => Some((spine, offset)),
            _ => None,
        }
    }

    fn section_of(&self, loc: &Locator) -> Option<usize> {
        match *loc {
            Locator::Epub { spine, .. } if spine < self.chapters.len() => Some(spine),
            _ => None,
        }
    }
}
