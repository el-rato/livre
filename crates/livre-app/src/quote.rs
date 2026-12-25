//! "Share quote": a passage as an image for stories, statuses and posts.
//!
//! The controls live in `QuoteState`. A worker thread draws: small previews
//! while things change (only the latest matters), and the full image to save
//! or copy.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use anyhow::Context as _;
use livre_core::{AppPaths, Book, Library, QuotePrefs, Settings};
use livre_layout::fonts::FAMILIES;
use livre_render::RenderedPage;
use livre_render::quote::{BACKGROUNDS, Quote, QuoteRenderer, QuoteStyle, SIZES, Shape};
use slint::{
    Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
    Weak,
};

use crate::{AppWindow, QuoteState, QuoteSwatch};

/// The name the cover background is saved under.
const COVER: &str = "Cover";

enum Then {
    /// Show it, this many pixels tall.
    Preview(u32),
    Save(PathBuf),
    Copy,
}

struct Job {
    quote: Quote,
    style: QuoteStyle,
    cover: Option<PathBuf>,
    then: Then,
}

/// The quote being made: what the controls don't hold.
#[derive(Default)]
struct Subject {
    author: String,
    title: String,
    cover: Option<PathBuf>,
}

thread_local! {
    static SUBJECT: RefCell<Subject> = RefCell::default();
    /// Kept open: on Linux, what was copied is served by the program that
    /// copied it, and is gone with the clipboard handle.
    static CLIPBOARD: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) };
}

fn with_clipboard(set: impl FnOnce(&mut arboard::Clipboard) -> Result<(), arboard::Error>) -> bool {
    CLIPBOARD.with_borrow_mut(|slot| {
        let done = match slot {
            Some(clipboard) => set(clipboard),
            None => arboard::Clipboard::new().and_then(|clipboard| set(slot.insert(clipboard))),
        };
        if let Err(err) = &done {
            tracing::warn!(%err, "could not copy");
        }
        done.is_ok()
    })
}

/// Copy text; false if the system refused.
pub fn copy_to_clipboard(text: &str) -> bool {
    with_clipboard(|c| c.set_text(text))
}

/// One line of clean text: line breaks in a selection come from the page.
/// Quotation marks around the whole passage go, as the image has its own.
fn tidy(text: &str) -> String {
    let text = text.replace('\u{AD}', "");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for (open, close) in [('“', '”'), ('"', '"'), ('«', '»'), ('‘', '’')] {
        if let Some(inner) = text
            .strip_prefix(open)
            .and_then(|t| t.strip_suffix(close))
            // Not `"Yes," she said, "no"`: two quotes, not one.
            && !inner.contains([open, close])
        {
            return inner.trim().to_string();
        }
    }
    text
}

/// Open the editor with `text` from `book`.
pub fn open(ui: &AppWindow, text: &str, book: &Book) {
    let text = tidy(text);
    if text.is_empty() {
        return;
    }
    let state = ui.global::<QuoteState>();
    let cover = book.cover_path.clone().filter(|p| p.exists());
    state.set_text(text.into());
    state.set_has_cover(cover.is_some());
    if cover.is_none() && state.get_background() < 0 {
        state.set_background(0);
    }
    SUBJECT.set(Subject {
        author: book.author.clone(),
        title: book.title.clone(),
        cover,
    });
    // Not the last quote's picture while the new one is drawn.
    state.set_preview(Image::default());
    // The editor asks for a preview once it knows how large it is.
    state.set_open(true);
}

/// "Austen, Jane" as "Jane Austen". Several names stay as they are.
pub fn first_name_first(author: &str) -> String {
    match author.split_once(", ") {
        Some((last, first))
            if !first.contains([',', ';', '&']) && !last.contains(' ') && !first.is_empty() =>
        {
            format!("{first} {last}")
        }
        _ => author.to_string(),
    }
}

