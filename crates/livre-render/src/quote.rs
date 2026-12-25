//! Quote images: a passage set on a coloured card, at the sizes stories,
//! statuses and posts use, for sharing.
//!
//! Everything is laid out in the image's own pixels (1080 wide) and then drawn
//! at any scale, so a small preview breaks its lines exactly like the export.

use std::borrow::Cow;

use livre_layout::{BRUSH_TEXT, Brush, fonts};
use parley::{
    Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontWeight, Layout,
    LayoutContext, LineHeight, StyleProperty,
};

use crate::{Canvas, PageRenderer, RenderedPage};

/// Every shape is this wide.
const WIDTH: f32 = 1080.0;

/// The image's proportions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shape {
    /// 9:16, for Instagram stories and WhatsApp statuses.
    #[default]
    Story,
    /// 4:5, a tall post.
    Portrait,
    Square,
}

impl Shape {
    pub const ALL: [Shape; 3] = [Shape::Story, Shape::Portrait, Shape::Square];

    /// Pixels of the exported image.
    pub fn size(self) -> (u32, u32) {
        match self {
            Shape::Story => (1080, 1920),
            Shape::Portrait => (1080, 1350),
            Shape::Square => (1080, 1080),
        }
    }

    /// Stories are seen whole on a phone, so they need larger type.
    fn type_scale(self) -> f32 {
        if self == Shape::Story { 1.22 } else { 1.0 }
    }

    /// Space kept free above and below the text. Apps draw their own buttons
    /// over the top and bottom of a story.
    fn margin_y(self) -> f32 {
        match self {
            Shape::Story => 270.0,
            Shape::Portrait | Shape::Square => MARGIN_X,
        }
    }
}

/// A backdrop with the colours that read well on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Background {
    pub name: &'static str,
    pub from: [u8; 3],
    pub to: [u8; 3],
    pub ink: [u8; 3],
    /// The quotation mark.
    pub accent: [u8; 3],
    /// A third colour: the three melt into each other. Without it the
    /// background is flat, like coloured paper.
    pub glow: Option<[u8; 3]>,
}

const CREAM: [u8; 3] = [246, 238, 224];
const WHITE: [u8; 3] = [255, 255, 255];

/// Coloured paper.
const fn flat(name: &'static str, paper: [u8; 3], ink: [u8; 3], accent: [u8; 3]) -> Background {
    Background {
        name,
        from: paper,
        to: paper,
        ink,
        accent,
        glow: None,
    }
}

/// Three colours running into each other.
const fn blend(
    name: &'static str,
    [from, to, glow]: [[u8; 3]; 3],
    ink: [u8; 3],
    accent: [u8; 3],
) -> Background {
    Background {
        name,
        from,
        to,
        ink,
        accent,
        glow: Some(glow),
    }
}

pub const BACKGROUNDS: [Background; 11] = [
    flat("Paper", [240, 230, 211], [30, 24, 18], [184, 62, 30]),
    flat("Snow", [250, 250, 248], [17, 17, 17], [17, 17, 17]),
    flat("Ink", [18, 18, 19], [244, 238, 228], [226, 172, 98]),
    blend(
        "Sunrise",
        [[250, 146, 70], [232, 62, 78], [255, 206, 112]],
        [44, 8, 14],
        [44, 8, 14],
    ),
    flat("Ember", [176, 58, 30], CREAM, [255, 196, 128]),
    blend(
        "Rose",
        [[244, 142, 160], [214, 60, 110], [255, 200, 172]],
        [54, 4, 28],
        [54, 4, 28],
    ),
    blend(
        "Plum",
        [[74, 26, 110], [196, 62, 128], [28, 14, 66]],
        WHITE,
        [255, 190, 214],
    ),
    flat("Midnight", [18, 30, 66], CREAM, [232, 184, 104]),
    blend(
        "Ocean",
        [[8, 74, 122], [22, 158, 164], [6, 28, 72]],
        WHITE,
        [164, 240, 228],
    ),
    flat("Forest", [22, 58, 42], CREAM, [226, 184, 96]),
    flat("Sage", [136, 160, 116], [16, 30, 18], [16, 30, 18]),
];

/// On a cover: white, whatever its colours are (it's darkened).
const ON_COVER: Background = flat("Cover", [0; 3], WHITE, WHITE);

