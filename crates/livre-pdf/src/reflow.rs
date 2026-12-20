//! Turning a PDF's pages back into flowing text, so it can be read like an
//! EPUB: in the reader's font, size and theme, re-paginated for the window.
//!
//! From the characters on each page we rebuild lines, drop running headers
//! and page numbers, join lines into paragraphs (undoing end-of-line
//! hyphens), spot headings by type size, and split the result into chapters
//! along the outline. Every PDF page leaves an anchor (`pdf-p<n>`) where its
//! text starts, so positions map back to printed pages.
//!
//! Two-column pages are read column by column. Tables (rows of three or
//! more cells) and figures are kept as pictures of the original, placed
//! where they sat on the page. It's heuristic: prose reads well; the page
//! view is there for the rest.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::{Glyph, OutlineEntry};

/// One page's text, as the backend reads it, plus its pictures.
#[derive(Default)]
pub struct PageText {
    pub width: f32,
    pub height: f32,
    pub glyphs: Vec<Glyph>,
    pub figures: Vec<PageFigure>,
}

/// A picture cut from the page (figure or table), already saved as `src`.
#[derive(Clone, Debug)]
pub struct PageFigure {
    pub top: f32,
    pub width_pt: f32,
    /// Path relative to the chapter documents.
    pub src: String,
}

/// A box on the page, in points from the top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Region {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    pub fn overlaps(&self, o: &Region) -> bool {
        self.x0 < o.x1 && o.x0 < self.x1 && self.y0 < o.y1 && o.y0 < self.y1
    }

    pub fn union(&self, o: &Region) -> Region {
        Region {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }
}

/// A chapter of reflowed text: an XHTML document.
pub struct ReflowChapter {
    pub title: String,
    pub xhtml: String,
}

/// A contents entry pointing into the reflowed chapters.
pub struct ReflowToc {
    pub title: String,
    pub depth: usize,
    pub chapter: usize,
    pub page: usize,
}

pub struct Reflowed {
    pub chapters: Vec<ReflowChapter>,
    pub toc: Vec<ReflowToc>,
    /// The chapter each PDF page's anchor ended up in.
    pub page_chapter: Vec<usize>,
}

/// The anchor id for a PDF page's first text.
pub fn page_anchor(page: usize) -> String {
    format!("pdf-p{page}")
}