fn job(ui: &AppWindow, then: Then) -> Job {
    let state = ui.global::<QuoteState>();
    let index = |i: i32| i.max(0) as usize;
    SUBJECT.with_borrow(|subject| {
        let credit = state.get_credit();
        let named = |s: &str| if credit { s.to_string() } else { String::new() };
        Job {
            quote: Quote {
                text: state.get_text().into(),
                author: named(&first_name_first(&subject.author)),
                title: named(&subject.title),
            },
            style: QuoteStyle {
                shape: Shape::ALL[index(state.get_shape()).min(2)],
                background: usize::try_from(state.get_background()).ok(),
                family: FAMILIES[index(state.get_font()).min(FAMILIES.len() - 1)].into(),
                size: index(state.get_size()),
                italic: state.get_italic(),
                centered: state.get_centered(),
                mark: state.get_mark(),
            },
            cover: subject.cover.clone(),
            then,
        }
    })
}

/// Write the image; the file's extension says how.
fn save(page: &RenderedPage, path: &Path) -> anyhow::Result<()> {
    let is_jpeg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
    let mut bytes = Vec::new();
    // Neither needs transparency, and some apps show it as black.
    let rgb: Vec<u8> = page
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let (w, h) = (page.width, page.height);
    let kind = image::ExtendedColorType::Rgb8;
    if is_jpeg {
        image::ImageEncoder::write_image(
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 93),
            &rgb,
            w,
            h,
            kind,
        )
    } else {
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new(&mut bytes),
            &rgb,
            w,
            h,
            kind,
        )
    }
    .context("encoding the image")?;
    std::fs::write(path, bytes).context("writing the file")?;
    Ok(())
}

/// Draw jobs until the app closes.
fn work(jobs: &Receiver<Job>, weak: &Weak<AppWindow>) {
    let mut renderer = QuoteRenderer::new();
    let mut cover: Option<(PathBuf, Option<image::RgbaImage>)> = None;
    while let Ok(mut job) = jobs.recv() {
        // Only the newest preview is worth drawing.
        while matches!(job.then, Then::Preview(_)) {
            match jobs.try_recv() {
                Ok(newer) => job = newer,
                Err(_) => break,
            }
        }
        if job.style.background.is_none()
            && let Some(path) = &job.cover
            && cover.as_ref().is_none_or(|(p, _)| p != path)
        {
            let img = image::open(path)
                .map_err(|err| tracing::warn!(%err, "no cover for the quote"))
                .ok();
            cover = Some((path.clone(), img.map(|i| i.to_rgba8())));
        }
        let cover = cover.as_ref().and_then(|(_, img)| img.as_ref());
        let height = match job.then {
            Then::Preview(height) => height,
            _ => job.style.shape.size().1,
        };
        let drawn = renderer.render(&job.quote, &job.style, cover, height);
        let page = drawn.page;
        let sent = match job.then {
            Then::Preview(_) => {
                let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    &page.rgba,
                    page.width,
                    page.height,
                );
                weak.upgrade_in_event_loop(move |ui| {
                    let state = ui.global::<QuoteState>();
                    state.set_preview(Image::from_rgba8(pixels));
                    state.set_cut(drawn.cut);
                    state.set_full(drawn.full);
                })
            }
            Then::Save(path) => {
                let saved = save(&page, &path);
                if let Err(err) = &saved {
                    tracing::warn!(%err, "could not save the quote");
                }
                weak.upgrade_in_event_loop(move |ui| {
                    ui.global::<QuoteState>().set_busy(false);
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let text = match saved {
                        Ok(()) => format!("Saved {name}"),
                        Err(err) => format!("Couldn't save the image: {err:#}"),
                    };
                    ui.invoke_show_toast(text.into());
                })
            }
            Then::Copy => weak.upgrade_in_event_loop(move |ui| {
                let copied = with_clipboard(|c| {
                    c.set_image(arboard::ImageData {
                        width: page.width as usize,
                        height: page.height as usize,
                        bytes: page.rgba.into(),
                    })
                });
                let text = if copied {
                    "Image copied: paste it into a chat or post"
                } else {
                    "Couldn't copy the image. Save it instead."
                };
                ui.invoke_show_toast(text.into());
            }),
        };
        if sent.is_err() {
            return; // the app is closing
        }
    }
}

/// A file name from the book's title.
fn file_name(title: &str, extension: &str) -> String {
    let title: String = title
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(80)
        .collect();
    match title.trim() {
        "" => format!("Quote.{extension}"),
        title => format!("{title} - Quote.{extension}"),
    }
}

