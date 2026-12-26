//! Connects the library (livre-core) to the window: models, background
//! imports, watched folders and the file dialogs.
//!
//! The UI thread owns one `Library`. Background threads open their own and,
//! when done, ask the UI thread to reload via `refresh-requested`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use livre_core::{
    AppPaths, Book, FolderWatcher, Format, ImportOutcome, KEEP_REMOVED_DAYS, Library, Query, Shelf,
    Sort, Source, scan_folder,
};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel, Weak};

use crate::{AppWindow, BookItem, BookMenu, CoverArt, HighlightRow, RemovedBook};

pub struct LibraryUi {
    lib: Library,
    paths: AppPaths,
    /// Loaded covers with their main colour.
    covers: HashMap<PathBuf, (Image, slint::Color)>,
    watcher: Option<FolderWatcher>,
}

pub type Shared = Rc<RefCell<LibraryUi>>;

pub fn install(
    ui: &AppWindow,
    paths: &AppPaths,
    reader: crate::reader::Shared,
) -> anyhow::Result<Shared> {
    install_cover_art(ui);
    let state: Shared = Rc::new(RefCell::new(LibraryUi {
        lib: Library::open(paths)?,
        paths: paths.clone(),
        covers: HashMap::new(),
        watcher: None,
    }));

    state.borrow_mut().watcher = start_watcher(ui.as_weak(), paths);
    refresh(ui, &state);

    {
        let state = state.clone();
        let weak = ui.as_weak();
        ui.on_refresh_requested(move || {
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let weak = ui.as_weak();
        ui.on_query_changed(move || {
            if let Some(ui) = weak.upgrade() {
                refresh_library_grid(&ui, &mut state.borrow_mut());
            }
        });
    }
    // Native dialogs run on their own thread (rfd's async API) so Livre's window
    // keeps drawing and Explorer's folder listing isn't starved; one at a time.
    let dialog_open = Rc::new(Cell::new(false));
    {
        let paths = paths.clone();
        let weak = ui.as_weak();
        let dialog_open = dialog_open.clone();
        ui.on_add_books(move || {
            let Some(ui) = weak.upgrade() else { return };
            if dialog_open.replace(true) {
                return;
            }
            let dialog = rfd::AsyncFileDialog::new()
                .set_title("Add books to Livre")
                .add_filter("Books", &["epub", "pdf"])
                .set_parent(&ui.window().window_handle())
                .pick_files();
            let (weak, paths, dialog_open) = (weak.clone(), paths.clone(), dialog_open.clone());
            spawn_dialog(async move {
                let files = dialog.await;
                dialog_open.set(false);
                if let Some(files) = files {
                    let files = files.into_iter().map(|f| f.path().to_path_buf()).collect();
                    import_in_background(weak, paths, files, false);
                }
            });
        });
    }
    {
        let state = state.clone();
        let open = Rc::new(move |id: i32, at: Option<i32>| {
            let s = state.borrow_mut();
            match s.lib.get(id.into()) {
                Ok(Some(book)) => {
                    if let Err(err) = s.lib.mark_opened(book.id) {
                        tracing::warn!(%err, "could not record opening");
                    }
                    let at = at.and_then(|a| s.lib.annotation(a.into()).ok().flatten());
                    tracing::info!(id = book.id, title = %book.title, "open book");
                    drop(s);
                    crate::reader::Reader::open(&reader, &book);
                    if let Some(a) = at {
                        reader.borrow().go_to(a.start);
                    }
                    // The library is reloaded when the book closes, not now:
                    // it would stall the opening animation.
                }
                Ok(None) => tracing::warn!(id, "book not found"),
                Err(err) => tracing::error!(%err, "could not load book"),
            }
        });
        let open_at = open.clone();
        ui.on_open_book(move |id| open(id, None));
        ui.on_open_highlight(move |book, highlight| open_at(book, Some(highlight)));
    }
    {
        let state = state.clone();
        let weak = ui.as_weak();
        let dialog_open = dialog_open.clone();
        ui.on_add_folder(move || {
            let Some(ui) = weak.upgrade() else { return };
            if dialog_open.replace(true) {
                return;
            }
            let dialog = rfd::AsyncFileDialog::new()
                .set_title("Choose a folder to watch")
                .set_parent(&ui.window().window_handle())
                .pick_folder();
            let (state, weak, dialog_open) = (state.clone(), weak.clone(), dialog_open.clone());
            spawn_dialog(async move {
                let folder = dialog.await;
                dialog_open.set(false);
                let (Some(folder), Some(ui)) = (folder, weak.upgrade()) else {
                    return;
                };
                add_watched_folder(&ui, &state, &weak, folder.path().to_path_buf());
            });
        });
    }
    {
        let state = state.clone();
        let weak = ui.as_weak();
        ui.on_remove_folder(move |path| {
            let Some(ui) = weak.upgrade() else { return };
            let folder = PathBuf::from(path.as_str());
            let mut s = state.borrow_mut();
            if let Some(w) = s.watcher.as_mut() {
                w.unwatch(&folder);
            }
            match s.lib.remove_watched_folder(&folder) {
                Ok(n) => tracing::info!(?folder, removed = n, "stopped watching folder"),
                Err(err) => tracing::error!(%err, "could not remove watched folder"),
            }
            drop(s);
            refresh(&ui, &state);
        });
    }

    install_book_actions(ui, &state);

    // Catch up with anything that changed in watched folders while Livre was closed.
    let folders = state.borrow().lib.watched_folders().unwrap_or_default();
    if folders.is_empty() {
        backfill_pdfs_in_background(ui.as_weak(), paths.clone());
    } else {
        sync_watched_in_background(ui.as_weak(), paths.clone(), folders);
    }

    Ok(state)
}

/// The book menu, "Undo", and Settings → Recently removed.
fn install_book_actions(ui: &AppWindow, state: &Shared) {
    // Do something with a book, then show the library as it is now.
    let with_book = {
        let (state, weak) = (state.clone(), ui.as_weak());
        move |id: i32, act: &dyn Fn(&Library, &Book) -> livre_core::library::Result<()>| {
            let ui = weak.upgrade()?;
            let book = {
                let s = state.borrow();
                let done = s.lib.get(id.into()).and_then(|book| {
                    if let Some(book) = &book {
                        act(&s.lib, book)?;
                    }
                    Ok(book)
                });
                match done {
                    Ok(book) => book?,
                    Err(err) => {
                        tracing::error!(%err, id, "could not change the book");
                        ui.invoke_show_toast("That didn't work. Nothing was changed.".into());
                        return None;
                    }
                }
            };
            refresh(&ui, &state);
            Some((ui, book))
        }
    };

    let menu = ui.global::<BookMenu>();
    let act = with_book.clone();
    menu.on_finish(move |id| {
        act(id, &|lib, book| lib.set_finished(book.id));
    });
    let act = with_book.clone();
    menu.on_unread(move |id| {
        act(id, &|lib, book| lib.set_unread(book.id));
    });
    let act = with_book.clone();
    menu.on_remove(move |id| {
        if let Some((ui, book)) = act(id, &|lib, book| lib.remove(book.id).map(|_| ())) {
            tracing::info!(id, "book removed");
            let text = format!("Removed \u{201c}{}\u{201d}", shortened(&book.title, 42));
            ui.invoke_show_undo(text.into(), id);
        }
    });
    let st = state.clone();
    menu.on_show_file(move |id| {
        if let Ok(Some(book)) = st.borrow().lib.get(id.into()) {
            show_in_folder(&book.file_path);
        }
    });
    let act = with_book.clone();
    ui.on_restore_book(move |id| {
        if let Some((ui, book)) = act(id, &|lib, book| lib.restore(book.id).map(|_| ())) {
            let text = format!(
                "\u{201c}{}\u{201d} is back in your library",
                shortened(&book.title, 42)
            );
            ui.invoke_show_toast(text.into());
        }
    });
    ui.on_delete_book(move |id| {
        let deleted = with_book(id, &|lib, book| lib.delete_removed(book.id).map(|_| ()));
        if let Some((ui, book)) = deleted {
            tracing::info!(id, "removed book deleted");
            let text = format!("Deleted \u{201c}{}\u{201d}", shortened(&book.title, 42));
            ui.invoke_show_toast(text.into());
        }
    });
}

/// At most `most` characters, cut at the end with an ellipsis.
pub fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_string();
    }
    let cut: String = text.chars().take(most - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// Open the file manager where `file` is, with it selected if that's possible.
fn show_in_folder(file: &Path) {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("explorer.exe");
        c.arg("/select,").arg(file);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(file.parent().unwrap_or(file));
        c
    };
    if let Err(err) = command.spawn() {
        tracing::warn!(%err, "could not open the file manager");
    }
}

impl LibraryUi {
    fn cover(&mut self, path: &Path) -> Option<(Image, slint::Color)> {
        if let Some(cover) = self.covers.get(path) {
            return Some(cover.clone());
        }
        match Image::load_from_path(path) {
            Ok(img) => {
                let tint = main_colour(&img).unwrap_or_default();
                let cover = (img, tint);
                self.covers.insert(path.to_path_buf(), cover.clone());
                Some(cover)
            }
            Err(_) => {
                tracing::warn!(?path, "could not load cover");
                None
            }
        }
    }

    fn book_item(&mut self, book: &Book) -> BookItem {
        let cover = book.cover_path.as_deref().and_then(|p| self.cover(p));
        BookItem {
            id: book.id as i32,
            title: book.title.as_str().into(),
            author: crate::quote::first_name_first(&book.author).into(),
            format: book.format.as_str().into(),
            has_cover: cover.is_some(),
            tint: cover
                .as_ref()
                .map_or_else(|| tint_for(&book.hash), |(_, tint)| *tint),
            cover: cover.map(|(img, _)| img).unwrap_or_default(),
            progress: book.progress as f32,
            is_new: book.last_opened_at.is_none(),
            finished: book.finished,
            ..Default::default()
        }
    }

    fn items(&mut self, books: Vec<Book>) -> ModelRc<BookItem> {
        let items: Vec<BookItem> = books.iter().map(|b| self.book_item(b)).collect();
        ModelRc::new(VecModel::from(items))
    }
}

fn refresh(ui: &AppWindow, state: &Shared) {
    let started = std::time::Instant::now();
    let mut s = state.borrow_mut();
    let result = (|| -> livre_core::library::Result<()> {
        let count = s.lib.count()?;
        ui.set_library_count(count as i32);
        crate::free_books::library_changed(&s.lib, count);
        let reading = s.lib.continue_reading(12)?;
        // What is being read has its place above.
        let mut recent = s.lib.recently_added(40)?;
        recent.retain(|b| b.last_opened_at.is_none());
        recent.truncate(16);
        let left = match reading.first() {
            Some(book) => crate::stats::book_left(book.progress, s.lib.reading_speed(book.id)?),
            None => None,
        };
        ui.set_hero_note(left.unwrap_or_default().into());
        let pdfs = s.lib.list(&Query {
            format: Some(Format::Pdf),
            ..Default::default()
        })?;
        let more = reading.iter().skip(1).cloned().collect();
        ui.set_reading_books(s.items(reading));
        ui.set_more_books(s.items(more));
        ui.set_recent_books(s.items(recent));
        ui.set_pdf_books(s.items(pdfs));
        let finished = crate::stats::finished_this_year(&s.lib)?;
        // On the shelf of books read, progress and "new" say nothing.
        let shelf: Vec<BookItem> = finished
            .iter()
            .map(|b| BookItem {
                progress: 0.0,
                is_new: false,
                ..s.book_item(b)
            })
            .collect();
        ui.set_finished_books(ModelRc::new(VecModel::from(shelf)));
        crate::stats::show(ui, &s.lib, &s.paths)?;
        let (rows, summary) = highlight_rows(&s.lib.highlights_by_book()?);
        ui.set_highlight_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_highlight_summary(summary.into());
        let folders: Vec<SharedString> = s
            .lib
            .watched_folders()?
            .iter()
            .map(|p| p.to_string_lossy().as_ref().into())
            .collect();
        let removed: Vec<RemovedBook> = s.lib.removed()?.iter().map(removed_row).collect();
        ui.set_removed_books(ModelRc::new(VecModel::from(removed)));
        ui.set_watched_folders(ModelRc::new(VecModel::from(folders)));
        Ok(())
    })();
    if let Err(err) = result {
        tracing::error!(%err, "could not refresh library");
    }
    refresh_library_grid(ui, &mut s);
    crate::covers::find_missing(&ui.as_weak(), &s.lib, &s.paths);
    tracing::debug!(elapsed = ?started.elapsed(), "library refreshed");
}

fn refresh_library_grid(ui: &AppWindow, s: &mut LibraryUi) {
    let query = query_from_ui(ui);
    match s.lib.list(&query) {
        Ok(books) => {
            let model = s.items(books);
            ui.set_library_books(model);
        }
        Err(err) => tracing::error!(%err, "could not list books"),
    }
}

fn query_from_ui(ui: &AppWindow) -> Query {
    Query {
        search: ui.get_search().to_string(),
        sort: match ui.get_sort() {
            1 => Sort::Title,
            2 => Sort::Author,
            _ => Sort::Recent,
        },
        shelf: match ui.get_filter() {
            1 => Shelf::Unread,
            2 => Shelf::Reading,
            3 => Shelf::Finished,
            _ => Shelf::All,
        },
        format: None,
    }
}

fn removed_row((book, removed_at): &(Book, i64)) -> RemovedBook {
    let own_copy = book.source == Source::Import;
    let days = (removed_at + KEEP_REMOVED_DAYS * 86_400 - chrono::Utc::now().timestamp()) / 86_400;
    let mut detail = crate::quote::first_name_first(&book.author);
    if !detail.is_empty() {
        detail.push_str("   ·   ");
    }
    detail.push_str(&if !own_copy {
        "Its file is still in your watched folder".to_string()
    } else if days < 1 {
        "Deleted within a day".to_string()
    } else if days == 1 {
        "Deleted in 1 day".to_string()
    } else {
        format!("Deleted in {days} days")
    });
    RemovedBook {
        id: book.id as i32,
        title: book.title.as_str().into(),
        detail: detail.into(),
        own_copy,
    }
}

/// The Highlights page: a heading for each book, then what's marked in it.
fn highlight_rows(books: &[(Book, Vec<livre_core::Annotation>)]) -> (Vec<HighlightRow>, String) {
    let count = |n: usize| format!("{n} highlight{}", if n == 1 { "" } else { "s" });
    let mut rows = Vec::new();
    let mut total = 0;
    for (book, notes) in books {
        total += notes.len();
        rows.push(HighlightRow {
            book: book.id as i32,
            id: -1,
            title: book.title.as_str().into(),
            // With one book, the page's own heading has the count.
            detail: if books.len() == 1 {
                crate::quote::first_name_first(&book.author).into()
            } else if book.author.is_empty() {
                count(notes.len()).into()
            } else {
                format!("{}   ·   {}", book.author, count(notes.len())).into()
            },
            ..Default::default()
        });
        rows.extend(notes.iter().map(|a| {
            HighlightRow {
                book: book.id as i32,
                id: a.id as i32,
                detail: a.chapter.as_str().into(),
                text: a
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into(),
                note: a.note.as_str().into(),
                color: a.color.map_or(0, |c| c.index() as i32),
                ..Default::default()
            }
        }));
    }
    let summary = match books.len() {
        0 => String::new(),
        1 => count(total),
        n => format!("{} in {n} books", count(total)),
    };
    (rows, summary)
}

/// The average colour of a cover, from a coarse grid of its pixels.
fn main_colour(img: &Image) -> Option<slint::Color> {
    let pixels = img.to_rgba8()?;
    let [r, g, b] = livre_render::main_colour(pixels.as_bytes())?;
    Some(slint::Color::from_rgb_u8(r, g, b))
}

/// `cover` made to fill `width` × `height` screen pixels. `None`: it is no
/// larger than that.
fn shrink_cover(cover: &Image, width: u32, height: u32) -> Option<Image> {
    let px = cover.to_rgba8()?;
    let small =
        livre_render::shrink_to_fill(px.as_bytes(), px.width(), px.height(), width, height)?;
    Some(Image::from_rgba8(
        slint::SharedPixelBuffer::clone_from_slice(&small, width, height),
    ))
}

const BACKDROP: (u32, u32) = (880, 330);

/// Answer the covers' requests for a picture of their own size.
fn install_cover_art(ui: &AppWindow) {
    /// Sizes kept; resizing the window asks for many that are never used again.
    const KEEP: usize = 300;
    // Behind the big card: soft, so a small picture is enough.
    let behind: RefCell<HashMap<PathBuf, Image>> = RefCell::default();
    ui.global::<CoverArt>().on_backdrop(move |cover| {
        let Some(path) = cover.path().map(Path::to_path_buf) else {
            return cover;
        };
        if let Some(soft) = behind.borrow().get(&path) {
            return soft.clone();
        }
        let soft = cover
            .to_rgba8()
            .and_then(|px| {
                let size = (px.width(), px.height());
                livre_render::quote::behind_text(px.as_bytes(), size, BACKDROP.0, BACKDROP.1)
            })
            .map_or(cover, |px| {
                Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
                    &px, BACKDROP.0, BACKDROP.1,
                ))
            });
        behind.borrow_mut().insert(path, soft.clone());
        soft
    });
    let made: RefCell<HashMap<(PathBuf, i32, i32), Image>> = RefCell::default();
    ui.global::<CoverArt>()
        .on_sized(move |cover, width, height| {
            let Some(path) = cover.path().map(Path::to_path_buf) else {
                return cover;
            };
            let key = (path, width, height);
            if let Some(small) = made.borrow().get(&key) {
                return small.clone();
            }
            let started = std::time::Instant::now();
            let size = |n: i32| u32::try_from(n).unwrap_or(0);
            let small = shrink_cover(&cover, size(width), size(height)).unwrap_or(cover);
            tracing::debug!(width, height, elapsed = ?started.elapsed(), "cover shrunk");
            let mut made = made.borrow_mut();
            if made.len() >= KEEP {
                made.clear();
            }
            made.insert(key, small.clone());
            small
        });
}

