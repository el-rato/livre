//! Free books: a small hand-picked shelf, a search through all of Project
//! Gutenberg (their list is kept on this computer, `livre_core::catalogue`)
//! and OpenStax's textbooks (`crate::textbooks`), a few books from GitHub
//! (`crate::code_books`), and a click that puts a book
//! in the library. Fills `FreeState`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use livre_core::{
    AppPaths, Catalogue, FIRST_TEXTBOOK, FreeBook, ImportOutcome, Library, Subject, Textbook,
    textbooks::search as search_textbooks,
};
use slint::{ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel, Weak};

use crate::code_books::{self, CodeBook};
use crate::{AppWindow, BookItem, CoverZoom, FreeShelf, FreeState, covers, textbooks};

const SITE: &str = "https://www.gutenberg.org";
/// Their list of books, made for apps like this one. About 5.6 MB.
const LIST: &str = "https://www.gutenberg.org/cache/epub/feeds/pg_catalog.csv.gz";
const LIST_BYTES: u64 = 5_600_000;
const LIST_KEEPS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Results shown. Someone who has to scroll further types another word.
const MOST: usize = 60;
/// Home's shelves, by number in `PICKS`. Each pick stands on one of them.
const SHELVES: [(&str, &[u32]); 6] = [
    (
        "Free Classics",
        &[1342, 64317, 11, 1661, 174, 55, 113, 98, 2680],
    ),
    ("Learn Something", &LEARN),
    ("Code and Computers", &code_books::SHELF),
    ("Dark and Strange", &[345, 84, 43, 36, 35, 5200, 2554]),
    ("Great Journeys", &[120, 2701, 1727, 1184, 236, 996]),
    ("Love and Longing", &[1260, 768, 514, 1399, 45, 7164, 2500]),
];
const LEARN: [u32; 8] = [
    FIRST_TEXTBOOK + 865,
    FIRST_TEXTBOOK + 775,
    FIRST_TEXTBOOK + 417,
    FIRST_TEXTBOOK + 847,
    FIRST_TEXTBOOK + 601,
    FIRST_TEXTBOOK + 620,
    FIRST_TEXTBOOK + 576,
    FIRST_TEXTBOOK + 515,
];
/// The choice "Textbooks" on the page.
const TEXTBOOKS: i32 = 6;
/// Clicking a book on its way stops it, but not the second click of two.
const STOPS_AFTER: Duration = Duration::from_secs(2);
const STOPPED: &str = "Download stopped.";
const GONE: &str = "This book isn't there any more.";
/// A shelf with fewer left on it isn't worth a line.
const LEAST: usize = 3;
/// Small covers kept from searches.
const KEEP_COVERS: usize = 800;

/// The shelf: books worth starting with, whose covers are lovely too.
const PICKS: [(u32, &str, &str); 37] = [
    (1342, "Pride and Prejudice", "Jane Austen"),
    (64317, "The Great Gatsby", "F. Scott Fitzgerald"),
    (11, "Alice's Adventures in Wonderland", "Lewis Carroll"),
    (2701, "Moby Dick", "Herman Melville"),
    (174, "The Picture of Dorian Gray", "Oscar Wilde"),
    (120, "Treasure Island", "Robert Louis Stevenson"),
    (
        1661,
        "The Adventures of Sherlock Holmes",
        "Arthur Conan Doyle",
    ),
    (2680, "Meditations", "Marcus Aurelius"),
    (345, "Dracula", "Bram Stoker"),
    (55, "The Wonderful Wizard of Oz", "L. Frank Baum"),
    (43, "Dr. Jekyll and Mr. Hyde", "Robert Louis Stevenson"),
    (1260, "Jane Eyre", "Charlotte Brontë"),
    (113, "The Secret Garden", "Frances Hodgson Burnett"),
    (1727, "The Odyssey", "Homer"),
    (36, "The War of the Worlds", "H. G. Wells"),
    (84, "Frankenstein", "Mary Shelley"),
    (1184, "The Count of Monte Cristo", "Alexandre Dumas"),
    (236, "The Jungle Book", "Rudyard Kipling"),
    (514, "Little Women", "Louisa May Alcott"),
    (2554, "Crime and Punishment", "Fyodor Dostoyevsky"),
    (1399, "Anna Karenina", "Leo Tolstoy"),
    (7164, "Gitanjali", "Rabindranath Tagore"),
    (768, "Wuthering Heights", "Emily Brontë"),
    (45, "Anne of Green Gables", "L. M. Montgomery"),
    (98, "A Tale of Two Cities", "Charles Dickens"),
    (35, "The Time Machine", "H. G. Wells"),
    (5200, "Metamorphosis", "Franz Kafka"),
    (996, "Don Quixote", "Miguel de Cervantes"),
    (2500, "Siddhartha", "Hermann Hesse"),
    (
        LEARN[0],
        "Principles of Data Science",
        "Shaun V. Ault and others",
    ),
    (
        LEARN[1],
        "Introduction to Python Programming",
        "Udayan Das and others",
    ),
    (LEARN[2], "Psychology", "Rose M. Spielman and others"),
    (
        LEARN[3],
        "Introduction to Computer Science",
        "Jean-Claude Franchitti",
    ),
    (LEARN[4], "Introduction to Philosophy", "Nathan Smith"),
    (
        LEARN[5],
        "Principles of Economics",
        "Steven A. Greenlaw and others",
    ),
    (LEARN[6], "Astronomy", "Andrew Fraknoi and others"),
    (
        LEARN[7],
        "Introduction to Sociology",
        "Tonja R. Conerly and others",
    ),
];