/// `path` as an image file: the dialog lets people type any name. With an
/// extension added, the dialog hasn't asked about replacing, so don't.
fn image_path(path: PathBuf, extension: &str) -> PathBuf {
    let known = path.extension().is_some_and(|e| {
        ["png", "jpg", "jpeg"]
            .iter()
            .any(|k| e.eq_ignore_ascii_case(k))
    });
    if known {
        return path;
    }
    let with = |suffix: &str| {
        let mut name = path.clone().into_os_string();
        name.push(format!("{suffix}.{extension}"));
        PathBuf::from(name)
    };
    let mut free = with("");
    let mut n = 2;
    while free.exists() {
        free = with(&format!(" {n}"));
        n += 1;
    }
    free
}

fn save_dialog(ui: &AppWindow, jobs: Sender<Job>) {
    let state = ui.global::<QuoteState>();
    if state.get_busy() {
        return;
    }
    state.set_busy(true);
    let (name, extension) = if state.get_format() == 1 {
        ("JPEG image", "jpg")
    } else {
        ("PNG image", "png")
    };
    let title = SUBJECT.with_borrow(|s| s.title.clone());
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Save quote image")
        .set_file_name(file_name(&title, extension))
        .add_filter(name, &[extension])
        .set_parent(&ui.window().window_handle())
        .save_file();
    // What's on screen now, whatever changes while the dialog is open.
    let mut job = job(ui, Then::Copy);
    let weak = ui.as_weak();
    let spawned = slint::spawn_local(async move {
        let file = dialog.await;
        if let Some(file) = file {
            job.then = Then::Save(image_path(file.path().to_path_buf(), extension));
            if jobs.send(job).is_ok() {
                return;
            }
        }
        if let Some(ui) = weak.upgrade() {
            ui.global::<QuoteState>().set_busy(false);
        }
    });
    if let Err(err) = spawned {
        state.set_busy(false);
        tracing::error!(%err, "could not show the save dialog");
    }
}

fn show_prefs(state: &QuoteState<'_>, prefs: &QuotePrefs) {
    state.set_shape(prefs.shape.min(2) as i32);
    state.set_background(if prefs.background == COVER {
        -1
    } else {
        BACKGROUNDS
            .iter()
            .position(|b| b.name == prefs.background)
            .unwrap_or(0) as i32
    });
    state.set_font(FAMILIES.iter().position(|f| *f == prefs.font).unwrap_or(0) as i32);
    state.set_size(prefs.size.min(SIZES.len() - 1) as i32);
    state.set_italic(prefs.italic);
    state.set_centered(prefs.centered);
    state.set_mark(prefs.mark);
    state.set_credit(prefs.credit);
    state.set_format(i32::from(prefs.jpeg));
}

fn read_prefs(state: &QuoteState<'_>) -> QuotePrefs {
    QuotePrefs {
        shape: state.get_shape().max(0) as usize,
        background: usize::try_from(state.get_background())
            .ok()
            .and_then(|i| BACKGROUNDS.get(i))
            .map_or(COVER, |b| b.name)
            .into(),
        font: FAMILIES[(state.get_font().max(0) as usize).min(FAMILIES.len() - 1)].into(),
        size: state.get_size().max(0) as usize,
        italic: state.get_italic(),
        centered: state.get_centered(),
        mark: state.get_mark(),
        credit: state.get_credit(),
        jpeg: state.get_format() == 1,
    }
}

