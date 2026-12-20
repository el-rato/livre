//! The EPUB reader: a worker thread that lays out and renders pages, and the
//! UI-thread controller that animates turns and handles the reader's controls.
//!
//! The worker owns the book, the layout engine and the page renderer. It always
//! keeps the previous, current and next pages rendered, so a turn only has to
//! slide images that already exist. Positions are saved as locators.

use std::cell::RefCell;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use livre_core::{
    AppPaths, Book, Format, Library, Locator, PageTurn, ReaderPrefs, ReaderTheme, Settings,
};
use livre_epub::{EpubBook, resolve_path};
use livre_layout::{Chapter, LayoutEngine, ReadingStyle, Resources, Viewport};
use livre_render::{Curl, CurlStyle, PageRenderer, RenderedPage, Theme, render_curl};
use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString,
    Timer, TimerMode, VecModel, Weak,
};

use crate::{AppWindow, ReaderColors, ReaderState, ReaderSwatch, TocItem};

// ---------------------------------------------------------------------------
// Settings tables
// ---------------------------------------------------------------------------

/// Fonts offered in the Aa panel. All ship with Windows.
const FONTS: [(&str, Option<&str>); 7] = [
    ("Original", None),
    ("Georgia", Some("Georgia")),
    ("Palatino Linotype", Some("Palatino Linotype")),
    ("Constantia", Some("Constantia")),
    ("Cambria", Some("Cambria")),
    ("Segoe UI", Some("Segoe UI")),
    ("Verdana", Some("Verdana")),
];
const SIZES: [f32; 10] = [14.0, 15.0, 16.0, 17.0, 19.0, 21.0, 23.0, 26.0, 29.0, 32.0];
const SPACINGS: [f32; 3] = [1.3, 1.5, 1.75];
const MARGINS: [f32; 3] = [28.0, 56.0, 96.0];
/// Top/bottom page margin (the footer sits inside the bottom one).
const MARGIN_Y: f32 = 52.0;
/// Text measure in ems: keeps lines readable in wide windows.
const MEASURE_EMS: f32 = 34.0;
const TURN_MS: u64 = 300;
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
        font_family: prefs.font.clone(),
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
    /// Draw the current sheet (forward) or the previous one (backward)
    /// curling over the page beneath. Points are fractions of the page size.
    Curl {
        forward: bool,
        corner: (f32, f32),
        touch: (f32, f32),
        token: u64,
    },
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
}

enum Msg {
    Opened {
        title: String,
        toc: Vec<(String, usize)>,
    },
    Frame(Box<Frame>),
    Curl {
        token: u64,
        page: PageBuf,
    },
    Failed(String),
}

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
        image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()
    }
}

/// Position: (spine index, page within that chapter).
type Pos = (usize, usize);

struct Worker {
    book_id: i64,
    book: EpubBook,
    library: Option<Library>,
    engine: LayoutEngine,
    renderer: PageRenderer,
    chapters: Vec<Option<Chapter>>,
    viewport: Viewport,
    scale: f32,
    style: ReadingStyle,
    theme: Theme,
    /// Where to land once the first layout arrives.
    pending_locator: Option<Locator>,
    pos: Option<Pos>,
    seq: u64,
    cache: Vec<(Pos, PageBuf)>,
    send: Box<dyn Fn(Msg) + Send>,
    /// Background layout waits until the reader stops turning pages.
    quiet_until: Instant,
}

