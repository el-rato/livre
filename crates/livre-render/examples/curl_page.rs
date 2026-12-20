//! Render a page mid-curl to a PNG (a development aid).

use std::io::Cursor;

use livre_epub::{EpubBook, resolve_path};
use livre_layout::{LayoutEngine, ReadingStyle, Resources, Viewport};
use livre_render::{Curl, CurlStyle, PageRenderer, Theme, render_curl};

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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: curl_page <book.epub> <spine> <page> <out.png> [progress 0..1] [night]");
        std::process::exit(2);
    }
    let book = EpubBook::open(args[1].as_ref()).expect("open epub");
    let spine: usize = args[2].parse().expect("spine index");
    let page: usize = args[3].parse().expect("page");
    let t: f32 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0.4);
    let night = args.get(6).is_some_and(|s| s == "night");
    let path = &book.spine[spine].path;
    let html = book.read_string(path).expect("chapter");
    let chapter = LayoutEngine::new().layout_chapter(
        &html,
        path,
        &Book(&book),
        &ReadingStyle::default(),
        Viewport {
            width: 758.0,
            height: 742.0,
        },
    );
    let theme = if night {
        Theme {
            background: [0, 0, 0, 255],
            text: [201, 201, 206, 255],
            link: [255, 180, 110, 255],
            rule: [38, 38, 40, 255],
        }
    } else {
        Theme {
            background: [255, 255, 255, 255],
            text: [29, 29, 31, 255],
            link: [184, 96, 26, 255],
            rule: [229, 229, 234, 255],
        }
    };
    let scale = 1.25;
    let mut renderer = PageRenderer::new();
    let load = |p: &str| book.read(p).ok();
    let front = renderer.render(&chapter, page, scale, &theme, &load);
    let under = renderer.render(&chapter, page + 1, scale, &theme, &load);
    let (w, h) = (front.width as f32, front.height as f32);
    // The click-to-turn path: the bottom corner sweeps left, lifting a little.
    let corner = (w, h);
    let touch = (
        w - t * 2.3 * w,
        h - (std::f32::consts::PI * t).sin() * 0.12 * h,
    );
    let mut out = vec![0u8; front.rgba.len()];
    let mut times = Vec::new();
    for _ in 0..12 {
        let started = std::time::Instant::now();
        render_curl(
            &front.rgba,
            &under.rgba,
            front.width,
            front.height,
            Curl { corner, touch },
            CurlStyle {
                page: theme.background,
                dark: night,
            },
            &mut out,
        );
        times.push(started.elapsed());
    }
    times.sort();
    let mut copies = Vec::new();
    for _ in 0..12 {
        let started = std::time::Instant::now();
        out.copy_from_slice(std::hint::black_box(&front.rgba));
        copies.push(started.elapsed());
    }
    copies.sort();
    println!("plain copy min {:?}", copies[0]);
    // Region probes: (label, corner, touch).
    let probes = [
        ("all next page", (w, h), (-3.0 * w, h)),
        ("all flat front", (w, h), (w - 1.0, h)),
        ("tiny lift", (w, h), (w - 0.05 * w, h)),
    ];
    for (label, corner, touch) in probes {
        let mut best = std::time::Duration::MAX;
        for _ in 0..8 {
            let started = std::time::Instant::now();
            render_curl(
                &front.rgba,
                &under.rgba,
                front.width,
                front.height,
                Curl { corner, touch },
                CurlStyle {
                    page: theme.background,
                    dark: night,
                },
                &mut out,
            );
            best = best.min(started.elapsed());
        }
        println!("{label}: {best:?}");
    }
    println!(
        "curl min {:?} median {:?} for {}x{}",
        times[0], times[6], front.width, front.height
    );
    image::save_buffer(
        &args[4],
        &out,
        front.width,
        front.height,
        image::ColorType::Rgba8,
    )
    .expect("write png");
}
