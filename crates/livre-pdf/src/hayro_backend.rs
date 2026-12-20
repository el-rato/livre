//! The pure-Rust backend: hayro parses and rasterises.

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

use crate::{OutlineEntry, PageImage, PdfBackend, PdfError, PdfInfo, Result, outline, text};

/// Largest side of a rendered page, in pixels (hayro's limit is u16).
const MAX_SIDE: f32 = 16_000.0;

pub struct HayroBackend {
    pdf: Pdf,
    settings: InterpreterSettings,
}

impl HayroBackend {
    pub fn new(data: Vec<u8>) -> Result<Self> {
        let pdf = Pdf::new(data).map_err(|err| match err {
            LoadPdfError::Decryption(_) => PdfError::Encrypted,
            LoadPdfError::Invalid => PdfError::Invalid,
        })?;
        Ok(Self {
            pdf,
            settings: InterpreterSettings::default(),
        })
    }
}

impl PdfBackend for HayroBackend {
    fn name(&self) -> &'static str {
        "hayro"
    }

    fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    fn page_size(&self, page: usize) -> Result<(f32, f32)> {
        let page = self
            .pdf
            .pages()
            .get(page)
            .ok_or(PdfError::NoSuchPage(page))?;
        Ok(page.render_dimensions())
    }

    fn render(&self, index: usize, scale: f32) -> Result<PageImage> {
        let pages = self.pdf.pages();
        let page = pages.get(index).ok_or(PdfError::NoSuchPage(index))?;
        let (w, h) = page.render_dimensions();
        // hayro truncates the pixmap size; aim a hair over whole pixels.
        let scale = scale.min(MAX_SIDE / w.max(h).max(1.0));
        let (sx, sy) = (
            whole_pixels(w, scale) / w.max(1.0),
            whole_pixels(h, scale) / h.max(1.0),
        );
        // A cache per render: it borrows the page, so it can't outlive this
        // call. Fonts get parsed again per page; fine at reading speed.
        let cache = RenderCache::new();
        let pixmap = hayro::render(
            page,
            &cache,
            &self.settings,
            &RenderSettings::default(),
            &PixmapSettings {
                x_scale: sx,
                y_scale: sy,
                bg_color: WHITE,
            },
        );
        let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
        // Opaque white paper underneath, so premultiplied equals straight.
        let rgba = pixmap.data_as_u8_slice().to_vec();
        Ok(PageImage {
            width,
            height,
            rgba,
        })
    }

    fn info(&self) -> PdfInfo {
        let meta = self.pdf.metadata();
        PdfInfo {
            title: meta.title.as_deref().and_then(text::decode_clean),
            author: meta.author.as_deref().and_then(text::decode_clean),
        }
    }

    fn outline(&self) -> Vec<OutlineEntry> {
        outline::read(&self.pdf)
    }
}

/// `len * scale` rounded to whole pixels, nudged so truncation keeps it.
fn whole_pixels(len: f32, scale: f32) -> f32 {
    (len * scale).round().max(1.0) + 0.25
}