/// Book-cloth colours for generated covers, picked by content hash so a book
/// always keeps its colour.
pub fn tint_for(hash: &str) -> slint::Color {
    const CLOTH: [(u8, u8, u8); 10] = [
        (0x24, 0x40, 0x6e), // navy
        (0x1d, 0x66, 0x50), // forest
        (0x8e, 0x2c, 0x40), // burgundy
        (0xb5, 0x74, 0x1c), // ochre
        (0x46, 0x5d, 0x78), // slate
        (0x66, 0x3a, 0x78), // plum
        (0x12, 0x70, 0x7a), // teal
        (0xb2, 0x4d, 0x2a), // rust
        (0x50, 0x66, 0x2c), // moss
        (0x7c, 0x4e, 0x36), // leather
    ];
    let n = u8::from_str_radix(hash.get(..2).unwrap_or("0"), 16).unwrap_or(0) as usize;
    let (r, g, b) = CLOTH[n % CLOTH.len()];
    slint::Color::from_rgb_u8(r, g, b)
}

#[derive(Default)]
struct Tally {
    added: usize,
    duplicates: usize,
    failed: usize,
}

impl Tally {
    fn record(&mut self, path: &Path, outcome: Result<ImportOutcome, livre_core::LibraryError>) {
        match outcome {
            Ok(ImportOutcome::Added(_)) => self.added += 1,
            Ok(ImportOutcome::Duplicate(_)) => self.duplicates += 1,
            Err(err) => {
                tracing::warn!(?path, %err, "import failed");
                self.failed += 1;
            }
        }
    }

