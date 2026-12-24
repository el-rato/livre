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

    /// Space kept free above and below the text. Apps draw their own buttons
    /// over the top and bottom of a story.
    fn margin_y(self) -> f32 {
        match self {
            Shape::Story => 270.0,
            Shape::Portrait => 120.0,
            Shape::Square => 100.0,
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
    /// The quotation mark and the rule.
    pub accent: [u8; 3],
}

const fn background(
    name: &'static str,
    from: [u8; 3],
    to: [u8; 3],
    ink: [u8; 3],
    accent: [u8; 3],
) -> Background {
    Background {
        name,
        from,
        to,
        ink,
        accent,
    }
}

const WHITE: [u8; 3] = [255, 255, 255];

pub const BACKGROUNDS: [Background; 11] = [
    background(
        "Paper",
        [251, 246, 234],
        [240, 230, 208],
        [59, 47, 32],
        [201, 110, 36],
    ),
    background(
        "Snow",
        [255, 255, 255],
        [240, 241, 245],
        [29, 29, 31],
        [240, 127, 29],
    ),
    background(
        "Ink",
        [38, 38, 42],
        [14, 14, 16],
        [242, 242, 247],
        [255, 159, 67],
    ),
    background(
        "Sunrise",
        [255, 214, 165],
        [250, 150, 122],
        [74, 30, 26],
        [150, 48, 36],
    ),
    background(
        "Ember",
        [196, 78, 40],
        [108, 26, 38],
        WHITE,
        [255, 205, 140],
    ),
    background(
        "Rose",
        [250, 222, 226],
        [234, 178, 192],
        [84, 26, 48],
        [176, 56, 94],
    ),
    background("Plum", [96, 58, 112], [42, 24, 62], WHITE, [240, 190, 220]),
    background(
        "Midnight",
        [36, 52, 96],
        [12, 18, 42],
        WHITE,
        [150, 184, 255],
    ),
    background(
        "Ocean",
        [22, 104, 128],
        [10, 48, 76],
        WHITE,
        [150, 226, 226],
    ),
    background("Forest", [44, 92, 76], [16, 44, 40], WHITE, [196, 222, 150]),
    background(
        "Sage",
        [226, 234, 218],
        [190, 206, 182],
        [36, 52, 40],
        [78, 118, 84],
    ),
];

/// On a cover: white, whatever its colours are (it's darkened).
const ON_COVER: Background = background("Cover", [0; 3], [0; 3], WHITE, [255, 255, 255]);

/// Type sizes the reader can choose from; a long quote is set smaller to fit.
pub const SIZES: [f32; 7] = [38.0, 46.0, 55.0, 66.0, 79.0, 95.0, 114.0];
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
                line_height: 1.38,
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
        let wanted = SIZES[style.size.min(SIZES.len() - 1)];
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

        let cover = cover.filter(|_| style.background.is_none());
        let (colors, mut canvas) = match cover {
            Some(cover) => (ON_COVER, blurred(cover, width, height)),
            None => {
                let b = BACKGROUNDS[style.background.unwrap_or(0).min(BACKGROUNDS.len() - 1)];
                (b, gradient(&b, width, height))
            }
        };

        let margin_x = 120.0;
        let column = WIDTH - 2.0 * margin_x;
        let align = if style.centered {
            Alignment::Center
        } else {
            Alignment::Start
        };

        // Who said it, under a short rule.
        // Stories are seen whole on a phone, so they need larger type.
        let larger = if style.shape == Shape::Story {
            1.18
        } else {
            1.0
        };
        let mut credits = Vec::new();
        for (text, size, weight, alpha) in [
            (quote.author.trim(), 34.0, 600.0, 255u8),
            (quote.title.trim(), 30.0, 400.0, 190),
        ] {
            if text.is_empty() {
                continue;
            }
            let mut layout = self.lay_out(
                &shortened(text, 90),
                &Type {
                    family: &style.family,
                    size: size * larger,
                    weight,
                    italic: false,
                    line_height: 1.35,
                },
            );
            layout.set_alignment(align, AlignmentOptions::default());
            layout.break_all_lines(Some(column));
            credits.push((layout, alpha));
        }
        let credits_height = if credits.is_empty() {
            0.0
        } else {
            RULE_ABOVE + RULE_BELOW + credits.iter().map(|(l, _)| l.height() + 6.0).sum::<f32>()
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
        let full = size < SIZES[style.size.min(SIZES.len() - 1)];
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

        let total = mark_height + body.height() + credits_height;
        let mut y = (full_h as f32 - total) / 2.0;

        if style.mark {
            self.draw_mark(&mut canvas, style, colors.accent, (margin_x, y), scale);
            y += mark_height;
        }
        let rgba = |c: [u8; 3], a: u8| [c[0], c[1], c[2], a];
        self.draw(
            &mut canvas,
            &body,
            (body_x, y),
            scale,
            rgba(colors.ink, 255),
        );
        y += body.height();
        if !credits.is_empty() {
            y += RULE_ABOVE;
            let rule = 72.0;
            let x = if style.centered {
                (WIDTH - rule) / 2.0
            } else {
                margin_x
            };
            canvas.fill_rect(
                (x * scale).round(),
                (y * scale).round(),
                (rule * scale).round(),
                (4.0 * scale).round().max(1.0),
                rgba(colors.accent, 255),
            );
            y += RULE_BELOW;
            for (layout, alpha) in &credits {
                self.draw(
                    &mut canvas,
                    layout,
                    (margin_x, y),
                    scale,
                    rgba(colors.ink, *alpha),
                );
                y += layout.height() + 6.0;
            }
        }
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

const RULE_ABOVE: f32 = 56.0;
const RULE_BELOW: f32 = 36.0;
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

/// A soft diagonal gradient, dithered so it doesn't show bands.
fn gradient(b: &Background, width: u32, height: u32) -> Canvas {
    const BAYER: [[f32; 4]; 4] = [
        [0.0, 8.0, 2.0, 10.0],
        [12.0, 4.0, 14.0, 6.0],
        [3.0, 11.0, 1.0, 9.0],
        [15.0, 7.0, 13.0, 5.0],
    ];
    let mut canvas = Canvas::new(width, height, [0; 4]);
    for (i, px) in canvas.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        let t = 0.3 * x as f32 / width as f32 + 0.7 * y as f32 / height as f32;
        let noise = (BAYER[y as usize % 4][x as usize % 4] + 0.5) / 16.0;
        // Light falling on the upper left.
        let (dx, dy) = (
            x as f32 / width as f32 - 0.2,
            (y as f32 / height as f32 - 0.12) * height as f32 / width as f32,
        );
        let light = 22.0 * (1.0 - (dx * dx + dy * dy).sqrt() / 1.1).max(0.0).powi(2);
        for c in 0..3 {
            let v = f32::from(b.from[c]) + (f32::from(b.to[c]) - f32::from(b.from[c])) * t + light;
            px[c] = (v + noise).floor().clamp(0.0, 255.0) as u8;
        }
    }
    canvas
}

/// The cover, filling the image, out of focus and dark enough for white text.
fn blurred(cover: &image::RgbaImage, width: u32, height: u32) -> Canvas {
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
    let soft = imageops::blur(&small, 2.6);
    let large = imageops::resize(&soft, width, height, imageops::FilterType::CatmullRom);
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
            px[c] = (f32::from(from[c]) * keep) as u8;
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
        let plain = gradient(b, img.width, img.height);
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