/// How much text a page has, to tell text PDFs from scans.
pub fn has_text(pages: &[PageText]) -> bool {
    let with_text = pages
        .iter()
        .filter(|p| p.glyphs.iter().filter(|g| g.ch.is_alphanumeric()).count() > 80)
        .count();
    with_text * 2 >= pages.len().max(1)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece {
    Text {
        text: String,
        bold: bool,
        italic: bool,
    },
    /// Where a PDF page's text begins.
    Anchor(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct Line {
    page: usize,
    pieces: Vec<Piece>,
    x0: f32,
    x1: f32,
    top: f32,
    bottom: f32,
    size: f32,
    chars: usize,
}

impl Line {
    fn new(page: usize) -> Self {
        Self {
            page,
            pieces: Vec::new(),
            x0: f32::MAX,
            x1: f32::MIN,
            top: f32::MAX,
            bottom: f32::MIN,
            size: 0.0,
            chars: 0,
        }
    }

    fn text(&self) -> String {
        let mut s = String::new();
        for p in &self.pieces {
            if let Piece::Text { text, .. } = p {
                s.push_str(text);
            }
        }
        s
    }

    fn ends_with_space(&self) -> bool {
        self.pieces.iter().rev().find_map(|p| match p {
            Piece::Text { text, .. } => text.chars().last().map(|c| c == ' '),
            Piece::Anchor(_) => None,
        }) != Some(false)
    }

    fn push_char(&mut self, ch: char, bold: bool, italic: bool) {
        if let Some(Piece::Text {
            text,
            bold: b,
            italic: i,
        }) = self.pieces.last_mut()
            && *b == bold
            && *i == italic
        {
            text.push(ch);
            return;
        }
        self.pieces.push(Piece::Text {
            text: ch.to_string(),
            bold,
            italic,
        });
    }

    fn trim_end(&mut self) {
        while let Some(Piece::Text { text, .. }) = self.pieces.last_mut() {
            let trimmed = text.trim_end().len();
            text.truncate(trimmed);
            if text.is_empty() {
                self.pieces.pop();
            } else {
                break;
            }
        }
    }
}

/// Characters → lines, in the order the page stores them.
pub(crate) fn page_lines(page: usize, text: &PageText) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut line = Line::new(page);
    let mut last_x1 = f32::MIN;
    let finish = |line: &mut Line, lines: &mut Vec<Line>| {
        line.trim_end();
        if line.chars > 0 {
            lines.push(std::mem::replace(line, Line::new(page)));
        } else {
            *line = Line::new(page);
        }
    };
    for g in &text.glyphs {
        match g.ch {
            '\r' | '\n' => {
                finish(&mut line, &mut lines);
                last_x1 = f32::MIN;
                continue;
            }
            c if c.is_control() && c != '\u{2}' => continue,
            _ => {}
        }
        let size = g.size.max(1.0);
        if g.ch.is_whitespace() {
            if line.chars > 0 && !line.ends_with_space() {
                line.push_char(' ', false, false);
            }
            continue;
        }
        let mid = (g.y0 + g.y1) / 2.0;
        if line.chars > 0 {
            let band = (line.bottom - line.top).max(size * 0.5);
            let off_line = mid < line.top - band * 0.35 || mid > line.bottom + band * 0.35;
            let went_back = g.x0 < last_x1 - size * 2.0;
            // A wide jump on the same line: another column or table cell.
            let jumped = g.x0 - last_x1 > size * 2.5;
            if off_line
                || jumped
                || (went_back && (mid - (line.top + line.bottom) / 2.0).abs() > size * 0.3)
            {
                finish(&mut line, &mut lines);
            } else if g.x0 - last_x1 > size * 0.18 && !line.ends_with_space() {
                line.push_char(' ', false, false);
            }
        }
        // PDFium reports a line-end hyphen it recognised as U+0002.
        let ch = if g.ch == '\u{2}' { '-' } else { g.ch };
        line.push_char(ch, g.bold, g.italic);
        line.chars += 1;
        line.x0 = line.x0.min(g.x0);
        line.x1 = line.x1.max(g.x1);
        line.top = line.top.min(g.y0);
        line.bottom = line.bottom.max(g.y1);
        line.size = line.size.max(size);
        last_x1 = g.x1;
    }
    finish(&mut line, &mut lines);
    lines
}

/// A page's lines in reading order, and its tables. Lines sharing a
/// baseline form rows; runs of rows with three or more cells are tables
/// (returned as regions, their lines removed). Pages where many rows have
/// two cells are two-column: read the left column, then the right.
pub(crate) fn arrange(lines: Vec<Line>) -> (Vec<Line>, Vec<Region>) {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let tol = l.size.max(1.0) * 0.35;
        match rows
            .iter_mut()
            .find(|r| (lines[r[0]].bottom - l.bottom).abs() < tol)
        {
            Some(r) => r.push(i),
            None => rows.push(vec![i]),
        }
    }
    let bbox = |idx: &[usize]| {
        idx.iter().fold(None::<Region>, |acc, &i| {
            let l = &lines[i];
            let r = Region {
                x0: l.x0,
                y0: l.top,
                x1: l.x1,
                y1: l.bottom,
            };
            Some(acc.map_or(r, |a| a.union(&r)))
        })
    };
    // Tables: neighbouring rows of 3+ cells.
    let mut table_rows: Vec<&Vec<usize>> = rows.iter().filter(|r| r.len() >= 3).collect();
    table_rows.sort_by(|a, b| lines[a[0]].top.total_cmp(&lines[b[0]].top));
    let mut tables: Vec<Region> = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    let mut run_rows = 0;
    let mut last_bottom = f32::MIN;
    for r in table_rows {
        let top = lines[r[0]].top;
        let size = lines[r[0]].size.max(1.0);
        if !run.is_empty() && top - last_bottom > size * 2.5 {
            if run_rows >= 2
                && let Some(b) = bbox(&run)
            {
                tables.push(b);
            }
            run.clear();
            run_rows = 0;
        }
        run.extend(r);
        run_rows += 1;
        last_bottom = r.iter().map(|&i| lines[i].bottom).fold(f32::MIN, f32::max);
    }
    if run_rows >= 2
        && let Some(b) = bbox(&run)
    {
        tables.push(b);
    }
    let in_table = |l: &Line| {
        let (x, y) = ((l.x0 + l.x1) / 2.0, (l.top + l.bottom) / 2.0);
        tables.iter().any(|t| t.contains(x, y))
    };
    // Two columns?
    let pairs: Vec<(f32, f32)> = rows
        .iter()
        .filter(|r| r.len() == 2 && !r.iter().any(|&i| in_table(&lines[i])))
        .map(|r| {
            let (a, b) = (&lines[r[0]], &lines[r[1]]);
            let (left, right) = if a.x0 < b.x0 { (a, b) } else { (b, a) };
            (left.x1, right.x0)
        })
        .filter(|(l, r)| r > l)
        .collect();
    let text_rows = rows
        .iter()
        .filter(|r| !r.iter().any(|&i| in_table(&lines[i])))
        .count();
    let mut kept: Vec<Line> = lines.iter().filter(|l| !in_table(l)).cloned().collect();
    if pairs.len() >= 4 && pairs.len() * 10 >= text_rows * 3 {
        let mut mids: Vec<f32> = pairs.iter().map(|(l, r)| (l + r) / 2.0).collect();
        mids.sort_by(f32::total_cmp);
        let gutter = mids[mids.len() / 2];
        let by_top = |v: &mut Vec<Line>| v.sort_by(|a, b| a.top.total_cmp(&b.top));
        let (mut left, mut right, mut full) = (Vec::new(), Vec::new(), Vec::new());
        for l in kept {
            if l.x1 <= gutter + 1.0 {
                left.push(l);
            } else if l.x0 >= gutter - 1.0 {
                right.push(l);
            } else {
                full.push(l);
            }
        }
        by_top(&mut left);
        by_top(&mut right);
        by_top(&mut full);
        let first_col = left
            .first()
            .map_or(f32::MAX, |l| l.top)
            .min(right.first().map_or(f32::MAX, |l| l.top));
        let (above, below): (Vec<Line>, Vec<Line>) =
            full.into_iter().partition(|l| l.top < first_col);
        kept = above
            .into_iter()
            .chain(left)
            .chain(right)
            .chain(below)
            .collect();
    }
    (kept, tables)
}

/// "Page 12", "12", "xiv", "— 3 —": nothing a reader needs.
fn is_page_number(text: &str) -> bool {
    let t: String = text
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '–' | '—' | '|' | '.'))
        .collect::<String>()
        .to_lowercase();
    let t = t.strip_prefix("page").unwrap_or(&t);
    !t.is_empty()
        && t.len() <= 8
        && (t.chars().all(|c| c.is_ascii_digit()) || t.chars().all(|c| "ivxlcdm".contains(c)))
}