    fn message(&self) -> String {
        let mut parts = Vec::new();
        match self.added {
            0 => {}
            1 => parts.push("Added 1 book".to_string()),
            n => parts.push(format!("Added {n} books")),
        }
        match self.duplicates {
            0 => {}
            1 => parts.push("1 was already in your library".to_string()),
            n => parts.push(format!("{n} were already in your library")),
        }
        match self.failed {
            0 => {}
            1 => parts.push("1 couldn't be added".to_string()),
            n => parts.push(format!("{n} couldn't be added")),
        }
        if parts.is_empty() {
            "No EPUB or PDF files found".into()
        } else {
            parts.join(" · ")
        }
    }
}

fn notify_ui(weak: Weak<AppWindow>, toast: Option<String>) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_refresh_requested();
            if let Some(msg) = toast {
                ui.invoke_show_toast(msg.into());
            }
        }
    });
}

/// Run a dialog future on the UI thread's executor, logging if it can't start.
fn spawn_dialog(fut: impl std::future::Future<Output = ()> + 'static) {
    if let Err(err) = slint::spawn_local(fut) {
        tracing::error!(%err, "could not show dialog");
    }
}

fn add_watched_folder(
    ui: &AppWindow,
    state: &Rc<RefCell<LibraryUi>>,
    weak: &Weak<AppWindow>,
    folder: PathBuf,
) {
    let mut s = state.borrow_mut();
    match s.lib.add_watched_folder(&folder) {
        Ok(true) => {
            if let Some(w) = s.watcher.as_mut()
                && let Err(err) = w.watch(&folder)
            {
                tracing::warn!(%err, ?folder, "could not watch folder");
            }
            sync_watched_in_background(weak.clone(), s.paths.clone(), vec![folder]);
        }
        Ok(false) => ui.invoke_show_toast("That folder is already being watched".into()),
        Err(err) => tracing::error!(%err, "could not add watched folder"),
    }
    drop(s);
    refresh(ui, state);
}

