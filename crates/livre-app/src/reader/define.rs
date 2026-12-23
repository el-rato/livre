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
use livre_dict::{Definition, Dictionary, Entry};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{Reader, Shared, with_reader};
use crate::{DefineRow, ReaderState};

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

/// The card's rows, and the line above them (empty for none).
fn rows(found: &Definition) -> (Vec<DefineRow>, String) {
    let mut out = Vec::new();
    match found {
        Definition::Term { entries, .. } if entries.is_empty() => {
            return (out, "Not in the dictionary.".into());
        }
        Definition::Term { entries, fits } => {
            for (n, e) in entries.iter().enumerate() {
                out.push(header(e));
                for (i, s) in e.senses.iter().take(8).enumerate() {
                    let synonyms: Vec<_> = s.synonyms.iter().take(5).cloned().collect();
                    out.push(DefineRow {
                        number: i as i32 + 1,
                        // Only worth saying when there was a choice.
                        best: *fits
                            && n == 0
                            && i == 0
                            && (entries.len() > 1 || e.senses.len() > 1),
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
            return (out, "None of these words are in the dictionary.".into());
        }
        Definition::Passage { parts, more } => {
            for e in parts {
                out.push(header(e));
                out.push(DefineRow {
                    definition: e.senses[0].definition.clone().into(),
                    ..Default::default()
                });
            }
            let status = if *more {
                format!(
                    "The first {} words, with a best guess at each meaning here:",
                    livre_dict::MAX_PARTS
                )
            } else {
                "Word by word, with a best guess at each meaning here:".into()
            };
            return (out, status);
        }
    }
    (out, String::new())
}

/// Show a status line, or what was found, in the define card.
fn show(token: u64, found: Result<Definition, String>) {
    let _ = slint::invoke_from_event_loop(move || {
        with_reader(|me| {
            if me.define_token != token {
                return;
            }
            let Some(ui) = me.weak.upgrade() else { return };
            let state = ui.global::<ReaderState>();
            match found {
                Ok(found) => {
                    let (rows, status) = rows(&found);
                    state.set_define_status(status.into());
                    state.set_define_rows(ModelRc::new(VecModel::from(rows)));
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
                    Ok(dict) => match dict.define(&text, &around.before, &around.after) {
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