fn picks() -> impl Iterator<Item = FreeBook> {
    PICKS
        .iter()
        .map(|(id, title, author)| FreeBook {
            id: *id,
            title: (*title).into(),
            author: (*author).into(),
            language: "en".into(),
        })
        .chain(code_books::all().map(CodeBook::to_free))
}

/// Small covers to fetch; a new page of results replaces what is waiting.
#[derive(Default)]
struct Wanted {
    covers: Mutex<Vec<(u32, String)>>,
    more: Condvar,
}

/// A book on its way.
struct Coming {
    part: f32, // 0..1
    since: Instant,
    stop: Arc<AtomicBool>,
}

struct Free {
    weak: Weak<AppWindow>,
    paths: AppPaths,
    list: Option<Catalogue>,
    /// The list is on its way.
    getting: bool,
    /// Why there is no list, or how much of it is here.
    list_state: (bool, f32),
    textbooks: Vec<Textbook>,
    getting_textbooks: bool,
    textbooks_failed: bool,
    /// The page has been looked at: from now on the list is needed.
    visited: bool,
    /// Books already in the library: their id there.
    mine: HashMap<u32, i64>,
    coming: HashMap<u32, Coming>,
    /// On the page, and on Home's shelves.
    page: Rc<VecModel<BookItem>>,
    shelves: Vec<Rc<VecModel<BookItem>>>,
    pictures: HashMap<u32, Image>,
    wanted: Arc<Wanted>,
    /// Waits for a pause in typing.
    pause: Timer,
}

thread_local! {
    static STATE: RefCell<Option<Free>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Free) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn on_ui(f: impl FnOnce(&mut Free) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        with(f);
    });
}

fn dir(paths: &AppPaths) -> PathBuf {
    paths.root().join("free-books")
}
fn list_file(paths: &AppPaths) -> PathBuf {
    dir(paths).join("list.db")
}
/// A newer list, waiting to take the old one's place: that one is open, and
/// Windows doesn't replace open files.
fn new_list_file(paths: &AppPaths) -> PathBuf {
    dir(paths).join("list-new.db")
}
fn picture_file(dir: &Path, id: u32) -> PathBuf {
    dir.join("covers").join(format!("{id}.jpg"))
}

pub fn install(ui: &AppWindow, paths: &AppPaths) {
    let page = Rc::<VecModel<_>>::default();
    clear_unfinished(&dir(paths));
    let (textbooks, old) = textbooks::load(paths);
    let state = ui.global::<FreeState>();
    state.set_books(ModelRc::from(page.clone()));
    STATE.with(|s| {
        *s.borrow_mut() = Some(Free {
            weak: ui.as_weak(),
            paths: paths.clone(),
            list: None,
            getting: false,
            list_state: (false, 0.0),
            textbooks,
            getting_textbooks: false,
            textbooks_failed: false,
            visited: false,
            mine: HashMap::new(),
            coming: HashMap::new(),
            page,
            shelves: Vec::new(),
            pictures: HashMap::new(),
            wanted: start_picture_threads(&dir(paths)),
            pause: Timer::default(),
        });
    });
    if old {
        with(Free::get_textbooks);
    }
    state.on_visited(|| {
        with(Free::visit);
    });
    state.on_query(|| {
        with(Free::query);
    });
    state.on_get_list(|| {
        with(|f| match f.subject() {
            TEXTBOOKS => f.get_textbooks(),
            _ => f.get_list(),
        });
    });
    let weak = ui.as_weak();
    state.on_choose(move |id| {
        let Ok(id) = u32::try_from(id) else { return };
        // Opening a book reloads things here: not while borrowed.
        let book = with(|f| f.choose(id)).flatten();
        if let (Some(book), Some(ui)) = (book, weak.upgrade()) {
            // Its cover here isn't the one in the library to return to.
            ui.global::<CoverZoom>().set_book(BookItem::default());
            ui.invoke_open(book as i32);
        }
    });
}

