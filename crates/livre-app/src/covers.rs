//! Covers for books that come without one, from Open Library
//! (openlibrary.org, the Internet Archive's free catalogue). A book gets one
//! on its own only when title and author both match; the "Change Cover" sheet
//! offers those of its other editions.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use livre_core::{AppPaths, Book, Library, Settings};
use serde_json::Value;
use slint::{ComponentHandle, Image, ModelRc, SharedPixelBuffer, VecModel, Weak};

use crate::{AppWindow, CoverChoice, CoverState};

const SITE: &str = "https://openlibrary.org";
const PICTURES: &str = "https://covers.openlibrary.org/b/id";
/// Offered in the sheet, with the book's own.
const CHOICES: usize = 10;
/// They ask for no more than one question a second.
const PAUSE: Duration = Duration::from_millis(1100);
/// After a failure (offline, most likely), leave it for a while.
const REST: Duration = Duration::from_secs(5 * 60);
const MOST_BYTES: u64 = 12 * 1024 * 1024;

/// The network or the site let us down: nothing is known about the book.
#[derive(Debug)]
struct Unreachable;

pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .https_only(true)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .user_agent("Livre")
        .build()
}

/// A picture, or `None` if there isn't one there.
fn picture(agent: &ureq::Agent, url: &str) -> Result<Option<Vec<u8>>, Unreachable> {
    use std::io::Read;
    let answer = match agent.get(url).call() {
        Ok(answer) => answer,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(err) => {
            tracing::debug!(%err, "no picture");
            return Err(Unreachable);
        }
    };
    let mut bytes = Vec::new();
    answer
        .into_reader()
        .take(MOST_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| Unreachable)?;
    Ok(Some(bytes))
}

fn cover_url(id: i64, size: char) -> String {
    // Without `default` a missing one is a single white pixel.
    format!("{PICTURES}/{id}-{size}.jpg?default=false")
}

fn ask(request: ureq::Request) -> Result<Value, Unreachable> {
    let text = request
        .call()
        .map_err(|err| tracing::debug!(%err, "Open Library didn't answer"))
        .map_err(|()| Unreachable)?
        .into_string()
        .map_err(|_| Unreachable)?;
    serde_json::from_str(&text).map_err(|_| Unreachable)
}

/// A book as Open Library knows it.
#[derive(Debug, PartialEq)]
struct Work {
    key: String,
    cover: Option<i64>,
}

