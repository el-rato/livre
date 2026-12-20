//! Define: the offline dictionary card for the selected word.
//!
//! The dictionary (Open English WordNet) is downloaded the first time it's
//! needed and indexed into `<data>/dict/`; lookups run off the UI thread.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use livre_core::AppPaths;
use livre_dict::{Dictionary, Entry};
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

fn rows(entries: &[Entry]) -> Vec<DefineRow> {
    let mut out = Vec::new();
    for e in entries {
        out.push(DefineRow {
            header: e.lemma.clone().into(),
            pos: e.pos.label().into(),
            ..Default::default()
        });
        for (i, s) in e.senses.iter().take(8).enumerate() {
            out.push(DefineRow {
                number: i as i32 + 1,
                definition: s.definition.clone().into(),
                example: s
                    .examples
                    .first()
                    .map(|x| format!("“{x}”"))
                    .unwrap_or_default()
                    .into(),
                synonyms: s
                    .synonyms
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
                    .into(),
                ..Default::default()
            });
        }
    }
    out
}

/// Show `text` in the UI's define card (status line, or the entries).
fn show(token: u64, status: Option<String>, entries: Option<Vec<Entry>>) {
    let _ = slint::invoke_from_event_loop(move || {
        with_reader(|me| {
            if me.define_token != token {
                return;
            }
            let Some(ui) = me.weak.upgrade() else { return };
            let state = ui.global::<ReaderState>();
            if let Some(entries) = entries {
                state.set_define_status(if entries.is_empty() {
                    "No definition found.".into()
                } else {
                    "".into()
                });
                state.set_define_rows(ModelRc::new(VecModel::from(rows(&entries))));
            } else if let Some(status) = status {
                state.set_define_status(status.into());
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
        let word: String = text
            .split_whitespace()
            .take(4)
            .collect::<Vec<_>>()
            .join(" ");
        let Some(ui) = me.weak.upgrade() else { return };
        let state = ui.global::<ReaderState>();
        me.define_token += 1;
        let token = me.define_token;
        state.set_popover(0);
        state.set_define_word(
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_string()
                .into(),
        );
        state.set_define_rows(ModelRc::default());
        state.set_define_status("Looking up…".into());
        state.set_define_open(true);
        let paths = me.paths.clone();
        let spawned = std::thread::Builder::new()
            .name("define".into())
            .spawn(move || {
                let status = |s: String| show(token, Some(s), None);
                match prepare(&paths, &status) {
                    Ok(dict) => match dict.lookup(&word) {
                        Ok(entries) => show(token, None, Some(entries)),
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