/// The library was reloaded.
pub fn library_changed(lib: &Library) {
    with(|f| {
        match lib.free_numbers() {
            Ok(mine) => f.mine = mine,
            Err(err) => tracing::warn!(%err, "free books: library error"),
        }
        f.show_home();
        // What is on the page stays; only "Get" and "Read" may change.
        f.renew(|_| true);
    });
}

impl Free {
    fn item(&mut self, book: &FreeBook) -> BookItem {
        let picture = self.picture(book.id);
        let mut author = book.author.clone();
        if !book.language.starts_with("en") && !book.language.is_empty() {
            author = format!("{} \u{b7} {author}", language(&book.language));
        }
        BookItem {
            id: book.id as i32,
            title: book.title.as_str().into(),
            author: author.trim_end_matches([' ', '\u{b7}']).into(),
            format: "epub".into(),
            has_cover: picture.is_some(),
            tint: crate::library_ui::tint_for(&format!("{:02x}", book.id % 251)),
            cover: picture.unwrap_or_default(),
            note: self.note(book.id).into(),
            free: true,
            ..Default::default()
        }
    }

    fn note(&self, id: u32) -> String {
        match self.coming.get(&id) {
            Some(coming) => format!("{:.0}%", coming.part * 100.0),
            None if self.mine.contains_key(&id) => "Read".into(),
            // Textbooks can be large.
            None => {
                let code = code_books::get(id).map(|b| b.bytes);
                match code.or_else(|| Some(self.textbook(id)?.bytes)) {
                    Some(bytes) if bytes > 0 => {
                        format!("Get \u{b7} {}", textbooks::size(bytes))
                    }
                    _ => "Get".into(),
                }
            }
        }
    }

    fn textbook(&self, id: u32) -> Option<&Textbook> {
        self.textbooks.iter().find(|b| b.id == id)
    }

    /// The subject chosen on the page.
    fn subject(&self) -> i32 {
        self.weak
            .upgrade()
            .map_or(0, |ui| ui.global::<FreeState>().get_subject())
    }

    fn picture(&mut self, id: u32) -> Option<Image> {
        if let Some(img) = self.pictures.get(&id) {
            return Some(img.clone());
        }
        let file = picture_file(&dir(&self.paths), id);
        if let Some(cover) = code_books::get(id).and_then(|b| b.cover)
            && !file.is_file()
        {
            let made = file.parent().map(std::fs::create_dir_all);
            made.and_then(|_| std::fs::write(&file, cover).ok())?;
        }
        let img = file
            .metadata()
            .is_ok_and(|m| m.len() > 0) // empty: it has none
            .then(|| Image::load_from_path(&file).ok())
            .flatten()?;
        self.pictures.insert(id, img.clone());
        Some(img)
    }

    /// Bring the books shown up to date, where `which` says so.
    fn renew(&mut self, which: impl Fn(u32) -> bool) {
        let shown: Vec<_> = self.shelves.iter().chain([&self.page]).cloned().collect();
        for model in shown {
            for i in 0..model.row_count() {
                let Some(mut item) = model.row_data(i) else {
                    continue;
                };
                let id = item.id as u32;
                if !which(id) {
                    continue;
                }
                let note = self.note(id);
                let picture = if item.has_cover {
                    None
                } else {
                    self.picture(id)
                };
                if item.note == note && picture.is_none() {
                    continue;
                }
                item.note = note.into();
                if let Some(picture) = picture {
                    item.has_cover = true;
                    item.cover = picture;
                }
                model.set_row_data(i, item);
            }
        }
    }