/// The works with this title by this author.
fn works(agent: &ureq::Agent, title: &str, author: &str) -> Result<Vec<Work>, Unreachable> {
    let main = main_title(title);
    let mut asked = vec![title];
    if main != title {
        asked.push(main); // they often leave the subtitle out
    }
    for (i, wording) in asked.into_iter().enumerate() {
        if i > 0 {
            std::thread::sleep(PAUSE);
        }
        let mut request = agent
            .get(&format!("{SITE}/search.json"))
            .query("title", wording)
            .query("fields", "key,title,author_name,cover_i")
            .query("limit", "10");
        if !author.is_empty() {
            request = request.query("author", author);
        }
        let found = matching(&ask(request)?, title, author);
        if found.iter().any(|w| w.cover.is_some()) {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

fn matching(answer: &Value, title: &str, author: &str) -> Vec<Work> {
    let wanted = plain(main_title(title));
    let surname = surname(author);
    let docs = answer["docs"].as_array().map_or(&[][..], Vec::as_slice);
    docs.iter()
        .filter(|d| plain(main_title(d["title"].as_str().unwrap_or_default())) == wanted)
        .filter(|d| {
            surname.is_empty()
                || d["author_name"].as_array().is_some_and(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|n| plain(n).split(' ').any(|word| word == surname))
                })
        })
        .filter_map(|d| {
            Some(Work {
                key: d["key"]
                    .as_str()
                    .filter(|k| k.starts_with("/works/"))?
                    .into(),
                cover: d["cover_i"].as_i64().filter(|id| *id > 0),
            })
        })
        .collect()
}

/// Without subtitle and remarks: "Sapiens: A Brief History" → "Sapiens".
fn main_title(title: &str) -> &str {
    let main = title
        .split([':', ';', '(', '['])
        .next()
        .unwrap_or_default()
        .trim();
    if main.is_empty() { title.trim() } else { main }
}

/// For comparing: lower case words without accents and punctuation, and
/// without a leading article.
fn plain(text: &str) -> String {
    let folded: String = text
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !matches!(c, '\'' | '\u{2019}' | '\u{300}'..='\u{36f}'))
        .map(|c| match c {
            'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è'..='ë' | 'ē' | 'ę' | 'ě' => 'e',
            'ì'..='ï' | 'ī' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ō' | 'ő' => 'o',
            'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ś' | 'š' => 's',
            'ź' | 'ż' | 'ž' => 'z',
            'ł' => 'l',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect();
    let words: Vec<&str> = folded.split_whitespace().collect();
    match words[..] {
        ["the" | "a" | "an", ref rest @ ..] if !rest.is_empty() => rest.join(" "),
        _ => words.join(" "),
    }
}

/// The first author's last name, for comparing.
fn surname(author: &str) -> String {
    let named = crate::quote::first_name_first(author);
    let first = named.split([',', ';', '&']).next().unwrap_or_default();
    let words = plain(first);
    words
        .split(' ')
        .rfind(|w| !matches!(*w, "jr" | "sr" | "phd"))
        .unwrap_or_default()
        .to_string()
}

static LOOKING: AtomicBool = AtomicBool::new(false);
static FAILED: Mutex<Option<Instant>> = Mutex::new(None);

/// Look for covers of books that have none, one after the other, without
/// getting in the way. Cheap when there is nothing to do.
pub fn find_missing(weak: &Weak<AppWindow>, lib: &Library, paths: &AppPaths) {
    let resting = || {
        let failed = FAILED.lock().ok().and_then(|f| *f);
        failed.is_some_and(|at| at.elapsed() < REST)
    };
    if LOOKING.load(Ordering::SeqCst)
        || resting()
        || !Settings::load(&paths.settings_file()).covers.find
        || !lib.wanting_cover().is_ok_and(|books| !books.is_empty())
        || LOOKING.swap(true, Ordering::SeqCst)
    {
        return;
    }
    let (weak, paths) = (weak.clone(), paths.clone());
    let spawned = std::thread::Builder::new()
        .name("covers".into())
        .spawn(move || {
            if look(&weak, &paths).is_err()
                && let Ok(mut failed) = FAILED.lock()
            {
                *failed = Some(Instant::now());
            }
            LOOKING.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        LOOKING.store(false, Ordering::SeqCst);
    }
}

fn look(weak: &Weak<AppWindow>, paths: &AppPaths) -> Result<(), Unreachable> {
    let library = |err| tracing::warn!(%err, "covers: library error");
    let lib = Library::open(paths)
        .map_err(library)
        .map_err(|()| Unreachable)?;
    let agent = agent();
    // Asked anew each time: books come and go meanwhile.
    while let Some(book) = lib
        .wanting_cover()
        .map_err(library)
        .map_err(|()| Unreachable)?
        .into_iter()
        .next()
    {
        if !Settings::load(&paths.settings_file()).covers.find {
            return Ok(());
        }
        // Without an author, a title alone is too little to go by.
        if !book.author.trim().is_empty() {
            let found = works(&agent, &book.title, &book.author)?;
            if let Some(id) = found.iter().find_map(|w| w.cover)
                && let Some(bytes) = picture(&agent, &cover_url(id, 'L'))?
                && lib
                    .set_cover(book.id, &format!("ol{id}"), &bytes)
                    .is_ok_and(|done| done)
            {
                tracing::info!(id = book.id, title = %book.title, cover = id, "cover found");
                reload(weak);
            }
            std::thread::sleep(PAUSE);
        }
        lib.cover_asked(book.id)
            .map_err(library)
            .map_err(|()| Unreachable)?;
    }
    Ok(())
}

fn reload(weak: &Weak<AppWindow>) {
    let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_refresh_requested());
}

/// A cover in the sheet, small.
struct Choice {
    /// At Open Library; 0: the one in the book's file.
    id: i64,
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

fn choice(id: i64, picture: &[u8]) -> Option<Choice> {
    let img = image::load_from_memory(picture).ok()?;
    if img.width() < 60 || img.height() < 60 {
        return None;
    }
    let small = img.resize(260, 390, image::imageops::FilterType::Triangle);
    let small = small.to_rgb8();
    Some(Choice {
        id,
        width: small.width(),
        height: small.height(),
        rgb: small.into_raw(),
    })
}

/// The covers of a work's editions, English ones first.
fn edition_covers(answer: &Value) -> Vec<i64> {
    let entries = answer["entries"].as_array().map_or(&[][..], Vec::as_slice);
    let english = |e: &&Value| {
        e["languages"]
            .as_array()
            .is_some_and(|l| l.iter().any(|l| l["key"] == "/languages/eng"))
    };
    let (first, rest): (Vec<_>, Vec<_>) = entries.iter().partition(english);
    first
        .into_iter()
        .chain(rest)
        .filter_map(|e| {
            let mut ids = e["covers"].as_array()?.iter().filter_map(Value::as_i64);
            ids.find(|id| *id > 0) // -1: there was one once
        })
        .collect()
}

/// Send the covers there are for `book` to the sheet as they arrive.
fn offer(book: &Book, lib: &Library, send: &dyn Fn(Choice)) -> Result<(), Unreachable> {
    if let Some(own) = lib.own_cover(book).and_then(|bytes| choice(0, &bytes)) {
        send(own);
    }
    let agent = agent();
    let works = works(&agent, &book.title, &book.author)?;
    let mut ids: Vec<i64> = works.iter().filter_map(|w| w.cover).collect();
    // The first is the one everyone means; the others are often odd reprints.
    if let Some(work) = works.first() {
        let url = format!("{SITE}{}/editions.json", work.key);
        ids.truncate(1);
        ids.extend(edition_covers(&ask(agent.get(&url).query("limit", "60"))?));
    }
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
    ids.truncate(CHOICES);
    let todo = Mutex::new(ids.into_iter());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        for _ in 0..3 {
            let (tx, todo, agent) = (tx.clone(), &todo, &agent);
            s.spawn(move || {
                loop {
                    let next = todo.lock().ok().and_then(|mut t| t.next());
                    let Some(id) = next else { return };
                    if let Ok(Some(bytes)) = picture(agent, &cover_url(id, 'M'))
                        && let Some(c) = choice(id, &bytes)
                    {
                        let _ = tx.send(c);
                    }
                }
            });
        }
        drop(tx);
        rx.iter().for_each(send);
    });
    Ok(())
}

thread_local! {
    /// The book the sheet is about, and which opening of it this is.
    static SHEET: RefCell<(i64, u64)> = const { RefCell::new((0, 0)) };
}

fn is_current(opening: u64) -> bool {
    SHEET.with_borrow(|s| s.1 == opening)
}

pub fn install(ui: &AppWindow, paths: &AppPaths) {
    let state = ui.global::<CoverState>();
    state.set_find(Settings::load(&paths.settings_file()).covers.find);
    let (weak, p) = (ui.as_weak(), paths.clone());
    state.on_set_find(move |on| {
        let mut settings = Settings::load(&p.settings_file());
        settings.covers.find = on;
        if let Err(err) = settings.save(&p.settings_file()) {
            tracing::error!(%err, "could not save settings");
        }
        if let Some(ui) = weak.upgrade() {
            ui.invoke_refresh_requested(); // looks for what is missing
        }
    });
    let (weak, p) = (ui.as_weak(), paths.clone());
    state.on_choose_for(move |book| {
        if let Some(ui) = weak.upgrade() {
            open_sheet(&ui, &p, book.into());
        }
    });
    let (weak, p) = (ui.as_weak(), paths.clone());
    state.on_pick(move |cover| {
        if let Some(ui) = weak.upgrade() {
            pick(&ui, &p, cover.parse().unwrap_or(0));
        }
    });
}

fn open_sheet(ui: &AppWindow, paths: &AppPaths, id: i64) {
    let opening = SHEET.with_borrow_mut(|s| {
        *s = (id, s.1 + 1);
        s.1
    });
    let state = ui.global::<CoverState>();
    state.set_choices(ModelRc::new(VecModel::<CoverChoice>::default()));
    state.set_message("".into());
    state.set_busy(true);
    state.set_picking(false);
    state.set_open(true);
    let (weak, paths) = (ui.as_weak(), paths.clone());
    let done = weak.clone();
    let spawned = std::thread::Builder::new()
        .name("cover-choices".into())
        .spawn(move || {
            let sent = std::cell::Cell::new(0);
            let send = |c: Choice| {
                sent.set(sent.get() + 1);
                let _ = weak.upgrade_in_event_loop(move |ui| add_choice(&ui, opening, &c));
            };
            let result = match Library::open(&paths).map(|lib| (lib.get(id), lib)) {
                Ok((Ok(Some(book)), lib)) => offer(&book, &lib, &send),
                _ => Err(Unreachable),
            };
            let message = match result {
                Err(Unreachable) => "Couldn't reach Open Library. Are you online?",
                Ok(()) if sent.get() == 0 => "No covers found for this title and author.",
                Ok(()) => "",
            };
            let _ = done.upgrade_in_event_loop(move |ui| {
                if is_current(opening) {
                    let state = ui.global::<CoverState>();
                    state.set_busy(false);
                    state.set_message(message.into());
                }
            });
        });
    if spawned.is_err() {
        state.set_busy(false);
    }
}

fn add_choice(ui: &AppWindow, opening: u64, c: &Choice) {
    use slint::Model;
    if !is_current(opening) {
        return;
    }
    let pixels = SharedPixelBuffer::clone_from_slice(&c.rgb, c.width, c.height);
    let choices = ui.global::<CoverState>().get_choices();
    if let Some(model) = choices.as_any().downcast_ref::<VecModel<CoverChoice>>() {
        model.push(CoverChoice {
            // Text: the numbers may not fit Slint's int exactly.
            id: c.id.to_string().into(),
            picture: Image::from_rgb8(pixels),
            own: c.id == 0,
        });
    }
}

fn pick(ui: &AppWindow, paths: &AppPaths, cover: i64) {
    let (book, opening) = SHEET.with_borrow(|s| *s);
    let state = ui.global::<CoverState>();
    state.set_picking(true);
    state.set_message("".into());
    let (weak, paths) = (ui.as_weak(), paths.clone());
    let spawned = std::thread::Builder::new()
        .name("cover-pick".into())
        .spawn(move || {
            let done = change(&paths, book, cover);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if done {
                    ui.invoke_refresh_requested();
                }
                if is_current(opening) {
                    let state = ui.global::<CoverState>();
                    state.set_picking(false);
                    if done {
                        state.invoke_close();
                    } else {
                        state.set_message("That cover couldn't be fetched. Try another.".into());
                    }
                }
            });
        });
    if spawned.is_err() {
        state.set_picking(false);
    }
}

