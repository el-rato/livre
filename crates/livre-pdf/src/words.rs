//! Where the words are on a printed page, for selecting and marking them.
//!
//! The text reads on across lines: lines of a paragraph are joined by a
//! space (a word cut by a hyphen is made whole), paragraphs and lines of code
//! end with a line break. Unlike [`crate::reflow`] nothing is left out or
//! moved: each character stays tied to its place.

use std::ops::Range;

use crate::Glyph;

/// A character's place: byte offset in the text, left and right edge (points).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    at: usize,
    x0: f32,
    x1: f32,
}

/// One printed line.
#[derive(Clone, Debug, PartialEq)]
pub struct WordLine {
    /// Its part of the text, without the break after it.
    pub range: Range<usize>,
    /// Its box in points, from the page's top left.
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    places: Vec<Place>,
}

impl WordLine {
    /// The text offset nearest `x`.
    pub fn offset_at(&self, x: f32) -> usize {
        self.places
            .iter()
            .find(|p| x < (p.x0 + p.x1) / 2.0)
            .map_or(self.range.end, |p| p.at)
    }

    /// Left and right edge of `range` on this line.
    pub fn extent(&self, range: &Range<usize>) -> Option<(f32, f32)> {
        let inside = self
            .places
            .iter()
            .filter(|p| p.at >= range.start && p.at < range.end);
        inside.fold(None, |found, p| match found {
            None => Some((p.x0, p.x1)),
            Some((x0, x1)) => Some((f32::min(x0, p.x0), f32::max(x1, p.x1))),
        })
    }
}

/// A page's text and where it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageWords {
    pub text: String,
    pub lines: Vec<WordLine>,
}

/// A line while it's being read.
struct Raw {
    chars: Vec<(char, f32, f32)>,
    y0: f32,
    y1: f32,
    size: f32,
    mono: usize,
    /// It ends with a hyphen that only cuts a word in two.
    cut: bool,
}

impl Raw {
    fn new() -> Self {
        Self {
            chars: Vec::new(),
            y0: f32::MAX,
            y1: f32::MIN,
            size: 0.0,
            mono: 0,
            cut: false,
        }
    }

    fn x0(&self) -> f32 {
        self.chars.first().map_or(0.0, |c| c.1)
    }

    fn x1(&self) -> f32 {
        self.chars.last().map_or(0.0, |c| c.2)
    }

    fn is_code(&self) -> bool {
        self.mono * 2 > self.chars.len()
    }
}

pub fn page_words(glyphs: &[Glyph]) -> PageWords {
    let lines = raw_lines(glyphs);
    let mut out = PageWords::default();
    for (i, line) in lines.iter().enumerate() {
        let start = out.text.len();
        let mut places = Vec::with_capacity(line.chars.len());
        for &(ch, x0, x1) in &line.chars {
            let at = out.text.len();
            places.push(Place { at, x0, x1 });
            out.text.push(ch);
        }
        out.lines.push(WordLine {
            range: start..out.text.len(),
            x0: line.x0(),
            y0: line.y0,
            x1: line.x1(),
            y1: line.y1,
            places,
        });
        match lines.get(i + 1) {
            Some(next) if reads_on(line, next) => {
                if !line.cut && !out.text.ends_with(['-', '\u{2010}']) {
                    out.text.push(' ');
                }
            }
            Some(_) => out.text.push('\n'),
            None => {}
        }
    }
    out
}

/// Characters → lines, in the order the page stores them.
fn raw_lines(glyphs: &[Glyph]) -> Vec<Raw> {
    let mut lines = Vec::new();
    let mut line = Raw::new();
    let mut space = false;
    let finish = |line: &mut Raw, lines: &mut Vec<Raw>| {
        let done = std::mem::replace(line, Raw::new());
        if !done.chars.is_empty() {
            lines.push(done);
        }
    };
    for g in glyphs {
        match g.ch {
            '\r' | '\n' => {
                finish(&mut line, &mut lines);
                space = false;
                continue;
            }
            // PDFium's sign for a hyphen that cuts a word; a soft hyphen.
            '\u{2}' | '\u{ad}' => {
                line.cut = true;
                continue;
            }
            c if c.is_whitespace() => {
                space = true;
                continue;
            }
            c if c.is_control() => continue,
            _ => {}
        }
        let size = g.size.max(1.0);
        let mid = (g.y0 + g.y1) / 2.0;
        if !line.chars.is_empty() {
            let last_x1 = line.x1();
            let band = (line.y1 - line.y0).max(size * 0.5);
            let off_line = mid < line.y0 - band * 0.1 || mid > line.y1 + band * 0.1;
            let went_back = g.x0 < last_x1 - size * 2.0;
            // Another column or table cell.
            let jumped = g.x0 - last_x1 > size * 2.5;
            if off_line || went_back || jumped {
                finish(&mut line, &mut lines);
            } else if space || g.x0 - last_x1 > size * 0.18 {
                line.chars.push((' ', last_x1, g.x0.max(last_x1)));
            }
        }
        space = false;
        line.cut = false;
        line.chars.push((g.ch, g.x0, g.x1));
        line.y0 = line.y0.min(g.y0);
        line.y1 = line.y1.max(g.y1);
        line.size = line.size.max(size);
        line.mono += usize::from(g.mono);
    }
    finish(&mut line, &mut lines);
    lines
}

