//! Pictures on a page, and the whole-book reflow that uses them.
//!
//! A figure is whatever ink is left once the text is blanked out: images,
//! diagrams, charts. We render the page at 1 px per point, paint over every
//! glyph box, and group the remaining ink into horizontal bands. Tables
//! (from the text layout) join them, so they keep their columns.

use crate::reflow::{
    PageFigure, PageText, Reflowed, Region, arrange, has_text, page_lines, reflow,
};
use crate::{PageImage, PdfDocument, encode_png};

/// Rendered figures are this many pixels per point: crisp at large sizes.
const FIGURE_SCALE: f32 = 3.0;
/// Bands of ink closer than this (points) are one figure.
const BAND_GAP: usize = 6;
/// Pages checked for text before reflowing a whole book.
const TEXT_SAMPLES: usize = 8;

/// A reflowed book and the pictures its chapters refer to
/// (paths relative to the book root, e.g. `OEBPS/images/p3-0.png`).
pub struct ReflowedBook {
    pub text: Reflowed,
    pub images: Vec<(String, Vec<u8>)>,
}

fn is_ink(px: &[u8; 4]) -> bool {
    px[0].min(px[1]).min(px[2]) < 200
}

/// The figures and tables on `page`, in points.
pub fn figure_regions(doc: &PdfDocument, page: usize, text: &PageText) -> Vec<Region> {
    let (lines, tables) = arrange(page_lines(page, text));
    let Ok(img) = doc.render(page, 1.0) else {
        return tables;
    };
    let (w, h) = (img.width as usize, img.height as usize);
    let sx = img.width as f32 / text.width.max(1.0);
    let sy = img.height as f32 / text.height.max(1.0);
    let mut rgba = img.rgba;
    // Blank out text (but not table text: tables are kept whole anyway).
    for g in &text.glyphs {
        let (cx, cy) = ((g.x0 + g.x1) / 2.0, (g.y0 + g.y1) / 2.0);
        if g.ch.is_whitespace() || tables.iter().any(|t| t.contains(cx, cy)) {
            continue;
        }
        let x0 = ((g.x0 - 0.8) * sx).floor().max(0.0) as usize;
        let x1 = (((g.x1 + 0.8) * sx).ceil() as usize).min(w);
        let y0 = ((g.y0 - 0.8) * sy).floor().max(0.0) as usize;
        let y1 = (((g.y1 + 0.8) * sy).ceil() as usize).min(h);
        for y in y0..y1 {
            rgba[(y * w + x0) * 4..(y * w + x1.max(x0)) * 4].fill(255);
        }
    }
    let px = rgba.as_chunks::<4>().0;
    let busy: Vec<bool> = (0..h)
        .map(|y| px[y * w..(y + 1) * w].iter().filter(|p| is_ink(p)).count() >= 2)
        .collect();
    let mut regions: Vec<Region> = Vec::new();
    let mut y = 0;
    while y < h {
        if !busy[y] {
            y += 1;
            continue;
        }
        let start = y;
        let mut end = y;
        let mut quiet = 0;
        while y < h && quiet <= BAND_GAP {
            if busy[y] {
                end = y;
                quiet = 0;
            } else {
                quiet += 1;
            }
            y += 1;
        }
        let (mut x0, mut x1) = (w, 0);
        for row in start..=end {
            for (x, p) in px[row * w..(row + 1) * w].iter().enumerate() {
                if is_ink(p) {
                    x0 = x0.min(x);
                    x1 = x1.max(x + 1);
                }
            }
        }
        let r = Region {
            x0: x0 as f32 / sx,
            y0: start as f32 / sy,
            x1: x1 as f32 / sx,
            y1: (end + 1) as f32 / sy,
        };
        // Rules and specks aren't figures.
        if r.y1 - r.y0 >= 20.0 && r.x1 - r.x0 >= 30.0 {
            regions.push(r);
        }
    }
    // A picture behind the whole page (a scan with a text layer) isn't a
    // figure; on a page without text (a cover, a plate) it's the page.
    let page_area = text.width * text.height;
    let has_words = text
        .glyphs
        .iter()
        .filter(|g| g.ch.is_alphanumeric())
        .count()
        >= 20;
    if has_words {
        regions.retain(|r| (r.x1 - r.x0) * (r.y1 - r.y0) < page_area * 0.7);
    }
    // A shaded or framed box of running text (a note, a sidebar) stays
    // text; a figure's own words are short labels.
    regions.retain(|r| {
        let inside = lines.iter().filter(|l| {
            let (x, y) = ((l.x0 + l.x1) / 2.0, (l.top + l.bottom) / 2.0);
            r.contains(x, y)
        });
        let (mut long, mut all, mut long_lines) = (0usize, 0usize, 0usize);
        for l in inside {
            all += l.chars;
            if l.chars >= 40 {
                long += l.chars;
                long_lines += 1;
            }
        }
        !(long_lines >= 2 && long * 10 >= all * 6)
    });
    regions.extend(tables);
    // Merge overlaps (a table next to a drawn frame, say).
    let mut merged: Vec<Region> = Vec::new();
    for r in regions {
        let mut r = r;
        while let Some(i) = merged.iter().position(|m| m.overlaps(&r)) {
            r = r.union(&merged.swap_remove(i));
        }
        merged.push(r);
    }
    merged.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    let pad = 3.0;
    merged
        .into_iter()
        .map(|r| Region {
            x0: (r.x0 - pad).max(0.0),
            y0: (r.y0 - pad).max(0.0),
            x1: (r.x1 + pad).min(text.width),
            y1: (r.y1 + pad).min(text.height),
        })
        .collect()
}

