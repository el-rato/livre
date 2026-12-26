//! PDF pages for the reader, laid out like a book rather than a document.
//!
//! - The printed margins are trimmed: we find the box the text sits in
//!   across the book, crop every page to it, and give the result the
//!   reader's own margins, so text is as large as the window allows.
//! - Wide windows show two pages side by side with a shadow at the spine
//!   (the first page alone, like a cover).
//! - Where that would make the print too small to read (`READABLE`), a page
//!   is shown larger by itself, unless the reader chose a size.
//! - Zoom past "fit" shows one page per screen at a time, split into
//!   overlapping screens that turn like pages.
//! - Pages are recoloured for the reading theme, with a little extra weight
//!   in thin antialiased text so it reads like print.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use livre_core::Locator;
use livre_layout::{ReadingStyle, Rect, Viewport};
use livre_pdf::figures::figure_regions;
use livre_pdf::reflow::{PageText, Region};
use livre_pdf::words::{PageWords, page_words};
use livre_pdf::{OutlineEntry, PageImage, PdfDocument};
use livre_render::{Mark, Theme, mark_over};

use super::text::{PagedText, PrintedText, Shown};
use super::{Labels, PageBuf, PageSource, Place, Pos};

/// Page margins in logical px: sides, top, bottom (the footer sits in it).
const MARGIN_X: f32 = 44.0;
const MARGIN_TOP: f32 = 36.0;
const MARGIN_BOTTOM: f32 = 52.0;
/// Space between the two pages of a spread, logical px.
const GUTTER: f32 = 64.0;
/// Show a spread when it keeps at least this much of the one-page size.
const SPREAD_MIN: f32 = 0.85;
/// Zoomed screens overlap by this share, so no line is lost at the seam.
const OVERLAP: f32 = 0.1;
/// Most zoom past "fit" there is, as a multiple of fit.
pub const MAX_ZOOM: f32 = 4.0;
/// "Zoom" that leaves the size to us.
pub const AUTO: f32 = 0.0;
/// Print smaller than this (logical px, the size of the type) is shown
/// larger, about `COMFORTABLE`.
const READABLE: f32 = 12.0;
const COMFORTABLE: f32 = 15.5;
/// Pages sampled for the size of the print, and texts of pages kept.
const SIZE_SAMPLES: usize = 7;
const KEEP_TEXTS: usize = 24;
/// Antialiasing gamma for ink: below 1 thickens thin, light strokes.
const INK_GAMMA: f32 = 0.8;
/// Pages sampled to find where the text sits.
const TRIM_SAMPLES: usize = 12;

/// A box as fractions of the page: left, top, right, bottom.
type Frac = [f32; 4];
const WHOLE: Frac = [0.0, 0.0, 1.0, 1.0];

pub struct PdfSource {
    doc: PdfDocument,
    title: String,
    outline: Vec<OutlineEntry>,
    /// The size most pages share, in points.
    typical: (f32, f32),
    /// Where the text sits on most pages.
    trim: Frac,
    /// Pages with ink outside `trim` (covers, plates): shown whole.
    untrimmed: RefCell<HashMap<usize, bool>>,
    /// Size of the type most text is set in, points; `None` without text.
    type_size: Option<f32>,
    /// Where the words are on pages lately asked for.
    words: RefCell<HashMap<usize, Rc<PageWords>>>,
    /// The same for what's shown together, by its first page.
    texts: HashMap<usize, PrintedText>,
    /// Each page's plain text, once it was searched.
    plain: HashMap<usize, Rc<str>>,
    /// Photos per page (points), spared when a theme recolours the page.
    photos: HashMap<usize, Vec<Region>>,
    /// Canvas (the whole reading area) in device pixels.
    canvas: (u32, u32),
    scale: f32,
    /// The zoom asked for (or `AUTO`), and what that comes to.
    asked: f32,
    zoom: f32,
    spread_allowed: bool,
    spread: bool,
    theme: Theme,
}

/// Which part of a rendered page (from `x`, `y`) goes where on the canvas.
#[derive(Clone, Copy, Debug)]
struct Placed {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    dx: i64,
    dy: i64,
}

