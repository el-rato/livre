//! Text that has places on the reader's pages, whichever view shows it: laid
//! out by Livre ([`Chapter`]) or printed (a PDF's page, [`PrintedText`]).
//! Selecting, highlights and search work on this.

use std::ops::Range;
use std::rc::Rc;

use livre_layout::{Chapter, Rect, select};
use livre_pdf::words::{PageWords, WordLine};

/// The text of one section. Places are in logical px from the corner of page
/// `page` of the section.
pub(super) trait PagedText {
    fn text(&self) -> &str;
    /// The text on a page.
    fn page_range(&self, page: usize) -> Range<usize>;
    fn page_for_offset(&self, offset: usize) -> usize;
    /// The text offset nearest a point.
    fn offset_at(&self, page: usize, x: f32, y: f32) -> Option<usize>;
    fn range_rects(&self, page: usize, range: Range<usize>) -> Vec<Rect>;
    /// Where pressing starts a selection.
    fn text_box(&self, page: usize) -> Option<Rect>;
    /// The middle of a note's dot, in the margin beside `line`.
    fn dot_x(&self, page: usize, line: &Rect) -> f32;

    fn word_at(&self, offset: usize) -> Range<usize> {
        select::word_at(self.text(), offset)
    }
    fn paragraph_at(&self, offset: usize) -> Range<usize> {
        select::paragraph_at(self.text(), offset)
    }
    fn sentence_at(&self, offset: usize) -> Range<usize> {
        select::sentence_at(self.text(), offset)
    }
    fn slice(&self, range: Range<usize>) -> &str {
        select::slice(self.text(), range)
    }
}

impl PagedText for Chapter {
    fn text(&self) -> &str {
        &self.text
    }
    fn page_range(&self, page: usize) -> Range<usize> {
        Chapter::page_range(self, page)
    }
    fn page_for_offset(&self, offset: usize) -> usize {
        Chapter::page_for_offset(self, offset)
    }
    fn offset_at(&self, page: usize, x: f32, y: f32) -> Option<usize> {
        Chapter::offset_at(self, page, x, y)
    }
    fn range_rects(&self, page: usize, range: Range<usize>) -> Vec<Rect> {
        Chapter::range_rects(self, page, range)
    }
    fn text_box(&self, page: usize) -> Option<Rect> {
        Chapter::text_box(self, page)
    }
    fn dot_x(&self, _page: usize, _line: &Rect) -> f32 {
        let margin = self.origin.0;
        self.viewport.width - margin + (margin * 0.4).min(18.0)
    }
}

/// How a printed page is shown on one screen: a point `p` (in PDF points)
/// lands at `origin + p × scale`, and only what's inside `clip` shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shown {
    pub origin: (f32, f32),
    pub scale: f32,
    pub clip: Rect,
}

impl Shown {
    /// The part of a box that shows, if it's most of its height.
    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Option<Rect> {
        let x = |v: f32| self.origin.0 + v * self.scale;
        let y = |v: f32| self.origin.1 + v * self.scale;
        let c = &self.clip;
        let (left, right) = (x(x0).max(c.x), x(x1).min(c.x + c.w));
        let (top, bottom) = (y(y0).max(c.y), y(y1).min(c.y + c.h));
        let most = (y1 - y0) * self.scale * 0.8;
        (right > left && bottom - top >= most).then_some(Rect {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
        })
    }

    fn line(&self, l: &WordLine) -> Option<Rect> {
        self.rect(l.x0, l.y0, l.x1, l.y1)
    }
}

/// One printed page of the section.
pub(super) struct Part {
    /// Its number in the document.
    pub page: usize,
    /// Where its text starts in the section's.
    start: usize,
    words: Rc<PageWords>,
    /// How each screen shows it.
    shown: Vec<Shown>,
}

/// The text of the one or two printed pages shown together.
pub(super) struct PrintedText {
    text: String,
    parts: Vec<Part>,
}

impl PrintedText {
    pub fn new(pages: Vec<(usize, Rc<PageWords>, Vec<Shown>)>) -> Self {
        let mut text = String::new();
        let mut parts = Vec::new();
        for (page, words, shown) in pages {
            if !text.is_empty() {
                text.push('\n');
            }
            let start = text.len();
            text.push_str(&words.text);
            parts.push(Part {
                page,
                start,
                words,
                shown,
            });
        }
        Self { text, parts }
    }

    /// A text offset as (page of the document, offset in its text, length of
    /// that).
    pub fn in_page(&self, offset: usize) -> Option<(usize, usize, usize)> {
        let part = self.parts.iter().rev().find(|p| p.start <= offset)?;
        let len = part.words.text.len();
        Some((part.page, (offset - part.start).min(len), len))
    }

    /// The reverse, from `share` (0..1) of a page's text.
    pub fn offset_on(&self, page: usize, share: f32) -> Option<usize> {
        let part = self.parts.iter().find(|p| p.page == page)?;
        Some(part.start + (part.words.text.len() as f32 * share.clamp(0.0, 1.0)) as usize)
    }

    /// The lines that show on `screen`, their text range and their part.
    fn lines(&self, screen: usize) -> impl Iterator<Item = (&Part, &WordLine, Shown, Rect)> {
        self.parts.iter().flat_map(move |part| {
            let shown = part.shown.get(screen).copied();
            part.words.lines.iter().filter_map(move |line| {
                let shown = shown?;
                Some((part, line, shown, shown.line(line)?))
            })
        })
    }
}

impl PagedText for PrintedText {
    fn text(&self) -> &str {
        &self.text
    }

