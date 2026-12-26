//! Free books from Project Gutenberg: a small hand-picked shelf, a search
//! through their whole list (kept on this computer, `livre_core::catalogue`),
//! and a click that puts a book in the library. Fills `FreeState`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use livre_core::{AppPaths, Catalogue, FreeBook, ImportOutcome, Library, Subject};
use slint::{ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel, Weak};

use crate::{AppWindow, BookItem, CoverZoom, FreeState, covers};

const SITE: &str = "https://www.gutenberg.org";
/// Their list of books, made for apps like this one. About 5.6 MB.
const LIST: &str = "https://www.gutenberg.org/cache/epub/feeds/pg_catalog.csv.gz";
const LIST_BYTES: u64 = 5_600_000;
const LIST_KEEPS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Results shown. Someone who has to scroll further types another word.
const MOST: usize = 60;
/// While the library is this small, Home offers some of the shelf.
const SMALL_LIBRARY: usize = 8;
const ON_HOME: usize = 12;
/// Small covers kept from searches.
const KEEP_COVERS: usize = 800;

/// The shelf: books worth starting with, whose covers are lovely too.
const PICKS: [(u32, &str, &str); 29] = [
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
];

fn picks() -> impl Iterator<Item = FreeBook> {
    PICKS.iter().map(|(id, title, author)| FreeBook {
        id: *id,
        title: (*title).into(),
        author: (*author).into(),
        language: "en".into(),
    })
}

/// Small covers to fetch; a new page of results replaces what is waiting.
#[derive(Default)]
struct Wanted {
    ids: Mutex<Vec<u32>>,
    more: Condvar,
}