/// Import files (and the books inside dropped folders) on a worker thread.
/// Import files and folders. With `open_after` and a single book, open it.
pub fn import_in_background(
    weak: Weak<AppWindow>,
    paths: AppPaths,
    inputs: Vec<PathBuf>,
    open_after: bool,
) {
    std::thread::spawn(move || {
        let lib = match Library::open(&paths) {
            Ok(lib) => lib,
            Err(err) => return tracing::error!(%err, "import: could not open library"),
        };
        let mut files = Vec::new();
        for input in inputs {
            if input.is_dir() {
                files.extend(scan_folder(&input));
            } else if Format::from_path(&input).is_some() {
                files.push(input);
            }
        }
        let mut tally = Tally::default();
        let mut opened = None;
        for file in &files {
            let outcome = lib.import(file);
            opened = match &outcome {
                Ok(ImportOutcome::Added(book)) => Some(book.id),
                Ok(ImportOutcome::Duplicate(id)) => Some(*id),
                Err(_) => None,
            };
            tally.record(file, outcome);
        }
        tracing::info!(
            added = tally.added,
            dup = tally.duplicates,
            failed = tally.failed,
            "import done"
        );
        // One book ("Open with Livre", a double-click): read it, don't just shelve it.
        let open_one = files.len() == 1 && open_after;
        let toast = (!open_one || opened.is_none()).then(|| tally.message());
        notify_ui(weak.clone(), toast);
        if let (true, Some(id)) = (open_one, opened) {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_open(id as i32);
                }
            });
        }
    });
}