/// Type sizes the reader can choose from; a long quote is set smaller to fit.
pub const SIZES: [f32; 7] = [48.0, 58.0, 70.0, 84.0, 100.0, 118.0, 140.0];
/// Below this nobody can read it on a phone: the text is cut instead.
const SMALLEST: f32 = 26.0;

#[derive(Debug, Clone, PartialEq)]
pub struct QuoteStyle {
    pub shape: Shape,
    /// Index into [`BACKGROUNDS`]; `None` for the blurred book cover.
    pub background: Option<usize>,
    pub family: String,
    /// Index into [`SIZES`].
    pub size: usize,
    pub italic: bool,
    pub centered: bool,
    /// The large opening quotation mark.
    pub mark: bool,
}

impl QuoteStyle {
    /// The chosen type size, for this shape.
    fn type_size(&self) -> f32 {
        SIZES[self.size.min(SIZES.len() - 1)] * self.shape.type_scale()
    }
}

/// What the image says. Empty author or title: left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Quote {
    pub text: String,
    pub author: String,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct QuoteImage {
    pub page: RenderedPage,
    /// Too long even at the smallest size: the end is missing.
    pub cut: bool,
    /// The text already fills the image: a larger size changes nothing.
    pub full: bool,
}

struct Type<'a> {
    family: &'a str,
    size: f32,
    weight: f32,
    italic: bool,
    line_height: f32,
    /// Extra space between letters, in ems.
    tracking: f32,
}

/// Draws quote images. Keep one: it caches fonts and glyphs.
pub struct QuoteRenderer {
    fcx: FontContext,
    lcx: LayoutContext<Brush>,
    glyphs: PageRenderer,
}

impl Default for QuoteRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl QuoteRenderer {
    pub fn new() -> Self {
        Self {
            fcx: fonts::context(),
            lcx: LayoutContext::new(),
            glyphs: PageRenderer::new(),
        }
    }