/// Header/footer text with its numbers blanked, to spot repeats.
fn running_key(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_digit() {
                '#'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Drop page numbers and running headers/footers: lines near the top or
/// bottom edge that are numbers or repeat across pages.
fn drop_running_lines(pages: &mut [Vec<Line>], sizes: &[(f32, f32)]) {
    let band = |line: &Line, h: f32| line.top < h * 0.09 || line.bottom > h * 0.91;
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (lines, &(_, h)) in pages.iter().zip(sizes) {
        for line in lines.iter().filter(|l| band(l, h)) {
            *counts.entry(running_key(&line.text())).or_default() += 1;
        }
    }
    let repeats = (pages.len() / 8).max(3);
    for (lines, &(_, h)) in pages.iter_mut().zip(sizes) {
        lines.retain(|line| {
            if !band(line, h) {
                return true;
            }
            let text = line.text();
            !(is_page_number(&text)
                || counts.get(&running_key(&text)).copied().unwrap_or(0) >= repeats)
        });
    }
}

/// The value most common by weight, rounded to `step`.
fn mode(values: impl Iterator<Item = (f32, usize)>, step: f32) -> Option<f32> {
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for (v, w) in values {
        *counts.entry((v / step).round() as i64).or_default() += w;
    }
    counts
        .into_iter()
        .max_by_key(|&(k, n)| (n, -k))
        .map(|(k, _)| k as f32 * step)
}

#[derive(Debug)]
enum Block {
    Heading {
        level: u8,
        pieces: Vec<Piece>,
        page: usize,
    },
    Para {
        pieces: Vec<Piece>,
        page: usize,
    },
    /// A page with no text: keeps its anchor.
    Marker {
        page: usize,
    },
    /// A picture cut from the page; width in ems of body text.
    Figure {
        page: usize,
        src: String,
        width_em: f32,
    },
}

impl Block {
    fn page(&self) -> usize {
        match self {
            Block::Heading { page, .. }
            | Block::Para { page, .. }
            | Block::Marker { page }
            | Block::Figure { page, .. } => *page,
        }
    }
}

/// Per-page measurements of the body text column.
struct Column {
    left: f32,
    right: f32,
    /// Usual distance from one line's top to the next.
    pitch: f32,
}

fn column(lines: &[Line], body: f32) -> Option<Column> {
    let body_lines: Vec<&Line> = lines
        .iter()
        .filter(|l| (l.size - body).abs() <= body * 0.12)
        .collect();
    if body_lines.is_empty() {
        return None;
    }
    let left = mode(body_lines.iter().map(|l| (l.x0, l.chars)), 2.0)?;
    let mut rights: Vec<f32> = body_lines.iter().map(|l| l.x1).collect();
    rights.sort_by(f32::total_cmp);
    let right = rights[rights.len() * 9 / 10];
    let pitch = mode(
        body_lines
            .windows(2)
            .map(|w| (w[1].top - w[0].top, 1))
            .filter(|&(d, _)| d > 0.0 && d < body * 3.0),
        0.5,
    )
    .unwrap_or(body * 1.25);
    Some(Column { left, right, pitch })
}

/// Rebuild a book's text from its pages.
pub fn reflow(pages: &[PageText], outline: &[OutlineEntry], title: &str) -> Reflowed {
    let sizes: Vec<(f32, f32)> = pages.iter().map(|p| (p.width, p.height)).collect();
    let mut lines: Vec<Vec<Line>> = pages
        .iter()
        .enumerate()
        .map(|(i, p)| arrange(page_lines(i, p)).0)
        .collect();
    drop_running_lines(&mut lines, &sizes);

    let body = mode(lines.iter().flatten().map(|l| (l.size, l.chars)), 0.5).unwrap_or(10.0);
    // Heading sizes, biggest first → h1, h2, h3.
    let mut heading_sizes: Vec<i64> = lines
        .iter()
        .flatten()
        .filter(|l| l.size >= body * 1.15 && l.chars <= 160)
        .map(|l| l.size.round() as i64)
        .collect();
    heading_sizes.sort_unstable_by(|a, b| b.cmp(a));
    heading_sizes.dedup();
    let level_of = |size: f32| -> u8 {
        let s = size.round() as i64;
        let rank = heading_sizes.iter().position(|&h| h == s).unwrap_or(2);
        (rank + 1).min(3) as u8
    };

    let spaced = spaced_paragraphs(&lines, body);
    let mut blocks: Vec<Block> = Vec::new();
    // The paragraph being built, and its last line.
    let mut open: Option<(Vec<Piece>, usize, Line, bool)> = None; // pieces, page, last, heading
    let flush = |open: &mut Option<(Vec<Piece>, usize, Line, bool)>, blocks: &mut Vec<Block>| {
        if let Some((pieces, page, last, heading)) = open.take() {
            blocks.push(if heading {
                Block::Heading {
                    level: level_of(last.size),
                    pieces,
                    page,
                }
            } else {
                Block::Para { pieces, page }
            });
        }
    };

    for (page, page_lines) in lines.into_iter().enumerate() {
        let col = column(&page_lines, body);
        let mut figures = pages[page].figures.iter().peekable();
        let mut anchor_pending = true;
        let mut place_figures =
            |until: f32, open: &mut Option<_>, blocks: &mut Vec<Block>, anchor: &mut bool| {
                while let Some(f) = figures.next_if(|f| f.top < until) {
                    flush(open, blocks);
                    if std::mem::take(anchor) {
                        blocks.push(Block::Marker { page });
                    }
                    blocks.push(Block::Figure {
                        page,
                        src: f.src.clone(),
                        width_em: f.width_pt / body,
                    });
                }
            };
        if page_lines.is_empty() {
            place_figures(f32::MAX, &mut open, &mut blocks, &mut anchor_pending);
            if anchor_pending {
                flush(&mut open, &mut blocks);
                blocks.push(Block::Marker { page });
            }
            continue;
        }
        for line in page_lines {
            place_figures(line.top, &mut open, &mut blocks, &mut anchor_pending);
            let heading = line.size >= body * 1.15 && line.chars <= 160;
            let starts_new = match &open {
                None => true,
                Some((_, _, last, last_heading)) => breaks(
                    last,
                    *last_heading,
                    &line,
                    heading,
                    col.as_ref(),
                    body,
                    spaced,
                ),
            };
            if starts_new {
                flush(&mut open, &mut blocks);
                let mut pieces = Vec::new();
                if anchor_pending {
                    pieces.push(Piece::Anchor(page));
                    anchor_pending = false;
                }
                pieces.extend(line.pieces.iter().cloned());
                open = Some((pieces, page, line, heading));
            } else if let Some((pieces, _, last, _)) = open.as_mut() {
                join_into(pieces, &line, anchor_pending.then_some(page));
                anchor_pending = false;
                *last = line;
            }
        }
        place_figures(f32::MAX, &mut open, &mut blocks, &mut anchor_pending);
    }
    flush(&mut open, &mut blocks);

    split_chapters(blocks, outline, pages.len(), title)
}

/// Does `next` start a new block after `last`?
fn breaks(
    last: &Line,
    last_heading: bool,
    next: &Line,
    heading: bool,
    col: Option<&Column>,
    body: f32,
    spaced: bool,
) -> bool {
    if heading != last_heading {
        return true;
    }
    if heading {
        // Multi-line headings: same size, close together.
        return (next.size - last.size).abs() > 0.5 || next.top - last.bottom > last.size * 1.2;
    }
    let size = body.max(1.0);
    let Some(col) = col else {
        return next.page != last.page;
    };
    let indented = next.x0 > col.left + size * 0.8 && next.x0 < col.left + size * 6.0;
    // A line ends early when its paragraph ends, or when the next word
    // didn't fit (ragged-right text): only the first means a break.
    let last_short = next_word_fits(last, next, col.right);
    let ends_sentence = last
        .text()
        .trim_end()
        .ends_with(['.', '!', '?', ':', '"', '\u{201D}']);
    // Up and to the right: the next column, like a page turn.
    let next_column = next.top < last.top - size && next.x0 > last.x1 - size;
    if next.page != last.page || next_column {
        // No spacing to go by across a page or column turn.
        return indented || (last_short && (!spaced || ends_sentence));
    }
    let pitch = next.top - last.top;
    let gap = pitch > col.pitch * 1.45 || pitch < -size;
    // Books that space their paragraphs say so with the space; a short line
    // there is just ragged-right text.
    gap || indented || (last_short && !spaced)
}

/// Does the book separate paragraphs with vertical space? Then a short
/// line alone doesn't end one.
fn spaced_paragraphs(pages: &[Vec<Line>], body: f32) -> bool {
    let (mut pairs, mut gaps) = (0usize, 0usize);
    for lines in pages {
        let Some(col) = column(lines, body) else {
            continue;
        };
        for w in lines.windows(2) {
            let is_body = |l: &Line| (l.size - body).abs() <= body * 0.12;
            if !(is_body(&w[0]) && is_body(&w[1])) {
                continue;
            }
            let pitch = w[1].top - w[0].top;
            if pitch <= 0.0 {
                continue;
            }
            pairs += 1;
            if pitch > col.pitch * 1.45 && pitch < col.pitch * 3.0 {
                gaps += 1;
            }
        }
    }
    pairs > 0 && gaps * 25 >= pairs
}

/// Would `next`'s first word have fit at the end of `last`?
fn next_word_fits(last: &Line, next: &Line, right: f32) -> bool {
    let text = next.text();
    let word = text.split(' ').next().unwrap_or("").chars().count().max(1);
    let per_char = (next.x1 - next.x0) / next.chars.max(1) as f32;
    // The word plus a space, with a little slack for kerning.
    let need = (word as f32 + 1.0) * per_char * 0.9;
    right - last.x1 > need
}

/// Append `line` to a paragraph: a space between, or nothing when a word
/// was hyphenated across the line end.
fn join_into(pieces: &mut Vec<Piece>, line: &Line, anchor: Option<usize>) {
    let first = line.text().chars().next();
    if let Some(Piece::Text { text, .. }) = pieces
        .iter_mut()
        .rev()
        .find(|p| matches!(p, Piece::Text { .. }))
    {
        let mut chars = text.chars().rev();
        let (last, before) = (chars.next(), chars.next());
        if matches!(last, Some('-' | '\u{AD}'))
            && before.is_some_and(char::is_alphabetic)
            && first.is_some_and(char::is_lowercase)
        {
            text.pop();
        } else if !text.ends_with(' ') {
            text.push(' ');
        }
    }
    if let Some(page) = anchor {
        pieces.push(Piece::Anchor(page));
    }
    pieces.extend(line.pieces.iter().cloned());
}

/// Where chapters start: the outline's chapter-level entries, else top-level
/// headings, else every 20 pages.
fn split_chapters(
    blocks: Vec<Block>,
    outline: &[OutlineEntry],
    page_count: usize,
    title: &str,
) -> Reflowed {
    let level = chapter_level(outline);
    let mut starts: Vec<(usize, String)> = outline
        .iter()
        .filter(|e| Some(e.depth) == level)
        .filter_map(|e| Some((e.page?, e.title.clone())))
        .collect();
    starts.sort_by_key(|(p, _)| *p);
    starts.dedup_by_key(|(p, _)| *p);

    // Block index where each chapter begins.
    let mut cuts: Vec<(usize, Option<String>)> = Vec::new();
    if starts.len() >= 2 {
        for (page, name) in &starts {
            if let Some(i) = blocks.iter().position(|b| b.page() >= *page)
                && cuts.last().is_none_or(|(c, _)| *c < i)
            {
                cuts.push((i, Some(name.clone())));
            }
        }
    } else {
        for (i, b) in blocks.iter().enumerate() {
            if matches!(b, Block::Heading { level: 1, .. }) {
                cuts.push((i, None));
            }
        }
        if cuts.len() < 2 {
            cuts.clear();
            let mut next_page = 0;
            for (i, b) in blocks.iter().enumerate() {
                if b.page() >= next_page {
                    cuts.push((i, None));
                    next_page = b.page() + 20;
                }
            }
        }
    }
    if cuts.first().is_none_or(|(c, _)| *c > 0) {
        cuts.insert(0, (0, None));
    }

    let mut chapters = Vec::new();
    let mut page_chapter = vec![0; page_count];
    for (k, (start, name)) in cuts.iter().enumerate() {
        let end = cuts.get(k + 1).map_or(blocks.len(), |c| c.0);
        let part = &blocks[*start..end];
        let first_heading = part.iter().find_map(|b| match b {
            Block::Heading { pieces, .. } => Some(plain(pieces)),
            _ => None,
        });
        let first_page = part.first().map_or(0, Block::page);
        let chapter_title = name.clone().or(first_heading).unwrap_or_else(|| {
            if k == 0 && cuts.len() == 1 {
                title.to_string()
            } else {
                format!("Page {}", first_page + 1)
            }
        });
        let mut body = String::new();
        for b in part {
            for page in anchors(b) {
                if let Some(slot) = page_chapter.get_mut(page) {
                    *slot = chapters.len();
                }
            }
            write_block(&mut body, b);
        }
        chapters.push(ReflowChapter {
            xhtml: document(&chapter_title, &body),
            title: chapter_title,
        });
    }
    // Pages before any text (rare) point at the first chapter; pages whose
    // anchor wasn't seen follow the page before.
    for p in 1..page_count {
        if !chapters.is_empty() && page_chapter[p] < page_chapter[p - 1] {
            page_chapter[p] = page_chapter[p - 1];
        }
    }

    let toc = if outline.iter().any(|e| e.page.is_some()) {
        outline
            .iter()
            .filter_map(|e| {
                let page = e.page?.min(page_count.saturating_sub(1));
                Some(ReflowToc {
                    title: e.title.clone(),
                    depth: e.depth,
                    chapter: page_chapter.get(page).copied().unwrap_or(0),
                    page,
                })
            })
            .collect()
    } else {
        chapters
            .iter()
            .enumerate()
            .map(|(i, c)| ReflowToc {
                title: c.title.clone(),
                depth: 0,
                chapter: i,
                page: page_chapter.iter().position(|&ch| ch == i).unwrap_or(0),
            })
            .collect()
    };
    Reflowed {
        chapters,
        toc,
        page_chapter,
    }
}

fn anchors(b: &Block) -> Vec<usize> {
    match b {
        Block::Marker { page } => vec![*page],
        Block::Figure { .. } => Vec::new(),
        Block::Heading { pieces, .. } | Block::Para { pieces, .. } => pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Anchor(page) => Some(*page),
                _ => None,
            })
            .collect(),
    }
}

