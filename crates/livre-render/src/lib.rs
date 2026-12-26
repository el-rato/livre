//! Page rasterization: draws a laid-out page (glyphs, images, rules) into an
//! RGBA pixel buffer.
//!
//! M2 renders on the CPU with swash (glyph outlines, color emoji) and the
//! `image` crate. Rendered glyphs and resized images are cached, so turning
//! pages costs a few milliseconds. The GPU path (vello, page-curl shader)
//! arrives in M6.

mod curl;
pub mod quote;

pub use curl::{Curl, CurlStyle, render_curl};

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use livre_layout::{BRUSH_LINK, BlockKind, Chapter, PageItem};
use swash::FontRef;
use swash::scale::image::{Content, Image as GlyphImage};
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Angle, Format, Transform, Vector};

/// Colors for one reading theme (straight RGBA).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub background: [u8; 4],
    pub text: [u8; 4],
    pub link: [u8; 4],
    pub rule: [u8; 4],
}

/// How a [`Mark`] is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkStyle {
    /// A tint behind the text (highlights, the selection, search matches).
    Fill,
    /// A line under the text.
    Underline,
    /// A filled circle inside the rectangle (note markers in the margin).
    Dot,
}

/// Something drawn on the text: rectangles in logical px from the page's
/// corner (as [`livre_layout::Chapter::range_rects`] gives them).
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub rects: Vec<livre_layout::Rect>,
    /// Straight RGBA; alpha is how strong the tint is.
    pub color: [u8; 4],
    pub style: MarkStyle,
}

/// Draw `marks` over a finished page (RGBA, `width` px wide) whose text can't
/// be drawn again on top. Ink on paper: tints darken a light page and light up
/// a dark one, and leave its text as strong as it was.
pub fn mark_over(rgba: &mut [u8], width: u32, scale: f32, marks: &[Mark], dark: bool) {
    for mark in marks {
        for r in &mark.rects {
            let (x, y, w, h, radius) = match mark.style {
                MarkStyle::Fill => (r.x, r.y, r.w, r.h, 3.0),
                MarkStyle::Underline => (r.x, r.y + r.h * 0.86, r.w, 1.6, 0.5),
                MarkStyle::Dot => (r.x, r.y, r.w, r.h, r.w / 2.0),
            };
            let area = [x, y, w, h].map(|v| v * scale);
            let blend = match mark.style {
                MarkStyle::Fill if dark => Over::Glow,
                MarkStyle::Fill => Over::Ink,
                _ => Over::Plain,
            };
            lay_over(rgba, width, area, radius * scale, mark.color, blend);
        }
    }
}

#[derive(Clone, Copy)]
enum Over {
    Ink,
    Glow,
    Plain,
}

/// A rounded rectangle (x, y, w, h) of `color` over the page.
fn lay_over(
    rgba: &mut [u8],
    width: u32,
    [x, y, w, h]: [f32; 4],
    radius: f32,
    color: [u8; 4],
    how: Over,
) {
    if w <= 0.0 || h <= 0.0 || width == 0 {
        return;
    }
    let height = rgba.len() as u32 / 4 / width;
    let radius = radius.min(w / 2.0).min(h / 2.0);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let (x0, x1) = (x.floor().max(0.0) as u32, (x + w).ceil().max(0.0) as u32);
    let (y0, y1) = (y.floor().max(0.0) as u32, (y + h).ceil().max(0.0) as u32);
    for py in y0..y1.min(height) {
        for px in x0..x1.min(width) {
            let dx = (px as f32 + 0.5 - cx).abs() - (w / 2.0 - radius);
            let dy = (py as f32 + 0.5 - cy).abs() - (h / 2.0 - radius);
            let outside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
            let mut alpha = (0.5 - outside).clamp(0.0, 1.0) * f32::from(color[3]) / 255.0;
            let i = ((py * width + px) * 4) as usize;
            let under = &mut rgba[i..i + 3];
            if matches!(how, Over::Glow) {
                let light = under.iter().map(|&c| f32::from(c)).sum::<f32>() / 765.0;
                alpha *= 1.0 - light;
            }
            for (u, c) in under.iter_mut().zip(color) {
                let was = f32::from(*u);
                let ink = match how {
                    Over::Ink => was * f32::from(c) / 255.0,
                    _ => f32::from(c),
                };
                *u = (was + (ink - was) * alpha).round() as u8;
            }
        }
    }
}

/// A rendered page: `width × height` pixels, RGBA8 rows top to bottom.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    font: u64,
    index: u32,
    glyph: u32,
    /// ppem in 1/8 px.
    size: u32,
    coords: u64,
    /// Subpixel x position in quarters.
    subpx: u8,
    embolden: bool,
    skew: u32,
}