    fn lay_out(&mut self, text: &str, kind: &Type<'_>) -> Layout<Brush> {
        // The chosen font first, then the default one, then the system's.
        let families = format!("'{}', '{}', serif", kind.family, fonts::DEFAULT_FAMILY);
        let mut b = self.lcx.ranged_builder(&mut self.fcx, text, 1.0, false);
        b.push_default(StyleProperty::FontFamily(FontFamily::Source(
            Cow::Borrowed(&families),
        )));
        b.push_default(StyleProperty::FontSize(kind.size));
        b.push_default(StyleProperty::FontWeight(FontWeight::new(kind.weight)));
        b.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            kind.line_height,
        )));
        b.push_default(StyleProperty::LetterSpacing(kind.tracking * kind.size));
        b.push_default(StyleProperty::Brush(BRUSH_TEXT));
        if kind.italic {
            b.push_default(StyleProperty::FontStyle(FontStyle::Italic));
        }
        b.build(text)
    }

    fn quote_at(&mut self, text: &str, style: &QuoteStyle, size: f32) -> Layout<Brush> {
        self.lay_out(
            text,
            &Type {
                family: &style.family,
                size,
                weight: 400.0,
                italic: style.italic,
                line_height: 1.22,
                // Large type looks loose at its natural spacing.
                tracking: -0.012,
            },
        )
    }

    /// Whether `text` fits a `width` × `height` box at `size`, with no word
    /// wider than the box.
    fn fits(&mut self, text: &str, style: &QuoteStyle, size: f32, (w, h): (f32, f32)) -> bool {
        let mut layout = self.quote_at(text, style, size);
        if layout.calculate_content_widths().min > w {
            return false;
        }
        layout.break_all_lines(Some(w));
        layout.height() <= h
    }

    /// The text and size to use: the chosen size, or the largest that fits,
    /// or the beginning of the text at the smallest.
    fn fit(&mut self, text: &str, style: &QuoteStyle, space: (f32, f32)) -> (String, f32, bool) {
        let wanted = style.type_size();
        if self.fits(text, style, wanted, space) {
            return (text.to_string(), wanted, false);
        }
        if self.fits(text, style, SMALLEST, space) {
            let (mut lo, mut hi) = (SMALLEST, wanted);
            while hi - lo > 0.5 {
                let mid = (lo + hi) / 2.0;
                if self.fits(text, style, mid, space) {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            return (text.to_string(), lo, false);
        }
        // Where each word ends.
        let ends: Vec<usize> = text
            .split_whitespace()
            .map(|w| w.as_ptr() as usize - text.as_ptr() as usize + w.len())
            .collect();
        let cut_to = |n: usize| {
            let kept = text[..ends[n - 1]].trim_end_matches([',', ';', ':', '.', '-', '—']);
            format!("{kept}…")
        };
        let (mut lo, mut hi) = (1, ends.len());
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if self.fits(&cut_to(mid), style, SMALLEST, space) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (cut_to(lo), SMALLEST, true)
    }

    /// Draw `quote`, `height` pixels tall (the shape's own height for the
    /// exported image). `cover` is used when the style asks for it.
    pub fn render(
        &mut self,
        quote: &Quote,
        style: &QuoteStyle,
        cover: Option<&image::RgbaImage>,
        height: u32,
    ) -> QuoteImage {
        let (full_w, full_h) = style.shape.size();
        let height = height.clamp(64, full_h);
        let scale = height as f32 / full_h as f32;
        let width = ((full_w as f32 * scale).round() as u32).max(1);

        let (colors, mut canvas) = match cover.filter(|_| style.background.is_none()) {
            Some(cover) => (ON_COVER, blurred(cover, width, height, 2.6)),
            None => {
                let b = BACKGROUNDS[style.background.unwrap_or(0).min(BACKGROUNDS.len() - 1)];
                (b, backdrop(&b, width, height))
            }
        };

        let margin_x = MARGIN_X;
        let column = WIDTH - 2.0 * margin_x;
        let align = if style.centered {
            Alignment::Center
        } else {
            Alignment::Start
        };

        // Who said it: small, under a hairline at the bottom edge.
        let larger = style.shape.type_scale();
        let mut credits = Vec::new();
        for (text, size, weight, italic, tracking) in [
            (quote.author.trim().to_uppercase(), 25.0, 600.0, false, 0.14),
            (quote.title.trim().to_string(), 31.0, 400.0, true, 0.0),
        ] {
            if text.is_empty() {
                continue;
            }
            let mut layout = self.lay_out(
                &shortened(&text, 90),
                &Type {
                    family: &style.family,
                    size: size * larger,
                    weight,
                    italic,
                    line_height: 1.3,
                    tracking,
                },
            );
            layout.set_alignment(align, AlignmentOptions::default());
            layout.break_all_lines(Some(column));
            credits.push(layout);
        }
        let names_height = credits.iter().map(|l| l.height() + CREDIT_GAP).sum::<f32>();
        let credits_height = if credits.is_empty() {
            0.0
        } else {
            QUOTE_BELOW + RULE_BELOW + names_height
        };
        let mark_height = if style.mark { MARK_HEIGHT } else { 0.0 };

        let text = quote.text.trim();
        let space = (
            column,
            full_h as f32 - 2.0 * style.shape.margin_y() - credits_height - mark_height,
        );
        let (text, size, cut) = if text.is_empty() {
            (String::new(), SIZES[0], false)
        } else {
            self.fit(text, style, space)
        };
        let full = !text.is_empty() && size < style.type_size();
        let mut body = self.quote_at(&text, style, size);
        body.set_alignment(align, AlignmentOptions::default());
        body.break_all_lines(Some(column));
        // Even lines, no lonely last word: the narrowest column with as many.
        let lines = body.len();
        let (mut lo, mut hi) = (body.calculate_content_widths().min.min(column), column);
        while hi - lo > 4.0 {
            let mid = (lo + hi) / 2.0;
            body.break_all_lines(Some(mid));
            if body.len() > lines {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        body.break_all_lines(Some(hi));
        let body_x = if style.centered {
            (WIDTH - hi) / 2.0
        } else {
            margin_x
        };

        let (top, bottom) = (
            style.shape.margin_y(),
            full_h as f32 - style.shape.margin_y(),
        );

        if style.mark {
            self.draw_mark(&mut canvas, style, colors.accent, (margin_x, top), scale);
        }
        let ink = |alpha: u8| [colors.ink[0], colors.ink[1], colors.ink[2], alpha];
        // In the middle of the image, unless the mark or the credit is in the way.
        let y = ((full_h as f32 - body.height()) / 2.0)
            .min(bottom - credits_height - body.height())
            .max(top + mark_height);
        self.draw(&mut canvas, &body, (body_x, y), scale, ink(255));

        if !credits.is_empty() {
            let mut y = bottom - names_height;
            canvas.fill_rect(
                (margin_x * scale).round(),
                ((y - RULE_BELOW) * scale).round(),
                (column * scale).round(),
                (2.0 * scale).round().max(1.0),
                ink(120),
            );
            for layout in &credits {
                self.draw(&mut canvas, layout, (margin_x, y), scale, ink(255));
                y += layout.height() + CREDIT_GAP;
            }
        }
        grain(&mut canvas, 7);
        QuoteImage {
            page: canvas.finish(),
            cut,
            full,
        }
    }

    /// The opening quotation mark, its top at `y`.
    fn draw_mark(
        &mut self,
        canvas: &mut Canvas,
        style: &QuoteStyle,
        color: [u8; 3],
        (margin_x, y): (f32, f32),
        scale: f32,
    ) {
        let mut mark = self.lay_out(
            "\u{201C}",
            &Type {
                family: &style.family,
                size: 220.0,
                weight: 700.0,
                italic: false,
                line_height: 1.0,
                tracking: 0.0,
            },
        );
        mark.break_all_lines(None);
        let x = if style.centered {
            (WIDTH - mark.full_width()) / 2.0
        } else {
            // Its own side bearing would indent it.
            margin_x - 10.0
        };
        // The mark hangs from the capitals' height, under 0.8 em over the
        // baseline, whatever the font's ascent is.
        let baseline = mark.first_baseline().unwrap_or(0.0);
        let color = [color[0], color[1], color[2], 255];
        self.draw(canvas, &mark, (x, y + 220.0 * 0.8 - baseline), scale, color);
    }

    fn draw(
        &mut self,
        canvas: &mut Canvas,
        layout: &Layout<Brush>,
        (x, y): (f32, f32),
        scale: f32,
        color: [u8; 4],
    ) {
        for line in layout.lines() {
            for item in line.items() {
                if let parley::PositionedLayoutItem::GlyphRun(run) = item {
                    self.glyphs
                        .draw_run(canvas, &run, (x * scale, y * scale), scale, color, false);
                }
            }
        }
    }
}

const MARGIN_X: f32 = 96.0;
/// Between the quote and the hairline, the hairline and the names.
const QUOTE_BELOW: f32 = 64.0;
const RULE_BELOW: f32 = 34.0;
const CREDIT_GAP: f32 = 8.0;
/// The quotation mark and the space under it.
const MARK_HEIGHT: f32 = 146.0;

/// At most `max` characters, cut at a word.
fn shortened(text: &str, max: usize) -> Cow<'_, str> {
    let Some((end, _)) = text.char_indices().nth(max) else {
        return Cow::Borrowed(text);
    };
    let kept = text[..end].rsplit_once(' ').map_or(&text[..end], |p| p.0);
    Cow::Owned(format!("{kept}…"))
}

/// Flat colour, or three colours melting into each other.
fn backdrop(b: &Background, width: u32, height: u32) -> Canvas {
    let mut canvas = Canvas::new(width, height, [b.from[0], b.from[1], b.from[2], 255]);
    let Some(glow) = b.glow else {
        return canvas;
    };
    // Centre and reach of each colour, over the first one.
    let spots = [(b.to, 0.95, 0.9, 0.62), (glow, 0.1, 0.05, 0.5)];
    for (i, px) in canvas.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i as u32 % width) as f32 / width as f32;
        let y = (i as u32 / width) as f32 / height as f32;
        let mut c = b.from.map(f32::from);
        for (color, cx, cy, reach) in spots {
            let far = ((x - cx).powi(2) + (y - cy).powi(2)) / (reach * reach);
            let part = (-far * 1.6).exp();
            for k in 0..3 {
                c[k] += (f32::from(color[k]) - c[k]) * part;
            }
        }
        for k in 0..3 {
            px[k] = c[k].round() as u8;
        }
    }
    canvas
}

