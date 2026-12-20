//! Chapter layout: styled DOM → blocks (parley paragraphs, images, rules) → pages.

use hyphenation::Standard;

use crate::hyphenate::{self, Hyphenators, SOFT_HYPHEN_LEN};
use std::borrow::Cow;
use std::ops::Range;

use parley::{
    Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontWeight, IndentOptions,
    Layout, LayoutContext, LineHeight, StyleProperty, VerticalAlign, WhiteSpaceCollapse,
};

use crate::css::{PathEntry, Stylesheet, parse_stylesheet};
use crate::dom::{self, Element, Node};
use crate::style::{Cascade, ComputedStyle, Display, Len, TextAlign, Transform, VAlign};

/// Text color role, resolved to a theme color at render time (so changing the
/// theme never needs a re-layout).
pub type Brush = u8;
pub const BRUSH_TEXT: Brush = 0;
pub const BRUSH_LINK: Brush = 1;

/// Fallback fonts used after whatever the book or the reader asks for: the
/// bundled default first, so books look the same on every OS.
const FALLBACK_FAMILIES: &str = "Literata, serif";

const ORPHANS: usize = 2;
const WIDOWS: usize = 2;

/// The reader's typography settings.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadingStyle {
    /// `None` keeps the publisher's fonts.
    pub font_family: Option<String>,
    /// Body text size in logical px.
    pub font_size: f32,
    /// Line height as a multiple of the font size.
    pub line_height: f32,
    pub justify: bool,
    /// Left/right page margin in logical px.
    pub margin_x: f32,
    /// Top/bottom page margin in logical px.
    pub margin_y: f32,
    /// Break long words with hyphens (body text only).
    pub hyphenate: bool,
    /// The book's language (BCP 47), which picks the hyphenation patterns.
    pub language: String,
}

impl Default for ReadingStyle {
    fn default() -> Self {
        Self {
            font_family: Some(crate::fonts::DEFAULT_FAMILY.into()),
            font_size: 19.0,
            line_height: 1.5,
            justify: true,
            margin_x: 56.0,
            margin_y: 52.0,
            hyphenate: true,
            language: "en-us".into(),
        }
    }
}

/// Size of a page in logical px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
}

/// What the layout engine needs from the book container.
pub trait Resources {
    /// Resolve `href` relative to the document `base` (a container path).
    fn resolve(&self, base: &str, href: &str) -> String;
    /// Text of a stylesheet.
    fn stylesheet(&self, path: &str) -> Option<String>;
    /// Pixel size of an image.
    fn image_size(&self, path: &str) -> Option<(u32, u32)>;
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // almost every block is text; boxing it buys nothing
pub enum BlockKind {
    Text(Layout<Brush>),
    Image {
        path: String,
        width: f32,
        height: f32,
    },
    Rule {
        width: f32,
    },
}

#[derive(Debug)]
pub struct Block {
    pub kind: BlockKind,
    /// Left edge within the content box.
    pub x: f32,
    /// Collapsed vertical space above the block (dropped at the top of a page).
    pub space_before: f32,
    pub break_before: bool,
    pub break_after: bool,
    /// Headings: never the last thing on a page.
    pub keep_with_next: bool,
    /// Offset of the block's first character in the chapter text.
    pub text_start: usize,
    /// Byte offsets of the soft hyphens inserted into the layout text (which
    /// the chapter text doesn't have), sorted.
    pub soft_hyphens: Vec<usize>,
}

impl Block {
    /// The chapter text offset of a byte offset into this block's layout.
    pub fn chapter_offset(&self, layout_offset: usize) -> usize {
        let inserted = self.soft_hyphens.partition_point(|&p| p < layout_offset);
        (self.text_start + layout_offset).saturating_sub(inserted * SOFT_HYPHEN_LEN)
    }

