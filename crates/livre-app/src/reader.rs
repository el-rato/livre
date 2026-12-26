//! The reader: a worker thread that lays out and renders pages, and the
//! UI-thread controller that animates turns and handles the reader's controls.
//!
//! The worker owns the book as a [`PageSource`] (EPUB: our layout engine and
//! page renderer; PDF: hayro through livre-pdf). It always
//! keeps the previous, current and next pages rendered, so a turn only has to
//! slide images that already exist. Positions are saved as locators.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use livre_core::{
    AppPaths, Book, Format, Library, Locator, PageTurn, ReaderPrefs, ReaderTheme, Settings,
};
use livre_epub::EpubBook;
use livre_layout::{ReadingStyle, Viewport};
use livre_pdf::PdfDocument;
use livre_render::{Curl, CurlStyle, Mark, Theme, render_curl};
use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString,
    Timer, TimerMode, VecModel, Weak,
};

use crate::{AppWindow, ReaderColors, ReaderState, ReaderSwatch, ScrollPage, ThumbItem, TocItem};

mod annotate;
mod assist;
mod define;
mod epub;
mod pdf;
mod reading;
mod reflow;
mod search;
mod speech;
mod text;

use search::{Found, Search, SearchCmd};
use speech::{Speech, SpeechCmd};

use crate::stats::Place;

use annotate::{NoteCmd, NoteHit, Notes, NotesUi, SelectPhase, SelectionInfo};
use text::{PagedText, PrintedText};

use epub::EpubSource;
use pdf::PdfSource;

// ---------------------------------------------------------------------------
// Settings tables
// ---------------------------------------------------------------------------

/// Fonts offered in the Aa panel: the publisher's own, then the fonts bundled
/// in `livre_layout::fonts` (so every OS offers the same list).
const FONTS: [(&str, Option<&str>); 6] = [
    ("Original", None),
    ("Literata", Some("Literata")),
    ("Source Serif 4", Some("Source Serif 4")),
    ("EB Garamond", Some("EB Garamond")),
    ("Atkinson Hyperlegible", Some("Atkinson Hyperlegible")),
    ("Inter", Some("Inter")),
];

/// The Aa panel entry for a saved font. A font that isn't offered any more
/// (v0.1.0 listed Windows fonts such as Georgia) reads as the default.
fn font_index(font: &Option<String>) -> usize {
    match font {
        None => 0,
        Some(name) => FONTS
            .iter()
            .position(|(_, f)| *f == Some(name.as_str()))
            .unwrap_or(1),
    }
}
const SIZES: [f32; 10] = [14.0, 15.0, 16.0, 17.0, 19.0, 21.0, 23.0, 26.0, 29.0, 32.0];
const SPACINGS: [f32; 3] = [1.3, 1.5, 1.75];
const MARGINS: [f32; 3] = [28.0, 56.0, 96.0];
/// Top/bottom page margin (the footer sits inside the bottom one).
const MARGIN_Y: f32 = 52.0;
/// Text measure in ems: keeps lines readable in wide windows.
const MEASURE_EMS: f32 = 34.0;
const TURN_MS: u64 = 300;
/// Page view zoom steps, as multiples of fit.
const ZOOMS: [f32; 8] = [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0];
/// A full curl turn (click, key or wheel).
const CURL_MS: f32 = 480.0;
/// Where the corner goes when a sheet has fully turned: past the left edge
/// far enough that the roll is off the page too.
const CURL_GONE_X: f32 = -1.35;
/// After a turn, background layout waits this long so turns stay smooth.
const QUIET_AFTER_TURN: Duration = Duration::from_millis(600);
/// Curl frames requested but not yet shown: more would only add latency.
const CURL_IN_FLIGHT: u32 = 2;
/// A drag commits once the sheet has travelled this far.
const CURL_COMMIT: f32 = 0.22;

/// Put `text` on the clipboard; whether that worked.
pub fn copy_text(text: &str) -> bool {
    annotate::copy_to_clipboard(text)
}

fn nearest(values: &[f32], v: f32) -> usize {
    values
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - v).abs().total_cmp(&(b.1 - v).abs()))
        .map_or(0, |(i, _)| i)
}

fn rgb(hex: u32) -> [u8; 4] {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255]
}

fn color(c: [u8; 4]) -> Color {
    Color::from_argb_u8(c[3], c[0], c[1], c[2])
}

struct ThemeSpec {
    name: &'static str,
    page: u32,
    ink: u32,
    muted: u32,
    panel: u32,
    line: u32,
    accent: u32,
    link: u32,
    dark: bool,
}

fn theme_spec(t: ReaderTheme) -> ThemeSpec {
    let s = |name, page, ink, muted, panel, line, accent, link, dark| ThemeSpec {
        name,
        page,
        ink,
        muted,
        panel,
        line,
        accent,
        link,
        dark,
    };
    match t {
        ReaderTheme::Original => s(
            "Original", 0xFFFFFF, 0x1D1D1F, 0x8E8E93, 0xF7F7F8, 0xE5E5EA, 0xF07F1D, 0xB8601A, false,
        ),
        ReaderTheme::Quiet => s(
            "Quiet", 0xEDEDEB, 0x2C2C2E, 0x7C7C80, 0xF6F6F4, 0xD8D8D5, 0xE07A1F, 0xA95A1C, false,
        ),
        ReaderTheme::Paper => s(
            "Paper", 0xF8F1E3, 0x3B2F20, 0x8C7A62, 0xFCF7EC, 0xE5D9C3, 0xC8691C, 0xA4561A, false,
        ),
        ReaderTheme::Calm => s(
            "Calm", 0xEEDFC3, 0x3E3424, 0x8A7756, 0xF6EBD6, 0xDCCBAA, 0xB8611E, 0x96501A, false,
        ),
        ReaderTheme::Focus => s(
            "Focus", 0x4A4A4D, 0xE8E6E1, 0xA9A7A2, 0x58585B, 0x606064, 0xFFA552, 0xFFB774, true,
        ),
        ReaderTheme::Night => s(
            "Night", 0x1C1C1E, 0xD9D9DE, 0x8E8E93, 0x2A2A2D, 0x38383B, 0xFF9F43, 0xFFB46E, true,
        ),
        ReaderTheme::Oled => s(
            "OLED", 0x000000, 0xC9C9CE, 0x7A7A80, 0x161618, 0x262628, 0xFF9F43, 0xFFB46E, true,
        ),
        ReaderTheme::Contrast => s(
            "Contrast", 0x000000, 0xFFFFFF, 0xD6D6D6, 0x000000, 0xA0A0A0, 0xFFD60A, 0xFFE45C, true,
        ),
    }
}

fn render_theme(t: ReaderTheme) -> Theme {
    let s = theme_spec(t);
    Theme {
        background: rgb(s.page),
        text: rgb(s.ink),
        link: rgb(s.link),
        rule: rgb(s.line),
    }
}

fn ui_colors(t: ReaderTheme) -> ReaderColors {
    let s = theme_spec(t);
    ReaderColors {
        page: color(rgb(s.page)),
        ink: color(rgb(s.ink)),
        muted: color(rgb(s.muted)),
        panel: color(rgb(s.panel)),
        line: color(rgb(s.line)),
        accent: color(rgb(s.accent)),
        dark: s.dark,
    }
}

fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

