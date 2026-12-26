//! Highlights, notes, bookmarks and the text selection.
//!
//! Worker side: where they fall on a page, how they're drawn, and the
//! commands that change them. UI side: the selection overlay, the popover,
//! the note editor and the Highlights/Bookmarks lists.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use livre_core::{Annotation, AnnotationKind, HighlightColor, Library, Locator, NewAnnotation};
use livre_layout::Rect;
use livre_render::{Mark, MarkStyle};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::text::PagedText;
use super::{Cmd, Msg, Pos, Reader, Shared, Worker};
use crate::{NoteItem, PageRect, ReaderState};

/// How far (bytes) from where a highlight should be its text is looked for,
/// when the text there no longer matches (a reflowed PDF rebuilt, a book
/// file replaced by another edition).
const FIND_WINDOW: usize = 6000;

/// Longest time between the presses of a double or triple click.
const MULTI_CLICK: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SelectPhase {
    Start,
    Move,
    End,
    /// A double click: the word under the pointer. Dragging on from it
    /// always keeps that word.
    Word,
    /// A triple click: the paragraph under the pointer.
    Paragraph,
    /// A handle was taken hold of: the first end moves, or the last.
    GrabStart,
    GrabEnd,
}

pub(super) enum NoteCmd {
    /// A point on the current page, logical px from its corner.
    Select {
        phase: SelectPhase,
        x: f32,
        y: f32,
    },
    ClearSelection,
    /// Highlight the selection.
    Highlight(HighlightColor),
    /// Highlight the selection and open the note editor on it.
    NoteSelection,
    Recolor {
        id: i64,
        color: HighlightColor,
    },
    SetNote {
        id: i64,
        note: String,
    },
    Delete(i64),
    ToggleBookmark,
}

/// The text selection, on one page.
pub(super) struct Selection {
    pos: Pos,
    /// Where it began: a point, or the word or paragraph clicked, which
    /// stays selected whichever way it grows.
    anchor: Range<usize>,
    /// The end that moves.
    focus: usize,
}

impl Selection {
    fn range(&self) -> Range<usize> {
        self.anchor.start.min(self.focus)..self.anchor.end.max(self.focus)
    }

    /// Where it starts: (section, offset).
    pub(super) fn start(&self) -> (usize, usize) {
        (self.pos.0, self.range().start)
    }
}

/// What the UI shows of the selection.
pub(super) struct SelectionInfo {
    rects: Vec<Rect>,
    text: String,
    /// The text around it, for Define and AI answers. Only once the pointer
    /// is up.
    around: Around,
    /// The pointer is up: show the popover.
    done: bool,
}

/// The text on either side of a selection or highlight.
#[derive(Debug, Clone, Default)]
pub(super) struct Around {
    pub(super) before: String,
    pub(super) after: String,
}

