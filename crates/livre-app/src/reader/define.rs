//! Define: the offline dictionary card for the selected word.
//!
//! The dictionary (Open English WordNet) is downloaded the first time it's
//! needed and indexed into `<data>/dict/`; lookups run off the UI thread.
//! The text around the selection goes along, so the meaning that fits the
//! sentence comes first.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use livre_core::AppPaths;
use livre_dict::{Definition, Dictionary, Entry, Reading};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{Reader, Shared, with_reader};
use crate::{DefineRow, DefineWord, ReaderState};

/// One download/build at a time.
static PREPARING: Mutex<()> = Mutex::new(());

fn db_file(paths: &AppPaths) -> PathBuf {
    paths
        .root()
        .join("dict")
        .join(format!("oewn-2026-v{}.db", livre_dict::DB_VERSION))
}

/// Download `url` to `to`, reporting progress 0..1.
fn download(url: &str, to: &Path, progress: &dyn Fn(f32)) -> Result<(), String> {
    let response = ureq::get(url)
        .call()
        .map_err(|err| format!("Couldn't download the dictionary: {err}"))?;
    let total: Option<u64> = response
        .header("Content-Length")
        .and_then(|v| v.parse().ok());
    let part = to.with_extension("part");
    let mut file = std::fs::File::create(&part).map_err(|err| err.to_string())?;
    let mut reader = response.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done: u64 = 0;
    let mut last = -1.0f32;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| format!("The download stopped: {err}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|err| err.to_string())?;
        done += n as u64;
        if let Some(total) = total {
            let f = done as f32 / total.max(1) as f32;
            if f - last >= 0.02 {
                last = f;
                progress(f);
            }
        }
    }
    drop(file);
    std::fs::rename(&part, to).map_err(|err| err.to_string())
}

