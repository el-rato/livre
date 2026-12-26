//! PDF documents for Livre, behind a [`PdfBackend`] trait.
//!
//! Two backends: [`PdfiumBackend`] (Chromium's engine, loaded from a DLL the
//! app provides via [`pdfium::init`]) renders best and is preferred when
//! loaded; [`HayroBackend`] (pure Rust) is always there and takes over when
//! PDFium is missing or can't open a file.
//!
//! Like the other format crates, this one knows nothing about the UI or the
//! database.

pub mod figures;
mod hayro_backend;
mod outline;
pub mod pdfium;
mod pdfium_backend;
pub mod reflow;
mod text;
pub mod words;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

use std::path::Path;

pub use hayro_backend::HayroBackend;
pub use pdfium_backend::PdfiumBackend;

#[derive(Debug, thiserror::Error)]
pub enum PdfError {
    #[error("could not read the file: {0}")]
    Io(#[from] std::io::Error),
    #[error("this PDF is password-protected")]
    Encrypted,
    #[error("this file is not a readable PDF")]
    Invalid,
    #[error("the PDF has no pages")]
    NoPages,
    #[error("page {0} does not exist")]
    NoSuchPage(usize),
    #[error("this PDF engine can't read text")]
    NoText,
}

pub type Result<T> = std::result::Result<T, PdfError>;

/// Document information from the PDF's Info dictionary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PdfInfo {
    pub title: Option<String>,
    pub author: Option<String>,
}

/// One entry of the document outline ("bookmarks"), flattened in reading
/// order. `page` is `None` when the entry points nowhere we understand.
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineEntry {
    pub title: String,
    pub depth: usize,
    pub page: Option<usize>,
}

/// A rendered page: tightly packed RGBA, straight alpha (always opaque).
#[derive(Clone)]
pub struct PageImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// One character of a page's text, in reading order as the PDF stores it.
/// Boxes are in points with the origin at the page's top left.
#[derive(Clone, Debug, PartialEq)]
pub struct Glyph {
    pub ch: char,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    /// Font size in points, after the text matrix.
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    /// From a monospaced font (code, usually).
    pub mono: bool,
    /// Made up by the engine (a space or line break it inferred).
    pub generated: bool,
}

/// A PDF engine. Page sizes are in PDF points (1/72 inch), after rotation and
/// cropping, so they describe the page as the reader sees it.
pub trait PdfBackend: Send {
    /// Short name for logs and Book Info ("hayro", "pdfium").
    fn name(&self) -> &'static str;
    fn page_count(&self) -> usize;
    fn page_size(&self, page: usize) -> Result<(f32, f32)>;
    /// Render `page` with `scale` device pixels per point onto white paper.
    fn render(&self, page: usize, scale: f32) -> Result<PageImage>;
    fn info(&self) -> PdfInfo;
    fn outline(&self) -> Vec<OutlineEntry>;
    /// The page's text, character by character.
    fn glyphs(&self, _page: usize) -> Result<Vec<Glyph>> {
        Err(PdfError::NoText)
    }
}

/// An open PDF: a backend plus what the reader asks for often.
pub struct PdfDocument {
    backend: Box<dyn PdfBackend>,
    sizes: Vec<(f32, f32)>,
}

impl PdfDocument {
    pub fn open(path: &Path) -> Result<Self> {
        let data = std::fs::read(path)?;
        Self::from_bytes(data)
    }

    /// Open with PDFium when it's loaded, else (or if PDFium refuses the
    /// file) with hayro.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        if pdfium::available() {
            match PdfiumBackend::new(data.clone()).and_then(|b| Self::with_backend(Box::new(b))) {
                Ok(doc) => return Ok(doc),
                Err(PdfError::Encrypted) => return Err(PdfError::Encrypted),
                Err(err) => tracing::info!(%err, "PDFium couldn't open this PDF; trying hayro"),
            }
        }
        Self::with_backend(Box::new(HayroBackend::new(data)?))
    }

    pub fn with_backend(backend: Box<dyn PdfBackend>) -> Result<Self> {
        let count = backend.page_count();
        if count == 0 {
            return Err(PdfError::NoPages);
        }
        let sizes = (0..count)
            .map(|i| backend.page_size(i).unwrap_or((612.0, 792.0)))
            .collect();
        Ok(Self { backend, sizes })
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    pub fn page_count(&self) -> usize {
        self.sizes.len()
    }

    /// Page size in points.
    pub fn page_size(&self, page: usize) -> Option<(f32, f32)> {
        self.sizes.get(page).copied()
    }

    pub fn render(&self, page: usize, scale: f32) -> Result<PageImage> {
        if page >= self.sizes.len() {
            return Err(PdfError::NoSuchPage(page));
        }
        self.backend.render(page, scale)
    }

    /// Render `page` to fit inside `width` × `height` device pixels.
    pub fn render_to_fit(&self, page: usize, width: u32, height: u32) -> Result<PageImage> {
        let (w, h) = self.page_size(page).ok_or(PdfError::NoSuchPage(page))?;
        let scale = (width as f32 / w).min(height as f32 / h);
        self.render(page, scale.max(0.01))
    }

    pub fn info(&self) -> PdfInfo {
        self.backend.info()
    }

    pub fn outline(&self) -> Vec<OutlineEntry> {
        self.backend.outline()
    }

    pub fn glyphs(&self, page: usize) -> Result<Vec<Glyph>> {
        if page >= self.sizes.len() {
            return Err(PdfError::NoSuchPage(page));
        }
        self.backend.glyphs(page)
    }
}

/// What the library needs from a PDF file.
#[derive(Clone, Debug)]
pub struct PdfMetadata {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub page_count: usize,
    /// The first page as a PNG, about 720 px tall.
    pub cover_png: Option<Vec<u8>>,
}

/// Title, authors, page count and a first-page cover.
pub fn read_metadata(path: &Path) -> Result<PdfMetadata> {
    let doc = PdfDocument::open(path)?;
    let info = doc.info();
    let cover_png = match doc.render_to_fit(0, 960, 1440) {
        // A blank first page makes a worse cover than the generated one.
        Ok(page) if is_blank(&page) => None,
        Ok(page) => encode_png(&page),
        Err(err) => {
            tracing::warn!(?path, %err, "could not render the PDF cover");
            None
        }
    };
    Ok(PdfMetadata {
        title: info.title,
        authors: info.author.map(split_authors).unwrap_or_default(),
        page_count: doc.page_count(),
        cover_png,
    })
}

/// "A. Writer; B. Writer" or "A. Writer and B. Writer" → two authors.
fn split_authors(author: String) -> Vec<String> {
    author
        .split([';', '&'])
        .flat_map(|part| part.split(" and "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a rendered page is (nearly) one flat colour.
fn is_blank(page: &PageImage) -> bool {
    let (pixels, _) = page.rgba.as_chunks::<4>();
    let Some(first) = pixels.first() else {
        return true;
    };
    pixels
        .iter()
        .step_by(7)
        .all(|px| px.iter().zip(first).all(|(a, b)| a.abs_diff(*b) <= 6))
}

pub(crate) fn encode_png(page: &PageImage) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, page.width, page.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&page.rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

#[cfg(test)]
mod tests;
