//! Text positions on laid-out pages: which character is under a point, and
//! which rectangles a range of text covers. Selection, highlights, search
//! matches and read-aloud all build on these.
//!
//! Positions are chapter text offsets (bytes into [`Chapter::text`]), the
//! same numbers locators use, so they survive relayout.

use std::ops::Range;

use parley::{Affinity, Cursor, Layout, Selection};

use crate::engine::{Block, BlockKind, Brush, Chapter, PageItem};
use crate::hyphenate::SOFT_HYPHEN_LEN;

/// A rectangle on a page, in logical px from the page's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }
}

impl Block {
    /// The layout byte offset of chapter offset `offset` (the inverse of
    /// [`Block::chapter_offset`]): soft hyphens inserted before it push it on.
    pub fn layout_offset(&self, offset: usize) -> usize {
        let mut at = offset.saturating_sub(self.text_start);
        for &p in &self.soft_hyphens {
            if p < at {
                at += SOFT_HYPHEN_LEN;
            } else {
                break;
            }
        }
        at
    }
}

/// Length of a layout's text in bytes.
fn layout_len(layout: &Layout<Brush>) -> usize {
    layout
        .lines()
        .last()
        .map_or(0, |line| line.text_range().end)
}

/// One text line on a page: its layout, where it is, and its extent.
struct PageLine<'a> {
    block: &'a Block,
    layout: &'a Layout<Brush>,
    index: usize,
    /// Left edge and the layout's top, in content-box coordinates.
    x: f32,
    dy: f32,
    top: f32,
    bottom: f32,
}

impl Chapter {
    fn page_lines(&self, page: usize) -> Vec<PageLine<'_>> {
        let mut out = Vec::new();
        let Some(page) = self.pages.get(page) else {
            return out;
        };
        for item in &page.items {
            let PageItem::Lines {
                block,
                lines,
                x,
                dy,
            } = item
            else {
                continue;
            };
            let blk = &self.blocks[*block];
            let BlockKind::Text(layout) = &blk.kind else {
                continue;
            };
            for index in lines.clone() {
                let Some(line) = layout.get(index) else {
                    continue;
                };
                let m = line.metrics();
                out.push(PageLine {
                    block: blk,
                    layout,
                    index,
                    x: *x,
                    dy: *dy,
                    top: dy + m.block_min_coord,
                    bottom: dy + m.block_max_coord,
                });
            }
        }
        out
    }

    /// The text offset nearest the point (`x`, `y`) on page `page`, in
    /// logical px from the page's corner. `None` on a page without text.
    pub fn offset_at(&self, page: usize, x: f32, y: f32) -> Option<usize> {
        let (cx, cy) = (x - self.origin.0, y - self.origin.1);
        let lines = self.page_lines(page);
        let line = lines.iter().min_by(|a, b| {
            let dist = |l: &PageLine| {
                if cy < l.top {
                    l.top - cy
                } else if cy > l.bottom {
                    cy - l.bottom
                } else {
                    0.0
                }
            };
            dist(a).total_cmp(&dist(b))
        })?;
        // Inside the chosen line, whatever the point's height.
        let ly = cy.clamp(line.top + 0.5, line.bottom - 0.5) - line.dy;
        let cursor = Cursor::from_point(line.layout, cx - line.x, ly);
        let range = line.layout.get(line.index).map_or(0..0, |l| l.text_range());
        let index = cursor.index().clamp(range.start, range.end);
        Some(line.block.chapter_offset(index))
    }

    /// The rectangles covering text `range` on page `page` (one or more per
    /// line), in logical px from the page's corner.
    pub fn range_rects(&self, page: usize, range: Range<usize>) -> Vec<Rect> {
        let mut out = Vec::new();
        if range.start >= range.end {
            return out;
        }
        let (ox, oy) = self.origin;
        // Lines of one block on this page share a selection.
        let lines = self.page_lines(page);
        let mut k = 0;
        while k < lines.len() {
            let first = &lines[k];
            let same: Vec<&PageLine> = lines[k..]
                .iter()
                .take_while(|l| std::ptr::eq(l.block, first.block))
                .collect();
            k += same.len();
            let blk = first.block;
            let len = layout_len(first.layout);
            let block_end = blk.chapter_offset(len);
            if range.end <= blk.text_start || range.start >= block_end {
                continue;
            }
            let a = blk.layout_offset(range.start.max(blk.text_start)).min(len);
            let b = blk.layout_offset(range.end.min(block_end)).min(len);
            if a >= b {
                continue;
            }
            let selection = Selection::new(
                Cursor::from_byte_index(first.layout, a, Affinity::Downstream),
                Cursor::from_byte_index(first.layout, b, Affinity::Upstream),
            );
            for (bb, line) in selection.geometry(first.layout) {
                let Some(on_page) = same.iter().find(|l| l.index == line) else {
                    continue;
                };
                let mut x1 = bb.x1 as f32;
                // Covered to its end: reach the last glyph (the box parley
                // gives ignores the space justification added).
                if let Some(l) = first.layout.get(line)
                    && b >= l.text_range().end
                {
                    x1 = x1.max(line_right(&l));
                }
                out.push(Rect {
                    x: ox + on_page.x + bb.x0 as f32,
                    y: oy + on_page.dy + bb.y0 as f32,
                    w: x1 - bb.x0 as f32,
                    h: (bb.y1 - bb.y0) as f32,
                });
            }
        }
        out
    }

    /// The text range shown on page `page`.
    pub fn page_range(&self, page: usize) -> Range<usize> {
        let start = self.pages.get(page).map_or(0, |p| p.start);
        let end = self
            .pages
            .get(page + 1)
            .map_or(self.text.len(), |p| p.start);
        start..end.max(start)
    }

    /// The part of page `page` its text covers: the full column width, from
    /// the first line to the last. `None` on a page without text.
    pub fn text_box(&self, page: usize) -> Option<Rect> {
        let lines = self.page_lines(page);
        let top = lines.iter().map(|l| l.top).reduce(f32::min)?;
        let bottom = lines.iter().map(|l| l.bottom).reduce(f32::max)?;
        let (ox, oy) = self.origin;
        Some(Rect {
            x: ox,
            y: oy + top,
            w: (self.viewport.width - 2.0 * ox).max(0.0),
            h: bottom - top,
        })
    }

    /// The word around `offset`.
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        word_at(&self.text, offset)
    }

    /// The paragraph around `offset`, without the spaces at its ends.
    pub fn paragraph_at(&self, offset: usize) -> Range<usize> {
        paragraph_at(&self.text, offset)
    }

    /// The sentence around `offset`.
    pub fn sentence_at(&self, offset: usize) -> Range<usize> {
        sentence_at(&self.text, offset)
    }

    /// `range` of the chapter text, cut back to character boundaries.
    pub fn slice(&self, range: Range<usize>) -> &str {
        slice(&self.text, range)
    }
}