/// Wire the editor. Call once, after the toast is installed.
pub fn install(ui: &AppWindow, paths: &AppPaths) {
    let state = ui.global::<QuoteState>();
    let rgb = |c: [u8; 3]| Color::from_rgb_u8(c[0], c[1], c[2]);
    state.set_backgrounds(ModelRc::new(VecModel::from_iter(BACKGROUNDS.iter().map(
        |b| QuoteSwatch {
            name: b.name.into(),
            from: rgb(b.from),
            to: rgb(b.to),
            ink: rgb(b.accent),
        },
    ))));
    state.set_fonts(ModelRc::new(VecModel::from_iter(
        FAMILIES.iter().map(|f| SharedString::from(*f)),
    )));
    state.set_sizes(SIZES.len() as i32);
    show_prefs(&state, &Settings::load(&paths.settings_file()).quote);

    let (jobs, queue) = channel::<Job>();
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("quote".into())
        .spawn(move || work(&queue, &weak));
    if let Err(err) = spawned {
        tracing::error!(%err, "could not start the quote thread");
    }

    let (weak, tx) = (ui.as_weak(), jobs.clone());
    state.on_refresh(move || {
        let Some(ui) = weak.upgrade() else { return };
        let state = ui.global::<QuoteState>();
        if !state.get_open() {
            return;
        }
        // Exactly the pixels the picture covers on screen.
        let room = state
            .get_room_height()
            .min(state.get_room_width() / state.get_aspect());
        let height = (room * ui.window().scale_factor()).round().max(64.0) as u32;
        let _ = tx.send(job(&ui, Then::Preview(height)));
    });
    let (weak, tx) = (ui.as_weak(), jobs.clone());
    state.on_copy(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = tx.send(job(&ui, Then::Copy));
        }
    });
    let weak = ui.as_weak();
    state.on_save(move || {
        if let Some(ui) = weak.upgrade() {
            save_dialog(&ui, jobs.clone());
        }
    });
    let (weak, file) = (ui.as_weak(), paths.settings_file());
    state.on_closing(move || {
        let Some(ui) = weak.upgrade() else { return };
        let prefs = read_prefs(&ui.global::<QuoteState>());
        let mut settings = Settings::load(&file);
        if settings.quote != prefs {
            settings.quote = prefs;
            if let Err(err) = settings.save(&file) {
                tracing::error!(%err, "could not save settings");
            }
        }
    });
    let (weak, paths) = (ui.as_weak(), paths.clone());
    state.on_from_highlight(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let found = Library::open(&paths).and_then(|lib| {
            let Some(note) = lib.annotation(id.into())? else {
                return Ok(None);
            };
            Ok(lib.get(note.book_id)?.map(|book| (note.text, book)))
        });
        match found {
            Ok(Some((text, book))) => open(&ui, &text, &book),
            Ok(None) => tracing::warn!(id, "highlight not found"),
            Err(err) => tracing::warn!(%err, "could not read the highlight"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authors_read_naturally() {
        assert_eq!(first_name_first("Kleppmann, Martin"), "Martin Kleppmann");
        assert_eq!(first_name_first("Jane Austen"), "Jane Austen");
        assert_eq!(first_name_first("Ann Leckie, Bo Lee"), "Ann Leckie, Bo Lee");
        assert_eq!(
            first_name_first("Gamma, Helm, Johnson"),
            "Gamma, Helm, Johnson"
        );
    }

    #[test]
    fn page_breaks_and_outer_quotes_go() {
        assert_eq!(tidy("one\n two\u{AD}fold  three "), "one twofold three");
        assert_eq!(tidy("“All of it.”"), "All of it.");
        assert_eq!(
            tidy("\"Yes,\" she said, \"no\""),
            "\"Yes,\" she said, \"no\""
        );
        assert_eq!(tidy("“"), "“");
    }

    #[test]
    fn typed_names_become_image_files_without_replacing_any() {
        let dir = tempfile::tempdir().unwrap();
        let name = dir.path().join("Mr. Darcy");
        let first = image_path(name.clone(), "png");
        assert_eq!(first, dir.path().join("Mr. Darcy.png"));
        std::fs::write(&first, "x").unwrap();
        assert_eq!(image_path(name, "png"), dir.path().join("Mr. Darcy 2.png"));
        // One with an extension was confirmed in the dialog.
        assert_eq!(image_path(first.clone(), "jpg"), first);
        assert_eq!(file_name("Who: me/you?", "jpg"), "Who_ me_you_ - Quote.jpg");
    }

    #[test]
    fn both_formats_are_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let page = RenderedPage {
            width: 4,
            height: 2,
            rgba: [200, 100, 50, 255].repeat(8),
        };
        for (name, format) in [
            ("a.png", image::ImageFormat::Png),
            ("a.JPG", image::ImageFormat::Jpeg),
        ] {
            let path = dir.path().join(name);
            save(&page, &path).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(image::guess_format(&bytes).unwrap(), format);
            let back = image::load_from_memory(&bytes).unwrap().to_rgb8();
            assert_eq!(back.dimensions(), (4, 2));
            assert!(back.get_pixel(1, 1)[0].abs_diff(200) < 6);
        }
    }
}