fn reading_style(prefs: &ReaderPrefs) -> ReadingStyle {
    ReadingStyle {
        font_family: FONTS[font_index(&prefs.font)].1.map(String::from),
        font_size: prefs.font_size,
        line_height: prefs.line_spacing,
        justify: prefs.justify,
        margin_x: prefs.margins,
        margin_y: MARGIN_Y,
        // Justified text needs hyphens to avoid gappy lines.
        hyphenate: prefs.justify,
        // Filled in by the worker from the book.
        language: String::new(),
    }
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

enum Cmd {
    Layout {
        viewport: Viewport,
        scale: f32,
        style: ReadingStyle,
    },
    Theme(Theme),
    Turn {
        delta: i32,
        seq: u64,
    },
    Toc(usize),
    Scrub(f32),
    /// Go to a position (e.g. a page picked from the thumbnails).
    GoTo(Locator),
    /// Continuous scroll moved to a position: remember it, update labels.
    ScrollPos {
        page: usize,
        /// How far down the page, 0..1.
        height: f32,
    },
    /// Continuous scroll: page heights at this width (device px).
    ScrollLayout {
        width_px: u32,
        token: u64,
    },
    /// Continuous scroll: draw these pages (page, height px).
    ScrollRender {
        pages: Vec<(usize, u32)>,
        width_px: u32,
        token: u64,
    },
    /// Page view zoom (multiple of fit) and whether spreads are allowed.
    Zoom {
        zoom: f32,
        spread: bool,
    },
    /// Draw the current sheet (forward) or the previous one (backward)
    /// curling over the page beneath. Points are fractions of the page size.
    Curl {
        forward: bool,
        corner: (f32, f32),
        touch: (f32, f32),
        token: u64,
    },
    /// Selection, highlights, notes, bookmarks.
    Note(NoteCmd),
    Search(SearchCmd),
    Speech(SpeechCmd),
    /// The text read so far, for a recap.
    RecapText {
        token: u64,
    },
}

impl Cmd {
    /// Commands where only the newest one queued matters.
    fn supersedes(&self, older: &Cmd) -> bool {
        let moving = |c: &Cmd| {
            matches!(
                c,
                Cmd::Note(NoteCmd::Select {
                    phase: SelectPhase::Move,
                    ..
                })
            )
        };
        (matches!(self, Cmd::Curl { .. }) && matches!(older, Cmd::Curl { .. }))
            || (moving(self) && moving(older))
    }
}

/// A page image, ready to become a `slint::Image` on the UI thread.
type PageBuf = SharedPixelBuffer<Rgba8Pixel>;

struct Frame {
    seq: u64,
    pages: [Option<PageBuf>; 3],
    page_size: (f32, f32),
    has_prev: bool,
    has_next: bool,
    chapter_title: String,
    page_label: String,
    page_hint: String,
    progress: f32,
    toc_current: Option<usize>,
    /// Where the page is in the book, once all pages are counted.
    place: Option<Place>,
    /// Zoom in effect (page view; 1 elsewhere).
    zoom: f32,
    /// The PDF page being read, if this is a PDF.
    pdf_page: Option<usize>,
    /// Highlights on the current page, for clicks.
    hits: Vec<NoteHit>,
    /// Where text can be selected on the current page.
    text_box: Option<livre_layout::Rect>,
    /// The words on the current page, for screen readers.
    text: String,
    bookmarked: bool,
    /// Two pages side by side.
    spread: bool,
    /// Where that is on the PDF's page, by height, for the scrolling list.
    scroll_to: Option<(usize, f32)>,
}

enum Msg {
    Opened {
        title: String,
        toc: Vec<(String, usize)>,
        /// Shown as printed pages (a PDF in page view).
        fixed: bool,
    },
    Frame(Box<Frame>),
    Curl {
        token: u64,
        page: PageBuf,
    },
    Failed(String),
    ScrollLayout {
        token: u64,
        heights: Vec<u32>,
        /// The page being read, and how far into it (0..1).
        at: (usize, f32),
    },
    ScrollPage {
        token: u64,
        page: usize,
        image: PageBuf,
    },
    Selection(Option<SelectionInfo>),
    /// The book's annotations, in reading order.
    Annotations(Vec<livre_core::Annotation>),
    /// Open the note editor on a highlight.
    EditNote {
        id: i64,
        note: String,
        quote: String,
    },
    SearchResults {
        token: u64,
        found: Vec<Found>,
        total: usize,
    },
    /// Read-aloud state.
    Speech {
        on: bool,
        paused: bool,
        error: Option<String>,
    },
    /// The text before the reading position (empty: none, or no text view).
    RecapText {
        token: u64,
        text: String,
        chapter: String,
    },
}

/// Position: (section, page within it). EPUB sections are spine documents;
/// a PDF is one section.
type Pos = (usize, usize);

/// What the footer and contents panel show for a page.
struct Labels {
    chapter_title: String,
    page_label: String,
    page_hint: String,
    toc_current: Option<usize>,
    place: Option<Place>,
}

/// A book format, as the reader worker sees it: positions, pages and labels.
/// The worker does the rest (turns, curls, caching, saving the position).
trait PageSource {
    /// New page area, device scale or reading style. Returns whether the
    /// pagination changed (positions must be located again).
    fn configure(&mut self, viewport: Viewport, scale: f32, style: &ReadingStyle) -> bool;
    fn set_theme(&mut self, theme: &Theme);
    fn locate(&mut self, loc: Locator) -> Pos;
    fn locator(&self, pos: Pos) -> Option<Locator>;
    fn next(&mut self, pos: Pos) -> Option<Pos>;
    fn prev(&mut self, pos: Pos) -> Option<Pos>;
    fn render(&mut self, pos: Pos) -> PageBuf;
    fn progress(&self, pos: Pos) -> f32;
    fn labels(&self, pos: Pos) -> Labels;
    fn toc_target(&mut self, index: usize) -> Option<Pos>;
    fn scrub(&mut self, fraction: f32) -> Pos;
    /// Page size in logical px (every page of a book has the same size).
    fn page_size(&self) -> (f32, f32);
    /// Page view zoom; `true` if anything changed.
    fn set_zoom(&mut self, _zoom: f32, _spread: bool) -> bool {
        false
    }
    /// The zoom in effect at `pos`.
    fn zoom(&mut self, _pos: Pos) -> f32 {
        1.0
    }
    /// Continuous scroll: each page's height at `width_px` (page view only).
    fn scroll_layout(&mut self, _width_px: u32) -> Option<Vec<u32>> {
        None
    }
    fn render_scroll(&mut self, _page: usize, _width_px: u32, _height_px: u32) -> Option<PageBuf> {
        None
    }
    fn has_background_work(&self) -> bool {
        false
    }
    /// Text views: chapter `section`, laid out now if it wasn't.
    fn text_chapter(&mut self, _section: usize) -> Option<&dyn PagedText> {
        None
    }
    /// Chapter `section` if it's laid out already.
    fn chapter_ready(&self, _section: usize) -> Option<&dyn PagedText> {
        None
    }
    /// Chapter `section`'s text, to search it; `None` after the last.
    fn search_text(&mut self, section: usize) -> Option<Rc<str>> {
        self.text_chapter(section).map(|c| c.text().into())
    }
    /// Page view: page `page` as the scrolling list shows it.
    fn scroll_text(&self, _page: usize, _width: u32, _height: u32) -> Option<PrintedText> {
        None
    }
    /// A place on a PDF page by its height (0..1), as a locator, and back.
    fn locator_at(&self, page: usize, height: f32) -> Locator {
        let y = (height * 1000.0) as u16;
        Locator::Pdf { page, y }
    }
    fn height_of(&self, _page: usize, y: u16) -> f32 {
        f32::from(y) / 1000.0
    }
    /// Two pages are shown side by side.
    fn is_spread(&self) -> bool {
        false
    }
    /// A text position as a locator that outlives this view (approximate
    /// for reflowed PDFs: the marked text pins it down again).
    fn text_locator(&self, _section: usize, _offset: usize) -> Option<Locator> {
        None
    }
    /// A locator as a text position (section, offset).
    fn text_point(&mut self, _loc: Locator) -> Option<(usize, usize)> {
        None
    }
    /// The section a locator falls in, without laying anything out.
    fn section_of(&self, _loc: &Locator) -> Option<usize> {
        None
    }
    /// The page with highlights and other marks drawn on it.
    fn render_marked(&mut self, pos: Pos, _marks: &[Mark]) -> PageBuf {
        self.render(pos)
    }
    /// Draw marks on a finished page of the scrolling list.
    fn draw_marks(&self, _page: &mut PageBuf, _marks: &[Mark]) {}
    /// One piece of background work near `here`; true when the labels
    /// should be refreshed.
    fn background_step(&mut self, _here: Pos) -> bool {
        false
    }
}

struct Worker {
    book_id: i64,
    source: Box<dyn PageSource>,
    library: Option<Library>,
    theme: Theme,
    /// Where to land once the first layout arrives.
    pending_locator: Option<Locator>,
    /// The exact spot asked for (the saved position, a highlight jumped
    /// to) and the page it fell on: a relayout keeps to it, not to that
    /// page's first word, until the page changes.
    exact: Option<(Pos, Locator)>,
    /// Continuous scroll: the exact spot being read (the page view itself
    /// only knows pages, or spreads).
    scroll_spot: Option<Locator>,
    pos: Option<Pos>,
    /// The reader asked to go somewhere: a scrolling list follows.
    jumped: bool,
    seq: u64,
    cache: Vec<(Pos, PageBuf)>,
    send: Box<dyn Fn(Msg) + Send>,
    /// Background layout waits until the reader stops turning pages.
    quiet_until: Instant,
    notes: Notes,
    search: Search,
    speech: Speech,
}

impl Worker {
    fn new(
        book_id: i64,
        source: Box<dyn PageSource>,
        library: Option<Library>,
        theme: Theme,
        send: Box<dyn Fn(Msg) + Send>,
    ) -> Self {
        let pending_locator = library
            .as_ref()
            .and_then(|l| l.position(book_id).ok().flatten());
        Self {
            book_id,
            source,
            library,
            theme,
            scroll_spot: pending_locator,
            pending_locator,
            exact: None,
            pos: None,
            jumped: false,
            seq: 0,
            cache: Vec::new(),
            send,
            quiet_until: Instant::now(),
            notes: Notes::default(),
            search: Search::default(),
            speech: Speech::default(),
        }
    }

    /// Run, and if the worker panics, close the reader with a message
    /// instead of leaving it stuck on "Opening…" (the panic hook logs it).
    fn run_guarded(self, rx: Receiver<Cmd>) {
        let run = std::panic::AssertUnwindSafe(move || self.run(rx));
        if std::panic::catch_unwind(run).is_err() {
            let msg =
                Msg::Failed("Something went wrong showing this book. Please try again.".into());
            let _ = slint::invoke_from_event_loop(move || deliver(msg));
        }
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        self.reload_notes();
        let mut held: Option<Cmd> = None;
        loop {
            let busy = self.pos.is_some() && self.source.has_background_work();
            let wait = self.quiet_until.saturating_duration_since(Instant::now());
            let cmd = if let Some(cmd) = held.take() {
                Some(cmd)
            } else if busy && !wait.is_zero() {
                // Turning pages: answer the next command first.
                match rx.recv_timeout(wait) {
                    Ok(cmd) => Some(cmd),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            } else if busy {
                match rx.try_recv() {
                    Ok(cmd) => Some(cmd),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                match rx.recv() {
                    Ok(cmd) => Some(cmd),
                    Err(_) => return,
                }
            };
            // Curl frames and selection drags go stale fast: only the newest
            // one queued counts.
            let cmd = match cmd {
                Some(mut cmd) if cmd.supersedes(&cmd) => {
                    while let Ok(next) = rx.try_recv() {
                        if next.supersedes(&cmd) {
                            cmd = next;
                        } else {
                            held = Some(next);
                            break;
                        }
                    }
                    Some(cmd)
                }
                other => other,
            };
            if matches!(cmd, Some(Cmd::Curl { .. } | Cmd::Turn { .. })) {
                self.quiet_until = Instant::now() + QUIET_AFTER_TURN;
            }
            match cmd {
                Some(cmd) => self.handle(cmd),
                None => {
                    if let Some(here) = self.pos
                        && self.source.background_step(here)
                    {
                        self.send_frame();
                    }
                }
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Layout {
                viewport,
                scale,
                style,
            } => {
                // Where we are, in terms that survive the new layout.
                let anchor = self.anchor();
                let changed = self.source.configure(viewport, scale, &style);
                if !changed && self.pos.is_some() {
                    return;
                }
                self.pending_locator = None;
                self.cache.clear();
                self.drop_selection();
                self.sections_moved();
                self.locate_exact(anchor.unwrap_or(Locator::START));
                self.send_frame();
            }
            Cmd::Note(cmd) => self.handle_note(cmd),
            Cmd::Search(cmd) => self.handle_search(cmd),
            Cmd::Speech(cmd) => self.handle_speech(cmd),
            Cmd::RecapText { token } => {
                let (text, chapter) = self.text_so_far();
                (self.send)(Msg::RecapText {
                    token,
                    text,
                    chapter,
                });
            }
            Cmd::Curl {
                forward,
                corner,
                touch,
                token,
            } => {
                let Some(pos) = self.pos else { return };
                let (front, under) = if forward {
                    match self.source.next(pos) {
                        Some(next) => (pos, next),
                        None => return,
                    }
                } else {
                    match self.source.prev(pos) {
                        Some(prev) => (prev, pos),
                        None => return,
                    }
                };
                let front = self.render(front);
                let under = self.render(under);
                let (w, h) = (front.width(), front.height());
                let mut page = PageBuf::new(w, h);
                let bg = self.theme.background;
                let luma = 0.2126 * bg[0] as f32 + 0.7152 * bg[1] as f32 + 0.0722 * bg[2] as f32;
                let (wf, hf) = (w as f32, h as f32);
                render_curl(
                    front.as_bytes(),
                    under.as_bytes(),
                    w,
                    h,
                    Curl {
                        corner: (corner.0 * wf, corner.1 * hf),
                        touch: (touch.0 * wf, touch.1 * hf),
                    },
                    CurlStyle {
                        page: bg,
                        dark: luma < 128.0,
                    },
                    page.make_mut_bytes(),
                );
                (self.send)(Msg::Curl { token, page });
            }
            Cmd::Theme(theme) => {
                self.theme = theme;
                self.source.set_theme(&theme);
                self.cache.clear();
                self.send_frame();
            }
            Cmd::Turn { delta, seq } => {
                self.seq = seq;
                let Some(mut pos) = self.pos else { return };
                for _ in 0..delta.unsigned_abs() {
                    let step = if delta > 0 {
                        self.source.next(pos)
                    } else {
                        self.source.prev(pos)
                    };
                    match step {
                        Some(p) => pos = p,
                        None => break,
                    }
                }
                self.go(pos);
            }
            Cmd::Toc(i) => {
                if let Some(pos) = self.source.toc_target(i) {
                    self.jumped = true;
                    self.go(pos);
                }
            }
            Cmd::Scrub(fraction) => {
                let pos = self.source.scrub(fraction.clamp(0.0, 1.0));
                self.jumped = true;
                self.go(pos);
            }
            Cmd::GoTo(loc) => {
                self.jumped = true;
                self.drop_selection();
                self.locate_exact(loc);
                self.save_position();
                self.send_frame();
            }
            Cmd::ScrollPos { page, height } => {
                let loc = self.source.locator_at(page, height);
                // Saved as is: the page view would snap it to a spread.
                let pos = self.source.locate(loc);
                self.pos = Some(pos);
                let progress = f64::from(self.source.progress(pos));
                if let Some(lib) = &self.library
                    && let Err(err) = lib.save_position(self.book_id, &loc, progress)
                {
                    tracing::warn!(%err, "could not save reading position");
                }
                self.scroll_spot = Some(loc);
                self.send_labels();
            }
            Cmd::ScrollLayout { width_px, token } => {
                let Some(heights) = self.source.scroll_layout(width_px) else {
                    return;
                };
                // The exact spot, if it's still on the page shown (pages may
                // have been turned since), else that page.
                let spot = self
                    .scroll_spot
                    .filter(|&l| self.pos.is_none() || Some(self.source.locate(l)) == self.pos);
                let at = match spot.or_else(|| self.pos.and_then(|p| self.source.locator(p))) {
                    Some(Locator::Pdf { page, y }) => (page, self.source.height_of(page, y)),
                    _ => (0, 0.0),
                };
                (self.send)(Msg::ScrollLayout { token, heights, at });
            }
            Cmd::ScrollRender {
                pages,
                width_px,
                token,
            } => {
                for (page, height) in pages {
                    if let Some(mut image) = self.source.render_scroll(page, width_px, height) {
                        let marks = self.scroll_marks(page, width_px, height);
                        self.source.draw_marks(&mut image, &marks);
                        (self.send)(Msg::ScrollPage { token, page, image });
                    }
                }
            }
            Cmd::Zoom { zoom, spread } => {
                let anchor = self.anchor();
                if !self.source.set_zoom(zoom, spread) {
                    return;
                }
                if self.pos.is_none() {
                    return; // the first layout will place us
                }
                self.cache.clear();
                self.drop_selection();
                self.sections_moved();
                self.locate_exact(anchor.unwrap_or(Locator::START));
                self.send_frame();
            }
        }
    }

    /// Where we are, in terms that survive a new layout.
    fn anchor(&self) -> Option<Locator> {
        if let Some((pos, loc)) = self.exact
            && Some(pos) == self.pos
        {
            return Some(loc);
        }
        self.pos
            .and_then(|p| self.source.locator(p))
            .or(self.pending_locator)
    }

    /// The view may have put its text in other sections (a PDF's page alone,
    /// or with the one beside it): find everything again.
    fn sections_moved(&mut self) {
        self.notes.placed.clear();
        self.search_again();
    }

    /// Go to `loc`, remembering it exactly.
    fn locate_exact(&mut self, loc: Locator) {
        let pos = self.source.locate(loc);
        self.pos = Some(pos);
        self.exact = Some((pos, loc));
    }

    /// The pages moved under the selection: it goes.
    fn drop_selection(&mut self) {
        if self.notes.selection.take().is_some() {
            (self.send)(Msg::Selection(None));
        }
    }

    fn go(&mut self, pos: Pos) {
        if self.pos != Some(pos) {
            self.drop_selection();
        }
        self.pos = Some(pos);
        self.save_position();
        self.send_frame();
    }

    fn save_position(&mut self) {
        let Some(pos) = self.pos else { return };
        let Some(loc) = self.anchor() else {
            return;
        };
        let progress = self.source.progress(pos) as f64;
        if let Some(lib) = &self.library
            && let Err(err) = lib.save_position(self.book_id, &loc, progress)
        {
            tracing::warn!(%err, "could not save reading position");
        }
    }

    fn render(&mut self, pos: Pos) -> PageBuf {
        if let Some((_, buf)) = self.cache.iter().find(|(p, _)| *p == pos) {
            return buf.clone();
        }
        let (mut marks, _) = self.marks(pos);
        marks.extend(self.search_marks(pos));
        marks.extend(self.speech_marks(pos));
        let buf = self.source.render_marked(pos, &marks);
        self.cache.push((pos, buf.clone()));
        if self.cache.len() > 8 {
            self.cache.remove(0);
        }
        buf
    }

    /// A frame without page images: labels and progress only (scroll mode).
    fn send_labels(&mut self) {
        let Some(pos) = self.pos else { return };
        let labels = self.source.labels(pos);
        let pdf_page = match self.source.locator(pos) {
            Some(Locator::Pdf { page, .. }) => Some(page),
            _ => None,
        };
        let bookmarked = self.bookmarked(pos);
        let frame = Frame {
            hits: Vec::new(),
            text_box: None,
            text: String::new(),
            bookmarked,
            spread: false,
            scroll_to: None,
            seq: self.seq,
            pages: [None, None, None],
            page_size: self.source.page_size(),
            has_prev: false,
            has_next: false,
            chapter_title: labels.chapter_title,
            page_label: labels.page_label,
            page_hint: labels.page_hint,
            progress: self.source.progress(pos),
            toc_current: labels.toc_current,
            place: labels.place,
            zoom: 1.0,
            pdf_page,
        };
        (self.send)(Msg::Frame(Box::new(frame)));
    }

    fn send_frame(&mut self) {
        let Some(pos) = self.pos else { return };
        let prev = self.source.prev(pos);
        let next = self.source.next(pos);
        let pages = [
            prev.map(|p| self.render(p)),
            Some(self.render(pos)),
            next.map(|p| self.render(p)),
        ];
        let labels = self.source.labels(pos);
        let zoom = self.source.zoom(pos);
        let pdf_page = match self.source.locator(pos) {
            Some(Locator::Pdf { page, .. }) => Some(page),
            _ => None,
        };
        let (_, hits) = self.marks(pos);
        let bookmarked = self.bookmarked(pos);
        let text_box = self
            .source
            .chapter_ready(pos.0)
            .and_then(|chapter| chapter.text_box(pos.1));
        let text = self
            .source
            .chapter_ready(pos.0)
            .map(|chapter| chapter.slice(chapter.page_range(pos.1)).trim().to_string())
            .unwrap_or_default();
        let frame = Frame {
            hits,
            text_box,
            text,
            bookmarked,
            spread: self.source.is_spread(),
            scroll_to: match self.anchor() {
                Some(Locator::Pdf { page, y }) if std::mem::take(&mut self.jumped) => {
                    Some((page, self.source.height_of(page, y)))
                }
                _ => None,
            },
            zoom,
            pdf_page,
            seq: self.seq,
            pages,
            page_size: self.source.page_size(),
            has_prev: prev.is_some(),
            has_next: next.is_some(),
            chapter_title: labels.chapter_title,
            page_label: labels.page_label,
            page_hint: labels.page_hint,
            progress: self.source.progress(pos),
            toc_current: labels.toc_current,
            place: labels.place,
        };
        (self.send)(Msg::Frame(Box::new(frame)));
    }
}

// ---------------------------------------------------------------------------
// UI-thread controller
// ---------------------------------------------------------------------------

thread_local! {
    static READER: RefCell<Option<Rc<RefCell<Reader>>>> = const { RefCell::new(None) };
}

struct Session {
    tx: Sender<Cmd>,
}

/// A sheet curling over, driven by a drag or by an animation.
struct CurlTurn {
    /// Forward turns lift the current sheet; backward ones bring the
    /// previous sheet back down.
    forward: bool,
    /// The lifted corner, as fractions of the page size.
    corner: (f32, f32),
    touch: (f32, f32),
    /// The touch point of the last frame requested.
    sent: (f32, f32),
    token: u64,
    /// A frame has been drawn: the curl image is showing.
    shown: bool,
    anim: Option<CurlAnim>,
    /// The turn was committed with this sequence number; the curl image
    /// stays up until its frame arrives.
    awaiting: Option<u64>,
}

struct CurlAnim {
    from: (f32, f32),
    to: (f32, f32),
    /// How far the corner rises mid-turn, for a natural arc.
    lift: f32,
    started: Instant,
    duration: Duration,
    commit: bool,
}

impl CurlTurn {
    /// Where the corner is when the sheet lies flat on the page / has gone.
    fn flat(&self) -> (f32, f32) {
        self.corner
    }
    fn gone(&self) -> (f32, f32) {
        (CURL_GONE_X, self.corner.1 + (0.5 - self.corner.1) * 0.06)
    }
    /// How far the sheet has turned, 0 (lying on the page) to 1 (gone), for
    /// the current sheet; backward turns run the other way.
    fn turned(&self) -> f32 {
        let t = (self.corner.0 - self.touch.0) / (self.corner.0 - CURL_GONE_X);
        t.clamp(0.0, 1.0)
    }
}

pub struct Reader {
    weak: Weak<AppWindow>,
    /// The open book, to reopen it in another view.
    book: Option<Book>,
    /// Shown as printed pages (PDF page view): pages use the whole window.
    fixed: bool,
    /// Page view zoom in effect, from the last frame.
    zoom: f32,
    /// Page thumbnails of the open PDF, filled in the background on demand.
    thumbs: Rc<VecModel<ThumbItem>>,
    /// Stops the thumbnail thread of the previous book.
    thumbs_cancel: Option<Arc<AtomicBool>>,
    /// Continuous scroll, when on.
    scroll: Option<Scroll>,
    scroll_pages: Rc<VecModel<ScrollPage>>,
    scroll_token: u64,
    paths: AppPaths,
    prefs: ReaderPrefs,
    session: Option<Session>,
    seq_sent: u64,
    last_delta: i32,
    animating: bool,
    stash: Option<Box<Frame>>,
    images: [Image; 3],
    toc: Rc<VecModel<TocItem>>,
    anim_timer: Timer,
    hide_timer: Timer,
    resize_timer: Timer,
    curl: Option<CurlTurn>,
    curl_token: u64,
    curl_timer: Timer,
    /// Curl frames requested and not yet received.
    curl_in_flight: u32,
    notes: NotesUi,
    /// The latest Define request (older answers are dropped).
    define_token: u64,
    search_token: u64,
    /// Matches listed, and the one shown (-1: none yet).
    search_count: usize,
    search_current: i32,
    sleep_timer: Timer,
    sleep_index: usize,
    /// Reading aloud was asked for before there was a voice.
    read_with_next_voice: bool,
    /// The passage the Explain card is about, for Simpler / More detail.
    explain_input: Option<livre_ai::PromptInput>,
    /// Offer a recap once the book is on screen (back after a break).
    recap_due: bool,
    recap_token: u64,
    recap_timer: Timer,
    /// Reading time of the open book.
    reading: Option<reading::Reading>,
    reading_timer: Timer,
    stats_db: Option<Library>,
}

pub type Shared = Rc<RefCell<Reader>>;

/// Wire the reader's callbacks. Call once at startup.
pub fn install(ui: &AppWindow, paths: &AppPaths) -> Shared {
    let prefs = Settings::load(&paths.settings_file()).reader;
    let toc = Rc::new(VecModel::<TocItem>::default());
    let thumbs = Rc::new(VecModel::<ThumbItem>::default());
    let scroll_pages = Rc::new(VecModel::<ScrollPage>::default());
    let reader = Rc::new(RefCell::new(Reader {
        weak: ui.as_weak(),
        book: None,
        fixed: false,
        zoom: 1.0,
        thumbs: thumbs.clone(),
        thumbs_cancel: None,
        scroll: None,
        scroll_pages: scroll_pages.clone(),
        scroll_token: 0,
        paths: paths.clone(),
        prefs,
        session: None,
        seq_sent: 0,
        last_delta: 0,
        animating: false,
        stash: None,
        images: Default::default(),
        toc: toc.clone(),
        anim_timer: Timer::default(),
        hide_timer: Timer::default(),
        resize_timer: Timer::default(),
        curl: None,
        curl_token: 0,
        curl_timer: Timer::default(),
        curl_in_flight: 0,
        notes: NotesUi::default(),
        define_token: 0,
        search_token: 0,
        search_count: 0,
        search_current: -1,
        sleep_timer: Timer::default(),
        sleep_index: 0,
        read_with_next_voice: false,
        explain_input: None,
        recap_due: false,
        recap_token: 0,
        recap_timer: Timer::default(),
        reading: None,
        reading_timer: Timer::default(),
        stats_db: None,
    }));
    READER.with(|r| *r.borrow_mut() = Some(reader.clone()));

    let state = ui.global::<ReaderState>();
    state.set_toc(ModelRc::from(toc));
    state.set_thumbs(ModelRc::from(thumbs));
    state.set_scroll_pages(ModelRc::from(scroll_pages));
    state.set_swatches(ModelRc::new(VecModel::from(
        ReaderTheme::ALL
            .iter()
            .map(|t| {
                let s = theme_spec(*t);
                ReaderSwatch {
                    name: s.name.into(),
                    page: color(rgb(s.page)),
                    ink: color(rgb(s.ink)),
                }
            })
            .collect::<Vec<_>>(),
    )));
    state.set_fonts(ModelRc::new(VecModel::from(
        FONTS
            .iter()
            .map(|(n, _)| SharedString::from(*n))
            .collect::<Vec<_>>(),
    )));
    reader.borrow().show_prefs();

    let r = reader.clone();
    state.on_turn(move |delta| Reader::turn(&r, delta));
    let r = reader.clone();
    state.on_activity(move || r.borrow_mut().activity());
    let r = reader.clone();
    state.on_close(move || r.borrow_mut().close());
    let weak = ui.as_weak();
    state.on_lock_in(move |on| lock_in(&weak, on));
    let r = reader.clone();
    state.on_toc_selected(move |i| r.borrow().send(Cmd::Toc(i as usize)));
    let r = reader.clone();
    state.on_scrub(move |f| r.borrow().send(Cmd::Scrub(f)));
    let r = reader.clone();
    state.on_set_theme(move |i| {
        r.borrow_mut().update_prefs(|p| {
            p.theme = ReaderTheme::ALL[(i as usize).min(ReaderTheme::ALL.len() - 1)]
        });
    });
    let r = reader.clone();
    state.on_set_font(move |i| {
        r.borrow_mut().update_prefs(|p| {
            p.font = FONTS[(i as usize).min(FONTS.len() - 1)].1.map(String::from)
        });
    });
    let r = reader.clone();
    state.on_change_size(move |d| {
        r.borrow_mut().update_prefs(|p| {
            let i = (nearest(&SIZES, p.font_size) as i32 + d).clamp(0, SIZES.len() as i32 - 1);
            p.font_size = SIZES[i as usize];
        });
    });
    let r = reader.clone();
    state.on_set_spacing(move |i| {
        r.borrow_mut()
            .update_prefs(|p| p.line_spacing = SPACINGS[(i as usize).min(2)])
    });
    let r = reader.clone();
    state.on_set_margin(move |i| {
        r.borrow_mut()
            .update_prefs(|p| p.margins = MARGINS[(i as usize).min(2)])
    });
    let r = reader.clone();
    state.on_set_justify(move |j| r.borrow_mut().update_prefs(|p| p.justify = j));
    let r = reader.clone();
    state.on_set_turn(move |i| {
        r.borrow_mut().update_prefs(|p| {
            p.page_turn = if i == 0 {
                PageTurn::Slide
            } else {
                PageTurn::Curl
            };
        });
    });
    let r = reader.clone();
    state.on_curl_drag(move |px, py, x, y| Reader::curl_drag(&r, (px, py), (x, y)));
    let r = reader.clone();
    state.on_curl_release(move || Reader::curl_release(&r));

    let r = reader.clone();
    state.on_set_scroll(move |on| Reader::set_scroll(&r, on));
    let r = reader.clone();
    state.on_scroll_moved(move |top, height| r.borrow_mut().scroll_moved(top, height));
    let r = reader.clone();
    state.on_thumbs_wanted(move || r.borrow_mut().start_thumbs());
    let r = reader.clone();
    state.on_thumb_selected(move |i| {
        r.borrow().send(Cmd::GoTo(Locator::Pdf {
            page: i.max(0) as usize,
            y: 0,
        }));
    });
    let r = reader.clone();
    state.on_zoom(move |step| Reader::zoom_step(&r, step));
    let r = reader.clone();
    state.on_set_pdf_view(move |i| Reader::set_pdf_view(&r, i == 1));
    let r = reader.clone();
    state.on_set_spread(move |on| {
        r.borrow_mut().update_prefs(|p| {
            p.pdf_spread = on;
            if on {
                // Even where that makes the print small.
                p.pdf_zoom = 1.0;
                p.pdf_auto = Some(false);
            }
        });
    });

    annotate::install(ui, &reader);
    define::install(ui, &reader);
    search::install(ui, &reader);
    speech::install(ui, &reader);
    assist::install(ui, &reader);

    let r = reader.clone();
    ui.on_window_resized(move || r.borrow().schedule_relayout());
    reader
}

/// Continuous scroll: the line (fraction down the window) whose page is
/// the one being read.
const SCROLL_PROBE: f32 = 0.3;

/// Space between pages in continuous scroll, logical px.
const SCROLL_GAP: f32 = 18.0;

/// Continuous scroll state: the list's geometry (logical px) and which
/// pages have images.
struct Scroll {
    width_px: u32,
    scale: f32,
    tops: Vec<f32>,
    heights: Vec<f32>,
    loaded: std::collections::HashSet<usize>,
    pending: std::collections::HashSet<usize>,
    /// The page being read.
    page: usize,
}

/// Thumbnail size in logical px (the card is a little smaller).
const THUMB_W: f32 = 118.0;
const THUMB_H: f32 = 178.0;

/// Thumbnail thread: page count first, then pages nearest `start` first.
fn render_thumbs(file: &std::path::Path, start: usize, scale: f32, cancel: Arc<AtomicBool>) {
    let doc = match PdfDocument::open(file) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::warn!(%err, "thumbnails: could not open the PDF");
            return;
        }
    };
    let count = doc.page_count();
    let flag = cancel.clone();
    let _ = slint::invoke_from_event_loop(move || {
        with_reader(|me| {
            if !flag.load(Ordering::Relaxed) {
                me.thumbs.set_vec(
                    (0..count)
                        .map(|i| ThumbItem {
                            image: Image::default(),
                            label: (i + 1).to_string().into(),
                        })
                        .collect::<Vec<_>>(),
                );
            }
        });
    });
    let start = start.min(count.saturating_sub(1));
    // start, start+1, start-1, start+2, …
    let order = (0..count * 2)
        .map(|k| {
            if k % 2 == 0 {
                start as i64 + (k / 2) as i64
            } else {
                start as i64 - (k / 2 + 1) as i64
            }
        })
        .filter(|&p| p >= 0 && (p as usize) < count)
        .map(|p| p as usize);
    let (w, h) = ((THUMB_W * scale) as u32, (THUMB_H * scale) as u32);
    for page in order {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(img) = doc.render_to_fit(page, w, h) else {
            continue;
        };
        let buf = PageBuf::clone_from_slice(&img.rgba, img.width, img.height);
        let flag = cancel.clone();
        let _ = slint::invoke_from_event_loop(move || {
            with_reader(|me| {
                if !flag.load(Ordering::Relaxed)
                    && let Some(mut item) = me.thumbs.row_data(page)
                {
                    item.image = Image::from_rgba8(buf);
                    me.thumbs.set_row_data(page, item);
                }
            });
        });
    }
}

/// Run `f` on the reader, on the UI thread.
fn with_reader(f: impl FnOnce(&mut Reader)) {
    READER.with(|r| {
        if let Some(reader) = r.borrow().as_ref() {
            f(&mut reader.borrow_mut());
        }
    });
}

/// Read aloud with another voice, from the current sentence on.
pub fn set_voice(key: &str) {
    with_reader(|me| me.voice_chosen(key));
}

/// Quiet for a moment: a voice's sample is about to play.
pub fn pause_speech() {
    with_reader(|me| {
        let speaking = me.weak.upgrade().is_some_and(|ui| {
            let state = ui.global::<ReaderState>();
            state.get_speaking() && !state.get_speech_paused()
        });
        if speaking {
            me.send(Cmd::Speech(speech::SpeechCmd::Pause));
        }
    });
}

/// "Previously on…" once more, after it failed.
pub fn recap_again() {
    with_reader(Reader::request_recap);
}

/// Livre is quitting, maybe with a book open: keep its reading time.
pub fn save_on_exit() {
    with_reader(Reader::end_reading);
}

/// Deliver a worker message on the UI thread.
fn deliver(msg: Msg) {
    READER.with(|r| {
        if let Some(reader) = r.borrow().as_ref() {
            Reader::receive(reader, msg);
        }
    });
}

/// The source, its title, contents, and whether it shows printed pages.
type Opened = (Box<dyn PageSource>, String, Vec<(String, usize)>, bool);

fn open_epub(file: &std::path::Path, theme: Theme) -> Result<Opened, String> {
    let book = EpubBook::open(file).map_err(|err| format!("Couldn't open this book: {err}"))?;
    if book.spine.is_empty() {
        return Err("This book has no pages".into());
    }
    let title = book.title.clone().unwrap_or_default();
    let toc = book
        .toc
        .iter()
        .map(|e| (e.title.clone(), e.depth))
        .collect();
    Ok((Box::new(EpubSource::new(book, theme)), title, toc, false))
}

/// Reflowed text unless `original` (or the PDF has no text to reflow).
fn open_pdf(
    file: &std::path::Path,
    fallback_title: &str,
    theme: Theme,
    original: bool,
    cache_dir: &std::path::Path,
) -> Result<Opened, String> {
    let doc = PdfDocument::open(file).map_err(|err| format!("Couldn't open this PDF: {err}"))?;
    let doc = if original {
        doc
    } else {
        let title = doc
            .info()
            .title
            .unwrap_or_else(|| fallback_title.to_string());
        match reflow::open(doc, file, cache_dir, &title, theme) {
            Ok(source) => {
                let toc = source.toc();
                let title = source.title().unwrap_or(title);
                return Ok((Box::new(source), title, toc, false));
            }
            Err(doc) => doc,
        }
    };
    let source = PdfSource::new(doc, fallback_title, theme);
    let title = source.title().to_string();
    let toc = source.toc();
    Ok((Box::new(source), title, toc, true))
}

/// Locked in: the book fills the screen and the mouse brings nothing up.
/// Runs on the next tick, because resizing the window calls back into the reader.
fn lock_in(weak: &slint::Weak<AppWindow>, on: bool) {
    thread_local! {
        /// The window was full screen already, so leaving keeps it that way.
        static WAS_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let _ = weak.upgrade_in_event_loop(move |ui| {
        let state = ui.global::<ReaderState>();
        if state.get_locked_in() == on || (on && !ui.get_reader_open()) {
            return;
        }
        if on {
            WAS_FULL.set(ui.window().is_fullscreen());
            state.set_panel(0);
            ui.invoke_show_toast("Locked in. Press Esc to leave.".into());
        }
        state.set_controls(false);
        state.set_locked_in(on);
        ui.window().set_fullscreen(on || WAS_FULL.get());
    });
}

fn zoom_label(zoom: f32) -> slint::SharedString {
    if zoom <= 1.001 {
        "Fit".into()
    } else {
        format!("{}%", (zoom * 100.0).round()).into()
    }
}

impl Reader {
    /// Open a book in the reader.
    pub fn open(this: &Shared, book: &Book) {
        let mut me = this.borrow_mut();
        let Some(ui) = me.weak.upgrade() else { return };
        me.book = Some(book.clone());
        me.stop_thumbs();
        me.end_scroll();
        me.fixed = book.format == Format::Pdf && me.shows_pages();
        me.zoom = 1.0;
        me.session = None; // the old worker stops when its channel closes
        me.reset_curl();
        me.seq_sent = 0;
        me.stash = None;
        me.animating = false;
        me.images = Default::default();
        me.toc.set_vec(Vec::new());
        me.reset_notes();
        me.reset_ai();
        me.recap_due = assist::recap_due(&me.paths, book);
        me.start_reading(book);

        let state = ui.global::<ReaderState>();
        state.set_book_title(book.title.clone().into());
        state.set_is_pdf(me.fixed);
        state.set_pdf_view(i32::from(me.shows_pages()));
        state.set_pdf_book(book.format == Format::Pdf);
        state.set_loading(true);
        state.set_shift(0.0);
        state.set_animate(false);
        state.set_panel(0);
        state.set_controls(false);
        state.set_hovered(0);
        state.set_page_label("".into());
        state.set_chapter_title("".into());
        state.set_has_prev(false);
        state.set_has_next(false);
        me.push_images(&state);
        ui.set_reader_open(true);

        let (tx, rx) = mpsc::channel();
        let (viewport, scale) = me.viewport();
        let style = reading_style(&me.prefs);
        let theme = render_theme(me.prefs.theme);
        let paths = me.paths.clone();
        let book_id = book.id;
        let file = book.file_path.clone();
        let send: Box<dyn Fn(Msg) + Send> = Box::new(|msg| {
            let _ = slint::invoke_from_event_loop(move || deliver(msg));
        });
        let format = book.format;
        let fallback_title = book.title.clone();
        let original = me.shows_pages();
        let cache_dir = me.paths.root().join("reflow");
        let spawned = std::thread::Builder::new()
            .name("reader".into())
            .spawn(move || {
                let opened = if !file.exists() {
                    Err("This book's file is missing: it was moved or deleted. \
                         Add the book again to restore it (your place is kept)."
                        .to_string())
                } else {
                    match format {
                        Format::Epub => open_epub(&file, theme),
                        Format::Pdf => {
                            open_pdf(&file, &fallback_title, theme, original, &cache_dir)
                        }
                    }
                };
                let (source, title, toc, fixed) = match opened {
                    Ok(opened) => opened,
                    Err(text) => {
                        tracing::error!(?file, %text, "could not open book");
                        send(Msg::Failed(text));
                        return;
                    }
                };
                let library = Library::open(&paths)
                    .map_err(|err| tracing::warn!(%err, "reader: no library"))
                    .ok();
                send(Msg::Opened { title, toc, fixed });
                Worker::new(book_id, source, library, theme, send).run_guarded(rx);
            });
        if let Err(err) = spawned {
            tracing::error!(%err, "could not start reader thread");
            return;
        }
        let _ = tx.send(Cmd::Layout {
            viewport,
            scale,
            style,
        });
        me.session = Some(Session { tx });
        me.send_zoom();
        if me.fixed && me.prefs.pdf_scroll {
            me.start_scroll();
        }
    }

    fn send(&self, cmd: Cmd) {
        if let Some(s) = &self.session {
            let _ = s.tx.send(cmd);
        }
    }

    fn send_zoom(&self) {
        self.send(Cmd::Zoom {
            zoom: if self.prefs.auto_zoom() {
                pdf::AUTO
            } else {
                self.prefs.pdf_zoom
            },
            spread: self.prefs.pdf_spread && self.scroll.is_none(),
        });
    }

    /// Show `loc` in the open book.
    pub fn go_to(&self, loc: Locator) {
        self.send(Cmd::GoTo(loc));
    }

    /// Page size in logical px and the device scale.
    fn viewport(&self) -> (Viewport, f32) {
        let Some(ui) = self.weak.upgrade() else {
            return (
                Viewport {
                    width: 800.0,
                    height: 900.0,
                },
                1.0,
            );
        };
        // Work in whole device pixels so pages map 1:1 onto the screen.
        let scale = ui.window().scale_factor();
        let size = ui.window().size();
        if self.fixed {
            // Printed pages: the whole window; the source sets its margins.
            let px_w = (size.width as f32).floor().max(100.0);
            let px_h = (size.height as f32).floor().max(100.0);
            return (
                Viewport {
                    width: px_w / scale,
                    height: px_h / scale,
                },
                scale,
            );
        }
        let max_w = (MEASURE_EMS * self.prefs.font_size + 2.0 * self.prefs.margins) * scale;
        let min_px = (300.0 * scale).ceil();
        let px_w = (size.width as f32).min(max_w).floor().max(min_px);
        let px_h = (size.height as f32).floor().max(min_px);
        (
            Viewport {
                width: px_w / scale,
                height: px_h / scale,
            },
            scale,
        )
    }

    fn receive(this: &Shared, msg: Msg) {
        let mut me = this.borrow_mut();
        let Some(ui) = me.weak.upgrade() else { return };
        let state = ui.global::<ReaderState>();
        match msg {
            Msg::Opened { title, toc, fixed } => {
                if fixed != me.fixed {
                    // Asked for reflow, but the PDF has no text to reflow.
                    me.fixed = fixed;
                    state.set_is_pdf(fixed);
                    me.relayout();
                    if fixed && me.prefs.pdf_scroll {
                        me.start_scroll();
                    }
                }
                if !title.is_empty() {
                    state.set_book_title(title.into());
                }
                me.toc.set_vec(
                    toc.into_iter()
                        .map(|(title, depth)| TocItem {
                            title: title.into(),
                            depth: depth.min(4) as i32,
                            current: false,
                        })
                        .collect::<Vec<_>>(),
                );
            }
            Msg::Failed(text) => {
                me.session = None;
                me.end_reading();
                lock_in(&ui.as_weak(), false);
                ui.set_reader_open(false);
                ui.invoke_refresh_requested();
                ui.invoke_show_toast(text.into());
            }
            Msg::Curl { token, page } => {
                me.curl_in_flight = me.curl_in_flight.saturating_sub(1);
                let Some(curl) = me.curl.as_mut() else { return };
                if curl.token != token {
                    return;
                }
                state.set_curl_page(Image::from_rgba8(page));
                if !curl.shown {
                    curl.shown = true;
                    state.set_curling(true);
                }
                // A drag moved on while frames were capped: catch up.
                if curl.anim.is_none() && curl.awaiting.is_none() && curl.sent != curl.touch {
                    me.send_curl(false);
                }
            }
            Msg::ScrollLayout { token, heights, at } => {
                if token == me.scroll_token {
                    me.scroll_laid_out(&ui, heights, at);
                }
            }
            Msg::ScrollPage { token, page, image } => {
                if token != me.scroll_token {
                    return;
                }
                if let Some(scroll) = me.scroll.as_mut() {
                    scroll.pending.remove(&page);
                    scroll.loaded.insert(page);
                }
                if let Some(mut row) = me.scroll_pages.row_data(page) {
                    row.image = Image::from_rgba8(image);
                    me.scroll_pages.set_row_data(page, row);
                }
            }
            Msg::SearchResults {
                token,
                found,
                total,
            } => me.receive_search(token, found, total),
            Msg::Speech { on, paused, error } => me.receive_speech(on, paused, error),
            Msg::RecapText {
                token,
                text,
                chapter,
            } => me.receive_recap_text(token, text, chapter),
            msg @ (Msg::Selection(_) | Msg::Annotations(_) | Msg::EditNote { .. }) => {
                me.receive_note_msg(&state, msg);
            }
            Msg::Frame(frame) => {
                if frame.seq < me.seq_sent {
                    return; // a newer turn is on its way
                }
                if me.animating {
                    me.stash = Some(frame);
                    return;
                }
                me.apply(&state, *frame);
            }
        }
    }

    fn apply(&mut self, state: &ReaderState<'_>, frame: Frame) {
        if let Some(curl) = &self.curl
            && curl.awaiting.is_some_and(|seq| seq <= frame.seq)
        {
            // The turned-to page is in place under the curl image: drop it.
            self.curl = None;
            state.set_curling(false);
        }
        for (slot, page) in frame.pages.into_iter().enumerate() {
            self.images[slot] = page.map(Image::from_rgba8).unwrap_or_default();
        }
        state.set_page_width(frame.page_size.0);
        state.set_page_height(frame.page_size.1);
        self.push_images(state);
        state.set_has_prev(frame.has_prev);
        state.set_has_next(frame.has_next);
        state.set_chapter_title(frame.chapter_title.into());
        state.set_page_label(frame.page_label.into());
        let time_left = frame.place.and_then(|p| self.reading_moved(p));
        state.set_page_hint(time_left.unwrap_or(frame.page_hint).into());
        state.set_progress(frame.progress);
        if self.scroll.is_some() {
            // Asked to go somewhere: the list follows.
            if let Some((page, height)) = frame.scroll_to {
                let _ = slint::invoke_from_event_loop(move || {
                    with_reader(|r| r.scroll_to(page, height));
                });
            }
        } else {
            self.zoom = frame.zoom;
            state.set_zoom_label(zoom_label(frame.zoom));
            if self.fixed {
                state.set_spread(frame.spread);
            }
        }
        if let Some(page) = frame.pdf_page {
            state.set_current_page(page as i32);
        }
        state.set_loading(false);
        if self.recap_due && frame.progress > 0.0 {
            self.recap_on_open();
        }
        self.notes.hits = frame.hits;
        state.set_page_text(frame.text.into());
        let text = frame.text_box.map(|r| annotate::page_rect(&r));
        state.set_text_box(text.unwrap_or_default());
        state.set_bookmarked(frame.bookmarked);
        for i in 0..self.toc.row_count() {
            if let Some(mut item) = self.toc.row_data(i) {
                let current = frame.toc_current == Some(i);
                if item.current != current {
                    item.current = current;
                    self.toc.set_row_data(i, item);
                }
            }
        }
    }

    fn push_images(&self, state: &ReaderState<'_>) {
        state.set_page_prev(self.images[0].clone());
        state.set_page_cur(self.images[1].clone());
        state.set_page_next(self.images[2].clone());
    }

    fn turn(this: &Shared, delta: i32) {
        tracing::debug!(delta, "turn requested");
        this.borrow_mut().close_popover();
        if this.borrow().prefs.page_turn == PageTurn::Curl {
            Reader::curl_turn(this, delta);
            return;
        }
        let mut me = this.borrow_mut();
        if me.session.is_none() {
            return;
        }
        let Some(ui) = me.weak.upgrade() else { return };
        let state = ui.global::<ReaderState>();
        if me.animating {
            me.finish_turn(&state);
        }
        let possible = if delta > 0 {
            state.get_has_next()
        } else {
            state.get_has_prev()
        };
        if !possible {
            state.set_animate(true);
            state.set_shift(0.0);
            return;
        }
        let width = ui.window().size().width as f32 / ui.window().scale_factor();
        me.animating = true;
        me.last_delta = delta;
        me.seq_sent += 1;
        let seq = me.seq_sent;
        me.send(Cmd::Turn { delta, seq });
        state.set_animate(true);
        state.set_shift(-(delta.signum() as f32) * width);

        let weak = Rc::downgrade(this);
        me.anim_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(TURN_MS),
            move || {
                if let Some(this) = weak.upgrade() {
                    let mut me = this.borrow_mut();
                    if let Some(ui) = me.weak.upgrade() {
                        me.finish_turn(&ui.global::<ReaderState>());
                    }
                }
            },
        );
    }

    /// End a slide: show the new page and put the neighbours back offscreen.
    fn finish_turn(&mut self, state: &ReaderState<'_>) {
        self.anim_timer.stop();
        self.animating = false;
        state.set_animate(false);
        state.set_shift(0.0);
        match self.stash.take() {
            Some(frame) if frame.seq == self.seq_sent => self.apply(state, *frame),
            _ => {
                // The worker hasn't answered yet: rotate what we have.
                let [prev, cur, next] = std::mem::take(&mut self.images);
                self.images = if self.last_delta > 0 {
                    [cur, next, Image::default()]
                } else {
                    [Image::default(), prev, cur]
                };
                self.push_images(state);
            }
        }
    }

    // --- Curl turns ------------------------------------------------------

    /// A click, key or wheel turn: animate the whole curl.
    fn curl_turn(this: &Shared, delta: i32) {
        let mut me = this.borrow_mut();
        if me.session.is_none() {
            return;
        }
        let Some(ui) = me.weak.upgrade() else { return };
        let state = ui.global::<ReaderState>();
        // A turn mid-animation: land the current one at once.
        let pending = me
            .curl
            .as_ref()
            .map(|c| (c.anim.as_ref().map(|a| a.commit), c.awaiting));
        tracing::debug!(?pending, "curl turn");
        match pending {
            Some((Some(commit), _)) => me.finish_curl(&state, commit),
            Some((None, None)) => return, // being dragged
            _ => {}
        }
        let forward = delta > 0;
        let possible = if forward {
            state.get_has_next()
        } else {
            state.get_has_prev()
        };
        if !possible {
            return;
        }
        let mut curl = me.new_curl(forward, (1.0, 1.0));
        let (from, to) = if forward {
            (curl.flat(), curl.gone())
        } else {
            (curl.gone(), curl.flat())
        };
        curl.touch = from;
        curl.anim = Some(CurlAnim {
            from,
            to,
            lift: 0.12,
            started: Instant::now(),
            duration: Duration::from_millis(CURL_MS as u64),
            commit: true,
        });
        me.curl = Some(curl);
        me.start_curl_timer(this);
    }

    fn new_curl(&mut self, forward: bool, corner: (f32, f32)) -> CurlTurn {
        self.curl_token += 1;
        CurlTurn {
            forward,
            corner,
            touch: corner,
            sent: (f32::NAN, f32::NAN),
            token: self.curl_token,
            shown: false,
            anim: None,
            awaiting: None,
        }
    }

    /// Ask for a curl frame, unless enough are on their way already
    /// (`force` for the first and last frames of an animation).
    fn send_curl(&mut self, force: bool) {
        if !force && self.curl_in_flight >= CURL_IN_FLIGHT {
            return;
        }
        let Some(c) = self.curl.as_mut() else { return };
        c.sent = c.touch;
        let cmd = Cmd::Curl {
            forward: c.forward,
            corner: c.corner,
            touch: c.touch,
            token: c.token,
        };
        self.curl_in_flight += 1;
        self.send(cmd);
    }

    fn start_curl_timer(&mut self, this: &Shared) {
        self.send_curl(true);
        let weak = Rc::downgrade(this);
        self.curl_timer
            .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                let Some(this) = weak.upgrade() else { return };
                let mut guard = this.borrow_mut();
                let me = &mut *guard;
                let Some(ui) = me.weak.upgrade() else { return };
                let state = ui.global::<ReaderState>();
                let Some(curl) = me.curl.as_mut() else {
                    me.curl_timer.stop();
                    return;
                };
                let Some(anim) = &curl.anim else {
                    me.curl_timer.stop();
                    return;
                };
                let t =
                    (anim.started.elapsed().as_secs_f32() / anim.duration.as_secs_f32()).min(1.0);
                let e = ease_in_out(t);
                curl.touch = (
                    anim.from.0 + (anim.to.0 - anim.from.0) * e,
                    anim.from.1 + (anim.to.1 - anim.from.1) * e
                        - anim.lift * (std::f32::consts::PI * e).sin(),
                );
                let (done, commit) = (t >= 1.0, anim.commit);
                me.send_curl(done);
                if done {
                    me.finish_curl(&state, commit);
                }
            });
    }

    /// End the curl: commit the turn, or put the sheet back.
    fn finish_curl(&mut self, state: &ReaderState<'_>, commit: bool) {
        self.curl_timer.stop();
        let Some(mut curl) = self.curl.take() else {
            return;
        };
        curl.anim = None;
        if !commit {
            state.set_curling(false);
            return;
        }
        if curl.awaiting.is_none() {
            self.seq_sent += 1;
            let seq = self.seq_sent;
            self.send(Cmd::Turn {
                delta: if curl.forward { 1 } else { -1 },
                seq,
            });
            curl.awaiting = Some(seq);
        }
        self.curl = Some(curl);
    }

    /// The pointer is dragging the page (positions are fractions of the page).
    fn curl_drag(this: &Shared, press: (f32, f32), at: (f32, f32)) {
        let mut me = this.borrow_mut();
        if me.session.is_none() {
            return;
        }
        let Some(ui) = me.weak.upgrade() else { return };
        let state = ui.global::<ReaderState>();
        let dx = at.0 - press.0;
        let dy = at.1 - press.1;
        let dragging = me
            .curl
            .as_ref()
            .is_some_and(|c| c.anim.is_none() && c.awaiting.is_none());
        if !dragging {
            if me.curl.is_some() || dx.abs() < 0.01 {
                return; // let an animation finish
            }
            let forward = dx < 0.0;
            let possible = if forward {
                state.get_has_next()
            } else {
                state.get_has_prev()
            };
            if !possible {
                return;
            }
            // Grabbed in the top half: lift the top corner.
            let corner = (1.0, if press.1 < 0.5 { 0.0 } else { 1.0 });
            me.curl = Some(me.new_curl(forward, corner));
        }
        let Some(curl) = me.curl.as_mut() else { return };
        let y = (curl.corner.1 + dy).clamp(-0.25, 1.25);
        let span = curl.corner.0 - CURL_GONE_X;
        curl.touch = if curl.forward {
            (
                (curl.corner.0 + dx * 1.15).clamp(CURL_GONE_X, curl.corner.0),
                y,
            )
        } else {
            (
                (CURL_GONE_X + dx * span).clamp(CURL_GONE_X, curl.corner.0),
                y,
            )
        };
        me.send_curl(false);
    }

    fn curl_release(this: &Shared) {
        let mut me = this.borrow_mut();
        let Some(curl) = me.curl.as_mut() else { return };
        if curl.anim.is_some() || curl.awaiting.is_some() {
            return;
        }
        let turned = curl.turned();
        let progress = if curl.forward { turned } else { 1.0 - turned };
        let commit = progress > CURL_COMMIT;
        let to = match (curl.forward, commit) {
            (true, true) | (false, false) => curl.gone(),
            (true, false) | (false, true) => curl.flat(),
        };
        let remaining = ((to.0 - curl.touch.0).abs() / (curl.corner.0 - CURL_GONE_X)).min(1.0);
        curl.anim = Some(CurlAnim {
            from: curl.touch,
            to,
            lift: 0.0,
            started: Instant::now(),
            duration: Duration::from_millis((120.0 + 300.0 * remaining) as u64),
            commit,
        });
        me.start_curl_timer(this);
    }

    fn reset_curl(&mut self) {
        self.curl = None;
        self.curl_in_flight = 0;
        self.curl_timer.stop();
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<ReaderState>().set_curling(false);
        }
    }

    /// Mouse movement: show the controls, hide them after a short pause.
    fn activity(&mut self) {
        self.reading_activity();
        self.show_controls();
    }

    /// Show the bars; they hide after a moment, unless a panel is open or
    /// the pointer rests on them.
    fn show_controls(&self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<ReaderState>();
        if state.get_locked_in() {
            return;
        }
        if !state.get_controls() {
            state.set_controls(true);
        }
        let weak = self.weak.clone();
        self.hide_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(2200),
            move || {
                if let Some(ui) = weak.upgrade() {
                    let state = ui.global::<ReaderState>();
                    if state.get_hovered() > 0 {
                        // Ask again later (off this timer's own callback).
                        let _ = slint::invoke_from_event_loop(|| {
                            with_reader(|me| me.show_controls());
                        });
                    } else if state.get_panel() == 0 {
                        state.set_controls(false);
                    }
                }
            },
        );
    }

    fn close(&mut self) {
        self.session = None;
        self.end_reading();
        self.reset_notes();
        self.reset_ai();
        self.stop_thumbs();
        self.end_scroll();
        self.reset_curl();
        self.hide_timer.stop();
        self.read_with_next_voice = false;
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<crate::VoiceState>().set_open(false);
        }
        lock_in(&self.weak, false);
        if let Some(ui) = self.weak.upgrade() {
            ui.set_reader_open(false);
            ui.global::<ReaderState>().set_panel(0);
            ui.invoke_refresh_requested(); // progress changed
        }
    }

    fn schedule_relayout(&self) {
        if self.session.is_none() {
            return;
        }
        let weak = self.weak.clone();
        self.resize_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(180),
            move || {
                let _ = weak;
                READER.with(|r| {
                    if let Some(reader) = r.borrow().as_ref() {
                        reader.borrow().relayout();
                    }
                });
            },
        );
    }

    fn relayout(&self) {
        let (viewport, scale) = self.viewport();
        self.send(Cmd::Layout {
            viewport,
            scale,
            style: reading_style(&self.prefs),
        });
        if self.scroll.is_some() {
            // A new width: lay the list out again (borrow rules: next tick).
            let _ = slint::invoke_from_event_loop(|| with_reader(Reader::start_scroll));
        }
    }

    /// Switch the page view between page turns and continuous scroll.
    fn set_scroll(this: &Shared, on: bool) {
        let mut me = this.borrow_mut();
        me.update_prefs(|p| p.pdf_scroll = on);
        if on && me.fixed {
            me.start_scroll();
        } else {
            me.end_scroll();
            me.send_zoom();
            me.relayout();
        }
    }

    /// Ask the worker for page heights at the list's width.
    fn start_scroll(&mut self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let scale = ui.window().scale_factor();
        let win_w = ui.window().size().width as f32;
        // A comfortable reading width at "fit", widened by zoom.
        let base = (win_w * 0.92).min(860.0 * scale);
        let width_px = (base * self.prefs.pdf_zoom)
            .min(win_w - 2.0 * 16.0 * scale)
            .max(200.0);
        self.zoom = width_px / base;
        self.scroll_token += 1;
        let width_px = width_px.round() as u32;
        self.scroll = Some(Scroll {
            width_px,
            scale,
            tops: Vec::new(),
            heights: Vec::new(),
            loaded: Default::default(),
            pending: Default::default(),
            page: usize::MAX,
        });
        let state = ui.global::<ReaderState>();
        state.set_scroll_mode(true);
        state.set_zoom_label(zoom_label(self.zoom));
        // Page by page: the list knows no spreads.
        self.send_zoom();
        self.send(Cmd::ScrollLayout {
            width_px,
            token: self.scroll_token,
        });
    }

    fn end_scroll(&mut self) {
        self.scroll = None;
        self.scroll_token += 1;
        self.scroll_pages.set_vec(Vec::new());
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<ReaderState>().set_scroll_mode(false);
        }
    }

    fn scroll_laid_out(&mut self, ui: &AppWindow, heights: Vec<u32>, at: (usize, f32)) {
        let Some(scroll) = self.scroll.as_mut() else {
            return;
        };
        let gap = (SCROLL_GAP * scroll.scale).round();
        let mut y = gap;
        scroll.tops = heights
            .iter()
            .map(|&h| {
                let top = y;
                y += h as f32 + gap;
                top / scroll.scale
            })
            .collect();
        scroll.heights = heights.iter().map(|&h| h as f32 / scroll.scale).collect();
        let rows: Vec<ScrollPage> = scroll
            .tops
            .iter()
            .zip(&scroll.heights)
            .map(|(&top, &h)| ScrollPage {
                image: Image::default(),
                y: top,
                height: h,
            })
            .collect();
        let total = y / scroll.scale;
        let state = ui.global::<ReaderState>();
        state.set_scroll_page_width(scroll.width_px as f32 / scroll.scale);
        state.set_scroll_height(total);
        self.scroll_pages.set_vec(rows);
        // Put the saved spot back where it was read from: the probe line
        // [`Reader::scroll_moved`] uses (the page top, at the start of one).
        let height = ui.window().size().height as f32 / scroll.scale;
        let (page, frac) = at;
        let target = scroll.tops.get(page).map_or(0.0, |&t| {
            if frac <= 0.0 {
                t - SCROLL_GAP
            } else {
                t + frac * scroll.heights[page] - height * SCROLL_PROBE
            }
        });
        state.set_loading(false);
        ui.invoke_reader_scroll_to(target.max(0.0));
        self.scroll_moved(target.max(0.0), height);
    }

    /// Bring a place on `page` (0..1 of its height) under the eye.
    fn scroll_to(&mut self, page: usize, height: f32) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let Some(scroll) = &self.scroll else { return };
        let Some(&top) = scroll.tops.get(page) else {
            return;
        };
        let view = ui.window().size().height as f32 / scroll.scale;
        let target = if height <= 0.0 {
            top - SCROLL_GAP
        } else {
            top + height * scroll.heights[page] - view * SCROLL_PROBE
        };
        ui.invoke_reader_scroll_to(target.max(0.0));
        self.scroll_moved(target.max(0.0), view);
    }

    /// The list scrolled: draw what's (nearly) in view, let go of what's
    /// far away, and remember the page being read.
    fn scroll_moved(&mut self, top: f32, height: f32) {
        let token = self.scroll_token;
        let Some(scroll) = self.scroll.as_mut() else {
            return;
        };
        if scroll.tops.is_empty() {
            return;
        }
        let visible = |from: f32, to: f32| {
            let first = scroll
                .tops
                .partition_point(|&t| t <= from)
                .saturating_sub(1);
            let last = scroll.tops.partition_point(|&t| t < to);
            first..last.max(first + 1).min(scroll.tops.len())
        };
        let want = visible(top - height * 0.5, top + height * 1.5);
        let keep = visible(top - height * 4.0, top + height * 5.0);
        let mut pages = Vec::new();
        for page in want {
            if !scroll.loaded.contains(&page) && scroll.pending.insert(page) {
                let h = (scroll.heights[page] * scroll.scale).round() as u32;
                pages.push((page, h));
            }
        }
        let far: Vec<usize> = scroll
            .loaded
            .iter()
            .copied()
            .filter(|p| !keep.contains(p))
            .collect();
        for page in far {
            scroll.loaded.remove(&page);
            if let Some(mut row) = self.scroll_pages.row_data(page) {
                row.image = Image::default();
                self.scroll_pages.set_row_data(page, row);
            }
        }
        // The page under the top third of the window is the one being read.
        let probe = top + height * SCROLL_PROBE;
        let page = scroll
            .tops
            .partition_point(|&t| t <= probe)
            .saturating_sub(1);
        let into = ((probe - scroll.tops[page]) / scroll.heights[page].max(1.0)).clamp(0.0, 1.0);
        let changed = page != scroll.page;
        scroll.page = page;
        let width_px = scroll.width_px;
        if !pages.is_empty() {
            self.send(Cmd::ScrollRender {
                pages,
                width_px,
                token,
            });
        }
        if changed {
            self.send(Cmd::ScrollPos { page, height: into });
        }
    }

    fn update_prefs(&mut self, change: impl FnOnce(&mut ReaderPrefs)) {
        let before = self.prefs.clone();
        change(&mut self.prefs);
        if self.prefs == before {
            return;
        }
        let path = self.paths.settings_file();
        let mut settings = Settings::load(&path);
        settings.reader = self.prefs.clone();
        if let Err(err) = settings.save(&path) {
            tracing::error!(%err, "could not save reader settings");
        }
        self.show_prefs();
        if self.prefs.theme != before.theme {
            self.send(Cmd::Theme(render_theme(self.prefs.theme)));
        }
        let view_changed = self.prefs.pdf_original != before.pdf_original;
        let zoom_changed = self.prefs.pdf_zoom != before.pdf_zoom
            || self.prefs.pdf_spread != before.pdf_spread
            || self.prefs.pdf_auto != before.pdf_auto;
        if view_changed {
            return; // the caller reopens the book
        }
        if zoom_changed {
            self.send_zoom();
        }
        // Text settings: everything but what's handled above.
        let layout_changed = ReaderPrefs {
            theme: before.theme,
            page_turn: before.page_turn,
            pdf_zoom: before.pdf_zoom,
            pdf_auto: before.pdf_auto,
            pdf_spread: before.pdf_spread,
            ..self.prefs.clone()
        } != before;
        if layout_changed {
            self.relayout();
        }
    }

    fn stop_thumbs(&mut self) {
        if let Some(cancel) = self.thumbs_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.thumbs.set_vec(Vec::new());
    }

    /// Render the open PDF's page thumbnails in the background, starting
    /// from the page being read. Once per book.
    fn start_thumbs(&mut self) {
        let Some(book) = self.book.clone().filter(|b| b.format == Format::Pdf) else {
            return;
        };
        if self.thumbs_cancel.is_some() {
            return;
        }
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let start = ui.global::<ReaderState>().get_current_page().max(0) as usize;
        let cancel = Arc::new(AtomicBool::new(false));
        self.thumbs_cancel = Some(cancel.clone());
        let file = book.file_path.clone();
        let scale = ui.window().scale_factor();
        let spawned = std::thread::Builder::new()
            .name("thumbs".into())
            .spawn(move || render_thumbs(&file, start, scale, cancel));
        if let Err(err) = spawned {
            tracing::warn!(%err, "could not start the thumbnail thread");
        }
    }

    /// Zoom in (+1), out (-1) or back to the size Livre picks (0).
    /// In continuous scroll, zoom widens the list. Page view zooms the page;
    /// text views change the type size.
    fn zoom_step(this: &Shared, step: i32) {
        let mut me = this.borrow_mut();
        if !me.fixed {
            me.update_prefs(|p| {
                let i = if step == 0 {
                    nearest(&SIZES, ReaderPrefs::default().font_size) as i32
                } else {
                    (nearest(&SIZES, p.font_size) as i32 + step).clamp(0, SIZES.len() as i32 - 1)
                };
                p.font_size = SIZES[i as usize];
            });
            return;
        }
        let current = me.zoom;
        let target = match step {
            0 => Some(1.0),
            s if s > 0 => ZOOMS.iter().copied().find(|&z| z > current + 0.01),
            _ => ZOOMS.iter().rev().copied().find(|&z| z < current - 0.01),
        }
        .unwrap_or(current);
        me.update_prefs(|p| {
            p.pdf_zoom = target;
            p.pdf_auto = Some(step == 0);
        });
        if me.scroll.is_some() {
            me.start_scroll();
        }
    }

    /// Whether PDFs, or this one, show their printed pages.
    fn shows_pages(&self) -> bool {
        let own = self.book.as_ref().and_then(|b| b.as_pages);
        own.unwrap_or(self.prefs.pdf_original)
    }

    /// Switch a PDF between reflowed text (0) and printed pages (1).
    fn set_pdf_view(this: &Shared, original: bool) {
        let book = {
            let mut me = this.borrow_mut();
            if me.shows_pages() == original {
                return;
            }
            // A book with its own way of being read keeps to itself.
            let own = me.book.as_mut().filter(|b| b.as_pages.is_some());
            if let Some(book) = own {
                book.as_pages = Some(original);
                let id = book.id;
                let saved = Library::open(&me.paths).and_then(|l| l.set_as_pages(id, original));
                if let Err(err) = saved {
                    tracing::warn!(%err, "could not save how this PDF is read");
                }
                me.show_prefs();
            } else {
                me.update_prefs(|p| p.pdf_original = original);
            }
            me.book.clone()
        };
        if let Some(book) = book {
            Reader::open(this, &book);
        }
    }

    /// Reflect the current preferences in the Aa panel.
    fn show_prefs(&self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<ReaderState>();
        let p = &self.prefs;
        state.set_colors(ui_colors(p.theme));
        state.set_theme_index(p.theme.index() as i32);
        state.set_font_index(font_index(&p.font) as i32);
        state.set_size_label(format!("{} pt", (p.font_size * 0.75).round()).into());
        state.set_spacing_index(nearest(&SPACINGS, p.line_spacing) as i32);
        state.set_margin_index(nearest(&MARGINS, p.margins) as i32);
        state.set_justify(p.justify);
        state.set_pdf_view(i32::from(self.shows_pages()));
        if !self.fixed {
            state.set_spread(p.pdf_spread);
        }
        state.set_turn_index(match p.page_turn {
            PageTurn::Slide => 0,
            PageTurn::Curl => 1,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_fonts_map_to_the_panel() {
        assert_eq!(font_index(&None), 0);
        assert_eq!(font_index(&Some("EB Garamond".into())), 3);
        // Windows-only fonts saved by v0.1.0 read as the default.
        assert_eq!(font_index(&Some("Georgia".into())), 1);
        assert_eq!(FONTS[1].1, Some(livre_layout::fonts::DEFAULT_FAMILY));
        // Every bundled family is offered, in the same order.
        let offered: Vec<_> = FONTS.iter().filter_map(|f| f.1).collect();
        assert_eq!(offered, livre_layout::fonts::FAMILIES);
    }

    #[test]
    fn nearest_step() {
        assert_eq!(nearest(&SIZES, 19.0), 4);
        assert_eq!(nearest(&SIZES, 18.2), 4);
        assert_eq!(nearest(&SPACINGS, 1.0), 0);
    }

    #[test]
    fn every_theme_has_readable_contrast() {
        for t in ReaderTheme::ALL {
            let s = theme_spec(t);
            let luma = |c: u32| {
                let [r, g, b, _] = rgb(c);
                0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32
            };
            assert!(
                (luma(s.page) - luma(s.ink)).abs() > 120.0,
                "{} lacks contrast",
                s.name
            );
            assert_eq!(s.dark, luma(s.page) < 128.0, "{} dark flag", s.name);
        }
    }
}