/// Fine film grain, the same every time. It also hides bands in the colours.
fn grain(canvas: &mut Canvas, most: i32) {
    let mut state = 0x9E37_79B9_u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state >> 24) as i32
    };
    for px in canvas.rgba.as_chunks_mut::<4>().0 {
        // Two throws: mostly small steps, up to `most` either way.
        let step = (next() + next() - 255) * (most + 1) / 256;
        for c in &mut px[..3] {
            *c = (i32::from(*c) + step).clamp(0, 255) as u8;
        }
    }
}

/// A cover out of focus and dark enough for white text, `width` × `height`
/// pixels of RGBA. `None`: no picture.
pub fn behind_text(rgba: &[u8], size: (u32, u32), width: u32, height: u32) -> Option<Vec<u8>> {
    if size.0 == 0 || size.1 == 0 || width == 0 || height == 0 {
        return None;
    }
    let cover = image::RgbaImage::from_raw(size.0, size.1, rgba.to_vec())?;
    let mut canvas = blurred(&cover, width, height, 7.0);
    grain(&mut canvas, 1); // or the soft colours show bands
    Some(canvas.rgba)
}

/// The cover, filling the image, out of focus and dark enough for white text.
fn blurred(cover: &image::RgbaImage, width: u32, height: u32, softness: f32) -> Canvas {
    use image::imageops;
    let (cw, ch) = (cover.width().max(1), cover.height().max(1));
    // The largest part of the cover with the image's proportions.
    let ratio = width as f32 / height as f32;
    let (w, h) = if cw as f32 / ch as f32 > ratio {
        (((ch as f32 * ratio) as u32).max(1), ch)
    } else {
        (cw, ((cw as f32 / ratio) as u32).max(1))
    };
    let part = imageops::crop_imm(cover, (cw - w) / 2, (ch - h) / 2, w, h).to_image();
    // Blurring a tiny copy is the same as blurring the whole, and quick.
    let small_h = (54.0 / ratio).round().max(1.0) as u32;
    let small = imageops::resize(&part, 54, small_h, imageops::FilterType::Triangle);
    let soft = imageops::blur(&small, softness);
    let large = imageops::resize(&soft, width, height, imageops::FilterType::CatmullRom);
    let vivid = crate::main_colour(cover.as_raw()).unwrap_or_default();
    let mut canvas = Canvas::new(width, height, [0; 4]);
    for (px, from) in canvas
        .rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(large.pixels())
    {
        // Bright covers are darkened more than dark ones.
        let luma =
            (0.3 * f32::from(from[0]) + 0.59 * f32::from(from[1]) + 0.11 * f32::from(from[2]))
                / 255.0;
        let keep = 0.72 - 0.38 * luma;
        for c in 0..3 {
            // Blurring averages colours to grey: bring the cover's own back.
            let v = 0.45 * f32::from(from[c]) + 0.55 * f32::from(vivid[c]);
            px[c] = (v * keep) as u8;
        }
    }
    canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> QuoteStyle {
        QuoteStyle {
            shape: Shape::Story,
            background: Some(0),
            family: "Literata".into(),
            size: 3,
            italic: false,
            centered: true,
            mark: true,
        }
    }

    fn quote(text: &str) -> Quote {
        Quote {
            text: text.into(),
            author: "Jane Austen".into(),
            title: "Pride and Prejudice".into(),
        }
    }

    const LINE: &str = "I declare after all there is no enjoyment like reading!";

    /// Rows with anything other than the plain gradient on them.
    fn inked_rows(img: &RenderedPage, b: &Background) -> (u32, u32) {
        let mut plain = backdrop(b, img.width, img.height);
        grain(&mut plain, 7);
        let row = img.width as usize * 4;
        let differs: Vec<u32> = (0..img.height)
            .filter(|y| {
                let r = *y as usize * row..(*y as usize + 1) * row;
                img.rgba[r.clone()] != plain.rgba[r]
            })
            .collect();
        (differs[0], differs[differs.len() - 1])
    }

    #[test]
    fn backdrops_are_dark_whatever_the_cover() {
        let white = vec![255; 40 * 60 * 4];
        let px = behind_text(&white, (40, 60), 90, 40).unwrap();
        assert_eq!(px.len(), 90 * 40 * 4);
        assert!(
            px.as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[0] < 120 && p[3] == 255)
        );
        assert!(behind_text(&white, (40, 61), 90, 40).is_none());
        assert!(behind_text(&[], (0, 0), 90, 40).is_none());
    }

    #[test]
    fn exports_are_full_size_and_centred() {
        let mut r = QuoteRenderer::new();
        for shape in Shape::ALL {
            let style = QuoteStyle { shape, ..style() };
            let img = r.render(&quote(LINE), &style, None, shape.size().1);
            assert_eq!((img.page.width, img.page.height), shape.size());
            assert!(!img.cut && !img.full);
            let (top, bottom) = inked_rows(&img.page, &BACKGROUNDS[0]);
            let below = img.page.height - bottom;
            assert!(
                top.abs_diff(below) < 60,
                "{shape:?}: {top} above, {below} below"
            );
        }
    }

    #[test]
    fn long_quotes_shrink_then_are_cut_and_never_leave_the_margins() {
        let mut r = QuoteRenderer::new();
        for (times, cut) in [(12, false), (400, true)] {
            let img = r.render(
                &quote(&[LINE; 400][..times].join(" ")),
                &style(),
                None,
                1920,
            );
            assert!(img.full);
            assert_eq!(img.cut, cut, "{times} times");
            let (top, bottom) = inked_rows(&img.page, &BACKGROUNDS[0]);
            assert!(top >= 265 && bottom <= 1660, "{top}..{bottom}");
        }
    }

    #[test]
    fn a_word_wider_than_the_image_is_set_smaller() {
        let mut r = QuoteRenderer::new();
        let word = QuoteStyle { size: 6, ..style() };
        let img = r.render(
            &quote("Donaudampfschifffahrtsgesellschaft"),
            &word,
            None,
            1920,
        );
        assert!(img.full && !img.cut);
    }

    #[test]
    fn empty_text_and_no_credit_still_draw() {
        let mut r = QuoteRenderer::new();
        let img = r.render(&Quote::default(), &style(), None, 400);
        assert_eq!(img.page.height, 400);
    }

    #[test]
    fn white_text_reads_on_a_white_cover() {
        let cover = image::RgbaImage::from_pixel(40, 60, image::Rgba([255; 4]));
        let mut r = QuoteRenderer::new();
        let on_cover = QuoteStyle {
            background: None,
            ..style()
        };
        let img = r.render(&quote(LINE), &on_cover, Some(&cover), 640);
        assert!(img.page.rgba[0] < 110, "{}", img.page.rgba[0]);
    }

    /// `LIVRE_QUOTES=<dir>` saves a few to look at.
    #[test]
    fn samples() {
        let Some(dir) = std::env::var_os("LIVRE_QUOTES").map(std::path::PathBuf::from) else {
            return;
        };
        let mut r = QuoteRenderer::new();
        let cover = std::env::var_os("LIVRE_COVER")
            .map(|p| image::open(p).expect("cover opens").to_rgba8());
        let real = Quote {
            text: "Reliability means making systems work correctly, even when faults occur.".into(),
            author: "Martin Kleppmann".into(),
            title: "Designing Data-Intensive Applications".into(),
        };
        let sage = QuoteStyle {
            background: Some(10),
            italic: true,
            ..style()
        };
        let img = r.render(&real, &sage, cover.as_ref(), 1920).page;
        image::RgbaImage::from_raw(img.width, img.height, img.rgba)
            .expect("the right size")
            .save(dir.join("story.png"))
            .expect("saves");
        for i in 0..=BACKGROUNDS.len() {
            let style = QuoteStyle {
                shape: Shape::ALL[i % 3],
                background: (i < BACKGROUNDS.len()).then_some(i),
                family: fonts::FAMILIES[i % 5].into(),
                size: 3 + i % 2,
                italic: i % 4 == 1,
                centered: i % 3 != 1,
                mark: i % 5 != 4,
            };
            let img = r.render(&quote(LINE), &style, cover.as_ref(), style.shape.size().1);
            image::RgbaImage::from_raw(img.page.width, img.page.height, img.page.rgba)
                .expect("the right size")
                .save(dir.join(format!("q{i:02}.png")))
                .expect("saves");
        }
    }
}