/// Covers and titles for PDFs added before PDF support (the folder sync
/// does this too, when there are watched folders).
fn backfill_pdfs_in_background(weak: Weak<AppWindow>, paths: AppPaths) {
    std::thread::spawn(move || {
        let Ok(lib) = Library::open(&paths) else {
            return;
        };
        purge_removed(&lib);
        match lib.backfill_pdfs() {
            Ok(0) => {}
            Ok(_) => notify_ui(weak, None),
            Err(err) => tracing::warn!(%err, "PDF backfill failed"),
        }
    });
}

/// Delete what was removed long ago.
fn purge_removed(lib: &Library) {
    match lib.purge_removed() {
        Ok(0) => {}
        Ok(n) => tracing::info!(n, "books removed long ago deleted"),
        Err(err) => tracing::warn!(%err, "could not delete old removed books"),
    }
}

/// Index watched folders in place and forget books whose files are gone.
fn sync_watched_in_background(weak: Weak<AppWindow>, paths: AppPaths, folders: Vec<PathBuf>) {
    std::thread::spawn(move || {
        let lib = match Library::open(&paths) {
            Ok(lib) => lib,
            Err(err) => return tracing::error!(%err, "sync: could not open library"),
        };
        let mut tally = Tally::default();
        for folder in &folders {
            for file in scan_folder(folder) {
                let outcome = lib.index_in_place(&file);
                tally.record(&file, outcome);
            }
        }
        purge_removed(&lib);
        let pruned = lib.prune_missing().unwrap_or(0);
        // PDFs from before PDF support: covers, titles, authors.
        let backfilled = lib
            .backfill_pdfs()
            .map_err(|err| tracing::warn!(%err, "PDF backfill failed"))
            .unwrap_or(0);
        tracing::info!(
            added = tally.added,
            pruned,
            backfilled,
            "watched folders synced"
        );
        if backfilled > 0 {
            notify_ui(weak.clone(), None);
        }
        let toast = (tally.added > 0).then(|| match tally.added {
            1 => "Found 1 new book in your folders".to_string(),
            n => format!("Found {n} new books in your folders"),
        });
        notify_ui(weak, toast);
    });
}