/// Caches glyphs and images between pages. Keep one per reader worker.
pub struct PageRenderer {
    scaler: ScaleContext,
    glyphs: HashMap<GlyphKey, Option<GlyphImage>>,
    images: HashMap<(String, u32, u32), Option<image::RgbaImage>>,
}

impl Default for PageRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl PageRenderer {
    pub fn new() -> Self {
        Self {
            scaler: ScaleContext::new(),
            glyphs: HashMap::new(),
            images: HashMap::new(),
        }
    }

    /// Forget cached images and glyphs (e.g. when a different book opens).
    pub fn clear(&mut self) {
        self.glyphs.clear();
        self.images.clear();
    }

    /// Render page `page` of `chapter` at `scale` device pixels per logical px.
    /// `load` returns the bytes of an image resource.
    pub fn render(
        &mut self,
        chapter: &Chapter,
        page: usize,
        scale: f32,
        theme: &Theme,
        load: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> RenderedPage {
        self.render_marked(chapter, page, scale, theme, load, &[])
    }

    /// [`render`](Self::render), with `marks` drawn: fills behind the text,
    /// underlines under it.
    pub fn render_marked(
        &mut self,
        chapter: &Chapter,
        page: usize,
        scale: f32,
        theme: &Theme,
        load: &dyn Fn(&str) -> Option<Vec<u8>>,
        marks: &[Mark],
    ) -> RenderedPage {
        // The app sizes viewports from whole device pixels, so rounding gets
        // them back exactly; the image must map 1:1 onto the screen.
        let width = (chapter.viewport.width * scale).round().max(1.0) as u32;
        let height = (chapter.viewport.height * scale).round().max(1.0) as u32;
        let mut canvas = Canvas::new(width, height, theme.background);
        let Some(page) = chapter.pages.get(page) else {
            return canvas.finish();
        };
        for mark in marks.iter().filter(|m| m.style == MarkStyle::Fill) {
            for r in &mark.rects {
                // Like a marker's stroke: a little shorter than the line, so
                // the paper shows between lines.
                let inset = r.h * 0.07;
                canvas.fill_ink(
                    r.x * scale,
                    (r.y + inset) * scale,
                    r.w * scale,
                    (r.h - 2.0 * inset) * scale,
                    3.0 * scale,
                    mark.color,
                );
            }
        }
        let (ox, oy) = chapter.origin;

        for item in &page.items {
            match item {
                PageItem::Lines {
                    block,
                    lines,
                    x,
                    dy,
                } => {
                    let blk = &chapter.blocks[*block];
                    let BlockKind::Text(layout) = &blk.kind else {
                        continue;
                    };
                    for line in layout.lines().skip(lines.start).take(lines.len()) {
                        // Broken at a soft hyphen: the last run ends with a hyphen.
                        let hyphen = blk.breaks_at_soft_hyphen(line.text_range().end);
                        let runs: Vec<_> = line
                            .items()
                            .filter_map(|part| match part {
                                parley::PositionedLayoutItem::GlyphRun(run) => Some(run),
                                _ => None,
                            })
                            .collect();
                        let last = runs.len().saturating_sub(1);
                        for (k, run) in runs.into_iter().enumerate() {
                            let color = if run.style().brush == BRUSH_LINK {
                                theme.link
                            } else {
                                theme.text
                            };
                            self.draw_run(
                                &mut canvas,
                                &run,
                                ((ox + x) * scale, (oy + dy) * scale),
                                scale,
                                color,
                                hyphen && k == last,
                            );
                        }
                    }
                }
                PageItem::Image {
                    block,
                    x,
                    y,
                    width: w,
                    height: h,
                } => {
                    let BlockKind::Image { path, .. } = &chapter.blocks[*block].kind else {
                        continue;
                    };
                    let pw = (w * scale).round().max(1.0) as u32;
                    let ph = (h * scale).round().max(1.0) as u32;
                    let key = (path.clone(), pw, ph);
                    let img = self
                        .images
                        .entry(key)
                        .or_insert_with(|| decode_resized(load(path)?, pw, ph));
                    if let Some(img) = img {
                        canvas.draw_image(
                            img,
                            ((ox + x) * scale).round() as i32,
                            ((oy + y) * scale).round() as i32,
                        );
                    }
                }
                PageItem::Rule { x, y, width: w } => {
                    let thickness = scale.max(1.0);
                    canvas.fill_rect(
                        (ox + x) * scale,
                        (oy + y) * scale,
                        w * scale,
                        thickness,
                        theme.rule,
                    );
                }
            }
        }
        for mark in marks.iter().filter(|m| m.style == MarkStyle::Underline) {
            let thickness = (1.6 * scale).round().max(1.0);
            for r in &mark.rects {
                // Just under the baseline: most of the box is above it.
                let y = (r.y + r.h * 0.86) * scale;
                canvas.fill_rect(r.x * scale, y, r.w * scale, thickness, mark.color);
            }
        }
        for mark in marks.iter().filter(|m| m.style == MarkStyle::Dot) {
            for r in &mark.rects {
                canvas.fill_circle(
                    (r.x + r.w / 2.0) * scale,
                    (r.y + r.h / 2.0) * scale,
                    r.w.min(r.h) / 2.0 * scale,
                    mark.color,
                );
            }
        }
        canvas.finish()
    }

    fn draw_run(
        &mut self,
        canvas: &mut Canvas,
        run: &parley::GlyphRun<'_, livre_layout::Brush>,
        (origin_x, origin_y): (f32, f32),
        scale: f32,
        color: [u8; 4],
        hyphen: bool,
    ) {
        let r = run.run();
        let font = r.font();
        let Some(font_ref) = FontRef::from_index(font.data.as_ref(), font.index as usize) else {
            return;
        };
        let ppem = r.font_size() * scale;
        let coords: Vec<i16> = r.normalized_coords().iter().map(|c| c.to_bits()).collect();
        let coords_hash = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            coords.hash(&mut h);
            h.finish()
        };
        let synthesis = r.synthesis();
        let embolden = synthesis.embolden();
        let skew = synthesis.skew().unwrap_or(0.0);

        let mut scaler = self
            .scaler
            .builder(font_ref)
            .size(ppem)
            .hint(false)
            .normalized_coords(coords.iter().copied())
            .build();

        let mut glyphs: Vec<(u32, f32, f32)> =
            run.positioned_glyphs().map(|g| (g.id, g.x, g.y)).collect();
        // Hang the hyphen just past the last glyph, so justified lines keep a
        // straight right edge optically.
        if hyphen && let Some(g) = run.positioned_glyphs().last() {
            let charmap = font_ref.charmap();
            let id = match charmap.map('\u{2010}') {
                0 => charmap.map('-'),
                id => id,
            };
            if id != 0 {
                glyphs.push((id as u32, g.x + g.advance, g.y));
            }
        }
        for (id, x, y) in glyphs {
            let g = Glyph { id, x, y };
            let gx = origin_x + g.x * scale;
            let gy = origin_y + g.y * scale;
            let px = gx.floor();
            let py = gy.round();
            let subpx = ((gx - px) * 4.0).floor().clamp(0.0, 3.0) as u8;
            let key = GlyphKey {
                font: font.data.id(),
                index: font.index,
                glyph: g.id,
                size: (ppem * 8.0).round() as u32,
                coords: coords_hash,
                subpx,
                embolden,
                skew: skew.to_bits(),
            };
            let image = self.glyphs.entry(key).or_insert_with(|| {
                let mut render = Render::new(&[
                    Source::ColorOutline(0),
                    Source::ColorBitmap(StrikeWith::BestFit),
                    Source::Outline,
                ]);
                render
                    .format(Format::Alpha)
                    .offset(Vector::new(subpx as f32 / 4.0, 0.0));
                if embolden {
                    render.embolden(ppem / 40.0);
                }
                if skew != 0.0 {
                    render.transform(Some(Transform::skew(
                        Angle::from_degrees(skew),
                        Angle::from_degrees(0.0),
                    )));
                }
                render.render(&mut scaler, g.id as u16)
            });
            if let Some(image) = image {
                canvas.draw_glyph(image, px as i32, py as i32, color);
            }
        }
    }
}