    fn show_home(&mut self) {
        let left: Vec<(&str, Vec<FreeBook>)> = SHELVES
            .iter()
            .map(|(title, ids)| {
                let books = ids.iter().filter(|id| !self.mine.contains_key(id));
                let books = books.filter_map(|id| picks().find(|b| b.id == *id));
                (*title, books.collect())
            })
            .filter(|(_, books): &(_, Vec<_>)| books.len() >= LEAST)
            .collect();
        let same = left.len() == self.shelves.len()
            && left.iter().zip(&self.shelves).all(|((_, books), shown)| {
                books.len() == shown.row_count()
                    && books
                        .iter()
                        .zip(shown.iter())
                        .all(|(b, item)| b.id as i32 == item.id)
            });
        if same {
            return; // they may be scrolled, or have the keyboard
        }
        let mut rows = Vec::new();
        self.shelves.clear();
        for (title, books) in left {
            let items: Vec<BookItem> = books.iter().map(|b| self.item(b)).collect();
            let model = Rc::new(VecModel::from(items));
            self.shelves.push(model.clone());
            rows.push(FreeShelf {
                title: title.into(),
                books: ModelRc::from(model),
            });
        }
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<FreeState>()
                .set_shelves(ModelRc::new(VecModel::from(rows)));
        }
        self.want_pictures();
    }

    fn visit(&mut self) {
        if self.visited {
            return;
        }
        self.visited = true;
        self.open_list();
        let old = std::fs::metadata(list_file(&self.paths))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_none_or(|age| age > LIST_KEEPS);
        if self.list.is_none() || old {
            self.get_list();
        }
        if self.textbooks.is_empty() {
            self.get_textbooks();
        }
        self.query();
    }

    fn open_list(&mut self) {
        self.list = None;
        let (file, new) = (list_file(&self.paths), new_list_file(&self.paths));
        if new.is_file()
            && let Err(err) = std::fs::rename(&new, &file)
        {
            tracing::warn!(%err, "could not take the new list of free books");
        }
        if !file.is_file() {
            return;
        }
        let opened = Catalogue::open(&file).and_then(|c| Ok((c.count()?, c)));
        match opened {
            Ok((count, list)) => {
                self.list = Some(list);
                if let Some(ui) = self.weak.upgrade() {
                    ui.global::<FreeState>()
                        .set_total(thousands(count).as_str().into());
                }
            }
            Err(err) => {
                tracing::warn!(%err, "free books: the list is damaged");
                let _ = std::fs::remove_file(&file);
            }
        }
    }

    /// Fetch the list, or a newer one.
    fn get_list(&mut self) {
        if std::mem::replace(&mut self.getting, true) {
            return;
        }
        self.show_list_state(false, 0.0);
        let paths = self.paths.clone();
        let spawned = std::thread::Builder::new()
            .name("free-books-list".into())
            .spawn(move || {
                let got = fetch_list(&new_list_file(&paths), &|part| {
                    on_ui(move |f| f.show_list_state(false, part));
                });
                on_ui(move |f| {
                    f.getting = false;
                    match got {
                        Ok(count) => {
                            tracing::info!(count, "list of free books ready");
                            f.open_list();
                        }
                        Err(err) => tracing::warn!(%err, "could not get the list of free books"),
                    }
                    f.show_list_state(f.list.is_none(), 0.0);
                    f.query();
                });
            });
        if spawned.is_err() {
            self.getting = false;
        }
    }

    /// Fetch the list of textbooks, or a newer one.
    fn get_textbooks(&mut self) {
        if std::mem::replace(&mut self.getting_textbooks, true) {
            return;
        }
        self.textbooks_failed = false;
        self.show_state();
        let paths = self.paths.clone();
        let spawned = std::thread::Builder::new()
            .name("textbooks-list".into())
            .spawn(move || {
                let got = textbooks::fetch(&paths);
                on_ui(move |f| {
                    f.getting_textbooks = false;
                    match got {
                        Ok(books) => {
                            tracing::info!(count = books.len(), "list of textbooks ready");
                            f.textbooks = books;
                        }
                        Err(err) => tracing::warn!(%err, "could not get the list of textbooks"),
                    }
                    f.textbooks_failed = f.textbooks.is_empty();
                    f.renew(Textbook::is); // their sizes
                    if f.visited && f.subject() == TEXTBOOKS {
                        f.query();
                    } else {
                        f.want_pictures();
                    }
                });
            });
        if spawned.is_err() {
            self.getting_textbooks = false;
        }
    }

    fn show_list_state(&mut self, failed: bool, progress: f32) {
        self.list_state = (failed, progress);
        self.show_state();
    }

    /// How the list that the page is about is doing.
    fn show_state(&self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<FreeState>();
        let (ready, failed, progress) = if state.get_subject() == TEXTBOOKS {
            let ready = !self.textbooks.is_empty();
            (ready, self.textbooks_failed, 0.5)
        } else {
            let (failed, progress) = self.list_state;
            (self.list.is_some(), failed, progress)
        };
        state.set_ready(ready);
        state.set_failed(failed);
        state.set_progress(progress);
    }

    /// Show what was asked for: the shelf, a subject, or a search.
    fn query(&mut self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        self.show_state();
        let state = ui.global::<FreeState>();
        let text = state.get_search().to_string();
        let chosen = state.get_subject();
        let subject = match chosen {
            1 => Subject::Mystery,
            2 => Subject::Adventure,
            3 => Subject::ScienceFiction,
            4 => Subject::Romance,
            5 => Subject::Philosophy,
            _ => Subject::All,
        };
        let textbooks = || {
            search_textbooks(&self.textbooks, &text)
                .into_iter()
                .map(Textbook::to_free)
        };
        let books: Vec<FreeBook> = if chosen == TEXTBOOKS {
            textbooks().collect()
        } else if text.trim().is_empty() && subject == Subject::All {
            picks().collect()
        } else {
            let found = self
                .list
                .as_ref()
                .map(|list| list.search(&text, subject, MOST));
            let found = found
                .transpose()
                .map_err(|err| tracing::warn!(%err, "free books: search failed"))
                .ok()
                .flatten()
                .unwrap_or_default();
            // One or two letters would bring half of the textbooks.
            let also = subject == Subject::All && text.trim().chars().count() > 2;
            let code = || code_books::search(&text).map(CodeBook::to_free);
            let also = also
                .then(|| code().chain(textbooks()))
                .into_iter()
                .flatten();
            also.chain(found).collect()
        };
        let items: Vec<BookItem> = books.iter().map(|b| self.item(b)).collect();
        self.page.set_vec(items);
        // Not for every letter typed.
        self.pause
            .start(TimerMode::SingleShot, Duration::from_millis(350), || {
                with(|f| f.want_pictures());
            });
    }

    /// Ask for the covers of what is shown, those at the top first.
    fn want_pictures(&mut self) {
        let mut ids: Vec<u32> = Vec::new();
        let page = self.visited.then(|| self.page.clone());
        for model in page.iter().chain(&self.shelves) {
            ids.extend(model.iter().filter(|b| !b.has_cover).map(|b| b.id as u32));
        }
        ids.reverse(); // taken from the end
        let covers = ids.into_iter().filter_map(|id| {
            if code_books::get(id).is_some() {
                return None; // comes with Livre, or there is none
            }
            let url = if Textbook::is(id) {
                self.textbook(id)?.cover.clone()
            } else {
                format!("{SITE}/cache/epub/{id}/pg{id}.cover.medium.jpg")
            };
            (!url.is_empty()).then_some((id, url))
        });
        if let Ok(mut wanted) = self.wanted.covers.lock() {
            *wanted = covers.collect();
        }
        self.wanted.more.notify_all();
    }

    /// A click on a book: returns its id in the library if it's there to be
    /// read, else starts the download, or stops it.
    fn choose(&mut self, id: u32) -> Option<i64> {
        if let Some(book) = self.mine.get(&id) {
            return Some(*book);
        }
        if let Some(coming) = self.coming.get(&id) {
            if coming.since.elapsed() > STOPS_AFTER {
                coming.stop.store(true, Ordering::Relaxed);
            }
            return None;
        }
        let textbook = self.textbook(id).cloned();
        if Textbook::is(id) && textbook.is_none() {
            self.get_textbooks(); // it says where the book is
            if let Some(ui) = self.weak.upgrade() {
                let text = "Getting the list of textbooks. Try again in a moment.";
                ui.invoke_show_toast(text.into());
            }
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let coming = Coming {
            part: 0.0,
            since: Instant::now(),
            stop: stop.clone(),
        };
        self.coming.insert(id, coming);
        self.renew(|b| b == id);
        let paths = self.paths.clone();
        let spawned = std::thread::Builder::new()
            .name("free-book".into())
            .spawn(move || {
                let progress = |part| {
                    on_ui(move |f| {
                        if let Some(coming) = f.coming.get_mut(&id) {
                            coming.part = part;
                            f.renew(|b| b == id);
                        }
                    });
                };
                let got = get_book(id, textbook.as_ref(), &paths, &progress, &stop);
                let _ = slint::invoke_from_event_loop(move || arrived(id, got));
            });
        if spawned.is_err() {
            self.coming.remove(&id);
            self.renew(|b| b == id);
        }
        None
    }
}

