//! OpenStax's textbooks for the Free Books page: fetches their list (once a
//! month) with the size of every book, and draws their covers.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use livre_core::{AppPaths, Textbook, textbooks};
use resvg::{tiny_skia, usvg};

use crate::covers;

const LIST: &str = "https://openstax.org/apps/cms/api/v2/pages/?type=books.Book&limit=250\
    &fields=title,authors,book_subjects,cover_url,high_resolution_pdf_url,book_state";
const LIST_KEEPS: Duration = Duration::from_secs(30 * 24 * 60 * 60);

fn file(paths: &AppPaths) -> PathBuf {
    paths.root().join("free-books").join("textbooks.json")
}

/// The list kept on this computer, and whether it's time for a newer one.
pub fn load(paths: &AppPaths) -> (Vec<Textbook>, bool) {
    let file = file(paths);
    let books: Vec<Textbook> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let old = std::fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > LIST_KEEPS);
    let old = old || books.is_empty();
    (books, old)
}

/// Fetch the list and keep it. Takes about ten seconds: each book is asked
/// for its size.
pub fn fetch(paths: &AppPaths) -> Result<Vec<Textbook>, String> {
    let agent = covers::agent();
    let text = agent.get(LIST).call().map_err(|e| e.to_string())?;
    let text = text.into_string().map_err(|e| e.to_string())?;
    let books = textbooks::parse(&text).ok_or("not the list of textbooks")?;

    let left = Mutex::new(books.into_iter());
    let done = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let next = left.lock().ok().and_then(|mut left| left.next());
                    let Some(mut book) = next else { return };
                    // Packed for the way, a file comes without its size.
                    let size = agent.head(&book.pdf).set("Accept-Encoding", "identity");
                    let size = size.call().ok();
                    let size = size.and_then(|a| a.header("content-length")?.parse().ok());
                    book.bytes = size.unwrap_or(0);
                    if let Ok(mut done) = done.lock() {
                        done.push(book);
                    }
                }
            });
        }
    });
    let mut books = done.into_inner().map_err(|e| e.to_string())?;
    books.sort_by(|a, b| a.title.cmp(&b.title));

    let file = file(paths);
    let part = file.with_extension("part");
    let saved = serde_json::to_vec(&books)
        .map_err(std::io::Error::from)
        .and_then(|json| {
            std::fs::create_dir_all(file.parent().unwrap_or(Path::new("")))?;
            std::fs::write(&part, json)?;
            std::fs::rename(&part, &file)
        });
    if let Err(err) = saved {
        tracing::warn!(%err, "could not keep the list of textbooks");
    }
    Ok(books)
}

/// "56 MB".
pub fn size(bytes: u64) -> String {
    format!("{} MB", (bytes as f64 / 1e6).round().max(1.0))
}

/// Their covers on the web are the square lower part of the printed ones, one
/// colour up to the edges: give it back its height. Returns a JPEG.
/// Where letters touch the top edge, the height goes below them instead.
pub fn draw_cover(svg: &[u8]) -> Option<Vec<u8>> {
    const W: u32 = 464;
    const H: u32 = 600;
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).ok()?;
    let scale = W as f32 / tree.size().width();
    let high = ((tree.size().height() * scale).round() as u32).clamp(1, H);
    let mut art = tiny_skia::Pixmap::new(W, high)?;
    art.fill(tiny_skia::Color::WHITE);
    let fit = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, fit, &mut art.as_mut());

    // Everything is opaque now.
    let at = |x, y| art.pixel(x, y).map(|p| [p.red(), p.green(), p.blue()]);
    let top: Vec<_> = (0..W).filter_map(|x| at(x, 1)).collect();
    let share = |c: &[u8; 3]| top.iter().filter(|t| *t == c).count();
    let ground = *top.iter().max_by_key(|c| share(c))?;
    let above = if share(&ground) == top.len() {
        H - high
    } else {
        0
    };
    let page = image::RgbImage::from_fn(W, H, |x, y| {
        let y = y.checked_sub(above);
        // The first row may be half covered: a pale line across the cover.
        image::Rgb(y.and_then(|y| at(x, y.max(1))).unwrap_or(ground))
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode_image(&page)
        .ok()?;
    Some(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_get_their_height_back() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 400">
            <rect width="400" height="400" fill="#009977"/>
            <rect y="300" width="400" height="100" fill="#ffffff"/></svg>"##;
        let img = image::load_from_memory(&draw_cover(svg).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!(img.dimensions(), (464, 600));
        let near = |x, y, want: [u8; 3]| {
            let p = img.get_pixel(x, y).0;
            p.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 6)
        };
        assert!(near(200, 5, [0, 0x99, 0x77]) && near(200, 200, [0, 0x99, 0x77]));
        assert!(near(200, 590, [255, 255, 255]));
        // A letter at the top left corner.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 400">
            <rect width="400" height="400" fill="#009977"/>
            <rect width="90" height="100" fill="#ffffff"/></svg>"##;
        let img = image::load_from_memory(&draw_cover(svg).unwrap()).unwrap();
        let img = img.to_rgb8();
        assert!(img.get_pixel(20, 5).0[0] > 249);
        assert!(img.get_pixel(20, 590).0[0] < 6);
        assert!(draw_cover(b"<html>busy</html>").is_none());
    }

    #[test]
    fn writes_sizes() {
        assert_eq!(size(9_963_388), "10 MB");
        assert_eq!(size(200_000), "1 MB");
    }

    /// Asks the real site: `cargo test -p livre-app -- --ignored`.
    #[test]
    #[ignore = "needs the internet"]
    fn gets_the_real_textbooks() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(tmp.path()).unwrap();
        assert!(load(&paths).1);
        let books = fetch(&paths).unwrap();
        assert!(books.len() > 60);
        assert!(books.iter().all(|b| b.bytes > 1_000_000));
        assert_eq!(load(&paths), (books.clone(), false));
        let python = &textbooks::search(&books, "python programming")[0];
        let to = tmp.path().join("c.jpg");
        assert!(covers::save_textbook(&covers::agent(), &python.cover, &to));
        assert!(to.metadata().unwrap().len() > 5_000);
    }
}
