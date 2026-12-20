//! The PDFium backend: Chromium's PDF engine, loaded from a DLL at runtime.
//!
//! PDFium documents can't move between threads, and PDFium itself isn't
//! thread-safe, so one service thread owns the library and every document.
//! [`PdfiumBackend`] is a handle that sends it jobs and waits for the answer.
//! Page sizes, info and the outline are read once at open, so only renders
//! go through the channel.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};

use pdfium_render::prelude::*;

use crate::{Glyph, OutlineEntry, PageImage, PdfBackend, PdfError, PdfInfo, Result, text};

/// Largest side of a rendered page, in pixels.
const MAX_SIDE: f32 = 16_000.0;
const MAX_OUTLINE: usize = 10_000;
const MAX_DEPTH: usize = 32;

static SERVICE: OnceLock<Sender<Job>> = OnceLock::new();

/// Load PDFium from `dll` and start its thread. Call once at startup; after
/// that [`crate::PdfDocument`] prefers PDFium. Later calls are ignored.
pub fn init(dll: &Path) -> std::result::Result<(), String> {
    if SERVICE.get().is_some() {
        return Ok(());
    }
    let bindings = Pdfium::bind_to_library(dll).map_err(|e| e.to_string())?;
    let (tx, rx) = channel::<Job>();
    std::thread::Builder::new()
        .name("pdfium".into())
        .spawn(move || serve(Pdfium::new(bindings), rx))
        .map_err(|e| e.to_string())?;
    // A race between two inits would only leave one idle thread behind.
    let _ = SERVICE.set(tx);
    Ok(())
}

/// Whether [`init`] succeeded.
pub fn available() -> bool {
    SERVICE.get().is_some()
}

struct Opened {
    id: u64,
    sizes: Vec<(f32, f32)>,
    info: PdfInfo,
    outline: Vec<OutlineEntry>,
}

enum Job {
    Open(Vec<u8>, Sender<Result<Opened>>),
    Render(u64, usize, f32, Sender<Result<PageImage>>),
    Glyphs(u64, usize, Sender<Result<Vec<Glyph>>>),
    Close(u64),
}

fn serve(pdfium: Pdfium, jobs: std::sync::mpsc::Receiver<Job>) {
    // The documents borrow the library for as long as the thread runs.
    let pdfium: &'static Pdfium = Box::leak(Box::new(pdfium));
    let mut docs: HashMap<u64, PdfDocument<'static>> = HashMap::new();
    let mut next_id = 0u64;
    for job in jobs {
        match job {
            Job::Open(bytes, reply) => {
                let result = pdfium
                    .load_pdf_from_byte_vec(bytes, None)
                    .map_err(open_error)
                    .map(|doc| {
                        next_id += 1;
                        let opened = Opened {
                            id: next_id,
                            sizes: page_sizes(&doc),
                            info: info(&doc),
                            outline: outline(&doc),
                        };
                        docs.insert(next_id, doc);
                        opened
                    });
                let _ = reply.send(result);
            }
            Job::Render(id, page, scale, reply) => {
                let result = match docs.get(&id) {
                    Some(doc) => render(doc, page, scale),
                    None => Err(PdfError::Invalid),
                };
                let _ = reply.send(result);
            }
            Job::Glyphs(id, page, reply) => {
                let result = match docs.get(&id) {
                    Some(doc) => glyphs(doc, page),
                    None => Err(PdfError::Invalid),
                };
                let _ = reply.send(result);
            }
            Job::Close(id) => {
                docs.remove(&id);
            }
        }
    }
}

fn open_error(err: PdfiumError) -> PdfError {
    match err {
        PdfiumError::PdfiumLibraryInternalError(
            PdfiumInternalError::PasswordError | PdfiumInternalError::SecurityError,
        ) => PdfError::Encrypted,
        _ => PdfError::Invalid,
    }
}

fn page_sizes(doc: &PdfDocument) -> Vec<(f32, f32)> {
    let pages = doc.pages();
    (0..pages.len())
        .map(|i| {
            pages
                .get(i)
                .map(|p| (p.width().value, p.height().value))
                .unwrap_or((612.0, 792.0))
        })
        .collect()
}

fn info(doc: &PdfDocument) -> PdfInfo {
    let tag = |t| {
        doc.metadata()
            .get(t)
            .and_then(|tag| text::clean(tag.value()))
    };
    PdfInfo {
        title: tag(PdfDocumentMetadataTagType::Title),
        author: tag(PdfDocumentMetadataTagType::Author),
    }
}

fn outline(doc: &PdfDocument) -> Vec<OutlineEntry> {
    let mut out = Vec::new();
    if let Some(root) = doc.bookmarks().root() {
        walk(Some(root), 0, &mut out);
    }
    out
}

/// Depth-first over first-child / next-sibling, with the same limits as the
/// hayro reader (PDFium itself guards against cycles).
fn walk(mut node: Option<PdfBookmark>, depth: usize, out: &mut Vec<OutlineEntry>) {
    while let Some(mark) = node {
        if out.len() >= MAX_OUTLINE {
            return;
        }
        if let Some(title) = mark.title().as_deref().and_then(text::clean) {
            let page = mark
                .destination()
                .and_then(|d| d.page_index().ok())
                .and_then(|i| usize::try_from(i).ok());
            out.push(OutlineEntry { title, depth, page });
        }
        if depth + 1 < MAX_DEPTH {
            walk(mark.first_child(), depth + 1, out);
        }
        node = mark.next_sibling();
    }
}