/// A download has ended. The reload comes back to this module, so nothing may
/// be borrowed here.
fn arrived(id: u32, got: Result<String, String>) {
    let Some(ui) = with(|f| {
        f.coming.remove(&id);
        f.renew(|b| b == id);
        f.weak.upgrade()
    })
    .flatten() else {
        return;
    };
    match got {
        Ok(title) => {
            tracing::info!(id, %title, "free book added");
            ui.invoke_refresh_requested();
            let title = crate::library_ui::shortened(&title, 42);
            ui.invoke_show_toast(format!("\u{201c}{title}\u{201d} is in your library").into());
        }
        Err(err) => {
            tracing::warn!(id, %err, "free book not added");
            ui.invoke_show_toast(err.into());
        }
    }
}

/// Counts what passes through, to show how far a download is, and ends it
/// when asked to.
struct Counting<'a, R> {
    from: R,
    total: u64,
    done: u64,
    shown: f32,
    progress: &'a dyn Fn(f32),
    stop: &'a AtomicBool,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::other(STOPPED));
        }
        let n = self.from.read(buf)?;
        self.done += n as u64;
        let part = (self.done as f32 / self.total.max(1) as f32).min(0.99);
        if part - self.shown >= 0.02 {
            self.shown = part;
            (self.progress)(part);
        }
        Ok(n)
    }
}