/// `region` of `page` as a PNG.
pub fn crop_png(doc: &PdfDocument, page: usize, region: Region) -> Option<Vec<u8>> {
    let img = doc.render(page, FIGURE_SCALE).ok()?;
    let (pw, ph) = doc.page_size(page)?;
    let sx = img.width as f32 / pw;
    let sy = img.height as f32 / ph;
    let x0 = (region.x0 * sx).floor().max(0.0) as u32;
    let y0 = (region.y0 * sy).floor().max(0.0) as u32;
    let x1 = ((region.x1 * sx).ceil() as u32).min(img.width);
    let y1 = ((region.y1 * sy).ceil() as u32).min(img.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (cw, ch) = (x1 - x0, y1 - y0);
    let mut rgba = Vec::with_capacity((cw * ch * 4) as usize);
    for y in y0..y1 {
        let row = ((y * img.width + x0) * 4) as usize;
        rgba.extend_from_slice(&img.rgba[row..row + (cw * 4) as usize]);
    }
    encode_png(&PageImage {
        width: cw,
        height: ch,
        rgba,
    })
}

/// Reflow a whole PDF: text, figures and tables. `None` when the PDF has
/// too little text (a scan) or the backend can't read text.
pub fn reflow_document(doc: &PdfDocument, title: &str) -> Option<ReflowedBook> {
    let count = doc.page_count();
    let read = |i: usize| -> Option<PageText> {
        let (width, height) = doc.page_size(i)?;
        Some(PageText {
            width,
            height,
            glyphs: doc.glyphs(i).ok()?,
            figures: Vec::new(),
        })
    };
    // Scans have no text: don't read the whole book to find that out.
    let picks = TEXT_SAMPLES.min(count);
    let sample: Vec<PageText> = (0..picks).filter_map(|k| read(k * count / picks)).collect();
    if sample.is_empty() || !has_text(&sample) {
        return None;
    }
    let mut images = Vec::new();
    let mut pages = Vec::with_capacity(count);
    for i in 0..count {
        let mut text = read(i).unwrap_or_default();
        for (k, r) in figure_regions(doc, i, &text).into_iter().enumerate() {
            let Some(png) = crop_png(doc, i, r) else {
                continue;
            };
            let name = format!("images/p{i}-{k}.png");
            images.push((format!("OEBPS/{name}"), png));
            text.figures.push(PageFigure {
                region: r,
                src: name,
            });
        }
        pages.push(text);
    }
    Some(ReflowedBook {
        text: reflow(&pages, &doc.outline(), title),
        images,
    })
}