/// Does `next` go on with the paragraph `line` is in?
fn reads_on(line: &Raw, next: &Raw) -> bool {
    if line.is_code() || next.is_code() {
        return false;
    }
    let size = line.size.max(1.0);
    let gap = next.y0 - line.y1;
    let below = (next.y0 + next.y1) / 2.0 > (line.y0 + line.y1) / 2.0 + size * 0.5;
    let same_size = (next.size - line.size).abs() < size * 0.12;
    let same_column = next.x0() < line.x1() && next.x1() > line.x0();
    if !below || gap > size * 0.6 || !same_size || !same_column {
        return false;
    }
    if line.cut {
        return true;
    }
    // A sentence that stops well short of the next line's end ends a paragraph.
    let last = line.chars.last().map_or(' ', |c| c.0);
    let short = line.x1() < next.x1() - size * 4.0;
    !(short && matches!(last, '.' | '!' | '?' | ':')) && !starts_item(next)
}

/// "• …", "– …", "3. …", "b) …".
fn starts_item(line: &Raw) -> bool {
    let mut chars = line.chars.iter().map(|c| c.0);
    match chars.next() {
        Some('•' | '▪' | '◦' | '‣' | '–' | '—') => return true,
        Some(c) if c.is_alphanumeric() => {}
        _ => return false,
    }
    let start: String = line.chars.iter().take(4).map(|c| c.0).collect();
    let Some((mark, rest)) = start.split_once(['.', ')']) else {
        return false;
    };
    let number = mark.chars().all(|c| c.is_ascii_digit());
    (number || mark.chars().count() == 1) && rest.starts_with(' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` set in 10-point type, 5 points a character, at (`x`, `y`).
    fn line(out: &mut Vec<Glyph>, text: &str, x: f32, y: f32, mono: bool) {
        for (i, ch) in text.chars().enumerate() {
            let x0 = x + i as f32 * 5.0;
            out.push(Glyph {
                ch,
                x0,
                y0: y,
                x1: x0 + 5.0,
                y1: y + 10.0,
                size: 10.0,
                bold: false,
                italic: false,
                mono,
                generated: false,
            });
        }
    }

    #[test]
    fn text_reads_on_across_lines() {
        let mut g = Vec::new();
        line(
            &mut g,
            "A line of words that is hyph\u{2}",
            50.0,
            100.0,
            false,
        );
        line(&mut g, "enated and goes on with well-", 50.0, 112.0, false);
        line(&mut g, "known words. The end.", 50.0, 124.0, false);
        line(
            &mut g,
            "Another paragraph, further down",
            50.0,
            150.0,
            false,
        );
        line(&mut g, "• an item", 50.0, 162.0, false);
        line(&mut g, "a = 1", 50.0, 174.0, true);
        line(&mut g, "b = 2", 50.0, 186.0, true);
        let words = page_words(&g);
        assert_eq!(
            words.text,
            "A line of words that is hyphenated and goes on with well-known words. The end.\n\
             Another paragraph, further down\n• an item\na = 1\nb = 2"
        );
        for l in &words.lines {
            assert!(words.text.is_char_boundary(l.range.start));
        }
        assert_eq!(words.lines.len(), 7);
    }

    #[test]
    fn columns_are_separate_lines() {
        let mut g = Vec::new();
        line(&mut g, "left", 50.0, 100.0, false);
        line(&mut g, "right", 300.0, 100.0, false);
        let words = page_words(&g);
        assert_eq!(words.text, "left\nright");
        assert_eq!((words.lines[1].x0, words.lines[1].x1), (300.0, 325.0));
    }

    #[test]
    fn points_and_ranges() {
        let mut g = Vec::new();
        line(&mut g, "one two", 50.0, 100.0, false);
        let l = &page_words(&g).lines[0];
        assert_eq!(l.offset_at(0.0), 0);
        assert_eq!(l.offset_at(71.0), 4);
        assert_eq!(l.offset_at(500.0), 7);
        assert_eq!(l.extent(&(4..7)), Some((70.0, 85.0)));
        assert_eq!(l.extent(&(7..9)), None);
    }
}