fn fetch<'a>(
    url: &str,
    guess: u64,
    progress: &'a dyn Fn(f32),
    stop: &'a AtomicBool,
) -> Result<impl Read + 'a, String> {
    let site = if url.starts_with(SITE) {
        "Project Gutenberg"
    } else if url.starts_with("https://github.com/") {
        "GitHub"
    } else {
        "OpenStax"
    };
    let answer = covers::agent()
        .get(url)
        .set("Accept-Encoding", "identity")
        .call()
        .map_err(|err| {
            tracing::warn!(%err, site, "request failed");
            match err {
                ureq::Error::Status(404, _) => GONE.to_string(),
                ureq::Error::Status(..) => format!("{site} is busy. Try again later."),
                ureq::Error::Transport(_) => format!("Couldn't reach {site}. Are you online?"),
            }
        })?;
    let total = answer
        .header("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(guess);
    Ok(Counting {
        from: answer.into_reader(),
        total,
        done: 0,
        shown: 0.0,
        progress,
        stop,
    })
}

fn fetch_list(to: &Path, progress: &dyn Fn(f32)) -> Result<usize, String> {
    let dir = to.parent().unwrap_or(to);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let go_on = AtomicBool::new(false);
    let list = fetch(LIST, LIST_BYTES, progress, &go_on)?;
    Catalogue::build(flate2::read::GzDecoder::new(list), to).map_err(|e| e.to_string())
}