    /// Whether the line whose text ends at `line_end` (a layout offset) was
    /// broken at an inserted soft hyphen, and so needs a visible hyphen.
    pub fn breaks_at_soft_hyphen(&self, line_end: usize) -> bool {
        line_end >= SOFT_HYPHEN_LEN
            && self
                .soft_hyphens
                .binary_search(&(line_end - SOFT_HYPHEN_LEN))
                .is_ok()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PageItem {
    /// Lines `lines` of text block `block`. Each line's baseline is at
    /// `dy + line.metrics().baseline` and starts at `x`, in content-box coordinates.
    Lines {
        block: usize,
        lines: Range<usize>,
        x: f32,
        dy: f32,
    },
    Image {
        block: usize,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
    Rule {
        x: f32,
        y: f32,
        width: f32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub items: Vec<PageItem>,
    /// Chapter text offset of the first character on the page.
    pub start: usize,
}

/// One laid-out chapter.
#[derive(Debug)]
pub struct Chapter {
    pub blocks: Vec<Block>,
    pub pages: Vec<Page>,
    /// The chapter's plain text: what text offsets (and so locators) index into.
    pub text: String,
    /// Element ids and their text offsets, for `#fragment` links.
    pub anchors: Vec<(String, usize)>,
    pub viewport: Viewport,
    /// Top-left of the content box on the page.
    pub origin: (f32, f32),
}

impl Chapter {
    /// The page showing text offset `offset`.
    pub fn page_for_offset(&self, offset: usize) -> usize {
        self.pages
            .partition_point(|p| p.start <= offset)
            .saturating_sub(1)
    }

    pub fn anchor(&self, id: &str) -> Option<usize> {
        self.anchors.iter().find(|(a, _)| a == id).map(|(_, o)| *o)
    }
}

/// Owns the font database and parley's scratch space. Create one per worker.
pub struct LayoutEngine {
    fcx: FontContext,
    lcx: LayoutContext<Brush>,
    hyphenators: Hyphenators,
}

impl Default for LayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutEngine {
    pub fn new() -> Self {
        let mut fcx = FontContext::new();
        crate::fonts::register(&mut fcx);
        Self {
            fcx,
            lcx: LayoutContext::new(),
            hyphenators: Hyphenators::default(),
        }
    }

    /// Lay out and paginate one chapter.
    pub fn layout_chapter(
        &mut self,
        html: &str,
        chapter_path: &str,
        resources: &dyn Resources,
        reading: &ReadingStyle,
        viewport: Viewport,
    ) -> Chapter {
        let root = dom::parse(html);
        let sheets = collect_stylesheets(&root, chapter_path, resources);
        let cascade = Cascade::new(sheets, reading.font_size);

        let content_w = (viewport.width - 2.0 * reading.margin_x).max(120.0);
        let content_h = (viewport.height - 2.0 * reading.margin_y).max(120.0);

        let root_style = ComputedStyle::root(reading.font_size, FALLBACK_FAMILIES);
        let hyphenator = if reading.hyphenate {
            self.hyphenators.get(&reading.language)
        } else {
            None
        };
        let mut builder = Builder {
            hyphenator,
            cascade: &cascade,
            reading,
            resources,
            chapter_path,
            fcx: &mut self.fcx,
            lcx: &mut self.lcx,
            content_w,
            content_h,
            blocks: Vec::new(),
            text: String::new(),
            anchors: Vec::new(),
            gap: 0.0,
            pending_break: false,
            para: None,
            left: 0.0,
            right: 0.0,
            block_styles: vec![root_style.clone()],
            lists: Vec::new(),
            heading: false,
        };
        let mut path = vec![PathEntry {
            element: &root,
            is_first_child: true,
        }];
        let html_style = cascade.compute(&path, &root_style);
        builder.walk_children(&root, &mut path, &html_style);
        builder.flush();

        let Builder {
            blocks,
            text,
            anchors,
            ..
        } = builder;
        let pages = paginate(&blocks, content_h);
        Chapter {
            blocks,
            pages,
            text,
            anchors,
            viewport,
            origin: (reading.margin_x, reading.margin_y),
        }
    }
}

fn collect_stylesheets(root: &Element, chapter_path: &str, res: &dyn Resources) -> Vec<Stylesheet> {
    let mut sheets = Vec::new();
    let Some(head) = root.find("head") else {
        return sheets;
    };
    for child in &head.children {
        let Node::Element(e) = child else { continue };
        match e.tag.as_str() {
            "link" => {
                let rel = e.attr("rel").unwrap_or("").to_ascii_lowercase();
                if rel.split_whitespace().any(|r| r == "stylesheet")
                    && let Some(href) = e.attr("href")
                    && let Some(css) = res.stylesheet(&res.resolve(chapter_path, href))
                {
                    sheets.push(parse_stylesheet(&css));
                }
            }
            "style" => {
                let css: String = e
                    .children
                    .iter()
                    .filter_map(|n| match n {
                        Node::Text(t) => Some(t.as_str()),
                        Node::Element(_) => None,
                    })
                    .collect();
                sheets.push(parse_stylesheet(&css));
            }
            _ => {}
        }
    }
    sheets
}

/// Style of one run of text inside a paragraph.
#[derive(Debug, Clone, PartialEq)]
struct Span {
    family: String,
    size: f32,
    weight: f32,
    italic: bool,
    link: bool,
    letter_spacing: f32,
    valign: VAlign,
}

struct Para {
    text: String,
    spans: Vec<(Range<usize>, Span)>,
    /// Style of the block that owns this paragraph.
    style: ComputedStyle,
    heading: bool,
    x: f32,
    width: f32,
    /// List marker, drawn hanging into the left margin.
    marker: Option<String>,
}

struct ListCtx {
    ordered: bool,
    counter: u32,
}

struct Builder<'a> {
    hyphenator: Option<&'a Standard>,
    cascade: &'a Cascade,
    reading: &'a ReadingStyle,
    resources: &'a dyn Resources,
    chapter_path: &'a str,
    fcx: &'a mut FontContext,
    lcx: &'a mut LayoutContext<Brush>,
    content_w: f32,
    content_h: f32,
    blocks: Vec<Block>,
    text: String,
    anchors: Vec<(String, usize)>,
    /// Collapsed vertical margin waiting to go above the next block.
    gap: f32,
    pending_break: bool,
    para: Option<Para>,
    left: f32,
    right: f32,
    block_styles: Vec<ComputedStyle>,
    lists: Vec<ListCtx>,
    heading: bool,
}

impl<'a> Builder<'a> {
    fn offset(&self) -> usize {
        self.text.len() + self.para.as_ref().map_or(0, |p| p.text.len())
    }

    fn walk_children(
        &mut self,
        element: &'a Element,
        path: &mut Vec<PathEntry<'a>>,
        style: &ComputedStyle,
    ) {
        let mut first = true;
        for child in &element.children {
            match child {
                Node::Text(t) => self.push_text(t, style),
                Node::Element(e) => {
                    path.push(PathEntry {
                        element: e,
                        is_first_child: first,
                    });
                    self.walk(e, path, style);
                    path.pop();
                    first = false;
                }
            }
        }
    }

    fn walk(&mut self, e: &'a Element, path: &mut Vec<PathEntry<'a>>, parent: &ComputedStyle) {
        let style = self.cascade.compute(path, parent);
        if style.display == Display::None {
            return;
        }
        if let Some(id) = e.id() {
            let at = self.offset();
            self.anchors.push((id.to_string(), at));
        }
        match e.tag.as_str() {
            "br" => {
                self.ensure_para();
                if let Some(p) = self.para.as_mut() {
                    p.text.push('\n');
                }
                return;
            }
            "img" | "image" => {
                let src = e.attr("src").or_else(|| e.attr("href"));
                if let Some(src) = src {
                    self.image(src, &style);
                }
                return;
            }
            "hr" => {
                self.flush();
                self.gap = self.gap.max(style.margin[0].resolve(self.content_w));
                let width = (self.content_w - self.left - self.right) * 0.3;
                let x = self.left + (self.content_w - self.left - self.right - width) / 2.0;
                self.push_block(BlockKind::Rule { width }, x, false);
                self.gap = self.gap.max(style.margin[2].resolve(self.content_w));
                return;
            }
            "td" | "th" => {
                self.walk_children(e, path, &style);
                self.push_text("\u{2003}", &style);
                return;
            }
            _ => {}
        }

        match style.display {
            Display::Inline | Display::None => self.walk_children(e, path, &style),
            Display::Block | Display::ListItem => {
                self.flush();
                let cw = self.content_w;
                if style.break_before {
                    self.pending_break = true;
                }
                self.gap = self.gap.max(style.margin[0].resolve(cw)) + style.padding[0].resolve(cw);
                let dl = style.margin[3].resolve(cw) + style.padding[3].resolve(cw);
                let dr = style.margin[1].resolve(cw) + style.padding[1].resolve(cw);
                self.left += dl;
                self.right += dr;
                let was_heading = self.heading;
                if matches!(e.tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                    self.heading = true;
                }
                let is_list = matches!(e.tag.as_str(), "ul" | "ol");
                if is_list {
                    let start = e.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                    self.lists.push(ListCtx {
                        ordered: e.tag == "ol",
                        counter: start,
                    });
                }
                self.block_styles.push(style.clone());
                if style.display == Display::ListItem {
                    let marker = match self.lists.last_mut() {
                        Some(l) if l.ordered => {
                            let m = format!("{}.", l.counter);
                            l.counter += 1;
                            m
                        }
                        _ => "\u{2022}".to_string(),
                    };
                    self.ensure_para();
                    if let Some(p) = self.para.as_mut() {
                        p.marker = Some(marker);
                    }
                }

                self.walk_children(e, path, &style);
                self.flush();

                self.block_styles.pop();
                if is_list {
                    self.lists.pop();
                }
                self.heading = was_heading;
                self.left -= dl;
                self.right -= dr;
                self.gap = self.gap.max(style.margin[2].resolve(cw)) + style.padding[2].resolve(cw);
                if style.break_after
                    && let Some(last) = self.blocks.last_mut()
                {
                    last.break_after = true;
                }
            }
        }
    }

    fn ensure_para(&mut self) {
        if self.para.is_none() {
            let style = self.block_styles.last().cloned().expect("root style");
            let width = (self.content_w - self.left - self.right).max(40.0);
            self.para = Some(Para {
                text: String::new(),
                spans: Vec::new(),
                style,
                heading: self.heading,
                x: self.left,
                width,
                marker: None,
            });
        }
    }

    fn push_text(&mut self, raw: &str, style: &ComputedStyle) {
        if raw.is_empty() {
            return;
        }
        if self.para.is_none() && !style.preserve_whitespace && raw.trim().is_empty() {
            return; // whitespace between blocks
        }
        self.ensure_para();
        let Some(para) = self.para.as_mut() else {
            return;
        };

        let mut out = String::with_capacity(raw.len());
        if style.preserve_whitespace {
            out.push_str(&raw.replace("\r\n", "\n").replace('\t', "    "));
        } else {
            let mut last_space =
                para.text.is_empty() || para.text.ends_with(' ') || para.text.ends_with('\n');
            for c in raw.chars() {
                if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}') {
                    if !last_space {
                        out.push(' ');
                        last_space = true;
                    }
                } else {
                    out.push(c);
                    last_space = false;
                }
            }
        }
        let small_caps = style.small_caps && style.transform == Transform::None;
        let out = match style.transform {
            Transform::Upper => out.to_uppercase(),
            Transform::Lower => out.to_lowercase(),
            Transform::Capitalize => capitalize(&out, para.text.chars().last()),
            Transform::None if small_caps => out.to_uppercase(),
            Transform::None => out,
        };
        if out.is_empty() {
            return;
        }
        let start = para.text.len();
        para.text.push_str(&out);
        let span = Span {
            family: style.font_family.clone(),
            size: if small_caps {
                style.font_size * 0.8
            } else {
                style.font_size
            },
            weight: style.font_weight,
            italic: style.italic,
            link: style.link,
            letter_spacing: style.letter_spacing,
            valign: style.valign,
        };
        para.spans.push((start..para.text.len(), span));
    }

    fn image(&mut self, src: &str, style: &ComputedStyle) {
        let path = self.resources.resolve(self.chapter_path, src);
        let Some((w, h)) = self.resources.image_size(&path) else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        self.flush();
        let avail_w = (self.content_w - self.left - self.right).max(40.0);
        let max_h = self.content_h;
        let natural_w = w as f32 * self.cascade.size_scale;
        let mut width = match (style.width, style.max_width) {
            (Len::Auto, _) => natural_w,
            (l, _) => l.resolve(avail_w),
        };
        if let Len::Px(_) | Len::Percent(_) = style.max_width {
            width = width.min(style.max_width.resolve(avail_w));
        }
        width = width.min(avail_w).max(1.0);
        let mut height = width * h as f32 / w as f32;
        if height > max_h {
            height = max_h;
            width = height * w as f32 / h as f32;
        }
        let x = self.left + (avail_w - width) / 2.0;
        self.push_block(
            BlockKind::Image {
                path,
                width,
                height,
            },
            x,
            false,
        );
        // The image occupies one character in the chapter text.
        self.text.push('\u{FFFC}');
        self.text.push('\n');
    }

    fn push_block(&mut self, kind: BlockKind, x: f32, keep_with_next: bool) {
        let block = Block {
            kind,
            x,
            space_before: self.gap,
            break_before: std::mem::take(&mut self.pending_break),
            break_after: false,
            keep_with_next,
            text_start: self.text.len(),
            soft_hyphens: Vec::new(),
        };
        self.gap = 0.0;
        self.blocks.push(block);
    }

    /// Finish the current paragraph (if any) into a text block.
    fn flush(&mut self) {
        let Some(mut para) = self.para.take() else {
            return;
        };
        // Trim trailing collapsible space.
        let trimmed = para.text.trim_end_matches([' ', '\n']).len();
        para.text.truncate(trimmed);
        if para.text.trim().is_empty() {
            return;
        }
        for (range, _) in &mut para.spans {
            range.end = range.end.min(trimmed);
            range.start = range.start.min(range.end);
        }

        // Soft hyphens go into the layout text only; spans move to match.
        let breaks = match self.hyphenator {
            Some(dict) if !para.heading && !para.style.preserve_whitespace => {
                hyphenate::break_points(dict, &para.text)
            }
            _ => Vec::new(),
        };
        let layout_para = hyphenate::insert(&para.text, &breaks);
        let moved = |o: usize| o + SOFT_HYPHEN_LEN * breaks.partition_point(|&p| p <= o);
        let spans: Vec<(Range<usize>, &Span)> = para
            .spans
            .iter()
            .map(|(r, s)| (moved(r.start)..moved(r.end), s))
            .collect();

        let mut text = String::new();
        let mut marker_w = 0.0;
        let mut shift = 0usize;
        if let Some(marker) = &para.marker {
            text.push_str(marker);
            text.push('\u{2002}');
            shift = text.len();
            marker_w = para.style.font_size * (0.55 * marker.chars().count() as f32 + 0.6);
        }
        text.push_str(&layout_para);
        let soft_hyphens: Vec<usize> = breaks
            .iter()
            .enumerate()
            .map(|(i, &p)| shift + p + i * SOFT_HYPHEN_LEN)
            .collect();

        let reading = self.reading;
        let resolve_family = |family: &str| -> String {
            match &reading.font_family {
                Some(user) if !family.to_ascii_lowercase().contains("monospace") => {
                    format!("\"{user}\", {FALLBACK_FAMILIES}")
                }
                _ => format!("{family}, {FALLBACK_FAMILIES}"),
            }
        };
        let base = &para.style;
        let line_height = if para.heading {
            1.25
        } else {
            reading.line_height
        };
        let base_family = resolve_family(&base.font_family);

        let mut builder = self.lcx.ranged_builder(self.fcx, &text, 1.0, true);
        builder.push_default(StyleProperty::FontFamily(FontFamily::Source(
            Cow::Borrowed(&base_family),
        )));
        builder.push_default(StyleProperty::FontSize(base.font_size));
        builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            line_height,
        )));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(base.font_weight)));
        builder.push_default(StyleProperty::Brush(BRUSH_TEXT));
        builder.push_default(StyleProperty::WhiteSpaceCollapse(
            WhiteSpaceCollapse::Preserve,
        ));
        if base.italic {
            builder.push_default(StyleProperty::FontStyle(FontStyle::Italic));
        }
        let families: Vec<(Range<usize>, String)> = spans
            .iter()
            .map(|(r, s)| (r.start + shift..r.end + shift, resolve_family(&s.family)))
            .collect();
        for ((range, span), (frange, family)) in spans.iter().zip(&families) {
            if range.is_empty() {
                continue;
            }
            let r = range.start + shift..range.end + shift;
            builder.push(
                StyleProperty::FontFamily(FontFamily::Source(Cow::Borrowed(family))),
                frange.clone(),
            );
            builder.push(StyleProperty::FontSize(span.size), r.clone());
            builder.push(
                StyleProperty::FontWeight(FontWeight::new(span.weight)),
                r.clone(),
            );
            builder.push(
                StyleProperty::FontStyle(if span.italic {
                    FontStyle::Italic
                } else {
                    FontStyle::Normal
                }),
                r.clone(),
            );
            if span.link {
                builder.push(StyleProperty::Brush(BRUSH_LINK), r.clone());
            }
            if span.letter_spacing != 0.0 {
                builder.push(StyleProperty::LetterSpacing(span.letter_spacing), r.clone());
            }
            match span.valign {
                VAlign::Super => {
                    builder.push(StyleProperty::VerticalAlign(VerticalAlign::SUPER), r)
                }
                VAlign::Sub => builder.push(StyleProperty::VerticalAlign(VerticalAlign::SUB), r),
                VAlign::Baseline => {}
            }
        }
        let mut layout: Layout<Brush> = builder.build(&text);

        let align = match (base.text_align, reading.justify) {
            (TextAlign::Center, _) => Alignment::Center,
            (TextAlign::End, _) => Alignment::End,
            // Never headings, and never code: its spaces mean something.
            (TextAlign::Start | TextAlign::Justify, true)
                if !para.heading && !para.style.preserve_whitespace =>
            {
                Alignment::Justify
            }
            _ => Alignment::Start,
        };
        let mut x = para.x;
        let width = para.width;
        if para.marker.is_some() {
            layout.set_text_indent(
                marker_w,
                IndentOptions {
                    each_line: false,
                    hanging: true,
                },
            );
            x -= marker_w;
        } else {
            let indent = base.text_indent.resolve(width);
            if indent != 0.0 {
                layout.set_text_indent(indent, IndentOptions::default());
            }
        }
        layout.set_alignment(align, AlignmentOptions::default());
        let line_width = if para.marker.is_some() {
            width + marker_w
        } else {
            width
        };
        layout.break_all_lines(Some(line_width));

        // The chapter text holds the paragraph text without the marker.
        let keep = para.heading;
        let block_text_start = self.text.len();
        self.push_block(BlockKind::Text(layout), x, keep);
        if let Some(b) = self.blocks.last_mut() {
            // Offsets inside the layout include the marker prefix; record it so
            // that `text_start + layout_offset - shift` maps into the chapter text.
            b.text_start = block_text_start.saturating_sub(shift);
            b.soft_hyphens = soft_hyphens;
        }
        self.text.push_str(&para.text);
        self.text.push('\n');
    }
}