/// Where page content goes on the canvas, device px.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl PdfSource {
    pub fn new(doc: PdfDocument, fallback_title: &str, theme: Theme) -> Self {
        let info = doc.info();
        let outline = doc.outline();
        let typical = typical_size(&doc);
        let started = std::time::Instant::now();
        let trim = find_trim(&doc);
        let type_size = type_size(&doc);
        tracing::info!(
            backend = doc.backend_name(),
            pages = doc.page_count(),
            outline = outline.len(),
            ?trim,
            ?type_size,
            trim_took = ?started.elapsed(),
            "PDF opened"
        );
        Self {
            title: info.title.unwrap_or_else(|| fallback_title.to_string()),
            doc,
            outline,
            typical,
            trim,
            untrimmed: RefCell::default(),
            type_size,
            words: RefCell::default(),
            texts: HashMap::new(),
            plain: HashMap::new(),
            photos: HashMap::new(),
            canvas: (0, 0),
            scale: 1.0,
            asked: 1.0,
            zoom: 1.0,
            spread_allowed: true,
            spread: false,
            theme,
        }
    }

    pub fn toc(&self) -> Vec<(String, usize)> {
        self.outline
            .iter()
            .map(|e| (e.title.clone(), e.depth))
            .collect()
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    fn last(&self) -> usize {
        self.doc.page_count() - 1
    }

    // --- Geometry ---------------------------------------------------------

    /// The text area of the canvas: inside the reader's margins.
    fn body(&self) -> Area {
        let (w, h) = (self.canvas.0 as f32, self.canvas.1 as f32);
        let mx = (MARGIN_X * self.scale).round();
        let top = (MARGIN_TOP * self.scale).round();
        let bottom = (MARGIN_BOTTOM * self.scale).round();
        Area {
            x: mx,
            y: top,
            w: (w - 2.0 * mx).max(1.0),
            h: (h - top - bottom).max(1.0),
        }
    }

    fn gutter(&self) -> f32 {
        (GUTTER * self.scale).round()
    }

    /// Whether `page` keeps all its ink inside the book's trim box.
    /// Checked once per page on a small render.
    fn trims(&self, page: usize) -> bool {
        if self.trim == WHOLE {
            return true;
        }
        if let Some(&whole) = self.untrimmed.borrow().get(&page) {
            return !whole;
        }
        let whole = match self.doc.render_to_fit(page, 200, 200) {
            Ok(img) => ink_outside(&img, self.trim),
            Err(_) => false,
        };
        self.untrimmed.borrow_mut().insert(page, whole);
        !whole
    }

    /// The part of `page` we show, as fractions of it.
    fn crop(&self, page: usize) -> Frac {
        if self.trims(page) { self.trim } else { WHOLE }
    }

    /// The cropped page's size in points.
    fn crop_size(&self, page: usize) -> (f32, f32) {
        let (w, h) = self.doc.page_size(page).unwrap_or(self.typical);
        let c = self.crop(page);
        ((c[2] - c[0]) * w, (c[3] - c[1]) * h)
    }

    /// Fit scale (device px per point) for a crop of `size` in one slot.
    fn fit(&self, size: (f32, f32)) -> f32 {
        let body = self.body();
        let slot_w = if self.spread {
            (body.w - self.gutter()) / 2.0
        } else {
            body.w
        };
        (slot_w / size.0).min(body.h / size.1).max(0.01)
    }

    /// Scale for `page`: fit, times zoom (one page only), but never wider
    /// than the body.
    fn page_scale(&self, page: usize) -> f32 {
        let size = self.crop_size(page);
        let fit = self.fit(size);
        if self.spread || self.zoom <= 1.0 {
            return fit;
        }
        let widest = self.body().w / size.0;
        (fit * self.zoom).min(widest.max(fit))
    }

    /// The zoom actually in effect (it stops where the page fills the width).
    fn effective_zoom(&self, page: usize) -> f32 {
        let size = self.crop_size(page);
        let fit = self.fit(size);
        self.page_scale(page) / fit
    }

    /// Screens a zoomed page takes, and the step between them, device px.
    fn screens(&self, page: usize) -> (usize, f32) {
        let height = self.crop_size(page).1 * self.page_scale(page);
        let view = self.body().h;
        if height <= view + 0.5 {
            return (1, view);
        }
        let step = (view * (1.0 - OVERLAP)).floor().max(1.0);
        let more = ((height - view) / step).ceil();
        // Even steps: no last screen with only a line that's new.
        (1 + more as usize, (height - view) / more)
    }

    /// First page of the spread `page` is on: the cover alone, then pairs.
    fn spread_start(&self, page: usize) -> usize {
        if !self.spread || page == 0 {
            page
        } else {
            page - (page + 1) % 2
        }
    }

    fn spread_pages(&self, start: usize) -> Vec<usize> {
        if self.spread && start > 0 && start < self.last() {
            vec![start, start + 1]
        } else {
            vec![start]
        }
    }

    fn decide_spread(&mut self) {
        let (w, h) = self.typical;
        let t = self.trim;
        let size = ((t[2] - t[0]) * w, (t[3] - t[1]) * h);
        let body = self.body();
        let one = (body.w / size.0).min(body.h / size.1);
        let two = ((body.w - self.gutter()) / 2.0 / size.0).min(body.h / size.1);
        // The size of the print, in logical px, at a scale.
        let print = |scale: f32| self.type_size.map_or(f32::MAX, |s| s * scale / self.scale);
        let auto = self.asked == AUTO;
        self.zoom = if auto { 1.0 } else { self.asked };
        self.spread = self.spread_allowed
            && self.zoom <= 1.0
            && self.doc.page_count() > 2
            && two >= one * SPREAD_MIN
            && !(auto && print(two) < READABLE);
        if auto && !self.spread && print(one) < READABLE {
            self.zoom = comfortable_zoom(body.h / (size.1 * one), COMFORTABLE / print(one));
        }
        self.texts.clear();
    }

    // --- Text -------------------------------------------------------------

    fn words(&self, page: usize) -> Rc<PageWords> {
        if let Some(words) = self.words.borrow().get(&page) {
            return words.clone();
        }
        let glyphs = self.doc.glyphs(page).unwrap_or_default();
        let words = Rc::new(page_words(&glyphs));
        let mut kept = self.words.borrow_mut();
        if kept.len() >= KEEP_TEXTS {
            kept.clear();
        }
        kept.insert(page, words.clone());
        words
    }

    /// The text shown with `first`, and where each screen has it.
    fn printed(&self, first: usize) -> PrintedText {
        let pages = self.areas(first).into_iter().map(|(page, area)| {
            let scale = self.page_scale(page);
            let screens = (0..self.screens(page).0)
                .map(|screen| {
                    let size = self.pixels(page, scale);
                    self.shown(page, size, self.place(page, screen, area, size))
                })
                .collect();
            (page, self.words(page), screens)
        });
        PrintedText::new(pages.collect())
    }

    /// The size `page` renders at, device px.
    fn pixels(&self, page: usize, scale: f32) -> (f32, f32) {
        let (w, h) = self.doc.page_size(page).unwrap_or(self.typical);
        ((w * scale).round().max(1.0), (h * scale).round().max(1.0))
    }

    /// `at` in the terms of the text: points and logical px.
    fn shown(&self, page: usize, rendered: (f32, f32), at: Placed) -> Shown {
        let width = self.doc.page_size(page).unwrap_or(self.typical).0;
        let px = |v: i64| v as f32 / self.scale;
        Shown {
            origin: (px(at.dx - at.x), px(at.dy - at.y)),
            scale: rendered.0 / width.max(1.0) / self.scale,
            clip: Rect {
                x: px(at.dx),
                y: px(at.dy),
                w: px(at.w),
                h: px(at.h),
            },
        }
    }

    fn has_words(&self, page: usize) -> bool {
        !self.words(page).lines.is_empty()
    }

    /// Where the pages shown with `first` go on the canvas.
    fn areas(&self, first: usize) -> Vec<(usize, Area)> {
        let body = self.body();
        let pages = self.spread_pages(first);
        let &[left, right] = &pages[..] else {
            return vec![(first, body)];
        };
        // Pages sit against the spine, not in the middle of their slots.
        let slot = (body.w - self.gutter()) / 2.0;
        let wide = |page| (self.crop_size(page).0 * self.page_scale(page)).round();
        let (lw, rw) = (wide(left), wide(right));
        let area = |x, w| Area { x, w, ..body };
        vec![
            (left, area(body.x + slot - lw, lw)),
            (right, area(body.x + slot + self.gutter(), rw)),
        ]
    }

    /// Screen `screen` of `page`, rendered at `iw` × `ih` px, centred in `area`.
    fn place(&self, page: usize, screen: usize, area: Area, (iw, ih): (f32, f32)) -> Placed {
        let crop = self.crop(page);
        let cw = ((crop[2] - crop[0]) * iw).round() as i64;
        let ch = ((crop[3] - crop[1]) * ih).round() as i64;
        // Zoomed: which slice of it this screen shows.
        let (_, step) = self.screens(page);
        let offset = if ch as f32 > area.h {
            ((screen as f32 * step).min(ch as f32 - area.h)).round() as i64
        } else {
            0
        };
        let h = ch.min(area.h as i64);
        Placed {
            x: (crop[0] * iw).round() as i64,
            y: (crop[1] * ih).round() as i64 + offset,
            w: cw.min(area.w as i64),
            h,
            dx: (area.x + ((area.w - cw as f32) / 2.0).max(0.0)).round() as i64,
            dy: (area.y + ((area.h - h as f32) / 2.0).max(0.0)).round() as i64,
        }
    }

    fn is_dark(&self) -> bool {
        self.theme.background[..3]
            .iter()
            .map(|&c| u32::from(c))
            .sum::<u32>()
            < 384
    }

    // --- Drawing ----------------------------------------------------------

    /// The photos on `page`: figures with lots of mid-tones or colour (line
    /// drawings and tables are recoloured with the text). Needs the page's
    /// text, so only PDFium finds them.
    fn photos(&mut self, page: usize) -> Vec<Region> {
        if let Some(p) = self.photos.get(&page) {
            return p.clone();
        }
        let found = (|| {
            let glyphs = self.doc.glyphs(page).ok()?;
            let (width, height) = self.doc.page_size(page)?;
            let text = PageText {
                width,
                height,
                glyphs,
                figures: Vec::new(),
            };
            let regions = figure_regions(&self.doc, page, &text);
            if regions.is_empty() {
                return Some(Vec::new());
            }
            let small = self.doc.render(page, 0.5).ok()?;
            Some(
                regions
                    .into_iter()
                    .filter(|r| is_photo(&small, 0.5, r))
                    // Figures come padded with paper; the paper recolours.
                    .map(|r| Region {
                        x0: r.x0 + PHOTO_INSET,
                        y0: r.y0 + PHOTO_INSET,
                        x1: r.x1 - PHOTO_INSET,
                        y1: r.y1 - PHOTO_INSET,
                    })
                    .collect(),
            )
        })()
        .unwrap_or_default();
        self.photos.insert(page, found.clone());
        found
    }

    /// Draw `page` (cropped, scaled, screen `screen`) into `area`, centred.
    /// Returns where its photos landed on the canvas (x, y, w, h).
    fn draw_page(
        &mut self,
        out: &mut [u8],
        page: usize,
        screen: usize,
        area: Area,
    ) -> Vec<[i64; 4]> {
        let scale = self.page_scale(page);
        let img = match self.doc.render(page, scale) {
            Ok(img) => img,
            Err(err) => {
                tracing::warn!(page, %err, "could not render PDF page");
                return Vec::new();
            }
        };
        let (iw, ih) = (img.width as f32, img.height as f32);
        let at = self.place(page, screen, area, (iw, ih));
        blit(
            out,
            self.canvas,
            &img,
            (at.x, at.y, at.w, at.h),
            (at.dx, at.dy),
        );
        if is_original(&self.theme) {
            return Vec::new();
        }
        self.photo_rects(page, (iw, ih), (at.x, at.y), (at.dx, at.dy), (at.w, at.h))
    }

    /// Where `page`'s photos land on a canvas: the page was rendered at
    /// `rendered` px, its pixels from `src` drawn at `dst`, `shown` big.
    fn photo_rects(
        &mut self,
        page: usize,
        rendered: (f32, f32),
        (sx0, sy0): (i64, i64),
        (dx, dy): (i64, i64),
        (shown_w, shown_h): (i64, i64),
    ) -> Vec<[i64; 4]> {
        let (pw, ph) = self.doc.page_size(page).unwrap_or(self.typical);
        let (sx, sy) = (rendered.0 / pw.max(1.0), rendered.1 / ph.max(1.0));
        self.photos(page)
            .iter()
            .filter_map(|r| {
                let x0 = (dx + (r.x0 * sx).round() as i64 - sx0).max(dx);
                let y0 = (dy + (r.y0 * sy).round() as i64 - sy0).max(dy);
                let x1 = (dx + (r.x1 * sx).round() as i64 - sx0).min(dx + shown_w);
                let y1 = (dy + (r.y1 * sy).round() as i64 - sy0).min(dy + shown_h);
                (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
            })
            .collect()
    }
}

impl PageSource for PdfSource {
    fn configure(&mut self, viewport: Viewport, scale: f32, _style: &ReadingStyle) -> bool {
        let canvas = (
            (viewport.width * scale).round().max(1.0) as u32,
            (viewport.height * scale).round().max(1.0) as u32,
        );
        let changed = canvas != self.canvas || scale != self.scale;
        self.canvas = canvas;
        self.scale = scale;
        self.decide_spread();
        changed
    }

    fn set_zoom(&mut self, zoom: f32, spread: bool) -> bool {
        let zoom = if zoom == AUTO {
            AUTO
        } else {
            zoom.clamp(1.0, MAX_ZOOM)
        };
        if zoom == self.asked && spread == self.spread_allowed {
            return false;
        }
        self.asked = zoom;
        self.spread_allowed = spread;
        self.decide_spread();
        true
    }

    fn scroll_layout(&mut self, width_px: u32) -> Option<Vec<u32>> {
        let t = self.trim;
        Some(
            (0..self.doc.page_count())
                .map(|page| {
                    let (w, h) = self.doc.page_size(page).unwrap_or(self.typical);
                    let aspect = ((t[3] - t[1]) * h) / ((t[2] - t[0]) * w).max(1.0);
                    (width_px as f32 * aspect).round().max(1.0) as u32
                })
                .collect(),
        )
    }

    fn render_scroll(&mut self, page: usize, width_px: u32, height_px: u32) -> Option<PageBuf> {
        let mut buf = PageBuf::new(width_px, height_px);
        let out = buf.make_mut_bytes();
        out.fill(255);
        let (at, size) = self.scroll_place(page, width_px, height_px);
        let (pw, _) = self.doc.page_size(page).unwrap_or(self.typical);
        let img = self.doc.render(page, size.0 / pw.max(1.0)).ok()?;
        let (iw, ih) = (img.width as f32, img.height as f32);
        let (cx, cy, cw, ch, dx, dy) = (at.x, at.y, at.w, at.h, at.dx, at.dy);
        let canvas = (width_px, height_px);
        blit(out, canvas, &img, (cx, cy, cw, ch), (dx, dy));
        let photos = if is_original(&self.theme) {
            Vec::new()
        } else {
            self.photo_rects(page, (iw, ih), (cx, cy), (dx, dy), (cw, ch))
        };
        recolor_around(out, canvas, &self.theme, &photos);
        Some(buf)
    }

    fn zoom(&mut self, (page, _): Pos) -> f32 {
        if self.spread {
            1.0
        } else {
            self.effective_zoom(page)
        }
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
    }

    fn locate(&mut self, loc: Locator) -> Pos {
        let Locator::Pdf { page, y } = loc else {
            return (0, 0);
        };
        let page = page.min(self.last());
        if self.spread {
            return (self.spread_start(page), 0);
        }
        let (screens, step) = self.screens(page);
        if screens == 1 || y == 0 {
            return (page, 0);
        }
        let share = f32::from(y) / 1000.0;
        if self.has_words(page) {
            let text = self.printed(page);
            let offset = text.offset_on(page, share).unwrap_or(0);
            return (page, text.page_for_offset(offset));
        }
        let at = share * self.crop_size(page).1 * self.page_scale(page);
        (page, ((at / step).round() as usize).min(screens - 1))
    }

    /// How far into the page's text a screen starts (into the page, when it
    /// has no text): that survives a change of size.
    fn locator(&self, (page, screen): Pos) -> Option<Locator> {
        let share = if screen == 0 {
            0.0
        } else if self.has_words(page) {
            let text = self.printed(page);
            text.page_range(screen).start as f32 / text.text().len().max(1) as f32
        } else {
            let (_, step) = self.screens(page);
            screen as f32 * step / (self.crop_size(page).1 * self.page_scale(page)).max(1.0)
        };
        // Up: down might be the line before.
        let y = (share * 1000.0).ceil().min(1000.0) as u16;
        Some(Locator::Pdf { page, y })
    }

    fn next(&mut self, (page, screen): Pos) -> Option<Pos> {
        if self.spread {
            let next = if page == 0 { 1 } else { page + 2 };
            return (next <= self.last()).then_some((next, 0));
        }
        if screen + 1 < self.screens(page).0 {
            return Some((page, screen + 1));
        }
        (page < self.last()).then_some((page + 1, 0))
    }

    fn prev(&mut self, (page, screen): Pos) -> Option<Pos> {
        if self.spread {
            return match page {
                0 => None,
                1 | 2 => Some((0, 0)),
                p => Some((self.spread_start(p - 2), 0)),
            };
        }
        if screen > 0 {
            return Some((page, screen - 1));
        }
        if page == 0 {
            return None;
        }
        let screens = self.screens(page - 1).0;
        Some((page - 1, screens - 1))
    }

    fn is_spread(&self) -> bool {
        self.spread
    }

    fn render_marked(&mut self, pos: Pos, marks: &[Mark]) -> PageBuf {
        let mut buf = self.render(pos);
        self.draw_marks(&mut buf, marks);
        buf
    }

    fn draw_marks(&self, page: &mut PageBuf, marks: &[Mark]) {
        let (width, dark) = (page.width(), self.is_dark());
        if !marks.is_empty() {
            mark_over(page.make_mut_bytes(), width, self.scale, marks, dark);
        }
    }

    fn text_chapter(&mut self, section: usize) -> Option<&dyn PagedText> {
        if section > self.last() {
            return None;
        }
        if !self.texts.contains_key(&section) {
            if self.texts.len() >= KEEP_TEXTS {
                self.texts.clear();
            }
            self.texts.insert(section, self.printed(section));
        }
        self.chapter_ready(section)
    }

    fn chapter_ready(&self, section: usize) -> Option<&dyn PagedText> {
        self.texts.get(&section).map(|t| t as &dyn PagedText)
    }

    fn text_locator(&self, section: usize, offset: usize) -> Option<Locator> {
        let (page, at, len) = self.texts.get(&section)?.in_page(offset)?;
        let y = (at * 1000 / len.max(1)) as u16;
        Some(Locator::Pdf { page, y })
    }

    fn text_point(&mut self, loc: Locator) -> Option<(usize, usize)> {
        let section = self.section_of(&loc)?;
        let Locator::Pdf { page, y } = loc else {
            return None;
        };
        self.text_chapter(section)?;
        let offset = self.texts[&section].offset_on(page, f32::from(y) / 1000.0)?;
        Some((section, offset))
    }

    fn section_of(&self, loc: &Locator) -> Option<usize> {
        match *loc {
            Locator::Pdf { page, .. } if page <= self.last() => Some(self.spread_start(page)),
            _ => None,
        }
    }

    /// Reads every page: only its plain text is kept.
    fn search_text(&mut self, section: usize) -> Option<Rc<str>> {
        if section > self.last() {
            return None;
        }
        if self.spread_start(section) != section {
            return Some("".into()); // with the page before
        }
        let mut all = String::new();
        for page in self.spread_pages(section) {
            if !self.plain.contains_key(&page) {
                let glyphs = self.doc.glyphs(page).unwrap_or_default();
                self.plain.insert(page, page_words(&glyphs).text.into());
            }
            if !all.is_empty() {
                all.push('\n');
            }
            all.push_str(&self.plain[&page]);
        }
        Some(all.into())
    }

    fn scroll_text(&self, page: usize, width_px: u32, height_px: u32) -> Option<PrintedText> {
        let (at, size) = self.scroll_place(page, width_px, height_px);
        let shown = vec![self.shown(page, size, at)];
        Some(PrintedText::new(vec![(page, self.words(page), shown)]))
    }

    /// The place in the page's text for a height on the page.
    fn locator_at(&self, page: usize, height: f32) -> Locator {
        let words = self.words(page);
        let (crop, (_, h)) = (
            self.crop(page),
            self.doc.page_size(page).unwrap_or(self.typical),
        );
        let y = (crop[1] + height * (crop[3] - crop[1])) * h;
        let line = words.lines.iter().filter(|l| l.y1 >= y);
        let line = line.min_by(|a, b| a.y0.total_cmp(&b.y0));
        let share = match line {
            _ if height <= 0.0 => 0.0,
            Some(l) => l.range.start as f32 / words.text.len().max(1) as f32,
            None => height,
        };
        let y = (share * 1000.0).ceil().clamp(0.0, 1000.0) as u16;
        Locator::Pdf { page, y }
    }

    fn height_of(&self, page: usize, y: u16) -> f32 {
        let share = f32::from(y) / 1000.0;
        let words = self.words(page);
        let offset = (words.text.len() as f32 * share) as usize;
        let line = words.lines.iter().find(|l| l.range.end >= offset);
        let Some(line) = line.filter(|_| y > 0) else {
            return share;
        };
        let (crop, (_, h)) = (
            self.crop(page),
            self.doc.page_size(page).unwrap_or(self.typical),
        );
        ((line.y0 / h - crop[1]) / (crop[3] - crop[1])).clamp(0.0, 1.0)
    }

    fn render(&mut self, (page, screen): Pos) -> PageBuf {
        let (cw, ch) = self.canvas;
        let mut buf = PageBuf::new(cw, ch);
        let out = buf.make_mut_bytes();
        out.fill(255);
        let started = std::time::Instant::now();
        let areas = self.areas(page);
        let mut photos = Vec::new();
        for &(page, area) in &areas {
            photos.extend(self.draw_page(out, page, screen, area));
        }
        recolor_around(out, self.canvas, &self.theme, &photos);
        if areas.len() == 2 {
            shade_spine(
                out,
                self.canvas,
                cw as f32 / 2.0,
                self.gutter() * 0.5 + 6.0 * self.scale,
            );
        }
        tracing::debug!(page, screen, elapsed = ?started.elapsed(), "PDF page rendered");
        buf
    }

    fn progress(&self, (page, _): Pos) -> f32 {
        page as f32 / self.last().max(1) as f32
    }

    fn labels(&self, (page, _): Pos) -> Labels {
        let total = self.doc.page_count();
        let pages = self.spread_pages(page);
        let shown_last = *pages.last().unwrap_or(&page);
        let section = self.section(page);
        let left = match self.section_end(shown_last) {
            Some(end) => end - shown_last - 1,
            None => self.last() - shown_last,
        };
        let in_what = if section.is_some() && self.section_end(shown_last).is_some() {
            "in section"
        } else {
            "in document"
        };
        Labels {
            chapter_title: section
                .map(|i| self.outline[i].title.clone())
                .unwrap_or_else(|| self.title.clone()),
            page_label: if pages.len() == 2 {
                format!("Pages {}–{} of {total}", page + 1, page + 2)
            } else {
                format!("Page {} of {total}", page + 1)
            },
            page_hint: match left {
                0 if in_what == "in section" => "Last page in section".into(),
                0 => "Last page".into(),
                1 => format!("1 page left {in_what}"),
                n => format!("{n} pages left {in_what}"),
            },
            toc_current: section,
            place: Some(Place {
                page,
                total,
                chapter_left: (in_what == "in section").then_some(left),
                last: shown_last + 1 >= total,
            }),
        }
    }

    fn toc_target(&mut self, index: usize) -> Option<Pos> {
        let page = self.outline.get(index)?.page?;
        Some(self.locate(Locator::Pdf { page, y: 0 }))
    }

    fn scrub(&mut self, fraction: f32) -> Pos {
        let page = (self.last() as f32 * fraction).round() as usize;
        self.locate(Locator::Pdf { page, y: 0 })
    }

    fn page_size(&self) -> (f32, f32) {
        (
            self.canvas.0 as f32 / self.scale,
            self.canvas.1 as f32 / self.scale,
        )
    }
}

impl PdfSource {
    /// Where a page goes in a scrolling list, and the size it renders at.
    fn scroll_place(&self, page: usize, width_px: u32, height_px: u32) -> (Placed, (f32, f32)) {
        let crop = self.crop(page);
        let size = self.crop_size(page);
        let scale = (width_px as f32 / size.0).min(height_px as f32 / size.1);
        let (iw, ih) = self.pixels(page, scale);
        let w = (((crop[2] - crop[0]) * iw).round() as i64).min(i64::from(width_px));
        let h = (((crop[3] - crop[1]) * ih).round() as i64).min(i64::from(height_px));
        let at = Placed {
            x: (crop[0] * iw).round() as i64,
            y: (crop[1] * ih).round() as i64,
            w,
            h,
            dx: (i64::from(width_px) - w) / 2,
            dy: (i64::from(height_px) - h) / 2,
        };
        (at, (iw, ih))
    }

    /// The outline entry the page belongs to: the last one that starts on
    /// or before it.
    fn section(&self, page: usize) -> Option<usize> {
        let mut current = None;
        for (i, entry) in self.outline.iter().enumerate() {
            match entry.page {
                Some(p) if p <= page => current = Some(i),
                Some(p) if p > page => break,
                _ => {}
            }
        }
        current
    }

    /// First page of the next chapter-level section after `page`, if the
    /// outline says. Nested entries (figures, subsections) don't end one.
    fn section_end(&self, page: usize) -> Option<usize> {
        let level = self.chapter_level()?;
        self.outline
            .iter()
            .filter(|e| e.depth <= level)
            .filter_map(|e| e.page)
            .filter(|&p| p > page)
            .min()
    }

    /// The outline depth that holds the chapters: the shallowest one with
    /// at least two entries (a lone root is usually the book's title).
    fn chapter_level(&self) -> Option<usize> {
        let deepest = self.outline.iter().map(|e| e.depth).max()?;
        (0..=deepest)
            .find(|&d| self.outline.iter().filter(|e| e.depth == d).count() >= 2)
            .or(Some(0))
    }
}

// --- Helpers ---------------------------------------------------------------

/// Copy `src_rect` (x, y, w, h) of `img` to `dst` on a `canvas`-sized RGBA
/// buffer, clipped to both.
fn blit(
    out: &mut [u8],
    canvas: (u32, u32),
    img: &PageImage,
    (sx, sy, w, h): (i64, i64, i64, i64),
    (dx, dy): (i64, i64),
) {
    let (cw, ch) = (i64::from(canvas.0), i64::from(canvas.1));
    let (iw, ih) = (i64::from(img.width), i64::from(img.height));
    for row in 0..h {
        let (y_src, y_dst) = (sy + row, dy + row);
        if y_src < 0 || y_src >= ih || y_dst < 0 || y_dst >= ch {
            continue;
        }
        let x0 = 0.max(-sx).max(-dx);
        let x1 = w.min(iw - sx).min(cw - dx);
        if x1 <= x0 {
            continue;
        }
        let src = ((y_src * iw + sx + x0) * 4) as usize;
        let dst = ((y_dst * cw + dx + x0) * 4) as usize;
        let len = ((x1 - x0) * 4) as usize;
        out[dst..dst + len].copy_from_slice(&img.rgba[src..src + len]);
    }
}

/// Is this pixel ink rather than paper?
fn is_ink(px: &[u8; 4]) -> bool {
    px[0].min(px[1]).min(px[2]) < 225
}

/// Bounding box of the ink on a page, as fractions; `None` if blank.
fn ink_box(img: &PageImage) -> Option<Frac> {
    let (w, h) = (img.width as usize, img.height as usize);
    let px = img.rgba.as_chunks::<4>().0;
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if is_ink(&px[y * w + x]) {
                x0 = x0.min(x);
                x1 = x1.max(x + 1);
                y0 = y0.min(y);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x1 > x0).then_some([
        x0 as f32 / w as f32,
        y0 as f32 / h as f32,
        x1 as f32 / w as f32,
        y1 as f32 / h as f32,
    ])
}

/// Any ink outside `trim` (a pixel of slack)?
fn ink_outside(img: &PageImage, trim: Frac) -> bool {
    let (w, h) = (img.width as f32, img.height as f32);
    let Some(b) = ink_box(img) else {
        return false;
    };
    b[0] * w < trim[0] * w - 1.0
        || b[1] * h < trim[1] * h - 1.0
        || b[2] * w > trim[2] * w + 1.0
        || b[3] * h > trim[3] * h + 1.0
}

/// The box the text sits in across the book: the union of the ink on a
/// sample of pages, ignoring pages printed edge to edge (covers, plates),
/// padded a little. `WHOLE` when trimming wouldn't help.
fn find_trim(doc: &PdfDocument) -> Frac {
    let count = doc.page_count();
    let first = usize::from(count > 2); // skip a likely cover
    let span = count - first;
    let picks = span.min(TRIM_SAMPLES);
    let mut union: Option<Frac> = None;
    for k in 0..picks {
        let page = first + k * span / picks.max(1);
        let Ok(img) = doc.render_to_fit(page, 240, 240) else {
            continue;
        };
        let Some(b) = ink_box(&img) else { continue };
        if b[2] - b[0] > 0.96 && b[3] - b[1] > 0.96 {
            continue; // full bleed
        }
        union = Some(match union {
            None => b,
            Some(u) => [
                u[0].min(b[0]),
                u[1].min(b[1]),
                u[2].max(b[2]),
                u[3].max(b[3]),
            ],
        });
    }
    let Some(u) = union else { return WHOLE };
    let pad = 0.012;
    let t = [
        (u[0] - pad).max(0.0),
        (u[1] - pad).max(0.0),
        (u[2] + pad).min(1.0),
        (u[3] + pad).min(1.0),
    ];
    // Hardly any margin to gain, or a suspiciously small box: leave it.
    let (w, h) = (t[2] - t[0], t[3] - t[1]);
    if (w > 0.92 && h > 0.92) || w < 0.3 || h < 0.3 {
        WHOLE
    } else {
        t
    }
}

/// The size of the type most of the text is set in, points.
fn type_size(doc: &PdfDocument) -> Option<f32> {
    let count = doc.page_count();
    let mut sizes: HashMap<u32, usize> = HashMap::new();
    for i in 1..=SIZE_SAMPLES {
        // Not the front matter, nor the index.
        let glyphs = doc.glyphs(count * (i + 1) / (SIZE_SAMPLES + 3)).ok()?;
        for g in glyphs.iter().filter(|g| !g.ch.is_whitespace()) {
            *sizes.entry((g.size * 2.0).round() as u32).or_default() += 1;
        }
    }
    let (size, _) = sizes.into_iter().max_by_key(|&(size, n)| (n, size))?;
    (size > 0).then_some(size as f32 / 2.0)
}

/// The zoom that brings the print near the size `wanted` (times fit), so that
/// the page fills whole screens: `view` is a screen's height in pages.
fn comfortable_zoom(view: f32, wanted: f32) -> f32 {
    let wanted = wanted.clamp(1.0, MAX_ZOOM);
    // The most zoom that takes `n` screens.
    let most = |n: f32| view * (1.0 + (n - 1.0) * (1.0 - OVERLAP));
    let mut screens = 1.0;
    while most(screens) < wanted * 0.85 {
        screens += 1.0;
    }
    wanted.min(most(screens) * 0.999)
}

/// The page size most pages share (by count), in points.
fn typical_size(doc: &PdfDocument) -> (f32, f32) {
    let mut counts: HashMap<(i32, i32), usize> = HashMap::new();
    for i in 0..doc.page_count().min(200) {
        if let Some((w, h)) = doc.page_size(i) {
            *counts
                .entry((w.round() as i32, h.round() as i32))
                .or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(size, n)| (n, size))
        .map(|((w, h), _)| (w.max(1) as f32, h.max(1) as f32))
        .unwrap_or((612.0, 792.0))
}

/// Darken a band either side of the spine at `cx`, `half` px wide each
/// way: the paper curving into the binding.
fn shade_spine(out: &mut [u8], (w, h): (u32, u32), cx: f32, half: f32) {
    let x0 = (cx - half).floor().max(0.0) as u32;
    let x1 = ((cx + half).ceil() as u32).min(w);
    let factors: Vec<u16> = (x0..x1)
        .map(|x| {
            let d = ((x as f32 + 0.5 - cx).abs() / half).min(1.0);
            let shade = 0.13 * (1.0 - d).powi(2) + 0.05 * (1.0 - d).powi(12);
            ((1.0 - shade) * 256.0) as u16
        })
        .collect();
    for y in 0..h {
        let row = (y * w) as usize * 4;
        for (i, f) in factors.iter().enumerate() {
            let p = row + (x0 as usize + i) * 4;
            for c in &mut out[p..p + 3] {
                *c = ((u16::from(*c) * f) >> 8) as u8;
            }
        }
    }
}

/// The padding `figure_regions` adds around a figure, plus a hair.
const PHOTO_INSET: f32 = 3.5;

/// Is the figure `r` (points) a photo? Judged on `img`, rendered at `scale`:
/// photos are mostly mid-tones or colour, drawings mostly paper and ink.
fn is_photo(img: &PageImage, scale: f32, r: &Region) -> bool {
    let (w, h) = (img.width as usize, img.height as usize);
    let x0 = ((r.x0 * scale) as usize).min(w);
    let x1 = ((r.x1 * scale) as usize).min(w);
    let y0 = ((r.y0 * scale) as usize).min(h);
    let y1 = ((r.y1 * scale) as usize).min(h);
    let px = img.rgba.as_chunks::<4>().0;
    let (mut total, mut rich) = (0usize, 0usize);
    for y in y0..y1 {
        for p in &px[y * w + x0..y * w + x1] {
            let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
            let luma = (r * 54 + g * 183 + b * 19) >> 8;
            let chroma = r.max(g).max(b) - r.min(g).min(b);
            total += 1;
            if (50..=205).contains(&luma) || chroma > 40 {
                rich += 1;
            }
        }
    }
    total > 0 && rich * 10 >= total * 3
}

/// [`recolor`] everything except `keep` rectangles (x, y, w, h) on a
/// `canvas`-sized page: photos keep their real colours.
fn recolor_around(out: &mut [u8], canvas: (u32, u32), theme: &Theme, keep: &[[i64; 4]]) {
    let stride = canvas.0 as usize * 4;
    let saved: Vec<(usize, Vec<u8>)> = keep
        .iter()
        .flat_map(|&[x, y, w, h]| {
            (y.max(0)..(y + h).min(i64::from(canvas.1))).map(move |row| {
                let start = row as usize * stride + x.max(0) as usize * 4;
                let len = (w.min(i64::from(canvas.0) - x.max(0)).max(0) as usize) * 4;
                (start, len)
            })
        })
        .map(|(start, len)| (start, out[start..start + len].to_vec()))
        .collect();
    recolor(out, theme);
    for (start, bytes) in saved {
        out[start..start + bytes.len()].copy_from_slice(&bytes);
    }
}

/// The theme that shows the page as printed.
fn is_original(theme: &Theme) -> bool {
    let (paper, ink) = (theme.background, theme.text);
    paper[..3] == [255, 255, 255] && ink[..3].iter().all(|&c| c < 40)
}

/// Recolour a white-paper page for a reading theme: white becomes the
/// theme's paper, black its ink, greys in between; colour is kept on top
/// (so dark themes invert lightness without turning red into cyan). Thin
/// antialiased strokes get a little more ink in every theme.
pub fn recolor(rgba: &mut [u8], theme: &Theme) {
    let mut paper = theme.background.map(i32::from);
    let mut ink = theme.text.map(i32::from);
    if paper[..3] == [255, 255, 255] && ink[..3].iter().all(|&c| c < 40) && is_neutral(&ink) {
        // Original theme: the page's own black and white.
        paper = [255; 4];
        ink = [0, 0, 0, 255];
    }
    // Lookup: luma → base colour, with ink coverage on a gamma curve.
    let mut base = [[0i32; 3]; 256];
    for (y, b) in base.iter_mut().enumerate() {
        let coverage = (255 - y) as f32 / 255.0;
        let t = (coverage.powf(INK_GAMMA) * 255.0).round() as i32;
        for c in 0..3 {
            b[c] = paper[c] + (ink[c] - paper[c]) * t / 255;
        }
    }
    for px in rgba.as_chunks_mut::<4>().0 {
        let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
        let y = (r * 54 + g * 183 + b * 19) >> 8;
        let base = base[y as usize];
        px[0] = (base[0] + r - y).clamp(0, 255) as u8;
        px[1] = (base[1] + g - y).clamp(0, 255) as u8;
        px[2] = (base[2] + b - y).clamp(0, 255) as u8;
    }
}

fn is_neutral(c: &[i32; 4]) -> bool {
    (c[0] - c[1]).abs() < 8 && (c[1] - c[2]).abs() < 8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(paper: [u8; 4], ink: [u8; 4]) -> Theme {
        Theme {
            background: paper,
            text: ink,
            link: ink,
            rule: ink,
        }
    }

    fn viewport(w: f32, h: f32) -> Viewport {
        Viewport {
            width: w,
            height: h,
        }
    }

    fn source(pages: usize) -> PdfSource {
        let doc = PdfDocument::with_backend(Box::new(
            livre_pdf::HayroBackend::new(livre_pdf::testing::sample_pdf(pages)).unwrap(),
        ))
        .unwrap();
        PdfSource::new(doc, "file name", theme([255; 4], [0, 0, 0, 255]))
    }

    #[test]
    fn night_inverts_lightness_and_keeps_colour() {
        let night = theme([28, 28, 30, 255], [217, 217, 222, 255]);
        let mut px = [255, 255, 255, 255, 0, 0, 0, 255, 200, 40, 40, 255];
        recolor(&mut px, &night);
        assert_eq!(&px[0..3], &[28, 28, 30], "paper");
        assert_eq!(&px[4..7], &[217, 217, 222], "ink");
        // Red stays reddish, just lighter on dark paper.
        assert!(
            px[8] > px[9] + 100 && px[8] > px[10] + 100,
            "{:?}",
            &px[8..11]
        );
    }

    #[test]
    fn original_keeps_black_and_white_and_firms_up_greys() {
        let original = theme([255, 255, 255, 255], [29, 29, 31, 255]);
        let mut px = [255, 255, 255, 255, 0, 0, 0, 255, 160, 160, 160, 255];
        recolor(&mut px, &original);
        assert_eq!(&px[0..3], &[255, 255, 255]);
        assert_eq!(&px[4..7], &[0, 0, 0]);
        assert!(px[8] < 160, "antialiased grey gets more ink: {}", px[8]);
    }

    #[test]
    fn trims_to_the_text_and_pages_through_spreads() {
        let mut src = source(6);
        assert_eq!(src.title(), "Café Notes");
        assert!(src.configure(viewport(1200.0, 700.0), 1.0, &ReadingStyle::default()));
        assert!(src.spread);
        assert_eq!(src.next((0, 0)), Some((1, 0)));
        assert_eq!(src.next((1, 0)), Some((3, 0)));
        assert_eq!(src.next((5, 0)), None);
        assert_eq!(src.prev((3, 0)), Some((1, 0)));
        assert_eq!(src.prev((1, 0)), Some((0, 0)));
        assert_eq!(src.locate(Locator::Pdf { page: 4, y: 0 }), (3, 0));
        assert_eq!(src.labels((1, 0)).page_label, "Pages 2–3 of 6");
        let page = src.render((1, 0));
        assert_eq!((page.width(), page.height()), (1200, 700));
        // A tall window: one page at a time.
        assert!(src.configure(viewport(500.0, 800.0), 2.0, &ReadingStyle::default()));
        assert!(!src.spread);
        assert_eq!(src.next((0, 0)), Some((1, 0)));
        assert_eq!(src.labels((1, 0)).page_label, "Page 2 of 6");
        assert_eq!(src.render((2, 0)).width(), 1000);
    }

    #[test]
    fn zoom_splits_a_page_into_screens() {
        let mut src = source(3);
        src.configure(viewport(1000.0, 600.0), 1.0, &ReadingStyle::default());
        assert!(src.set_zoom(2.0, true));
        assert!(!src.spread, "zoomed in shows one page");
        assert!((src.zoom((1, 0)) - 2.0).abs() < 0.01);
        let (screens, _) = src.screens(1);
        assert!(screens >= 2, "{screens}");
        assert_eq!(src.next((1, 0)), Some((1, 1)));
        assert_eq!(src.prev((2, 0)), Some((1, screens - 1)));
        // Coming back to a screen through its locator.
        let loc = src.locator((1, 1)).unwrap();
        assert_eq!(src.locate(loc), (1, 1));
        // Zoom stops where the page fills the width.
        src.set_zoom(MAX_ZOOM, true);
        let widest = src.body().w / src.crop_size(1).0;
        assert!((src.page_scale(1) - widest).abs() < 0.01);
    }

    #[test]
    fn small_print_is_shown_larger() {
        let mut src = source(4);
        src.type_size = Some(10.0);
        // Letter pages in a laptop's window: 10 points are about 8 px.
        src.configure(viewport(1366.0, 768.0), 1.0, &ReadingStyle::default());
        src.set_zoom(AUTO, true);
        assert!(!src.spread);
        let print = 10.0 * src.page_scale(1);
        assert!((13.0..=16.0).contains(&print), "{print}");
        // Two whole screens, no sliver of a third.
        assert_eq!(src.screens(1).0, 2);
        // Asked for: two pages, as small as they are.
        src.set_zoom(1.0, true);
        assert!(src.spread);
        // A large screen has room for both.
        src.set_zoom(AUTO, true);
        src.configure(viewport(2560.0, 1400.0), 1.0, &ReadingStyle::default());
        assert!(src.spread);
        assert_eq!(comfortable_zoom(1.0, 1.0), 1.0 * 0.999);
    }

    #[test]
    fn scroll_lays_out_and_draws_single_pages() {
        let mut src = source(3);
        src.configure(viewport(1000.0, 700.0), 1.0, &ReadingStyle::default());
        let heights = src.scroll_layout(600).unwrap();
        assert_eq!(heights.len(), 3);
        // Letter pages, untrimmed: 600 wide → 776 tall.
        assert_eq!(heights[0], 776);
        let page = src.render_scroll(1, 600, heights[1]).unwrap();
        assert_eq!((page.width(), page.height()), (600, 776));
    }

    #[test]
    fn spots_the_ink_box() {
        let mut rgba = vec![255u8; 10 * 10 * 4];
        for (x, y) in [(2, 3), (7, 8)] {
            rgba[(y * 10 + x) * 4..(y * 10 + x) * 4 + 3].fill(0);
        }
        let img = PageImage {
            width: 10,
            height: 10,
            rgba,
        };
        assert_eq!(ink_box(&img), Some([0.2, 0.3, 0.8, 0.9]));
        assert!(!ink_outside(&img, [0.1, 0.2, 0.9, 1.0]));
        assert!(ink_outside(&img, [0.4, 0.2, 0.9, 1.0]));
    }
}