/// Download a book and add it to the library. Returns its title.
fn get_book(
    id: u32,
    textbook: Option<&Textbook>,
    paths: &AppPaths,
    progress: &dyn Fn(f32),
    stop: &AtomicBool,
) -> Result<String, String> {
    const NOT_SAVED: &str = "The book couldn't be saved.";
    let dir = dir(paths);
    std::fs::create_dir_all(&dir).map_err(|_| NOT_SAVED)?;
    let code = code_books::get(id);
    let (urls, guess, kind) = match (textbook, code) {
        (Some(book), _) => (vec![book.pdf.clone()], book.bytes, "pdf"),
        (_, Some(book)) => (book.addresses(), book.bytes, book.kind()),
        _ => {
            let url = format!("{SITE}/ebooks/{id}.epub3.images");
            (vec![url], 1_000_000, "epub")
        }
    };
    let name = textbook.map(|b| (b.title.as_str(), b.author.as_str()));
    let name = name.or(code.map(|b| (b.title, b.author)));
    let mut from = Err(GONE.to_string());
    for url in &urls {
        from = fetch(url, guess, progress, stop);
        if !from.as_ref().is_err_and(|err| err == GONE) {
            break;
        }
    }
    let mut from = from?;
    let file = dir.join(format!("{id}.{kind}"));
    let added = (|| {
        let mut to = std::fs::File::create(&file).map_err(|_| NOT_SAVED)?;
        std::io::copy(&mut from, &mut to).map_err(|_| {
            if stop.load(Ordering::Relaxed) {
                STOPPED
            } else {
                "The download stopped. Try again."
            }
        })?;
        to.flush().map_err(|_| NOT_SAVED)?;
        drop(to);
        // A page that says "too many visitors" is no book.
        let sound = if kind == "pdf" {
            livre_pdf::read_metadata(&file).is_ok()
        } else {
            livre_epub::read_metadata(&file).is_ok()
        };
        if !sound {
            return Err("The site didn't send the book. Try again later.");
        }
        let lib = Library::open(paths).map_err(|_| NOT_SAVED)?;
        let added = match name {
            Some((title, author)) => lib.import_as(&file, title, author),
            None => lib.import(&file),
        };
        let book = match added.map_err(|_| NOT_SAVED)? {
            ImportOutcome::Added(book) => {
                // Full of tables, boxes and figures: the text alone reads
                // badly, and takes long to work out.
                if kind == "pdf" && book.as_pages.is_none() {
                    lib.set_as_pages(book.id, true).map_err(|_| NOT_SAVED)?;
                }
                let plain = match (textbook, code) {
                    (Some(_), _) => false,
                    (_, Some(code)) => code.cover.is_none(),
                    _ => lib
                        .own_cover(&book)
                        .is_some_and(|c| covers::is_stand_in(&c)),
                };
                if plain {
                    lib.drop_cover(book.id).map_err(|_| NOT_SAVED)?;
                }
                book.id
            }
            ImportOutcome::Duplicate(book) => book,
        };
        lib.set_free_number(book, id).map_err(|_| NOT_SAVED)?;
        let title = lib.get(book).ok().flatten().map(|b| b.title);
        Ok(title.unwrap_or_default())
    })();
    let _ = std::fs::remove_file(&file); // the library has its own copy
    added.map_err(str::to_string)
}