struct Glyph {
    id: u32,
    x: f32,
    y: f32,
}

fn decode_resized(bytes: Vec<u8>, w: u32, h: u32) -> Option<image::RgbaImage> {
    let img = image::load_from_memory(&bytes).ok()?;
    Some(image::imageops::resize(
        &img.to_rgba8(),
        w,
        h,
        image::imageops::FilterType::CatmullRom,
    ))
}

/// An opaque RGBA8 canvas.
struct Canvas {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(width: u32, height: u32, background: [u8; 4]) -> Self {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            rgba.extend_from_slice(&[background[0], background[1], background[2], 255]);
        }
        Self {
            width,
            height,
            rgba,
        }
    }

    fn finish(self) -> RenderedPage {
        RenderedPage {
            width: self.width,
            height: self.height,
            rgba: self.rgba,
        }
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, color: [u8; 3], alpha: u32) {
        if alpha == 0 || x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let i = ((y as u32 * self.width + x as u32) * 4) as usize;
        let px = &mut self.rgba[i..i + 3];
        for c in 0..3 {
            let dst = px[c] as u32;
            px[c] = ((color[c] as u32 * alpha + dst * (255 - alpha) + 127) / 255) as u8;
        }
    }

    /// A rounded, soft-edged stroke of ink. On light paper it multiplies, as
    /// ink does (the paper's own colour stays in it); on dark pages, where
    /// that would vanish, it glows on top.
    fn fill_ink(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: [u8; 4]) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let radius = radius.min(w / 2.0).min(h / 2.0);
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        let (x0, x1) = (x.floor().max(0.0) as u32, (x + w).ceil().max(0.0) as u32);
        let (y0, y1) = (y.floor().max(0.0) as u32, (y + h).ceil().max(0.0) as u32);
        for py in y0..y1.min(self.height) {
            for px in x0..x1.min(self.width) {
                // Distance to the rounded rectangle's edge gives the coverage.
                let dx = (px as f32 + 0.5 - cx).abs() - (w / 2.0 - radius);
                let dy = (py as f32 + 0.5 - cy).abs() - (h / 2.0 - radius);
                let outside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
                let alpha = (0.5 - outside).clamp(0.0, 1.0) * f32::from(color[3]);
                let i = ((py * self.width + px) * 4) as usize;
                let under = &self.rgba[i..i + 3];
                let luma = under.iter().map(|&c| u32::from(c)).sum::<u32>() / 3;
                let ink: [u8; 3] = std::array::from_fn(|c| {
                    if luma < 128 {
                        color[c]
                    } else {
                        (u32::from(color[c]) * u32::from(under[c]) / 255) as u8
                    }
                });
                self.blend(px as i32, py as i32, ink, alpha.round() as u32);
            }
        }
    }

    fn draw_glyph(&mut self, image: &GlyphImage, x: i32, y: i32, color: [u8; 4]) {
        let p = image.placement;
        let left = x + p.left;
        let top = y - p.top;
        let w = p.width as usize;
        match image.content {
            Content::Mask => {
                for row in 0..p.height as usize {
                    for col in 0..w {
                        let a = image.data[row * w + col] as u32 * color[3] as u32 / 255;
                        self.blend(
                            left + col as i32,
                            top + row as i32,
                            [color[0], color[1], color[2]],
                            a,
                        );
                    }
                }
            }
            Content::Color => {
                for row in 0..p.height as usize {
                    for col in 0..w {
                        let i = (row * w + col) * 4;
                        let px = &image.data[i..i + 4];
                        self.blend(
                            left + col as i32,
                            top + row as i32,
                            [px[0], px[1], px[2]],
                            px[3] as u32,
                        );
                    }
                }
            }
            Content::SubpixelMask => {}
        }
    }

    fn draw_image(&mut self, img: &image::RgbaImage, x: i32, y: i32) {
        for (col, row, px) in img.enumerate_pixels() {
            self.blend(
                x + col as i32,
                y + row as i32,
                [px[0], px[1], px[2]],
                px[3] as u32,
            );
        }
    }

    /// An anti-aliased disc.
    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: [u8; 4]) {
        let (x0, x1) = ((cx - radius).floor() as i32, (cx + radius).ceil() as i32);
        let (y0, y1) = ((cy - radius).floor() as i32, (cy + radius).ceil() as i32);
        for py in y0..=y1 {
            for px in x0..=x1 {
                let d = ((px as f32 + 0.5 - cx).powi(2) + (py as f32 + 0.5 - cy).powi(2)).sqrt();
                let cover = (radius + 0.5 - d).clamp(0.0, 1.0);
                let alpha = (cover * color[3] as f32).round() as u32;
                self.blend(px, py, [color[0], color[1], color[2]], alpha);
            }
        }
    }

    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
        let (x0, y0) = (x.round() as i32, y.round() as i32);
        let (x1, y1) = (
            (x + w).round() as i32,
            (y + h).round().max(y0 as f32 + 1.0) as i32,
        );
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend(px, py, [color[0], color[1], color[2]], color[3] as u32);
            }
        }
    }
}