fn start_watcher(weak: Weak<AppWindow>, paths: &AppPaths) -> Option<FolderWatcher> {
    let worker_paths = paths.clone();
    let watcher = FolderWatcher::new(move |changed| {
        // Runs on the watcher thread.
        let lib = match Library::open(&worker_paths) {
            Ok(lib) => lib,
            Err(err) => return tracing::error!(%err, "watch: could not open library"),
        };
        let mut added = 0;
        for path in changed {
            let files = if path.is_dir() {
                scan_folder(&path)
            } else if path.is_file() {
                vec![path]
            } else {
                continue; // gone: prune_missing below handles it
            };
            for file in files {
                if let Ok(ImportOutcome::Added(_)) = lib.index_in_place(&file) {
                    added += 1;
                }
            }
        }
        let pruned = lib.prune_missing().unwrap_or(0);
        if added > 0 || pruned > 0 {
            tracing::info!(added, pruned, "watched folder changed");
            let toast = (added > 0).then(|| {
                if added == 1 {
                    "New book added".to_string()
                } else {
                    format!("{added} new books added")
                }
            });
            notify_ui(weak.clone(), toast);
        }
    });

    let mut watcher = match watcher {
        Ok(w) => w,
        Err(err) => {
            tracing::error!(%err, "could not start folder watcher");
            return None;
        }
    };
    if let Ok(lib) = Library::open(paths) {
        for folder in lib.watched_folders().unwrap_or_default() {
            if let Err(err) = watcher.watch(&folder) {
                tracing::warn!(%err, ?folder, "could not watch folder");
            }
        }
    }
    Some(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_is_stable_and_safe_for_short_hashes() {
        assert_eq!(tint_for("ab12"), tint_for("ab99"));
        let _ = tint_for("");
        let _ = tint_for("zz");
    }

    #[test]
    fn long_titles_are_cut() {
        assert_eq!(shortened("Émile", 5), "Émile");
        assert_eq!(shortened("The Origin of Species", 11), "The Origin\u{2026}");
    }

    #[test]
    fn tally_messages() {
        let t = Tally {
            added: 3,
            duplicates: 1,
            failed: 0,
        };
        assert_eq!(t.message(), "Added 3 books · 1 was already in your library");
        assert_eq!(Tally::default().message(), "No EPUB or PDF files found");
        let t = Tally {
            added: 1,
            duplicates: 0,
            failed: 2,
        };
        assert_eq!(t.message(), "Added 1 book · 2 couldn't be added");
    }

    #[test]
    fn shrinks_covers_smoothly() {
        // One-pixel stripes: skipping pixels gives black or white, averaging grey.
        let mut px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(480, 640);
        for (i, p) in px.make_mut_slice().iter_mut().enumerate() {
            let v = if i % 2 == 0 { 0 } else { 255 };
            *p = slint::Rgba8Pixel::new(v, v, v, 255);
        }
        let cover = Image::from_rgba8(px);
        let small = shrink_cover(&cover, 120, 150).unwrap().to_rgba8().unwrap();
        assert_eq!((small.width(), small.height()), (120, 150));
        assert!(small.as_slice().iter().all(|p| (100..156).contains(&p.r)));
        assert!(shrink_cover(&cover, 480, 640).is_none());
        assert!(shrink_cover(&cover, 0, 0).is_none());
    }
}