struct Free {
    weak: Weak<AppWindow>,
    paths: AppPaths,
    list: Option<Catalogue>,
    /// The list is on its way.
    getting: bool,
    /// The page has been looked at: from now on the list is needed.
    visited: bool,
    /// Books already in the library: their id there.
    mine: HashMap<u32, i64>,
    /// Being downloaded, how far (0..1).
    coming: HashMap<u32, f32>,
    /// On the page, and on Home.
    page: Rc<VecModel<BookItem>>,
    home: Rc<VecModel<BookItem>>,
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
    let (page, home) = (Rc::<VecModel<_>>::default(), Rc::<VecModel<_>>::default());
    let state = ui.global::<FreeState>();
    state.set_books(ModelRc::from(page.clone()));
    state.set_home(ModelRc::from(home.clone()));
    STATE.with(|s| {
        *s.borrow_mut() = Some(Free {
            weak: ui.as_weak(),
            paths: paths.clone(),
            list: None,
            getting: false,
            visited: false,
            mine: HashMap::new(),
            coming: HashMap::new(),
            page,
            home,
            pictures: HashMap::new(),
            wanted: start_picture_threads(&dir(paths)),
            pause: Timer::default(),
        });
    });
    state.on_visited(|| {
        with(Free::visit);
    });
    state.on_query(|| {
        with(Free::query);
    });
    state.on_get_list(|| {
        with(Free::get_list);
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
pub fn library_changed(lib: &Library, count: usize) {
    with(|f| {
        match lib.from_gutenberg() {
            Ok(mine) => f.mine = mine,
            Err(err) => tracing::warn!(%err, "free books: library error"),
        }
        f.show_home(count);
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
            Some(part) => format!("{:.0}%", part * 100.0),
            None if self.mine.contains_key(&id) => "Read".into(),
            None => "Get".into(),
        }
    }

    fn picture(&mut self, id: u32) -> Option<Image> {
        if let Some(img) = self.pictures.get(&id) {
            return Some(img.clone());
        }
        let file = picture_file(&dir(&self.paths), id);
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
        for model in [self.page.clone(), self.home.clone()] {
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

    fn show_home(&mut self, library: usize) {
        let books: Vec<FreeBook> = if library < SMALL_LIBRARY {
            picks()
                .filter(|b| !self.mine.contains_key(&b.id))
                .take(ON_HOME)
                .collect()
        } else {
            Vec::new()
        };
        let same = books.len() == self.home.row_count()
            && books
                .iter()
                .zip(self.home.iter())
                .all(|(b, item)| b.id as i32 == item.id);
        if same {
            return; // it may be scrolled, or have the keyboard
        }
        let items: Vec<BookItem> = books.iter().map(|b| self.item(b)).collect();
        self.home.set_vec(items);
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

    fn show_list_state(&self, failed: bool, progress: f32) {
        if let Some(ui) = self.weak.upgrade() {
            let state = ui.global::<FreeState>();
            state.set_ready(self.list.is_some());
            state.set_failed(failed);
            state.set_progress(progress);
        }
    }

    /// Show what was asked for: the shelf, a subject, or a search.
    fn query(&mut self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<FreeState>();
        let text = state.get_search().to_string();
        let subject = match state.get_subject() {
            1 => Subject::Mystery,
            2 => Subject::Adventure,
            3 => Subject::ScienceFiction,
            4 => Subject::Romance,
            5 => Subject::Philosophy,
            _ => Subject::All,
        };
        let books: Vec<FreeBook> = if text.trim().is_empty() && subject == Subject::All {
            picks().collect()
        } else {
            let found = self
                .list
                .as_ref()
                .map(|list| list.search(&text, subject, MOST));
            found
                .transpose()
                .map_err(|err| tracing::warn!(%err, "free books: search failed"))
                .ok()
                .flatten()
                .unwrap_or_default()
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
        for model in page.iter().chain([&self.home]) {
            ids.extend(model.iter().filter(|b| !b.has_cover).map(|b| b.id as u32));
        }
        ids.reverse(); // taken from the end
        if let Ok(mut wanted) = self.wanted.ids.lock() {
            *wanted = ids;
        }
        self.wanted.more.notify_all();
    }

    /// A click on a book: returns its id in the library if it's there to be
    /// read, else starts the download.
    fn choose(&mut self, id: u32) -> Option<i64> {
        if let Some(book) = self.mine.get(&id) {
            return Some(*book);
        }
        if self.coming.insert(id, 0.0).is_some() {
            return None; // on its way
        }
        self.renew(|b| b == id);
        let paths = self.paths.clone();
        let spawned = std::thread::Builder::new()
            .name("free-book".into())
            .spawn(move || {
                let got = get_book(id, &paths, &|part| {
                    on_ui(move |f| {
                        if let Some(p) = f.coming.get_mut(&id) {
                            *p = part;
                            f.renew(|b| b == id);
                        }
                    });
                });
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

/// Counts what passes through, to show how far a download is.
struct Counting<'a, R> {
    from: R,
    total: u64,
    done: u64,
    shown: f32,
    progress: &'a dyn Fn(f32),
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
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

fn fetch(url: &str, guess: u64, progress: &dyn Fn(f32)) -> Result<impl Read, String> {
    let answer = covers::agent().get(url).call().map_err(|err| {
        tracing::warn!(%err, "Project Gutenberg request failed");
        match err {
            ureq::Error::Status(404, _) => "This book isn't available as an EPUB.",
            ureq::Error::Status(..) => "Project Gutenberg is busy. Try again later.",
            ureq::Error::Transport(_) => "Couldn't reach Project Gutenberg. Are you online?",
        }
        .to_string()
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
    })
}

fn fetch_list(to: &Path, progress: &dyn Fn(f32)) -> Result<usize, String> {
    let dir = to.parent().unwrap_or(to);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let list = fetch(LIST, LIST_BYTES, progress)?;
    Catalogue::build(flate2::read::GzDecoder::new(list), to).map_err(|e| e.to_string())
}

/// Download a book and add it to the library. Returns its title.
fn get_book(id: u32, paths: &AppPaths, progress: &dyn Fn(f32)) -> Result<String, String> {
    const NOT_SAVED: &str = "The book couldn't be saved.";
    let dir = dir(paths);
    std::fs::create_dir_all(&dir).map_err(|_| NOT_SAVED)?;
    let url = format!("{SITE}/ebooks/{id}.epub3.images");
    let mut from = fetch(&url, 1_000_000, progress)?;
    let file = dir.join(format!("{id}.epub"));
    let added = (|| {
        let mut to = std::fs::File::create(&file).map_err(|_| NOT_SAVED)?;
        std::io::copy(&mut from, &mut to).map_err(|_| "The download stopped. Try again.")?;
        to.flush().map_err(|_| NOT_SAVED)?;
        drop(to);
        // A page that says "too many visitors" is no book.
        livre_epub::read_metadata(&file)
            .map_err(|_| "Project Gutenberg didn't send the book. Try again later.")?;
        let lib = Library::open(paths).map_err(|_| NOT_SAVED)?;
        let book = match lib.import(&file).map_err(|_| NOT_SAVED)? {
            ImportOutcome::Added(book) => {
                if lib
                    .own_cover(&book)
                    .is_some_and(|c| covers::is_stand_in(&c))
                {
                    lib.drop_cover(book.id).map_err(|_| NOT_SAVED)?;
                }
                book.id
            }
            ImportOutcome::Duplicate(book) => book,
        };
        lib.set_gutenberg(book, id).map_err(|_| NOT_SAVED)?;
        let title = lib.get(book).ok().flatten().map(|b| b.title);
        Ok(title.unwrap_or_default())
    })();
    let _ = std::fs::remove_file(&file); // the library has its own copy
    added.map_err(str::to_string)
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
                    let Some(id) = next_wanted(&wanted) else {
                        return;
                    };
                    let file = picture_file(&dir, id);
                    let url = format!("{SITE}/cache/epub/{id}/pg{id}.cover.medium.jpg");
                    let here = file.is_file()
                        || (std::fs::create_dir_all(dir.join("covers")).is_ok()
                            && covers::save_small(&agent, &url, &file));
                    if here {
                        on_ui(move |f| f.renew(|b| b == id));
                    }
                }
            });
    }
    wanted
}

fn next_wanted(wanted: &Wanted) -> Option<u32> {
    let mut ids = wanted.ids.lock().ok()?;
    loop {
        if let Some(id) = ids.pop() {
            // Home and the page may both want it.
            ids.retain(|other| *other != id);
            return Some(id);
        }
        ids = wanted.more.wait(ids).ok()?;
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
        assert_eq!(ids.len(), PICKS.len());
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
        *wanted.ids.lock().unwrap() = vec![3, 1, 2, 1];
        assert_eq!(next_wanted(&wanted), Some(1));
        assert_eq!(next_wanted(&wanted), Some(2));
        assert_eq!(next_wanted(&wanted), Some(3));
    }

    /// Asks the real site: `cargo test -p livre-app -- --ignored`.
    #[test]
    #[ignore = "needs the internet"]
    fn gets_a_real_book() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(tmp.path()).unwrap();
        let title = get_book(11, &paths, &|_| {}).unwrap();
        assert!(title.starts_with("Alice"));
        let lib = Library::open(&paths).unwrap();
        let book = lib
            .get(lib.from_gutenberg().unwrap()[&11])
            .unwrap()
            .unwrap();
        assert!(book.cover_path.is_some() && book.file_path.is_file());
        assert!(!dir(&paths).join("11.epub").exists());
        assert!(get_book(999_999_999, &paths, &|_| {}).is_err());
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