/// The colour an RGBA picture is remembered by: its strongest hue, not the
/// average, which is a dull grey or brown for most covers. Pictures with
/// (almost) no colour give their average. `None`: no pixels.
pub fn main_colour(rgba: &[u8]) -> Option<[u8; 3]> {
    const HUES: usize = 12;
    // Colour sums and weight, for each hue and for everything.
    let mut hues = [([0.0f32; 3], 0.0f32); HUES];
    let (mut all, mut n) = ([0.0f32; 3], 0.0f32);
    for p in rgba.as_chunks::<4>().0.iter().step_by(17) {
        let c = [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])];
        n += 1.0;
        (0..3).for_each(|i| all[i] += c[i]);
        let max = c[0].max(c[1]).max(c[2]);
        let chroma = max - c[0].min(c[1]).min(c[2]);
        if chroma < 40.0 {
            continue;
        }
        let sixth = if max == c[0] {
            (c[1] - c[2]) / chroma
        } else if max == c[1] {
            2.0 + (c[2] - c[0]) / chroma
        } else {
            4.0 + (c[0] - c[1]) / chroma
        };
        // Half a step on, so that pure red is in the middle of its hue.
        let hue = ((sixth.rem_euclid(6.0) * 2.0 + 0.5) as usize) % HUES;
        let weight = (chroma / 255.0).powi(2);
        (0..3).for_each(|i| hues[hue].0[i] += c[i] * weight);
        hues[hue].1 += weight;
    }
    if n == 0.0 {
        return None;
    }
    let (sum, weight) = hues.into_iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let (sum, weight) = if weight > 0.01 * n {
        (sum, weight)
    } else {
        (all, n)
    };
    Some(sum.map(|v| (v / weight).round() as u8))
}

