//! Render one page of an EPUB to a PNG (a development aid).
//!
//! `cargo run -p livre-render --example render_page -- book.epub <spine> <page> out.png [scale]`

use std::io::Cursor;

use livre_epub::{EpubBook, resolve_path};
use livre_layout::{LayoutEngine, ReadingStyle, Resources, Viewport};
use livre_render::{PageRenderer, Theme};

struct Book<'a>(&'a EpubBook);

impl Resources for Book<'_> {
    fn resolve(&self, base: &str, href: &str) -> String {
        resolve_path(base, href)
    }
    fn stylesheet(&self, path: &str) -> Option<String> {
        self.0.read_string(path).ok()
    }
    fn image_size(&self, path: &str) -> Option<(u32, u32)> {
        let bytes = self.0.read(path).ok()?;
        image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()
    }
}

/// `LIVRE_VIEWPORT=758x742` matches a reader window; default 620x860.
fn viewport() -> Viewport {
    let (w, h) = std::env::var("LIVRE_VIEWPORT")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((620.0, 860.0));
    Viewport {
        width: w,
        height: h,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: render_page <book.epub> <spine index> <page> <out.png> [scale]");
        std::process::exit(2);
    }
    let book = EpubBook::open(args[1].as_ref()).expect("open epub");
    let spine: usize = args[2].parse().expect("spine index");
    let page: usize = args[3].parse().expect("page");
    let scale: f32 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(1.5);
    let path = &book.spine[spine].path;
    let html = book.read_string(path).expect("chapter");

    let started = std::time::Instant::now();
    let chapter = LayoutEngine::new().layout_chapter(
        &html,
        path,
        &Book(&book),
        &ReadingStyle {
            language: std::env::var("LIVRE_LANG").unwrap_or_else(|_| "en-us".into()),
            ..ReadingStyle::default()
        },
        viewport(),
    );
    let laid_out = started.elapsed();
    let theme = Theme {
        background: [251, 248, 241, 255],
        text: [38, 34, 30, 255],
        link: [168, 92, 40, 255],
        rule: [200, 190, 175, 255],
    };
    let started = std::time::Instant::now();
    let img = PageRenderer::new().render(&chapter, page, scale, &theme, &|p| book.read(p).ok());
    let rendered = started.elapsed();
    image::save_buffer(
        &args[4],
        &img.rgba,
        img.width,
        img.height,
        image::ColorType::Rgba8,
    )
    .expect("write png");
    println!(
        "{} pages in chapter; layout {laid_out:?}, render {rendered:?}",
        chapter.pages.len()
    );
}