/// The outline depth that holds the chapters: the shallowest with at least
/// two entries.
fn chapter_level(outline: &[OutlineEntry]) -> Option<usize> {
    let deepest = outline.iter().map(|e| e.depth).max()?;
    (0..=deepest).find(|&d| {
        outline
            .iter()
            .filter(|e| e.depth == d && e.page.is_some())
            .count()
            >= 2
    })
}

fn plain(pieces: &[Piece]) -> String {
    let mut s = String::new();
    for p in pieces {
        if let Piece::Text { text, .. } = p {
            s.push_str(text);
        }
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

fn write_pieces(out: &mut String, pieces: &[Piece]) {
    for p in pieces {
        match p {
            Piece::Anchor(page) => {
                let _ = write!(out, "<span id=\"{}\"></span>", page_anchor(*page));
            }
            Piece::Text { text, bold, italic } => {
                if *bold {
                    out.push_str("<b>");
                }
                if *italic {
                    out.push_str("<i>");
                }
                escape(out, text);
                if *italic {
                    out.push_str("</i>");
                }
                if *bold {
                    out.push_str("</b>");
                }
            }
        }
    }
}

fn write_block(out: &mut String, b: &Block) {
    match b {
        Block::Heading { level, pieces, .. } => {
            let _ = write!(out, "<h{level}>");
            write_pieces(out, pieces);
            let _ = writeln!(out, "</h{level}>");
        }
        Block::Para { pieces, .. } => {
            out.push_str("<p>");
            write_pieces(out, pieces);
            out.push_str("</p>\n");
        }
        Block::Marker { page } => {
            let _ = writeln!(out, "<div id=\"{}\"></div>", page_anchor(*page));
        }
        Block::Figure { src, width_em, .. } => {
            out.push_str("<div class=\"pdf-figure\" style=\"margin: 0.9em 0\"><img src=\"");
            escape(out, src);
            let _ = writeln!(
                out,
                "\" alt=\"\" style=\"width: {:.2}em\"/></div>",
                width_em.max(1.0)
            );
        }
    }
}

fn document(title: &str, body: &str) -> String {
    let mut t = String::new();
    escape(&mut t, title);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>{t}</title></head>\n<body>\n{body}</body></html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lay out `lines` of (text, size, x, bold) top to bottom, like a page.
    fn page(lines: &[(&str, f32, f32)]) -> PageText {
        let mut glyphs = Vec::new();
        let mut y = 72.0;
        for &(text, size, x0) in lines {
            if text.is_empty() {
                y += size * 1.2;
                continue;
            }
            let mut x = x0;
            for ch in text.chars() {
                let w = size * 0.5;
                if ch != ' ' {
                    glyphs.push(Glyph {
                        ch,
                        x0: x,
                        y0: y,
                        x1: x + w,
                        y1: y + size,
                        size,
                        bold: false,
                        italic: false,
                        generated: false,
                    });
                }
                x += w;
            }
            y += size * 1.2;
        }
        PageText {
            width: 612.0,
            height: 792.0,
            glyphs,
            figures: Vec::new(),
        }
    }

    const FULL: &str = "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm";

    #[test]
    fn rebuilds_headings_paragraphs_and_hyphenation() {
        let p0 = page(&[
            ("Chapter One", 20.0, 72.0),
            ("", 10.0, 72.0),
            (FULL, 10.0, 72.0),
            (
                "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll won-",
                10.0,
                72.0,
            ),
            ("derful end.", 10.0, 72.0),
            (
                "    Second paragraph starts here and runs right across the edge",
                10.0,
                72.0,
            ),
            (FULL, 10.0, 72.0),
            ("1", 10.0, 300.0),
        ]);
        // The page number sits low on the page.
        let mut p0 = p0;
        for g in p0.glyphs.iter_mut().filter(|g| g.ch == '1') {
            g.y0 = 750.0;
            g.y1 = 760.0;
        }
        let p1 = page(&[(FULL, 10.0, 72.0), ("last line.", 10.0, 72.0)]);
        let out = reflow(&[p0, p1], &[], "Book");
        assert_eq!(out.chapters.len(), 1);
        let x = &out.chapters[0].xhtml;
        assert!(
            x.contains("<h1><span id=\"pdf-p0\"></span>Chapter One</h1>"),
            "{x}"
        );
        assert!(x.contains("wonderful end.</p>"), "{x}");
        // The paragraph runs on to page 2, with the page's anchor inside.
        assert!(x.contains("mmmm <span id=\"pdf-p1\"></span>aaaa"), "{x}");
        assert!(!x.contains(">1<"), "page number dropped: {x}");
        assert_eq!(out.page_chapter, [0, 0]);
    }

    #[test]
    fn splits_chapters_along_the_outline() {
        let pages: Vec<PageText> = (0..4)
            .map(|_| page(&[(FULL, 10.0, 72.0), ("end.", 10.0, 72.0)]))
            .collect();
        let outline = [
            OutlineEntry {
                title: "One".into(),
                depth: 0,
                page: Some(0),
            },
            OutlineEntry {
                title: "Two".into(),
                depth: 0,
                page: Some(2),
            },
            OutlineEntry {
                title: "Figure".into(),
                depth: 1,
                page: Some(3),
            },
        ];
        let out = reflow(&pages, &outline, "Book");
        assert_eq!(
            out.chapters
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            ["One", "Two"]
        );
        assert_eq!(out.page_chapter, [0, 0, 1, 1]);
        assert_eq!(out.toc.len(), 3);
        assert_eq!((out.toc[2].chapter, out.toc[2].page), (1, 3));
        assert!(out.chapters[1].xhtml.contains("pdf-p3"));
    }

    #[test]
    fn ragged_right_lines_stay_one_paragraph() {
        let p = page(&[
            (FULL, 10.0, 72.0),
            // Ends early only because the next word is long.
            (
                "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk",
                10.0,
                72.0,
            ),
            (
                "extraordinarily long words follow here and then it ends.",
                10.0,
                72.0,
            ),
            ("New one.", 10.0, 72.0),
            (FULL, 10.0, 72.0),
        ]);
        let out = reflow(&[p], &[], "Book");
        let x = &out.chapters[0].xhtml;
        assert!(x.contains("kkkk extraordinarily"), "{x}");
        assert!(x.contains("it ends.</p>"), "{x}");
        // "New one." ends with room to spare: a paragraph of its own.
        assert_eq!(x.matches("<p>").count(), 3, "{x}");
    }

    fn run(glyphs: &mut Vec<Glyph>, text: &str, x: f32, y: f32) {
        let mut x = x;
        for ch in text.chars() {
            if ch != ' ' {
                glyphs.push(Glyph {
                    ch,
                    x0: x,
                    y0: y,
                    x1: x + 5.0,
                    y1: y + 10.0,
                    size: 10.0,
                    bold: false,
                    italic: false,
                    generated: false,
                });
            }
            x += 5.0;
        }
    }

    #[test]
    fn reads_two_columns_left_then_right() {
        // The PDF stores the columns interleaved, row by row.
        let mut glyphs = Vec::new();
        for i in 0..6 {
            let y = 100.0 + i as f32 * 12.0;
            run(&mut glyphs, &format!("left{i} words go here"), 72.0, y);
            run(&mut glyphs, &format!("right{i} words go here"), 320.0, y);
        }
        let text = PageText {
            width: 612.0,
            height: 792.0,
            glyphs,
            figures: Vec::new(),
        };
        let (lines, tables) = arrange(page_lines(0, &text));
        assert!(tables.is_empty());
        let order: Vec<String> = lines.iter().map(|l| l.text()).collect();
        assert!(
            order[5].starts_with("left5") && order[6].starts_with("right0"),
            "{order:?}"
        );
    }

    #[test]
    fn tables_are_cut_out_whole() {
        let mut glyphs = Vec::new();
        run(&mut glyphs, "Some text above the table.", 72.0, 80.0);
        for i in 0..3 {
            let y = 110.0 + i as f32 * 12.0;
            run(&mut glyphs, &format!("Item {i}"), 72.0, y);
            run(&mut glyphs, "12.5", 220.0, y);
            run(&mut glyphs, "yes", 360.0, y);
        }
        let text = PageText {
            width: 612.0,
            height: 792.0,
            glyphs,
            figures: Vec::new(),
        };
        let (lines, tables) = arrange(page_lines(0, &text));
        assert_eq!(tables.len(), 1);
        let t = tables[0];
        assert!(
            t.x0 <= 72.0 && t.x1 >= 375.0 && t.y0 <= 110.0 && t.y1 >= 144.0,
            "{t:?}"
        );
        assert_eq!(lines.len(), 1, "only the text line is left");
    }

    #[test]
    fn figures_sit_where_they_were() {
        let mut p = page(&[(FULL, 10.0, 72.0), ("end.", 10.0, 72.0), ("", 10.0, 72.0)]);
        let mut after = Vec::new();
        run(&mut after, "After the figure.", 72.0, 400.0);
        p.glyphs.extend(after);
        p.figures.push(PageFigure {
            top: 200.0,
            width_pt: 300.0,
            src: "images/p0-0.png".into(),
        });
        let out = reflow(&[p], &[], "Book");
        let x = &out.chapters[0].xhtml;
        let (end, fig, after) = (
            x.find("end.</p>").unwrap(),
            x.find("images/p0-0.png").unwrap(),
            x.find("After the figure.").unwrap(),
        );
        assert!(end < fig && fig < after, "{x}");
        assert!(x.contains("width: 30.00em"), "300 pt at 10 pt body: {x}");
    }

    #[test]
    fn spots_page_numbers() {
        assert!(is_page_number("12"));
        assert!(is_page_number("— xiv —"));
        assert!(is_page_number("Page 3"));
        assert!(!is_page_number("Chapter 3"));
    }
}