/// Downloads that were cut off when Livre closed.
fn clear_unfinished(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "epub" || e == "pdf") {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Three threads that fetch the small covers wanted, and keep them.
fn start_picture_threads(dir: &Path) -> Arc<Wanted> {
    let wanted = Arc::new(Wanted::default());
    let kept = dir.join("covers");
    if std::fs::read_dir(&kept).is_ok_and(|files| files.count() > KEEP_COVERS) {
        let _ = std::fs::remove_dir_all(&kept);
    }
    for _ in 0..3 {
        let (wanted, dir) = (wanted.clone(), dir.to_path_buf());
        let _ = std::thread::Builder::new()
            .name("free-covers".into())
            .spawn(move || {
                let agent = covers::agent();
                // Not asked for twice, also if it isn't there.
                loop {
                    let Some((id, url)) = next_wanted(&wanted) else {
                        return;
                    };
                    let file = picture_file(&dir, id);
                    let save = if Textbook::is(id) {
                        covers::save_textbook
                    } else {
                        covers::save_small
                    };
                    let here = file.is_file()
                        || (std::fs::create_dir_all(dir.join("covers")).is_ok()
                            && save(&agent, &url, &file));
                    if here {
                        on_ui(move |f| f.renew(|b| b == id));
                    }
                }
            });
    }
    wanted
}

fn next_wanted(wanted: &Wanted) -> Option<(u32, String)> {
    let mut covers = wanted.covers.lock().ok()?;
    loop {
        if let Some(cover) = covers.pop() {
            // Home and the page may both want it.
            covers.retain(|other| other.0 != cover.0);
            return Some(cover);
        }
        covers = wanted.more.wait(covers).ok()?;
    }
}

/// "78572" → "78,572".
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

fn language(code: &str) -> String {
    let name = match code.split([';', '-', ' ']).next().unwrap_or_default() {
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "nl" => "Dutch",
        "fi" => "Finnish",
        "sv" => "Swedish",
        "da" => "Danish",
        "hu" => "Hungarian",
        "pl" => "Polish",
        "el" => "Greek",
        "la" => "Latin",
        "zh" => "Chinese",
        "ja" => "Japanese",
        "ru" => "Russian",
        "eo" => "Esperanto",
        "tl" => "Tagalog",
        other => return other.to_uppercase(),
    };
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shelf_has_no_book_twice() {
        let ids: std::collections::HashSet<u32> = picks().map(|b| b.id).collect();
        assert_eq!(ids.len(), PICKS.len() + code_books::SHELF.len());
        // On Home, each stands on one shelf.
        let mut there: Vec<u32> = SHELVES.iter().flat_map(|s| s.1).copied().collect();
        there.sort_unstable();
        let mut all: Vec<u32> = ids.into_iter().collect();
        all.sort_unstable();
        assert_eq!(there, all);
    }

    #[test]
    fn writes_numbers_and_languages() {
        assert_eq!(thousands(78_572), "78,572");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!(language("fr"), "French");
        assert_eq!(language("fr; en"), "French");
        assert_eq!(language("cy"), "CY");
    }

    #[test]
    fn covers_are_fetched_from_the_top_and_once() {
        let wanted = Wanted::default();
        *wanted.covers.lock().unwrap() = [3, 1, 2, 1].map(|id| (id, String::new())).into();
        for id in [1, 2, 3] {
            assert_eq!(next_wanted(&wanted).unwrap().0, id);
        }
    }

    /// Asks the real site: `cargo test -p livre-app -- --ignored`.
    #[test]
    #[ignore = "needs the internet"]
    fn gets_a_real_book() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(tmp.path()).unwrap();
        let go = AtomicBool::new(false);
        let title = get_book(11, None, &paths, &|_| {}, &go).unwrap();
        assert!(title.starts_with("Alice"));
        let lib = Library::open(&paths).unwrap();
        let book = lib.get(lib.free_numbers().unwrap()[&11]).unwrap().unwrap();
        assert!(book.cover_path.is_some() && book.file_path.is_file());
        assert!(!dir(&paths).join("11.epub").exists());
        assert!(get_book(999_999_999, None, &paths, &|_| {}, &go).is_err());

        // One from GitHub, a PDF with only a title page.
        let algebra = code_books::SHELF[5];
        get_book(algebra, None, &paths, &|_| {}, &go).unwrap();
        let book = lib.get(lib.free_numbers().unwrap()[&algebra]);
        let book = book.unwrap().unwrap();
        assert_eq!(book.title, "The Little Book of Linear Algebra");
        assert_eq!((book.as_pages, book.cover_path), (Some(true), None));

        // The smallest textbook, and one stopped on the way.
        let books = textbooks::fetch(&paths).unwrap();
        let small = books.iter().filter(|b| b.bytes > 0);
        let small = small.min_by_key(|b| b.bytes).unwrap();
        let stop = AtomicBool::new(false);
        let stopping = |_| stop.store(true, Ordering::Relaxed);
        let stopped = get_book(small.id, Some(small), &paths, &stopping, &stop);
        assert_eq!(stopped.unwrap_err(), STOPPED);
        assert!(!dir(&paths).join(format!("{}.pdf", small.id)).exists());
        get_book(small.id, Some(small), &paths, &|_| {}, &go).unwrap();
        let book = lib.get(lib.free_numbers().unwrap()[&small.id]);
        let book = book.unwrap().unwrap();
        assert_eq!((&book.title, &book.author), (&small.title, &small.author));
        assert_eq!(book.as_pages, Some(true));
    }

    /// Asks the real site, and takes a newer list as the app does.
    #[test]
    #[ignore = "needs the internet"]
    fn gets_the_real_list() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(tmp.path()).unwrap();
        let (file, new) = (list_file(&paths), new_list_file(&paths));
        std::fs::create_dir_all(dir(&paths)).unwrap();
        Catalogue::build("Text#,Type\n".as_bytes(), &file).ok();
        let old = Catalogue::open(&file).ok();
        assert!(fetch_list(&new, &|_| {}).unwrap() > 50_000);
        drop(old);
        std::fs::rename(&new, &file).unwrap();
        let list = Catalogue::open(&file).unwrap();
        let found = list.search("moby dick melville", Subject::All, 5).unwrap();
        assert!(found.iter().any(|b| b.author.contains("Melville")));
    }
}