fn render(doc: &PdfDocument, index: usize, scale: f32) -> Result<PageImage> {
    let page_index = PdfPageIndex::try_from(index).map_err(|_| PdfError::NoSuchPage(index))?;
    let page = doc
        .pages()
        .get(page_index)
        .map_err(|_| PdfError::NoSuchPage(index))?;
    let (w, h) = (page.width().value.max(1.0), page.height().value.max(1.0));
    let scale = scale.min(MAX_SIDE / w.max(h));
    let px = |len: f32| ((len * scale).round() as i32).max(1);
    let config = PdfRenderConfig::new()
        .set_fixed_size(px(w), px(h))
        .set_clear_color(PdfColor::WHITE)
        .render_form_data(true)
        .render_annotations(true);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|_| PdfError::Invalid)?;
    Ok(PageImage {
        width: bitmap.width() as u32,
        height: bitmap.height() as u32,
        rgba: bitmap.as_rgba_bytes(),
    })
}

fn glyphs(doc: &PdfDocument, index: usize) -> Result<Vec<Glyph>> {
    let page_index = PdfPageIndex::try_from(index).map_err(|_| PdfError::NoSuchPage(index))?;
    let page = doc
        .pages()
        .get(page_index)
        .map_err(|_| PdfError::NoSuchPage(index))?;
    let height = page.height().value;
    let text = page.text().map_err(|_| PdfError::NoText)?;
    let chars = text.chars();
    let mut out = Vec::with_capacity(chars.len());
    for c in chars.iter() {
        let Some(ch) = c.unicode_char() else { continue };
        let Ok(b) = c.loose_bounds() else { continue };
        let bold = matches!(
            c.font_weight(),
            Some(
                PdfFontWeight::Weight600
                    | PdfFontWeight::Weight700Bold
                    | PdfFontWeight::Weight800
                    | PdfFontWeight::Weight900
            )
        ) || c.font_is_bold_reenforced();
        out.push(Glyph {
            ch,
            x0: b.left().value,
            y0: height - b.top().value,
            x1: b.right().value,
            y1: height - b.bottom().value,
            size: c.scaled_font_size().value,
            bold,
            italic: c.font_is_italic(),
            mono: c.font_is_fixed_pitch() || is_mono_name(&c.font_name()),
            generated: c.is_generated().unwrap_or(false),
        });
    }
    Ok(out)
}

/// Subset fonts often drop the fixed-pitch flag; their names keep it.
fn is_mono_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "mono",
        "courier",
        "consol",
        "code",
        "menlo",
        "typewriter",
        "fixed",
    ]
    .iter()
    .any(|k| n.contains(k))
}

pub struct PdfiumBackend {
    service: Sender<Job>,
    id: u64,
    sizes: Vec<(f32, f32)>,
    info: PdfInfo,
    outline: Vec<OutlineEntry>,
}

impl PdfiumBackend {
    /// Open `data` with PDFium. Fails with [`PdfError::Invalid`] when PDFium
    /// isn't loaded (see [`init`]).
    pub fn new(data: Vec<u8>) -> Result<Self> {
        let service = SERVICE.get().ok_or(PdfError::Invalid)?.clone();
        let (tx, rx) = channel();
        service
            .send(Job::Open(data, tx))
            .map_err(|_| PdfError::Invalid)?;
        let opened = rx.recv().map_err(|_| PdfError::Invalid)??;
        Ok(Self {
            service,
            id: opened.id,
            sizes: opened.sizes,
            info: opened.info,
            outline: opened.outline,
        })
    }
}

impl Drop for PdfiumBackend {
    fn drop(&mut self) {
        let _ = self.service.send(Job::Close(self.id));
    }
}

impl PdfBackend for PdfiumBackend {
    fn name(&self) -> &'static str {
        "pdfium"
    }

    fn page_count(&self) -> usize {
        self.sizes.len()
    }

    fn page_size(&self, page: usize) -> Result<(f32, f32)> {
        self.sizes
            .get(page)
            .copied()
            .ok_or(PdfError::NoSuchPage(page))
    }

    fn render(&self, page: usize, scale: f32) -> Result<PageImage> {
        let (tx, rx) = channel();
        self.service
            .send(Job::Render(self.id, page, scale, tx))
            .map_err(|_| PdfError::Invalid)?;
        rx.recv().map_err(|_| PdfError::Invalid)?
    }

    fn info(&self) -> PdfInfo {
        self.info.clone()
    }

    fn glyphs(&self, page: usize) -> Result<Vec<Glyph>> {
        let (tx, rx) = channel();
        self.service
            .send(Job::Glyphs(self.id, page, tx))
            .map_err(|_| PdfError::Invalid)?;
        rx.recv().map_err(|_| PdfError::Invalid)?
    }

    fn outline(&self) -> Vec<OutlineEntry> {
        self.outline.clone()
    }
}