fn change(paths: &AppPaths, book: i64, cover: i64) -> bool {
    let Ok(lib) = Library::open(paths) else {
        return false;
    };
    if cover == 0 {
        return lib.reset_cover(book).is_ok();
    }
    // The large one; not every cover has it.
    let agent = agent();
    ['L', 'M'].into_iter().any(|size| {
        picture(&agent, &cover_url(cover, size))
            .ok()
            .flatten()
            .is_some_and(|bytes| {
                lib.set_cover(book, &format!("ol{cover}"), &bytes)
                    .is_ok_and(|done| done)
            })
    })
}

/// Save a small cover from Project Gutenberg to a file, whole or not at all.
/// The file is empty if there is none worth showing.
pub fn save_small(agent: &ureq::Agent, url: &str, to: &Path) -> bool {
    let bytes = match picture(agent, url) {
        Ok(Some(bytes)) if image::guess_format(&bytes).is_err() => return false,
        Ok(Some(bytes)) if !is_stand_in(&bytes) => bytes,
        Ok(_) => Vec::new(),
        Err(Unreachable) => return false,
    };
    let part = to.with_extension("part");
    std::fs::write(&part, bytes).is_ok() && std::fs::rename(&part, to).is_ok()
}

/// Fetch a textbook's cover and keep it as a picture.
pub fn save_textbook(agent: &ureq::Agent, url: &str, to: &Path) -> bool {
    let drawn = match picture(agent, url) {
        Ok(Some(svg)) => crate::textbooks::draw_cover(&svg).unwrap_or_default(),
        Ok(None) => Vec::new(),
        Err(Unreachable) => return false,
    };
    let part = to.with_extension("part");
    std::fs::write(&part, drawn).is_ok() && std::fs::rename(&part, to).is_ok()
}