/// The dictionary, downloading and indexing it first if needed.
fn prepare(paths: &AppPaths, status: &dyn Fn(String)) -> Result<Dictionary, String> {
    let db = db_file(paths);
    if let Ok(dict) = Dictionary::open(&db) {
        return Ok(dict);
    }
    let _one = PREPARING.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(dict) = Dictionary::open(&db) {
        return Ok(dict); // another lookup just made it
    }
    let dir = db.parent().expect("dict dir").to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    let zip = dir.join("oewn-2026.zip");
    if !zip.exists() {
        status(format!(
            "Downloading the dictionary ({} MB, once)…",
            livre_dict::SOURCE_SIZE_MB
        ));
        download(livre_dict::SOURCE_URL, &zip, &|f| {
            status(format!(
                "Downloading the dictionary… {}%",
                (f * 100.0).round()
            ));
        })?;
    }
    status("Preparing the dictionary…".into());
    let built = livre_dict::build(&zip, &db);
    let _ = std::fs::remove_file(&zip);
    built.map_err(|err| format!("Couldn't prepare the dictionary: {err}"))?;
    // Older versions' files.
    if let Ok(list) = std::fs::read_dir(&dir) {
        for e in list.flatten() {
            let p = e.path();
            if p != db && p.extension().is_some_and(|x| x == "db") {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Dictionary::open(&db).map_err(|err| err.to_string())
}

fn header(e: &Entry) -> DefineRow {
    DefineRow {
        header: e.lemma.clone().into(),
        pos: e.pos.label().into(),
        ..Default::default()
    }
}

/// A word of the sentence, with its one meaning there.
fn word(e: &Entry) -> DefineWord {
    DefineWord {
        word: e.lemma.clone().into(),
        pos: e.pos.label().into(),
        definition: e
            .senses
            .first()
            .map(|s| s.definition.clone())
            .unwrap_or_default()
            .into(),
    }
}

/// What the card shows.
#[derive(Default)]
struct Card {
    /// The dictionary entry with the meaning that fits.
    rows: Vec<DefineRow>,
    /// Its other meanings, behind a button.
    extra: Vec<DefineRow>,
    /// How many meanings are behind the button.
    more: usize,
    /// The words of the sentence, or of the passage.
    words: Vec<DefineWord>,
    sentence: String,
    /// A line above the rows (empty for none).
    status: String,
}

fn card(reading: &Reading) -> Card {
    let mut out = Card {
        sentence: reading.sentence.clone(),
        words: reading.others.iter().map(word).collect(),
        ..Default::default()
    };
    match &reading.found {
        Definition::Term { entries, .. } if entries.is_empty() => {
            out.status = "Not in the dictionary.".into();
        }
        Definition::Term { entries, fits } => {
            for (n, e) in entries.iter().enumerate() {
                let rows = if n == 0 {
                    &mut out.rows
                } else {
                    &mut out.extra
                };
                rows.push(header(e));
                for (i, s) in e.senses.iter().take(8).enumerate() {
                    let first = n == 0 && i == 0;
                    out.more += usize::from(!first);
                    let synonyms: Vec<_> = s.synonyms.iter().take(5).cloned().collect();
                    let rows = if first { &mut out.rows } else { &mut out.extra };
                    rows.push(DefineRow {
                        number: i as i32 + 1,
                        // Only worth saying when there was a choice.
                        best: *fits && first && (entries.len() > 1 || e.senses.len() > 1),
                        definition: s.definition.clone().into(),
                        example: s
                            .examples
                            .first()
                            .map(|x| format!("“{x}”"))
                            .unwrap_or_default()
                            .into(),
                        synonyms: synonyms.join(", ").into(),
                        ..Default::default()
                    });
                }
            }
        }
        Definition::Passage { parts, .. } if parts.is_empty() => {
            out.status = "None of these words are in the dictionary.".into();
        }
        Definition::Passage { parts, more } => {
            out.words = parts.iter().map(word).collect();
            if *more {
                out.status = format!("The first {} words:", livre_dict::MAX_PARTS);
            }
        }
    }
    out
}

/// Show a status line, or what was found, in the define card.
fn show(token: u64, found: Result<Reading, String>) {
    let _ = slint::invoke_from_event_loop(move || {
        with_reader(|me| {
            if me.define_token != token {
                return;
            }
            let Some(ui) = me.weak.upgrade() else { return };
            let state = ui.global::<ReaderState>();
            match found {
                Ok(found) => {
                    let card = card(&found);
                    state.set_define_status(card.status.into());
                    state.set_define_sentence(card.sentence.into());
                    state.set_define_more(card.more as i32);
                    state.set_define_rows(ModelRc::new(VecModel::from(card.rows)));
                    state.set_define_extra(ModelRc::new(VecModel::from(card.extra)));
                    state.set_define_words(ModelRc::new(VecModel::from(card.words)));
                }
                Err(status) => state.set_define_status(status.into()),
            }
        });
    });
}

pub(super) fn install(ui: &crate::AppWindow, reader: &Shared) {
    let state = ui.global::<ReaderState>();
    let r = reader.clone();
    state.on_define_selection(move || Reader::define(&r));
    let r = reader.clone();
    state.on_close_define(move || {
        crate::ai::with(|s| s.cancel(crate::ai::Slot::Word));
        if let Some(ui) = r.borrow().weak.upgrade() {
            ui.global::<ReaderState>().set_define_open(false);
        }
    });
}

impl Reader {
    fn define(this: &Shared) {
        let mut me = this.borrow_mut();
        let Some(text) = me.selected_text() else {
            return;
        };
        // All of it, on one line.
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let Some(ui) = me.weak.upgrade() else { return };
        let state = ui.global::<ReaderState>();
        me.define_token += 1;
        let token = me.define_token;
        state.set_popover(0);
        let passage = text.split_whitespace().count() > super::assist::PHRASE_WORDS;
        let shown = if passage {
            text.as_str()
        } else {
            text.trim_matches(|c: char| !c.is_alphanumeric())
        };
        state.set_define_word(shown.into());
        state.set_define_passage(passage);
        state.set_define_rows(ModelRc::default());
        state.set_define_words(ModelRc::default());
        state.set_define_sentence("".into());
        state.set_define_more(0);
        state.set_define_all(false);
        state.set_define_status("Looking up…".into());
        state.set_define_open(true);
        crate::ai::with(|s| s.cancel(crate::ai::Slot::Explain));
        me.define_in_context(shown);
        let around = me.notes.around.clone();
        let paths = me.paths.clone();
        let spawned = std::thread::Builder::new()
            .name("define".into())
            .spawn(move || {
                let status = |s: String| show(token, Err(s));
                match prepare(&paths, &status) {
                    Ok(dict) => match dict.read(&text, &around.before, &around.after) {
                        Ok(found) => show(token, Ok(found)),
                        Err(err) => status(format!("Couldn't look that up: {err}")),
                    },
                    Err(text) => {
                        tracing::warn!(%text, "dictionary unavailable");
                        status(text);
                    }
                }
            });
        if let Err(err) = spawned {
            tracing::error!(%err, "could not start the dictionary thread");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use livre_dict::{Pos, Sense};

    fn entry(lemma: &str, meanings: &[&str]) -> Entry {
        Entry {
            lemma: lemma.into(),
            pos: Pos::Noun,
            senses: meanings
                .iter()
                .map(|m| Sense {
                    definition: m.to_string(),
                    examples: vec![],
                    synonyms: vec![],
                    proper: false,
                })
                .collect(),
        }
    }

    #[test]
    fn only_the_meaning_here_is_shown_at_first() {
        let card = card(&Reading {
            found: Definition::Term {
                entries: vec![
                    entry("bank", &["river side", "money house"]),
                    entry("bank", &["to tilt"]),
                ],
                fits: true,
            },
            sentence: "They sat on the bank.".into(),
            others: vec![entry("sit", &["be seated"])],
        });
        assert_eq!(card.rows.len(), 2); // the headword and one meaning
        assert_eq!(card.rows[1].definition, "river side");
        assert!(card.rows[1].best);
        assert_eq!(card.extra.len(), 3);
        assert_eq!(card.more, 2);
        assert_eq!(card.words[0].definition, "be seated");
    }
}