fn capitalize(s: &str, prev: Option<char>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut at_word_start = prev.is_none_or(|c| !c.is_alphanumeric());
    for c in s.chars() {
        if at_word_start && c.is_alphabetic() {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        at_word_start = !c.is_alphanumeric() && c != '\'' && c != '\u{2019}';
    }
    out
}

struct LineBox {
    top: f32,
    bottom: f32,
    text_start: usize,
}

fn line_boxes(layout: &Layout<Brush>) -> Vec<LineBox> {
    layout
        .lines()
        .map(|l| LineBox {
            top: l.metrics().block_min_coord,
            bottom: l.metrics().block_max_coord,
            text_start: l.text_range().start,
        })
        .collect()
}

/// Height of the first `n` lines of a block (for keep-with-next decisions).
fn leading_height(block: &Block, n: usize) -> f32 {
    match &block.kind {
        BlockKind::Text(layout) => {
            let lines = line_boxes(layout);
            match (
                lines.first(),
                lines.get(n.min(lines.len()).saturating_sub(1)),
            ) {
                (Some(a), Some(b)) => b.bottom - a.top,
                _ => 0.0,
            }
        }
        BlockKind::Image { height, .. } => *height,
        BlockKind::Rule { .. } => 2.0,
    }
}

fn block_height(block: &Block) -> f32 {
    match &block.kind {
        BlockKind::Text(layout) => layout.height(),
        BlockKind::Image { height, .. } => *height,
        BlockKind::Rule { .. } => 2.0,
    }
}

/// Split blocks into pages of `height` px, with widow/orphan control and
/// headings kept with what follows.
pub fn paginate(blocks: &[Block], height: f32) -> Vec<Page> {
    let mut pages: Vec<Page> = Vec::new();
    let mut page = Page {
        items: Vec::new(),
        start: 0,
    };
    let mut y = 0.0f32;
    let mut force_break = false;

    let new_page = |pages: &mut Vec<Page>, page: &mut Page, y: &mut f32| {
        if !page.items.is_empty() {
            pages.push(std::mem::replace(
                page,
                Page {
                    items: Vec::new(),
                    start: 0,
                },
            ));
        }
        *y = 0.0;
    };

    for (bi, block) in blocks.iter().enumerate() {
        if (block.break_before || force_break) && !page.items.is_empty() {
            new_page(&mut pages, &mut page, &mut y);
        }
        force_break = block.break_after;
        let mut gap = if page.items.is_empty() {
            0.0
        } else {
            block.space_before
        };

        if block.keep_with_next && !page.items.is_empty() {
            let next = blocks
                .get(bi + 1)
                .map_or(0.0, |n| n.space_before + leading_height(n, 2));
            if y + gap + block_height(block) + next > height {
                new_page(&mut pages, &mut page, &mut y);
                gap = 0.0;
            }
        }

        match &block.kind {
            BlockKind::Text(layout) => {
                let lines = line_boxes(layout);
                let n = lines.len();
                let mut i = 0;
                let mut y_start = y + gap;
                while i < n {
                    let top = lines[i].top;
                    let mut k = i;
                    while k < n && y_start + (lines[k].bottom - top) <= height + 0.5 {
                        k += 1;
                    }
                    let mut fit = k - i;
                    if fit == 0 && page.items.is_empty() {
                        fit = 1; // a line taller than the page: place it anyway
                    }
                    if fit == 0 || (i == 0 && fit < ORPHANS.min(n) && !page.items.is_empty()) {
                        new_page(&mut pages, &mut page, &mut y);
                        y_start = 0.0;
                        continue;
                    }
                    let remaining = n - (i + fit);
                    if remaining > 0 && remaining < WIDOWS {
                        let min_here = if i == 0 { ORPHANS } else { 1 };
                        let give = WIDOWS - remaining;
                        if fit > give && fit - give >= min_here {
                            fit -= give;
                        }
                    }
                    let end = i + fit;
                    if page.items.is_empty() {
                        page.start = block.chapter_offset(lines[i].text_start);
                    }
                    page.items.push(PageItem::Lines {
                        block: bi,
                        lines: i..end,
                        x: block.x,
                        dy: y_start - top,
                    });
                    y = y_start + (lines[end - 1].bottom - top);
                    i = end;
                    if i < n {
                        new_page(&mut pages, &mut page, &mut y);
                        y_start = 0.0;
                    }
                }
            }
            BlockKind::Image {
                width, height: h, ..
            } => {
                if y + gap + h > height + 0.5 && !page.items.is_empty() {
                    new_page(&mut pages, &mut page, &mut y);
                    gap = 0.0;
                }
                if page.items.is_empty() {
                    page.start = block.text_start;
                }
                page.items.push(PageItem::Image {
                    block: bi,
                    x: block.x,
                    y: y + gap,
                    width: *width,
                    height: *h,
                });
                y += gap + h;
            }
            BlockKind::Rule { width } => {
                if y + gap + 2.0 > height && !page.items.is_empty() {
                    new_page(&mut pages, &mut page, &mut y);
                    gap = 0.0;
                }
                if page.items.is_empty() {
                    page.start = block.text_start;
                }
                page.items.push(PageItem::Rule {
                    x: block.x,
                    y: y + gap,
                    width: *width,
                });
                y += gap + 2.0;
            }
        }
    }
    if !page.items.is_empty() {
        pages.push(page);
    }
    if pages.is_empty() {
        pages.push(Page {
            items: Vec::new(),
            start: 0,
        });
    }
    pages
}
