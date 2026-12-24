//! AI in the reader (spec §9.2): word meaning in context (under the
//! dictionary entry), Explain for a selected passage, and the spoiler-free
//! "Previously on…" recap.

use livre_ai::{Feature, Level, PromptInput};
use livre_core::{AppPaths, Book};
use slint::ComponentHandle;

use super::{Cmd, Reader, Shared, Worker};
use crate::ai::{self, Slot};
use crate::{AiState, ReaderState};

/// Selections longer than this are passages, not phrases.
pub(super) const PHRASE_WORDS: usize = 5;

pub(super) fn install(ui: &crate::AppWindow, reader: &Shared) {
    let state = ui.global::<ReaderState>();
    let r = reader.clone();
    state.on_explain_selection(move |level| r.borrow_mut().explain(level));
    state.on_close_explain(|| {
        ai::with(|s| s.cancel(Slot::Explain));
    });
    let r = reader.clone();
    state.on_recap(move || r.borrow_mut().request_recap());
    state.on_close_recap(|| {
        ai::with(|s| s.cancel(Slot::Recap));
    });
}

/// Whether opening `book` should offer a recap: it was last opened long
/// enough ago, and recaps are on. (Whether there's a key is checked once
/// the book is on screen: the keychain may not have answered yet.)
pub(super) fn recap_due(paths: &AppPaths, book: &Book) -> bool {
    let prefs = ai::prefs(paths);
    let Some(last) = book.last_opened_at else {
        return false;
    };
    let away = chrono::Utc::now().timestamp() - last;
    prefs.enabled && prefs.recap && away >= i64::from(prefs.recap_after_days) * 86_400
}

impl Reader {
    fn book_input(&self) -> PromptInput {
        let (book_title, author) = self
            .book
            .as_ref()
            .map(|b| (b.title.clone(), b.author.clone()))
            .unwrap_or_default();
        PromptInput {
            book_title,
            author,
            ..Default::default()
        }
    }

    fn book_id(&self) -> Option<i64> {
        self.book.as_ref().map(|b| b.id)
    }

    /// The selection as prompt input (the text around it when known).
    fn selection_input(&self, selection: String) -> PromptInput {
        let around = &self.notes.around;
        let context = livre_ai::marked(&around.before, &selection, &around.after);
        PromptInput {
            selection,
            context,
            ..self.book_input()
        }
    }

    /// Ask what the selection means where it is (from Define): a word or
    /// phrase with its sentence, or a longer passage with its words.
    pub(super) fn define_in_context(&mut self, text: &str) {
        let allowed = ai::with(|s| s.allowed(Feature::Word)).unwrap_or(false);
        if !allowed || text.is_empty() {
            ai::with(|s| s.cancel(Slot::Word));
            return;
        }
        let input = self.selection_input(text.to_string());
        let feature = if text.split_whitespace().count() > PHRASE_WORDS {
            Feature::Sentence
        } else {
            Feature::Word
        };
        let book = self.book_id();
        ai::with(|s| s.ask(Slot::Word, feature, &input, book));
    }

    /// Explain the selection, or re-explain the last passage at another
    /// level (Simpler / More detail).
    fn explain(&mut self, level: i32) {
        let level_kind = match level {
            1 => Level::Simpler,
            2 => Level::Detailed,
            _ => Level::Normal,
        };
        let fresh = self.selected_text().filter(|t| !t.trim().is_empty());
        let input = match fresh {
            // From the popover: a new passage.
            Some(text) if level == 0 || self.explain_input.is_none() => self.selection_input(text),
            _ => match &self.explain_input {
                Some(input) => input.clone(),
                None => return,
            },
        };
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<ReaderState>();
        state.set_popover(0);
        state.set_define_open(false);
        ui.global::<AiState>().set_explain_level(level);
        self.explain_input = Some(input.clone());
        let book = self.book_id();
        ai::with(|s| {
            s.cancel(Slot::Word);
            s.ask(Slot::Explain, Feature::Explain(level_kind), &input, book);
        });
    }

    /// The book is on screen after a break: recap, once the keychain has
    /// said whether there's a key (retried briefly at startup).
    pub(super) fn recap_on_open(&mut self) {
        if !self.recap_due {
            return;
        }
        if !ai::with(|s| s.key_checked()).unwrap_or(true) {
            self.recap_timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(250),
                || super::with_reader(|me| me.recap_on_open()),
            );
            return;
        }
        self.recap_due = false;
        if ai::with(|s| s.allowed(Feature::Recap)).unwrap_or(false) {
            self.request_recap();
        }
    }

    /// Ask the worker for the text read so far; the recap follows.
    pub(super) fn request_recap(&mut self) {
        if self.session.is_none() {
            return;
        }
        if self.fixed {
            ai::with(|s| {
                s.fail(
                    Slot::Recap,
                    "Recaps need the book's text: switch to the text view (Aa → PDF view: Text).",
                )
            });
            return;
        }
        self.recap_token += 1;
        let token = self.recap_token;
        ai::with(|s| s.pending(Slot::Recap));
        self.send(Cmd::RecapText { token });
    }

    pub(super) fn receive_recap_text(&mut self, token: u64, text: String, chapter: String) {
        if token != self.recap_token {
            return;
        }
        if text.split_whitespace().count() < 60 {
            ai::with(|s| {
                s.fail(
                    Slot::Recap,
                    "Not much read yet: a recap needs a few pages to work from.",
                )
            });
            return;
        }
        let input = PromptInput {
            context: text,
            chapter,
            ..self.book_input()
        };
        let book = self.book_id();
        ai::with(|s| s.ask(Slot::Recap, Feature::Recap, &input, book));
    }

    /// A book opened or closed: stop and hide every AI answer.
    pub(super) fn reset_ai(&mut self) {
        self.explain_input = None;
        self.recap_due = false;
        self.recap_timer.stop();
        self.recap_token += 1;
        ai::with(|s| {
            for slot in [Slot::Word, Slot::Explain, Slot::Recap] {
                s.cancel(slot);
            }
        });
    }
}

impl Worker {
    /// Everything before the reading position, as plain text, capped at
    /// `livre_ai::RECAP_CHARS` (the most recent part kept), and the chapter
    /// title. Empty when there's no text view (PDF page view).
    pub(super) fn text_so_far(&mut self) -> (String, String) {
        let Some((section, page)) = self.pos else {
            return Default::default();
        };
        let chapter = self.source.labels((section, page)).chapter_title;
        let mut parts: Vec<String> = Vec::new();
        let mut total = 0;
        for s in (0..=section).rev() {
            let Some(ch) = self.source.text_chapter(s) else {
                break;
            };
            let end = if s == section {
                ch.pages.get(page).map_or(0, |p| p.start)
            } else {
                ch.text.len()
            };
            let text = ch.slice(0..end).trim();
            if !text.is_empty() {
                total += text.len() + 2;
                parts.push(text.to_string());
            }
            if total >= livre_ai::RECAP_CHARS {
                break;
            }
        }
        parts.reverse();
        let all = parts.join("\n\n");
        (
            livre_ai::tail_chars(&all, livre_ai::RECAP_CHARS).to_string(),
            chapter,
        )
    }
}