    fn page_range(&self, screen: usize) -> Range<usize> {
        self.lines(screen)
            .map(|(part, line, ..)| part.start + line.range.start..part.start + line.range.end)
            .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
            .unwrap_or(0..0)
    }

    /// Screens overlap: the last that shows it, where it's nearest the top.
    fn page_for_offset(&self, offset: usize) -> usize {
        let screens = self.parts.iter().map(|p| p.shown.len()).max().unwrap_or(1);
        (0..screens)
            .rev()
            .find(|&s| {
                self.lines(s).any(|(part, line, ..)| {
                    (part.start + line.range.start..=part.start + line.range.end).contains(&offset)
                })
            })
            .unwrap_or(0)
    }

    fn offset_at(&self, screen: usize, x: f32, y: f32) -> Option<usize> {
        let away = |v: f32, from: f32, len: f32| (from - v).max(v - from - len).max(0.0);
        // The page the pointer is over (or nearest), then its nearest line.
        let distance = |shown: &Shown, r: &Rect| {
            [
                away(x, shown.clip.x, shown.clip.w),
                away(y, r.y, r.h),
                away(x, r.x, r.w),
            ]
        };
        let (part, line, shown, _) = self.lines(screen).min_by(|a, b| {
            let (a, b) = (distance(&a.2, &a.3), distance(&b.2, &b.3));
            a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
        })?;
        Some(part.start + line.offset_at((x - shown.origin.0) / shown.scale))
    }

    fn range_rects(&self, screen: usize, range: Range<usize>) -> Vec<Rect> {
        self.lines(screen)
            .filter_map(|(part, line, shown, _)| {
                let from = range.start.max(part.start) - part.start;
                let to = range.end.max(part.start) - part.start;
                let (x0, x1) = line.extent(&(from..to))?;
                shown.rect(x0, line.y0, x1, line.y1)
            })
            .collect()
    }

    fn text_box(&self, screen: usize) -> Option<Rect> {
        self.lines(screen).map(|l| l.3).reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect {
                x,
                y,
                w: (a.x + a.w).max(b.x + b.w) - x,
                h: (a.y + a.h).max(b.y + b.h) - y,
            }
        })
    }

    fn dot_x(&self, screen: usize, line: &Rect) -> f32 {
        let clips = self.parts.iter().filter_map(|p| p.shown.get(screen));
        let right = clips.map(|s| s.clip.x + s.clip.w);
        right.filter(|&r| r > line.x).fold(f32::MAX, f32::min) + 12.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use livre_pdf::Glyph;
    use livre_pdf::words::page_words;

    fn page(lines: &[(&str, f32)]) -> Rc<PageWords> {
        let mut out = Vec::new();
        for (text, y) in lines {
            for (i, ch) in text.chars().enumerate() {
                let x0 = 100.0 + i as f32 * 5.0;
                out.push(Glyph {
                    ch,
                    x0,
                    y0: *y,
                    x1: x0 + 5.0,
                    y1: y + 10.0,
                    size: 10.0,
                    bold: false,
                    italic: false,
                    mono: false,
                    generated: false,
                });
            }
        }
        Rc::new(page_words(&out))
    }

    fn shown(x: f32, y: f32, clip: [f32; 4]) -> Shown {
        let [cx, cy, w, h] = clip;
        Shown {
            origin: (x, y),
            scale: 2.0,
            clip: Rect { x: cx, y: cy, w, h },
        }
    }

    #[test]
    fn two_pages_side_by_side() {
        let text = PrintedText::new(vec![
            (
                3,
                page(&[("left page", 50.0)]),
                vec![shown(0.0, 0.0, [0.0, 0.0, 400.0, 600.0])],
            ),
            (
                4,
                page(&[("right page", 50.0)]),
                vec![shown(400.0, 0.0, [420.0, 0.0, 400.0, 600.0])],
            ),
        ]);
        assert_eq!(text.text(), "left page\nright page");
        // "right" starts at 400 + 100 × 2.
        assert_eq!(text.offset_at(0, 599.0, 110.0), Some(10));
        assert_eq!(text.in_page(12), Some((4, 2, 10)));
        assert_eq!(text.offset_on(4, 0.2), Some(12));
        let all = text.range_rects(0, 0..20);
        assert_eq!(all.len(), 2);
        assert_eq!(
            (all[1].x, all[1].y, all[1].w, all[1].h),
            (600.0, 100.0, 100.0, 20.0)
        );
        // Notes on the left page stay beside it.
        assert_eq!(text.dot_x(0, &all[0]), 412.0);
        assert_eq!(text.dot_x(0, &all[1]), 832.0);
    }

    #[test]
    fn a_page_in_two_screens() {
        let words = page(&[
            ("first line.", 10.0),
            ("both screens.", 60.0),
            ("the last.", 110.0),
        ]);
        let clip = [0.0, 0.0, 800.0, 150.0];
        let text = PrintedText::new(vec![(
            7,
            words,
            vec![shown(0.0, 0.0, clip), shown(0.0, -100.0, clip)],
        )]);
        let at = |s: &str| text.text().find(s).unwrap();
        assert_eq!(
            text.page_range(0),
            0..at("\nthe last").min(at("the last") - 1)
        );
        assert_eq!(text.page_for_offset(0), 0);
        assert_eq!(text.page_for_offset(at("both")), 1);
        assert_eq!(text.page_for_offset(at("last")), 1);
        assert!(
            text.range_rects(0, at("the last")..text.text().len())
                .is_empty()
        );
        assert_eq!(
            text.range_rects(1, at("the last")..text.text().len())[0].y,
            120.0
        );
    }
}