/// The text around `range` in `text`: about half before, half after, up to
/// `livre_ai::CONTEXT_WORDS` words with the selection itself.
fn context_around(text: &str, range: Range<usize>) -> Around {
    let floor = |mut i: usize| {
        i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let (a, b) = (floor(range.start), floor(range.end).max(floor(range.start)));
    let selected = text[a..b].split_whitespace().count();
    let side = livre_ai::CONTEXT_WORDS.saturating_sub(selected) / 2;
    Around {
        before: livre_ai::last_words(&text[..a], side).to_string(),
        after: livre_ai::first_words(&text[b..], side).to_string(),
    }
}

/// A highlight on the page shown, for clicks.
#[derive(Debug, Clone)]
pub(super) struct NoteHit {
    id: i64,
    rects: Vec<Rect>,
    /// How many of `rects`, from the first, are its text; a note's dot in
    /// the margin comes after.
    lines: usize,
    color: Option<HighlightColor>,
    around: Around,
}

/// Worker state for annotations.
#[derive(Default)]
pub(super) struct Notes {
    all: Vec<Annotation>,
    /// Where each highlight is (section, text range), once looked up.
    pub(super) placed: HashMap<i64, Option<(usize, Range<usize>)>>,
    pub(super) selection: Option<Selection>,
}

/// Tint for a highlight colour, over a light or dark page.
fn mark_color(color: HighlightColor, dark: bool) -> [u8; 4] {
    let (rgb, light_a, dark_a) = match color {
        HighlightColor::Yellow => ([255, 205, 40], 120, 95),
        HighlightColor::Green => ([90, 200, 110], 95, 90),
        HighlightColor::Blue => ([80, 155, 255], 85, 100),
        HighlightColor::Pink => ([255, 95, 140], 80, 95),
        HighlightColor::Purple => ([180, 110, 235], 80, 100),
        HighlightColor::Underline => ([235, 70, 60], 230, 230),
    };
    [rgb[0], rgb[1], rgb[2], if dark { dark_a } else { light_a }]
}

/// Where `snapshot` is in `text`, nearest `near`; `near` itself if it can't
/// be found.
fn find_text(text: &str, snapshot: &str, near: Range<usize>) -> Range<usize> {
    let clamp = |r: Range<usize>| {
        r.start.min(text.len())..r.end.min(text.len()).max(r.start.min(text.len()))
    };
    if snapshot.is_empty() {
        return clamp(near);
    }
    if text.get(near.start..near.start + snapshot.len()) == Some(snapshot) {
        return near.start..near.start + snapshot.len();
    }
    let floor = |mut i: usize| {
        i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let lo = floor(near.start.saturating_sub(FIND_WINDOW));
    let hi = floor(near.start + FIND_WINDOW + snapshot.len());
    let best = text[lo..hi]
        .match_indices(snapshot)
        .map(|(i, _)| lo + i)
        .min_by_key(|&i| i.abs_diff(near.start));
    match best {
        Some(i) => i..i + snapshot.len(),
        None => find_loose(text, snapshot, lo..hi, near.start).unwrap_or_else(|| clamp(near)),
    }
}

/// The same, by letters and digits alone: a PDF's two views break lines,
/// hyphenate and space differently.
fn find_loose(
    text: &str,
    snapshot: &str,
    within: Range<usize>,
    near: usize,
) -> Option<Range<usize>> {
    let letters = |s: &str| -> Vec<(usize, char)> {
        let plain = s.char_indices().filter(|(_, c)| c.is_alphanumeric());
        plain.collect()
    };
    let want: Vec<char> = letters(snapshot).into_iter().map(|l| l.1).collect();
    let have = letters(text.get(within.clone())?);
    if want.len() < 3 {
        return None;
    }
    let (first, last) = have
        .windows(want.len())
        .filter(|w| w.iter().zip(&want).all(|(l, c)| l.1 == *c))
        .map(|w| (w[0], w[w.len() - 1]))
        .min_by_key(|(first, _)| (within.start + first.0).abs_diff(near))?;
    Some(within.start + first.0..within.start + last.0 + last.1.len_utf8())
}

/// `range` grown to whole words at both ends.
fn snap_to_words(chapter: &dyn PagedText, range: Range<usize>) -> Range<usize> {
    if range.is_empty() {
        return range;
    }
    let first = chapter.word_at(range.start);
    let start = if first.start <= range.start && range.start < first.end {
        first.start
    } else {
        range.start
    };
    let last = chapter.word_at(range.end - 1);
    let end = if last.start < range.end && range.end <= last.end {
        last.end
    } else {
        range.end
    };
    // No spaces hanging off the ends.
    let text = chapter.slice(start..end);
    let lead = text.len() - text.trim_start().len();
    let len = text.trim().len();
    start + lead..start + lead + len
}

/// `sel` with one end (`first`, or the last) let go to follow the pointer.
/// The word at the other end stays, so it can't be dragged away to nothing.
fn grab(chapter: &dyn PagedText, sel: &Selection, first: bool) -> Selection {
    let range = snap_to_words(chapter, sel.range());
    let (kept, focus) = if first {
        let word = chapter.word_at(range.end.saturating_sub(1));
        (word.start.max(range.start)..range.end, range.start)
    } else {
        let word = chapter.word_at(range.start);
        (
            range.start..word.end.clamp(range.start, range.end),
            range.end,
        )
    };
    Selection {
        pos: sel.pos,
        // A lone dash or the like: keep it all rather than nothing.
        anchor: if kept.is_empty() { range } else { kept },
        focus,
    }
}

fn luma(c: [u8; 4]) -> f32 {
    0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32
}

impl Worker {
    /// Read the book's annotations again and tell the UI.
    pub(super) fn reload_notes(&mut self) {
        if let Some(lib) = &self.library {
            match lib.annotations(self.book_id) {
                Ok(all) => self.notes.all = all,
                Err(err) => tracing::warn!(%err, "could not read annotations"),
            }
        }
        self.notes.placed.clear();
        (self.send)(Msg::Annotations(self.notes.all.clone()));
    }

    fn placement(&mut self, a: &Annotation) -> Option<(usize, Range<usize>)> {
        let section = self.source.section_of(&a.start)?;
        let (s, start) = self.source.text_point(a.start)?;
        let end = match self.source.text_point(a.end) {
            Some((e_section, end)) if e_section == s && end >= start => end,
            _ => start + a.text.len(),
        };
        let chapter = self.source.text_chapter(section)?;
        Some((section, find_text(chapter.text(), &a.text, start..end)))
    }

    /// Highlights and note markers on page `pos`, and where to click them.
    pub(super) fn marks(&mut self, pos: Pos) -> (Vec<Mark>, Vec<NoteHit>) {
        self.place_notes(pos.0);
        match self.source.chapter_ready(pos.0) {
            Some(chapter) => self.note_marks(chapter, pos),
            None => Default::default(),
        }
    }

    /// Marks on a page of the scrolling list.
    pub(super) fn scroll_marks(&mut self, page: usize, width: u32, height: u32) -> Vec<Mark> {
        self.place_notes(page);
        let Some(text) = self.source.scroll_text(page, width, height) else {
            return Vec::new();
        };
        let (mut marks, _) = self.note_marks(&text, (page, 0));
        marks.extend(self.found_marks(&text, (page, 0)));
        marks
    }

    /// Find this section's highlights in its text.
    fn place_notes(&mut self, section: usize) {
        // Has it at hand from here on, too.
        self.source.text_chapter(section);
        let unplaced: Vec<Annotation> = self
            .notes
            .all
            .iter()
            .filter(|a| {
                a.kind == AnnotationKind::Highlight
                    && !self.notes.placed.contains_key(&a.id)
                    && self.source.section_of(&a.start) == Some(section)
            })
            .cloned()
            .collect();
        for a in unplaced {
            let at = self.placement(&a);
            self.notes.placed.insert(a.id, at);
        }
    }

    fn note_marks(&self, chapter: &dyn PagedText, pos: Pos) -> (Vec<Mark>, Vec<NoteHit>) {
        let section = pos.0;
        let mut marks = Vec::new();
        let mut hits = Vec::new();
        let page = chapter.page_range(pos.1);
        let dark = luma(self.theme.background) < 128.0;
        for a in &self.notes.all {
            let Some(Some((s, range))) = self.notes.placed.get(&a.id) else {
                continue;
            };
            if *s != section || range.start >= page.end || range.end <= page.start {
                continue;
            }
            let rects = chapter.range_rects(pos.1, range.clone());
            let Some(&first) = rects.first() else {
                continue;
            };
            let color = a.color.unwrap_or(HighlightColor::Yellow);
            marks.push(Mark {
                rects: rects.clone(),
                color: mark_color(color, dark),
                style: if color == HighlightColor::Underline {
                    MarkStyle::Underline
                } else {
                    MarkStyle::Fill
                },
            });
            let lines = rects.len();
            let mut hit_rects = rects;
            // A note: a dot in the right margin, by the highlight's first line.
            if !a.note.trim().is_empty() && range.start >= page.start {
                let size = 8.0;
                let x = chapter.dot_x(pos.1, &first) - size / 2.0;
                let dot = Rect {
                    x,
                    y: first.y + (first.h - size) / 2.0,
                    w: size,
                    h: size,
                };
                let mut c = mark_color(color, dark);
                c[3] = 235;
                marks.push(Mark {
                    rects: vec![dot],
                    color: c,
                    style: MarkStyle::Dot,
                });
                hit_rects.push(Rect {
                    x: dot.x - 8.0,
                    y: dot.y - 8.0,
                    w: dot.w + 16.0,
                    h: dot.h + 16.0,
                });
            }
            hits.push(NoteHit {
                id: a.id,
                rects: hit_rects,
                lines,
                color: a.color,
                around: context_around(chapter.text(), range.clone()),
            });
        }
        (marks, hits)
    }

    /// Whether page `pos` has a bookmark.
    pub(super) fn bookmarked(&mut self, pos: Pos) -> bool {
        let marks: Vec<Locator> = self
            .notes
            .all
            .iter()
            .filter(|a| a.kind == AnnotationKind::Bookmark)
            .map(|a| a.start)
            .collect();
        marks.into_iter().any(|l| self.source.locate(l) == pos)
    }

    fn send_selection(&mut self, done: bool) {
        let Some(sel) = &self.notes.selection else {
            (self.send)(Msg::Selection(None));
            return;
        };
        let (pos, range) = (sel.pos, sel.range());
        let Some(chapter) = self.source.chapter_ready(pos.0) else {
            return;
        };
        let range = snap_to_words(chapter, range);
        if range.is_empty() {
            if done {
                self.notes.selection = None;
                (self.send)(Msg::Selection(None));
            } else {
                (self.send)(Msg::Selection(Some(SelectionInfo {
                    rects: Vec::new(),
                    text: String::new(),
                    around: Around::default(),
                    done: false,
                })));
            }
            return;
        }
        let info = SelectionInfo {
            rects: chapter.range_rects(pos.1, range.clone()),
            text: chapter.slice(range.clone()).to_string(),
            around: if done {
                context_around(chapter.text(), range)
            } else {
                Around::default()
            },
            done,
        };
        (self.send)(Msg::Selection(Some(info)));
    }

    /// The selection, snapped to words: (page, range, text, chapter title).
    fn take_selection(&mut self) -> Option<(Pos, Range<usize>, String, String)> {
        let sel = self.notes.selection.take()?;
        let chapter = self.source.chapter_ready(sel.pos.0)?;
        let range = snap_to_words(chapter, sel.range());
        if range.is_empty() {
            return None;
        }
        let text = chapter.slice(range.clone()).to_string();
        let title = self.source.labels(sel.pos).chapter_title;
        Some((sel.pos, range, text, title))
    }

    /// Highlight the selection (merging highlights it overlaps); its id.
    fn highlight_selection(&mut self, color: HighlightColor) -> Option<i64> {
        let (pos, mut range, _, chapter_title) = self.take_selection()?;
        (self.send)(Msg::Selection(None));
        let section = pos.0;
        // Overlapping highlights merge into the new one.
        let mut notes = Vec::new();
        let mut merged = Vec::new();
        for a in &self.notes.all {
            if let Some(Some((s, r))) = self.notes.placed.get(&a.id)
                && *s == section
                && r.start < range.end
                && range.start < r.end
            {
                range = range.start.min(r.start)..range.end.max(r.end);
                if !a.note.trim().is_empty() {
                    notes.push(a.note.trim().to_string());
                }
                merged.push(a.id);
            }
        }
        let text = self
            .source
            .chapter_ready(section)?
            .slice(range.clone())
            .to_string();
        let start = self.source.text_locator(section, range.start)?;
        let end = self.source.text_locator(section, range.end)?;
        let lib = self.library.as_ref()?;
        let id = lib
            .add_annotation(
                self.book_id,
                &NewAnnotation {
                    kind: AnnotationKind::Highlight,
                    start,
                    end,
                    color: Some(color),
                    text,
                    note: notes.join("\n\n"),
                    chapter: chapter_title,
                },
            )
            .map_err(|err| tracing::warn!(%err, "could not save highlight"))
            .ok()?;
        for old in merged {
            let _ = lib.delete_annotation(old);
        }
        Some(id)
    }

    pub(super) fn handle_note(&mut self, cmd: NoteCmd) {
        match cmd {
            NoteCmd::Select { phase, x, y } => {
                let Some(pos) = self.pos else { return };
                let Some(chapter) = self.source.text_chapter(pos.0) else {
                    return;
                };
                let Some(at) = chapter.offset_at(pos.1, x, y) else {
                    return;
                };
                let begin = |anchor: Range<usize>| {
                    (!anchor.is_empty()).then_some(Selection {
                        pos,
                        focus: anchor.start,
                        anchor,
                    })
                };
                match phase {
                    SelectPhase::Start => {
                        self.notes.selection = Some(Selection {
                            pos,
                            anchor: at..at,
                            focus: at,
                        });
                    }
                    SelectPhase::Move | SelectPhase::End => match &mut self.notes.selection {
                        Some(sel) if sel.pos == pos => sel.focus = at,
                        _ => return,
                    },
                    SelectPhase::Word => self.notes.selection = begin(chapter.word_at(at)),
                    SelectPhase::Paragraph => {
                        self.notes.selection = begin(chapter.paragraph_at(at));
                    }
                    SelectPhase::GrabStart | SelectPhase::GrabEnd => {
                        let Some(sel) = &mut self.notes.selection else {
                            return;
                        };
                        *sel = grab(chapter, sel, phase == SelectPhase::GrabStart);
                    }
                }
                self.send_selection(phase == SelectPhase::End);
            }
            NoteCmd::ClearSelection => {
                self.notes.selection = None;
                // Also undoes a drag still on its way to the screen.
                (self.send)(Msg::Selection(None));
            }
            NoteCmd::Highlight(color) => {
                if self.highlight_selection(color).is_some() {
                    self.notes_changed();
                }
            }
            NoteCmd::NoteSelection => {
                // Highlighting yellow, unless it joins a highlight already there.
                if let Some(id) = self.highlight_selection(HighlightColor::Yellow) {
                    self.notes_changed();
                    if let Some(a) = self.notes.all.iter().find(|a| a.id == id) {
                        (self.send)(Msg::EditNote {
                            id,
                            note: a.note.clone(),
                            quote: a.text.clone(),
                        });
                    }
                }
            }
            NoteCmd::Recolor { id, color } => {
                if let Some(lib) = &self.library {
                    let _ = lib.set_annotation_color(id, color);
                }
                self.notes_changed();
            }
            NoteCmd::SetNote { id, note } => {
                if let Some(lib) = &self.library {
                    let _ = lib.set_annotation_note(id, note.trim());
                }
                self.notes_changed();
            }
            NoteCmd::Delete(id) => {
                if let Some(lib) = &self.library {
                    let _ = lib.delete_annotation(id);
                }
                self.notes_changed();
            }
            NoteCmd::ToggleBookmark => self.toggle_bookmark(),
        }
    }

    fn notes_changed(&mut self) {
        self.reload_notes();
        self.cache.clear();
        self.send_frame();
    }

    fn toggle_bookmark(&mut self) {
        let Some(pos) = self.pos else { return };
        let here: Vec<i64> = {
            let marks: Vec<(i64, Locator)> = self
                .notes
                .all
                .iter()
                .filter(|a| a.kind == AnnotationKind::Bookmark)
                .map(|a| (a.id, a.start))
                .collect();
            marks
                .into_iter()
                .filter(|&(_, l)| self.source.locate(l) == pos)
                .map(|(id, _)| id)
                .collect()
        };
        let Some(lib) = &self.library else { return };
        if here.is_empty() {
            let Some(start) = self.source.locator(pos) else {
                return;
            };
            let labels = self.source.labels(pos);
            let text = match self.source.chapter_ready(pos.0) {
                Some(chapter) => {
                    let range = chapter.page_range(pos.1);
                    let text = chapter
                        .slice(range)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    text.chars().take(160).collect()
                }
                None => labels.page_label.clone(),
            };
            let added = lib.add_annotation(
                self.book_id,
                &NewAnnotation {
                    kind: AnnotationKind::Bookmark,
                    start,
                    end: start,
                    color: None,
                    text,
                    note: String::new(),
                    chapter: labels.chapter_title,
                },
            );
            if let Err(err) = added {
                tracing::warn!(%err, "could not save bookmark");
            }
        } else {
            for id in here {
                let _ = lib.delete_annotation(id);
            }
        }
        self.reload_notes();
        self.send_frame();
    }
}

// ---------------------------------------------------------------------------
// UI side
// ---------------------------------------------------------------------------

/// Counts presses close together in time and place.
#[derive(Default)]
struct Presses {
    last: Option<(Instant, f32, f32)>,
    count: i32,
}

impl Presses {
    /// 1 for a single press, 2 for a double, 3 for a triple, then again.
    fn press(&mut self, now: Instant, x: f32, y: f32) -> i32 {
        let again = self.last.is_some_and(|(at, px, py)| {
            now.duration_since(at) < MULTI_CLICK && (x - px).abs() < 6.0 && (y - py).abs() < 6.0
        });
        self.count = if again { self.count % 3 + 1 } else { 1 };
        self.last = Some((now, x, y));
        self.count
    }
}

/// UI state for annotations.
#[derive(Default)]
pub(super) struct NotesUi {
    /// The selection's text, once the pointer is up.
    selection: Option<String>,
    /// The text around the selection, or the highlight clicked.
    pub(super) around: Around,
    /// Highlights on the current page.
    pub(super) hits: Vec<NoteHit>,
    /// The last presses, to tell double and triple clicks.
    presses: Presses,
    /// The highlight the popover or note editor is about.
    active: Option<i64>,
    all: Vec<Annotation>,
    /// Highlights panel colour filter (-1: all).
    filter: i32,
    /// Rows of the Highlights and Bookmarks lists → annotation ids.
    highlight_ids: Vec<i64>,
    bookmark_ids: Vec<i64>,
    sel_rects: Rc<VecModel<PageRect>>,
    highlights: Rc<VecModel<NoteItem>>,
    bookmarks: Rc<VecModel<NoteItem>>,
}

pub(super) fn page_rect(r: &Rect) -> PageRect {
    PageRect {
        x: r.x,
        y: r.y,
        width: r.w,
        height: r.h,
    }
}

/// The box around some rectangles.
fn bounds(rects: &[Rect]) -> Option<Rect> {
    let first = rects.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x + first.w, first.y + first.h);
    for r in rects {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.x + r.w);
        y1 = y1.max(r.y + r.h);
    }
    Some(Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

pub(super) use crate::quote::copy_to_clipboard;

pub(super) fn install(ui: &crate::AppWindow, reader: &Shared) {
    let state = ui.global::<ReaderState>();
    {
        let me = reader.borrow();
        state.set_selection(ModelRc::from(me.notes.sel_rects.clone()));
        state.set_highlights(ModelRc::from(me.notes.highlights.clone()));
        state.set_bookmarks(ModelRc::from(me.notes.bookmarks.clone()));
    }
    state.set_highlight_filter(-1);

    let r = reader.clone();
    state.on_select(move |phase, x, y| {
        let phase = match phase {
            0 => SelectPhase::Start,
            1 => SelectPhase::Move,
            2 => SelectPhase::End,
            3 => SelectPhase::Word,
            4 => SelectPhase::Paragraph,
            5 => SelectPhase::GrabStart,
            _ => SelectPhase::GrabEnd,
        };
        let mut me = r.borrow_mut();
        match phase {
            SelectPhase::Start | SelectPhase::Word | SelectPhase::Paragraph => me.close_popover(),
            // Out of the way while the selection changes.
            _ => {
                me.hide_popover();
                me.close_cards();
            }
        }
        me.send(Cmd::Note(NoteCmd::Select { phase, x, y }));
    });
    let r = reader.clone();
    state.on_press(move |x, y| r.borrow_mut().notes.presses.press(Instant::now(), x, y));
    let r = reader.clone();
    state.on_page_click(move |x, y| r.borrow_mut().page_click(x, y));
    let r = reader.clone();
    state.on_clear_selection(move || r.borrow_mut().clear_selection());
    let r = reader.clone();
    state.on_highlight(move |i| {
        let color = HighlightColor::ALL[(i.max(0) as usize).min(5)];
        let mut me = r.borrow_mut();
        match me.notes.active {
            Some(id) => me.send(Cmd::Note(NoteCmd::Recolor { id, color })),
            None => me.send(Cmd::Note(NoteCmd::Highlight(color))),
        }
        me.close_popover();
    });
    let r = reader.clone();
    state.on_copy_selection(move || {
        let mut me = r.borrow_mut();
        let text = match me.notes.active {
            Some(id) => me
                .notes
                .all
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.text.clone()),
            None => me.notes.selection.clone(),
        };
        if let Some(text) = text
            && copy_to_clipboard(text.trim())
        {
            me.toast("Copied");
        }
        me.clear_selection();
    });
    let r = reader.clone();
    state.on_quote_selection(move || {
        let mut me = r.borrow_mut();
        let (text, book) = (me.selected_text(), me.book.clone());
        me.close_popover();
        if let (Some(ui), Some(text), Some(book)) = (me.weak.upgrade(), text, book) {
            crate::quote::open(&ui, &text, &book);
        }
    });
    let r = reader.clone();
    state.on_edit_note(move || {
        let mut me = r.borrow_mut();
        match me.notes.active {
            Some(id) => {
                let Some(a) = me.notes.all.iter().find(|a| a.id == id).cloned() else {
                    return;
                };
                me.hide_popover();
                me.open_note_editor(id, &a.note, &a.text);
            }
            None => {
                me.hide_popover();
                me.send(Cmd::Note(NoteCmd::NoteSelection));
            }
        }
    });
    let r = reader.clone();
    state.on_save_note(move |text| {
        let mut me = r.borrow_mut();
        if let Some(id) = me.notes.active {
            me.send(Cmd::Note(NoteCmd::SetNote {
                id,
                note: text.to_string(),
            }));
        }
        me.close_note_editor();
    });
    let r = reader.clone();
    state.on_cancel_note(move || r.borrow_mut().close_note_editor());
    let r = reader.clone();
    state.on_delete_annotation(move || {
        let mut me = r.borrow_mut();
        if let Some(id) = me.notes.active {
            me.send(Cmd::Note(NoteCmd::Delete(id)));
        }
        me.close_popover();
        me.close_note_editor();
    });
    let r = reader.clone();
    state.on_toggle_bookmark(move || r.borrow().send(Cmd::Note(NoteCmd::ToggleBookmark)));
    let r = reader.clone();
    state.on_set_highlight_filter(move |i| {
        let mut me = r.borrow_mut();
        me.notes.filter = i;
        me.fill_note_lists();
    });
    let r = reader.clone();
    state.on_highlight_selected(move |row| {
        let me = r.borrow();
        let id = me.notes.highlight_ids.get(row.max(0) as usize).copied();
        if let Some(a) = id.and_then(|id| me.notes.all.iter().find(|a| a.id == id)) {
            me.send(Cmd::GoTo(a.start));
        }
    });
    let r = reader.clone();
    state.on_bookmark_selected(move |row| {
        let me = r.borrow();
        let id = me.notes.bookmark_ids.get(row.max(0) as usize).copied();
        if let Some(a) = id.and_then(|id| me.notes.all.iter().find(|a| a.id == id)) {
            me.send(Cmd::GoTo(a.start));
        }
    });
    let r = reader.clone();
    state.on_delete_bookmark(move |row| {
        let me = r.borrow();
        if let Some(&id) = me.notes.bookmark_ids.get(row.max(0) as usize) {
            me.send(Cmd::Note(NoteCmd::Delete(id)));
        }
    });
    let r = reader.clone();
    state.on_copy_highlights(move || {
        let me = r.borrow();
        if let Some(md) = me.highlights_markdown()
            && copy_to_clipboard(&md)
        {
            me.toast("Highlights copied as Markdown");
        }
    });
    let r = reader.clone();
    state.on_export_highlights(move || Reader::export_highlights(&r));
}

impl Reader {
    /// The selected text, or the text of the highlight the popover is for.
    pub(super) fn selected_text(&self) -> Option<String> {
        match self.notes.active {
            Some(id) => self
                .notes
                .all
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.text.clone()),
            None => self.notes.selection.clone(),
        }
    }

    /// A book opened or closed: nothing selected, nothing listed.
    pub(super) fn reset_notes(&mut self) {
        self.notes.selection = None;
        self.notes.hits.clear();
        self.notes.active = None;
        self.notes.all.clear();
        self.notes.sel_rects.set_vec(Vec::new());
        self.fill_note_lists();
        if let Some(ui) = self.weak.upgrade() {
            let state = ui.global::<ReaderState>();
            state.set_popover(0);
            state.set_note_open(false);
            state.set_define_open(false);
            state.set_bookmarked(false);
        }
    }

    fn toast(&self, text: &str) {
        if let Some(ui) = self.weak.upgrade() {
            ui.invoke_show_toast(text.into());
        }
    }

    pub(super) fn receive_note_msg(&mut self, state: &ReaderState<'_>, msg: Msg) {
        match msg {
            Msg::Selection(None) => {
                self.notes.selection = None;
                self.notes.sel_rects.set_vec(Vec::new());
                if self.notes.active.is_none() {
                    state.set_popover(0);
                    self.close_cards();
                }
            }
            Msg::Selection(Some(info)) => {
                if let (Some(a), Some(b)) = (info.rects.first(), info.rects.last()) {
                    state.set_selection_first(page_rect(a));
                    state.set_selection_last(page_rect(b));
                }
                self.notes
                    .sel_rects
                    .set_vec(info.rects.iter().map(page_rect).collect::<Vec<_>>());
                if info.done {
                    self.notes.selection = Some(info.text);
                    self.notes.around = info.around;
                    self.notes.active = None;
                    if let Some(b) = bounds(&info.rects) {
                        self.show_popover(state, 1, b, -1);
                    }
                }
            }
            Msg::Annotations(all) => {
                self.notes.all = all;
                self.fill_note_lists();
            }
            Msg::EditNote { id, note, quote } => self.open_note_editor(id, &note, &quote),
            _ => {}
        }
    }

    fn show_popover(&self, state: &ReaderState<'_>, kind: i32, at: Rect, color: i32) {
        state.set_popover_x(at.x + at.w / 2.0);
        state.set_popover_top(at.y);
        state.set_popover_bottom(at.y + at.h);
        state.set_popover_color(color);
        state.set_popover(kind);
    }

    pub(super) fn hide_popover(&self) {
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<ReaderState>().set_popover(0);
        }
    }

    /// Close the dictionary and Explain cards: they're about a selection or
    /// highlight, and go when it does.
    fn close_cards(&self) {
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<ReaderState>().set_define_open(false);
        }
        crate::ai::with(|s| {
            s.cancel(crate::ai::Slot::Word);
            s.cancel(crate::ai::Slot::Explain);
        });
    }

    /// Close the popover and cards, and drop the selection with them.
    pub(super) fn close_popover(&mut self) {
        self.hide_popover();
        self.close_cards();
        self.notes.active = None;
        if self.notes.selection.is_some() || self.notes.sel_rects.row_count() > 0 {
            self.clear_selection();
        }
    }

    pub(super) fn clear_selection(&mut self) {
        self.notes.selection = None;
        self.notes.sel_rects.set_vec(Vec::new());
        self.notes.active = None;
        self.hide_popover();
        self.close_cards();
        self.send(Cmd::Note(NoteCmd::ClearSelection));
    }

    /// A click on the page: true if it was about a highlight (or closed what
    /// was open), false to turn the page or toggle the controls.
    fn page_click(&mut self, x: f32, y: f32) -> bool {
        let Some(ui) = self.weak.upgrade() else {
            return false;
        };
        let state = ui.global::<ReaderState>();
        let card =
            state.get_define_open() || ui.global::<crate::AiState>().get_explain_answer().visible;
        if card || state.get_popover() != 0 || self.notes.sel_rects.row_count() > 0 {
            self.close_popover();
            return true;
        }
        let hit = self
            .notes
            .hits
            .iter()
            .find(|h| {
                h.rects.iter().any(|r| {
                    Rect {
                        x: r.x - 2.0,
                        y: r.y - 2.0,
                        w: r.w + 4.0,
                        h: r.h + 4.0,
                    }
                    .contains(x, y)
                })
            })
            .cloned();
        let Some(hit) = hit else { return false };
        self.notes.active = Some(hit.id);
        self.notes.around = hit.around;
        // The highlight's own lines, not the note dot.
        let at = bounds(&hit.rects[..hit.lines]);
        if let Some(at) = at {
            let color = hit.color.map_or(-1, |c| c.index() as i32);
            self.show_popover(&state, 2, at, color);
        }
        true
    }

    fn open_note_editor(&mut self, id: i64, note: &str, quote: &str) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        self.notes.active = Some(id);
        self.notes.around = Around::default();
        let state = ui.global::<ReaderState>();
        state.set_popover(0);
        state.set_note_text(note.into());
        state.set_note_quote(
            quote
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .into(),
        );
        let color = self
            .notes
            .all
            .iter()
            .find(|a| a.id == id)
            .and_then(|a| a.color)
            .map_or(0, |c| c.index() as i32);
        state.set_note_color(color);
        state.set_note_open(true);
    }

    fn close_note_editor(&mut self) {
        self.notes.active = None;
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<ReaderState>().set_note_open(false);
            ui.invoke_reader_focus();
        }
    }

    /// Rebuild the Highlights and Bookmarks lists.
    fn fill_note_lists(&mut self) {
        let filter = self.notes.filter;
        let mut rows = Vec::new();
        let mut ids = Vec::new();
        let mut last_chapter: Option<&str> = None;
        for a in self
            .notes
            .all
            .iter()
            .filter(|a| a.kind == AnnotationKind::Highlight)
        {
            let color = a.color.unwrap_or(HighlightColor::Yellow).index() as i32;
            if filter >= 0 && color != filter {
                continue;
            }
            let first = last_chapter != Some(a.chapter.as_str());
            last_chapter = Some(&a.chapter);
            rows.push(NoteItem {
                chapter: if first {
                    a.chapter.clone().into()
                } else {
                    "".into()
                },
                text: a
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into(),
                note: a.note.clone().into(),
                color,
            });
            ids.push(a.id);
        }
        self.notes.highlights.set_vec(rows);
        self.notes.highlight_ids = ids;

        let mut rows = Vec::new();
        let mut ids = Vec::new();
        for a in self
            .notes
            .all
            .iter()
            .filter(|a| a.kind == AnnotationKind::Bookmark)
        {
            rows.push(NoteItem {
                chapter: a.chapter.clone().into(),
                text: a.text.clone().into(),
                note: "".into(),
                color: -1,
            });
            ids.push(a.id);
        }
        self.notes.bookmarks.set_vec(rows);
        self.notes.bookmark_ids = ids;
        if let Some(ui) = self.weak.upgrade() {
            let total = self
                .notes
                .all
                .iter()
                .filter(|a| a.kind == AnnotationKind::Highlight)
                .count();
            ui.global::<ReaderState>().set_highlight_count(total as i32);
        }
    }

    fn highlights_markdown(&self) -> Option<String> {
        let book = self.book.as_ref()?;
        let lib = Library::open(&self.paths)
            .map_err(|err| tracing::warn!(%err, "no library"))
            .ok()?;
        lib.export_markdown(book.id)
            .map_err(|err| tracing::warn!(%err, "could not export highlights"))
            .ok()
    }

    fn export_highlights(this: &Shared) {
        let me = this.borrow();
        let (Some(ui), Some(book), Some(md)) =
            (me.weak.upgrade(), me.book.clone(), me.highlights_markdown())
        else {
            return;
        };
        let name: String = book
            .title
            .chars()
            .map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
            .collect();
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Export highlights")
            .set_file_name(format!("{} - Highlights.md", name.trim()))
            .add_filter("Markdown", &["md"])
            .set_parent(&ui.window().window_handle())
            .save_file();
        let weak = me.weak.clone();
        let spawned = slint::spawn_local(async move {
            let Some(file) = dialog.await else { return };
            let text = match std::fs::write(file.path(), md) {
                Ok(()) => "Highlights exported".to_string(),
                Err(err) => format!("Couldn't save the highlights: {err}"),
            };
            if let Some(ui) = weak.upgrade() {
                ui.invoke_show_toast(text.into());
            }
        });
        if let Err(err) = spawned {
            tracing::error!(%err, "could not show the save dialog");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_highlight_from_the_other_view() {
        let text = "One. The hy-\nphenated word is\nhere. Two.";
        let found = find_text(text, "hyphenated word is here", 0..5);
        assert_eq!(&text[found], "hy-\nphenated word is\nhere");
        assert_eq!(find_text("abc", "not there", 1..2), 1..2);
    }

    #[test]
    fn finds_moved_text_nearest_its_old_place() {
        let text = "one two three. one two three. four";
        // Exactly where it was.
        assert_eq!(find_text(text, "two", 4..7), 4..7);
        // Moved: the nearest copy wins.
        assert_eq!(find_text(text, "two", 17..20), 19..22);
        // Gone: the old place, clamped to the text.
        assert_eq!(find_text(text, "five", 30..34), 30..34);
        assert_eq!(find_text(text, "five", 40..44), 34..34);
    }

    #[test]
    fn counts_double_and_triple_clicks() {
        let mut p = Presses::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(p.press(t, 10.0, 10.0), 1);
        assert_eq!(p.press(t + ms(150), 12.0, 10.0), 2);
        assert_eq!(p.press(t + ms(300), 12.0, 10.0), 3);
        assert_eq!(p.press(t + ms(450), 12.0, 10.0), 1);
        // Too far, too late.
        assert_eq!(p.press(t + ms(500), 40.0, 10.0), 1);
        assert_eq!(p.press(t + ms(1000), 40.0, 10.0), 1);
    }

    #[test]
    fn a_selection_keeps_the_word_it_grew_from() {
        let sel = |focus| Selection {
            pos: (0, 0),
            anchor: 10..15,
            focus,
        };
        assert_eq!(sel(12).range(), 10..15);
        assert_eq!(sel(3).range(), 3..15);
        assert_eq!(sel(30).range(), 10..30);
    }
}