/// The word around `offset` (letters, digits, apostrophes and inner
/// hyphens).
pub fn word_at(text: &str, offset: usize) -> Range<usize> {
    let offset = floor_char(text, offset.min(text.len()));
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '\'' | '’' | '-' | '\u{2010}');
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_word(c))
        .last()
        .map_or(offset, |(i, _)| i);
    let end = text[offset..]
        .char_indices()
        .take_while(|&(_, c)| is_word(c))
        .last()
        .map_or(offset, |(i, c)| offset + i + c.len_utf8());
    // No hyphens or apostrophes hanging off the ends.
    let word = &text[start..end];
    let trim = |c: char| !c.is_alphanumeric();
    let lead = word.len() - word.trim_start_matches(trim).len();
    let tail = word.len() - word.trim_end_matches(trim).len();
    (start + lead)..(end - tail).max(start + lead)
}

/// The paragraph around `offset`, without the spaces at its ends.
pub fn paragraph_at(text: &str, offset: usize) -> Range<usize> {
    let offset = floor_char(text, offset.min(text.len()));
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    let s = &text[start..end];
    let lead = s.len() - s.trim_start().len();
    let len = s.trim().len();
    (start + lead)..(start + lead + len)
}

/// The sentence around `offset`: from after the previous sentence end
/// (or paragraph break) to the next.
pub fn sentence_at(text: &str, offset: usize) -> Range<usize> {
    let offset = floor_char(text, offset.min(text.len()));
    let ends = |c: char| matches!(c, '.' | '!' | '?' | '\n' | '…');
    let start = text[..offset]
        .char_indices()
        .rev()
        .find(|&(_, c)| ends(c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let end = text[offset..]
        .char_indices()
        .find(|&(_, c)| ends(c))
        .map_or(text.len(), |(i, c)| offset + i + c.len_utf8());
    let s = &text[start..end];
    let lead = s.len() - s.trim_start().len();
    (start + lead)..end.max(start + lead)
}

/// `range` of the chapter text, cut back to character boundaries.
pub fn slice(text: &str, range: Range<usize>) -> &str {
    let a = floor_char(text, range.start.min(text.len()));
    let b = floor_char(text, range.end.min(text.len())).max(a);
    &text[a..b]
}

/// Right edge of a line's last glyph run.
fn line_right(line: &parley::Line<'_, Brush>) -> f32 {
    line.items()
        .filter_map(|item| match item {
            parley::PositionedLayoutItem::GlyphRun(run) => Some(run.offset() + run.advance()),
            _ => None,
        })
        .fold(0.0, f32::max)
}

fn floor_char(text: &str, mut i: usize) -> usize {
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}