/// Project Gutenberg draws a cover for books that have none: the title on
/// white, above shapes in two loud colours. Ours look better.
pub fn is_stand_in(picture: &[u8]) -> bool {
    const W: u32 = 100;
    const H: u32 = 150;
    let Ok(img) = image::load_from_memory(picture) else {
        return false;
    };
    let small = img
        .resize_exact(W, H, image::imageops::FilterType::Nearest)
        .to_rgb8();
    let part = |from: u32, to: u32| {
        let small = &small;
        (from..to).flat_map(move |y| (4..W - 4).map(move |x| small.get_pixel(x, y).0))
    };
    let share = |n: usize, from: u32, to: u32| n as f32 / ((to - from) * (W - 8)) as f32;

    let white = part(8, 48).filter(|p| p.iter().all(|c| *c >= 245)).count();
    if share(white, 8, 48) < 0.8 {
        return false;
    }
    let mut counts = std::collections::HashMap::<[u8; 3], usize>::new();
    for p in part(60, 135) {
        *counts.entry(p.map(|c| c / 16)).or_default() += 1;
    }
    let near = |a: &[u8; 3], b: &[u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1);
    let most = |other_than: Option<[u8; 3]>| {
        counts
            .iter()
            .filter(|(c, _)| other_than.is_none_or(|o| !near(c, &o)))
            .max_by_key(|(c, n)| (**n, **c))
            .map(|(c, _)| *c)
    };
    let Some(first) = most(None) else {
        return false;
    };
    let Some(second) = most(Some(first)) else {
        return false;
    };
    let two: usize = counts
        .iter()
        .filter(|(c, _)| near(c, &first) || near(c, &second))
        .map(|(_, n)| n)
        .sum();
    let loud = |c: &[u8; 3]| c.iter().max() >= c.iter().min().map(|m| m + 11).as_ref();
    share(two, 60, 135) >= 0.7 && (loud(&first) || loud(&second))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(title: &str, author: &str) -> Value {
        serde_json::json!({"docs": [
            {"key": "/works/OL1W", "title": title, "author_name": [author], "cover_i": 7}
        ]})
    }

    #[test]
    fn takes_only_the_same_book() {
        let same = |t: &str, a: &str, theirs: &str, by: &str| {
            !matching(&answer(theirs, by), t, a).is_empty()
        };
        assert!(same(
            "Sapiens: A Brief History",
            "Yuval Noah Harari",
            "Sapiens",
            "Yuval Noah Harari"
        ));
        assert!(same(
            "Jane Eyre: An Autobiography",
            "Brontë, Charlotte",
            "Jane Eyre",
            "Charlotte Bronte"
        ));
        assert!(same(
            "Hobbit",
            "J.R.R. Tolkien",
            "The Hobbit [adaptation]",
            "J. R. R. Tolkien"
        ));
        assert!(!same(
            "Dune",
            "Frank Herbert",
            "Dune Messiah",
            "Frank Herbert"
        ));
        assert!(!same(
            "Emma",
            "Jane Austen",
            "Emma",
            "Alexander McCall Smith"
        ));
        assert!(!same("Emma", "Jane Austen", "Emma", ""));
        // The sheet, for a book without an author: any with the title.
        assert!(same("Emma", "", "Emma", "Jane Austen"));
    }

    #[test]
    fn a_work_without_a_cover_has_none() {
        let mut a = answer("Emma", "Jane Austen");
        a["docs"][0]["cover_i"] = Value::Null;
        assert_eq!(matching(&a, "Emma", "Jane Austen")[0].cover, None);
        assert!(matching(&serde_json::json!({"error": 1}), "Emma", "").is_empty());
    }

    #[test]
    fn edition_covers_start_with_english() {
        let a = serde_json::json!({"entries": [
            {"covers": [-1, 5], "languages": [{"key": "/languages/fre"}]},
            {"covers": [9], "languages": [{"key": "/languages/eng"}]},
            {"title": "no cover"},
            {"covers": [-1]},
        ]});
        assert_eq!(edition_covers(&a), [9, 5]);
    }

    #[test]
    fn tells_a_drawn_cover_from_a_real_one() {
        let png = |f: fn(u32, u32) -> [u8; 3]| {
            let img = image::RgbImage::from_fn(200, 300, |x, y| image::Rgb(f(x, y)));
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let shapes = |x: u32, y: u32| match (y, (x / 40 + y / 40) % 2) {
            (..100, _) => [255; 3],
            (_, 0) => [10, 210, 30],
            _ => [20, 60, 220],
        };
        assert!(is_stand_in(&png(shapes)));
        // A white title page, a plain cloth cover, a photo under white.
        assert!(!is_stand_in(&png(|x, _| if x % 30 == 0 {
            [40; 3]
        } else {
            [255; 3]
        })));
        assert!(!is_stand_in(&png(|_, _| [30, 60, 160])));
        assert!(!is_stand_in(&png(|x, y| match y {
            ..100 => [255; 3],
            _ => [(x % 256) as u8, (y % 256) as u8, 90],
        })));
        assert!(!is_stand_in(b"no picture"));
    }

    /// Asks the real site: `cargo test -p livre-app -- --ignored`.
    #[test]
    #[ignore = "needs the internet"]
    fn finds_a_real_cover() {
        let agent = agent();
        let found = works(
            &agent,
            "Sapiens: A Brief History of Humankind",
            "Yuval Noah Harari",
        );
        let id = found.unwrap().iter().find_map(|w| w.cover).unwrap();
        let bytes = picture(&agent, &cover_url(id, 'L')).unwrap().unwrap();
        assert!(image::load_from_memory(&bytes).unwrap().width() > 200);
        assert!(
            works(&agent, "My Notes Xyzzy", "Nobody Atall")
                .unwrap()
                .is_empty()
        );
    }
}