impl Worker {
    fn run(mut self, rx: Receiver<Cmd>) {
        let mut held: Option<Cmd> = None;
        loop {
            let busy = self.pos.is_some() && self.chapters.iter().any(Option::is_none);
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
            // Curl frames go stale fast: only draw the newest one queued.
            let cmd = match cmd {
                Some(mut cmd @ Cmd::Curl { .. }) => {
                    while let Ok(next) = rx.try_recv() {
                        if matches!(next, Cmd::Curl { .. }) {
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
                None => self.layout_in_background(),
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Layout {
                viewport,
                scale,
                mut style,
            } => {
                style.language = self.book.language.clone().unwrap_or_else(|| "en".into());
                let same = viewport == self.viewport && scale == self.scale && style == self.style;
                if same && self.pos.is_some() {
                    return;
                }
                let anchor = self.locator().or(self.pending_locator.take());
                self.viewport = viewport;
                self.scale = scale;
                self.style = style;
                self.chapters.iter_mut().for_each(|c| *c = None);
                self.cache.clear();
                let target = anchor.unwrap_or(Locator::START);
                self.pos = Some(self.locate(target));
                self.send_frame();
            }
            Cmd::Curl {
                forward,
                corner,
                touch,
                token,
            } => {
                let Some(pos) = self.pos else { return };
                let (front, under) = if forward {
                    match self.next(pos) {
                        Some(next) => (pos, next),
                        None => return,
                    }
                } else {
                    match self.prev(pos) {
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
                self.cache.clear();
                self.send_frame();
            }
            Cmd::Turn { delta, seq } => {
                self.seq = seq;
                let Some(mut pos) = self.pos else { return };
                for _ in 0..delta.unsigned_abs() {
                    let step = if delta > 0 {
                        self.next(pos)
                    } else {
                        self.prev(pos)
                    };
                    match step {
                        Some(p) => pos = p,
                        None => break,
                    }
                }
                self.pos = Some(pos);
                self.save_position();
                self.send_frame();
            }
            Cmd::Toc(i) => {
                let Some(entry) = self.book.toc.get(i).cloned() else {
                    return;
                };
                let Some(spine) = self.book.spine_index(&entry.path) else {
                    return;
                };
                let chapter = self.chapter(spine);
                let offset = entry
                    .fragment
                    .as_deref()
                    .and_then(|f| chapter.anchor(f))
                    .unwrap_or(0);
                let page = chapter.page_for_offset(offset);
                self.pos = Some((spine, page));
                self.save_position();
                self.send_frame();
            }
            Cmd::Scrub(fraction) => {
                let fraction = fraction.clamp(0.0, 1.0);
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
                self.pos = Some(pos);
                self.save_position();
                self.send_frame();
            }
        }
    }

    /// Lay out the not-yet-laid-out chapter closest to the reader.
    fn layout_in_background(&mut self) {
        let here = self.pos.map_or(0, |p| p.0);
        let next = (0..self.chapters.len())
            .filter(|&i| self.chapters[i].is_none())
            .min_by_key(|&i| i.abs_diff(here));
        if let Some(i) = next {
            self.chapter(i);
            if self.chapters.iter().all(Option::is_some) {
                // Page totals are known now: refresh the labels.
                self.send_frame();
            }
        }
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

    fn locate(&mut self, loc: Locator) -> Pos {
        let Locator::Epub { spine, offset } = loc;
        let spine = spine.min(self.book.spine.len().saturating_sub(1));
        let page = self.chapter(spine).page_for_offset(offset);
        (spine, page)
    }

    fn locator(&self) -> Option<Locator> {
        let (c, p) = self.pos?;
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

    fn page_counts(&self) -> Option<Vec<usize>> {
        self.chapters
            .iter()
            .map(|c| c.as_ref().map(|c| c.pages.len()))
            .collect()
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

    fn save_position(&mut self) {
        let (Some(loc), Some(pos)) = (self.locator(), self.pos) else {
            return;
        };
        let progress = self.progress(pos) as f64;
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
        let book = &self.book;
        let chapter = self.chapters[pos.0]
            .as_ref()
            .expect("laid out before render");
        let page: RenderedPage =
            self.renderer
                .render(chapter, pos.1, self.scale, &self.theme, &|p| {
                    book.read(p).ok()
                });
        let buf = PageBuf::clone_from_slice(&page.rgba, page.width, page.height);
        self.cache.push((pos, buf.clone()));
        if self.cache.len() > 8 {
            self.cache.remove(0);
        }
        buf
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

    fn send_frame(&mut self) {
        let Some(pos) = self.pos else { return };
        let prev = self.prev(pos);
        let next = self.next(pos);
        let pages = [
            prev.map(|p| self.render(p)),
            Some(self.render(pos)),
            next.map(|p| self.render(p)),
        ];
        let pages_in_chapter = self.chapters[pos.0].as_ref().map_or(1, |c| c.pages.len());
        let left = pages_in_chapter.saturating_sub(pos.1 + 1);
        let page_hint = match left {
            0 => "Last page in chapter".to_string(),
            1 => "1 page left in chapter".to_string(),
            n => format!("{n} pages left in chapter"),
        };
        let page_label = match self.page_counts() {
            Some(counts) => {
                let total: usize = counts.iter().sum();
                let global = counts[..pos.0].iter().sum::<usize>() + pos.1 + 1;
                format!("Page {global} of {total}")
            }
            None => String::new(),
        };
        let toc_current = self.toc_current(pos);
        let chapter_title = toc_current
            .and_then(|i| self.book.toc.get(i))
            .map(|e| e.title.clone())
            .or_else(|| self.book.title.clone())
            .unwrap_or_default();
        let frame = Frame {
            seq: self.seq,
            pages,
            page_size: (self.viewport.width, self.viewport.height),
            has_prev: prev.is_some(),
            has_next: next.is_some(),
            chapter_title,
            page_label,
            page_hint,
            progress: self.progress(pos),
            toc_current,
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
}

pub type Shared = Rc<RefCell<Reader>>;

/// Wire the reader's callbacks. Call once at startup.
pub fn install(ui: &AppWindow, paths: &AppPaths) -> Shared {
    let prefs = Settings::load(&paths.settings_file()).reader;
    let toc = Rc::new(VecModel::<TocItem>::default());
    let reader = Rc::new(RefCell::new(Reader {
        weak: ui.as_weak(),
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
    }));
    READER.with(|r| *r.borrow_mut() = Some(reader.clone()));

    let state = ui.global::<ReaderState>();
    state.set_toc(ModelRc::from(toc));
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
    state.on_activity(move || r.borrow().activity());
    let r = reader.clone();
    state.on_close(move || r.borrow_mut().close());
    let r = reader.clone();
    state.on_toc_selected(move |i| r.borrow().send(Cmd::Toc(i as usize)));
    let r = reader.clone();
    state.on_scrub(move |f| r.borrow().send(Cmd::Scrub(f)));
    let r = reader.clone();
    state.on_set_theme(move |i| {
        r.borrow_mut()
            .update_prefs(|p| p.theme = ReaderTheme::ALL[(i as usize).min(6)]);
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
    ui.on_window_resized(move || r.borrow().schedule_relayout());
    reader
}

/// Deliver a worker message on the UI thread.
fn deliver(msg: Msg) {
    READER.with(|r| {
        if let Some(reader) = r.borrow().as_ref() {
            Reader::receive(reader, msg);
        }
    });
}

impl Reader {
    /// Open a book in the reader.
    pub fn open(this: &Shared, book: &Book) {
        let mut me = this.borrow_mut();
        let Some(ui) = me.weak.upgrade() else { return };
        if book.format != Format::Epub {
            ui.invoke_show_toast("PDF reading arrives in the next update".into());
            return;
        }
        me.session = None; // the old worker stops when its channel closes
        me.reset_curl();
        me.seq_sent = 0;
        me.stash = None;
        me.animating = false;
        me.images = Default::default();
        me.toc.set_vec(Vec::new());

        let state = ui.global::<ReaderState>();
        state.set_book_title(book.title.clone().into());
        state.set_loading(true);
        state.set_shift(0.0);
        state.set_animate(false);
        state.set_panel(0);
        state.set_controls(false);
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
        let spawned = std::thread::Builder::new()
            .name("reader".into())
            .spawn(move || {
                let book = match EpubBook::open(&file) {
                    Ok(b) => b,
                    Err(err) => {
                        tracing::error!(%err, ?file, "could not open book");
                        send(Msg::Failed(format!("Couldn't open this book: {err}")));
                        return;
                    }
                };
                if book.spine.is_empty() {
                    send(Msg::Failed("This book has no pages".into()));
                    return;
                }
                let library = Library::open(&paths)
                    .map_err(|err| tracing::warn!(%err, "reader: no library"))
                    .ok();
                let pending_locator = library
                    .as_ref()
                    .and_then(|l| l.position(book_id).ok().flatten());
                let toc = book
                    .toc
                    .iter()
                    .map(|e| (e.title.clone(), e.depth))
                    .collect();
                send(Msg::Opened {
                    title: book.title.clone().unwrap_or_default(),
                    toc,
                });
                let chapters = (0..book.spine.len()).map(|_| None).collect();
                Worker {
                    book_id,
                    book,
                    library,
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
                    pending_locator,
                    pos: None,
                    seq: 0,
                    cache: Vec::new(),
                    send,
                    quiet_until: Instant::now(),
                }
                .run(rx);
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
    }

    fn send(&self, cmd: Cmd) {
        if let Some(s) = &self.session {
            let _ = s.tx.send(cmd);
        }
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
            Msg::Opened { title, toc } => {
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
                ui.set_reader_open(false);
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
        state.set_page_hint(frame.page_hint.into());
        state.set_progress(frame.progress);
        state.set_loading(false);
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
    fn activity(&self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<ReaderState>();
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
                    if state.get_panel() == 0 {
                        state.set_controls(false);
                    }
                }
            },
        );
    }

    fn close(&mut self) {
        self.session = None;
        self.reset_curl();
        self.hide_timer.stop();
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
        let layout_changed = ReaderPrefs {
            theme: before.theme,
            page_turn: before.page_turn,
            ..self.prefs.clone()
        } != before;
        if layout_changed {
            self.relayout();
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
        let font = FONTS
            .iter()
            .position(|(_, f)| f.map(String::from) == p.font)
            .unwrap_or(0);
        state.set_font_index(font as i32);
        state.set_size_label(format!("{} pt", (p.font_size * 0.75).round()).into());
        state.set_spacing_index(nearest(&SPACINGS, p.line_spacing) as i32);
        state.set_margin_index(nearest(&MARGINS, p.margins) as i32);
        state.set_justify(p.justify);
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