/// An RGBA picture made smaller to fill `width` × `height`, cutting off evenly
/// what doesn't fit. Every pixel counts towards the result, unlike when the
/// GPU shrinks it. `None`: the picture is no larger than that.
pub fn shrink_to_fill(rgba: &[u8], w: u32, h: u32, width: u32, height: u32) -> Option<Vec<u8>> {
    use image::imageops;
    if width == 0 || height == 0 || width >= w || height >= h {
        return None;
    }
    let full: image::ImageBuffer<image::Rgba<u8>, &[u8]> =
        image::ImageBuffer::from_raw(w, h, rgba)?;
    let scale = (w as f32 / width as f32).min(h as f32 / height as f32);
    let part_w = ((width as f32 * scale).round() as u32).clamp(1, w);
    let part_h = ((height as f32 * scale).round() as u32).clamp(1, h);
    let part = imageops::crop_imm(&full, (w - part_w) / 2, (h - part_h) / 2, part_w, part_h);
    let small = imageops::resize(&*part, width, height, imageops::FilterType::CatmullRom);
    Some(small.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use livre_layout::{LayoutEngine, ReadingStyle, Resources, Viewport};

    struct NoResources;
    impl Resources for NoResources {
        fn resolve(&self, _: &str, href: &str) -> String {
            href.into()
        }
        fn stylesheet(&self, _: &str) -> Option<String> {
            None
        }
        fn image_size(&self, _: &str) -> Option<(u32, u32)> {
            None
        }
    }

    #[test]
    fn renders_ink_on_the_page() {
        let chapter = LayoutEngine::new().layout_chapter(
            "<html><body><h1>Title</h1><p>Some words to draw on the page.</p></body></html>",
            "c.xhtml",
            &NoResources,
            &ReadingStyle::default(),
            Viewport {
                width: 400.0,
                height: 300.0,
            },
        );
        let theme = Theme {
            background: [255, 255, 255, 255],
            text: [0, 0, 0, 255],
            link: [0, 0, 255, 255],
            rule: [128, 128, 128, 255],
        };
        let page = PageRenderer::new().render(&chapter, 0, 2.0, &theme, &|_| None);
        assert_eq!((page.width, page.height), (800, 600));
        assert_eq!(page.rgba.len(), 800 * 600 * 4);
        let dark = page.rgba.chunks(4).filter(|p| p[0] < 100).count();
        assert!(dark > 500, "expected glyph ink, found {dark} dark pixels");
        // Margins stay clean.
        assert!(page.rgba[..800 * 4 * 20].chunks(4).all(|p| p[0] == 255));
    }

    #[test]
    fn main_colour_is_the_strongest_not_the_average() {
        // Mostly white, a red block, some black: like many covers.
        let mut px = [255u8; 4].repeat(700);
        px.extend([228, 23, 54, 255].repeat(200));
        px.extend([0, 0, 0, 255].repeat(100));
        assert_eq!(main_colour(&px), Some([228, 23, 54]));
        assert_eq!(main_colour(&[90, 90, 90, 255].repeat(50)), Some([90; 3]));
        assert_eq!(main_colour(&[]), None);
    }
}
