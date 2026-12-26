//! AI features (spec §9): one "ai" thread talks to Claude or Gemini, answers stream
//! into the `AiState` global. Cached answers come from SQLite without a
//! request. Also wires the AI section of Settings.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use livre_ai::{AiError, AiProvider, Feature, Prompt, PromptInput, Provider};
use livre_core::{AiPrefs, AiVendor, AppPaths, Library, Settings};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::{AiAnswer, AiGloss, AiState, AppWindow};

/// Where an answer is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// Under the dictionary entry.
    Word = 0,
    Explain = 1,
    Recap = 2,
}

enum Job {
    Ask {
        slot: Slot,
        token: u64,
        provider: Provider,
        prompt: Box<Prompt>,
        book_id: Option<i64>,
    },
    /// Check the keychain (at start, and when the provider changes).
    CheckKey(Provider),
    SaveKey(Provider, String),
    RemoveKey(Provider),
    ClearCache,
}

/// What the AI thread reports to the UI thread.
enum Event {
    Text(String),
    Done,
    Failed(String),
    Key {
        provider: Provider,
        label: Option<String>,
        status: String,
    },
    Usage(String),
}

pub struct AiService {
    tx: Sender<Job>,
    /// The live request per slot; older ones stop streaming.
    live: Arc<[AtomicU64; 3]>,
    next: u64,
    /// The keychain has been checked once (until then `has_key` is unknown).
    key_checked: bool,
    /// The provider in use.
    provider: Provider,
    /// The last question in each slot, to ask it again.
    last: [Option<(Feature, PromptInput, Option<i64>)>; 3],
    weak: Weak<AppWindow>,
    paths: AppPaths,
}

thread_local! {
    static SERVICE: RefCell<Option<AiService>> = const { RefCell::new(None) };
}

/// Run `f` with the AI service (UI thread only).
pub fn with<R>(f: impl FnOnce(&mut AiService) -> R) -> Option<R> {
    SERVICE.with(|s| s.borrow_mut().as_mut().map(f))
}

pub fn prefs(paths: &AppPaths) -> AiPrefs {
    Settings::load(&paths.settings_file()).ai
}

/// Start the AI thread and wire the Settings controls. Call once.
pub fn install(ui: &AppWindow, paths: &AppPaths) {
    let (tx, rx) = mpsc::channel();
    let live: Arc<[AtomicU64; 3]> = Arc::new(Default::default());
    {
        let live = live.clone();
        let paths = paths.clone();
        let spawned = std::thread::Builder::new()
            .name("ai".into())
            .spawn(move || run(rx, live, paths));
        if let Err(err) = spawned {
            tracing::error!(%err, "could not start the ai thread");
        }
    }
    let current = provider(&prefs(paths));
    let _ = tx.send(Job::CheckKey(current));
    SERVICE.with(|s| {
        *s.borrow_mut() = Some(AiService {
            tx,
            live,
            next: 0,
            key_checked: false,
            provider: current,
            last: Default::default(),
            weak: ui.as_weak(),
            paths: paths.clone(),
        })
    });

    let state = ui.global::<AiState>();
    show_prefs(&state, &prefs(paths));
    state.on_retry(|slot| {
        let slot = match slot {
            0 => Slot::Word,
            1 => Slot::Explain,
            _ => Slot::Recap,
        };
        let asked = with(|s| match s.last[slot as usize].clone() {
            Some((feature, input, book)) => {
                s.ask(slot, feature, &input, book);
                true
            }
            None => false,
        });
        // A recap that failed before anything was asked: gather it anew.
        if asked == Some(false) && slot == Slot::Recap {
            crate::reader::recap_again();
        }
    });
    let p = paths.clone();
    state.on_set_pref(move |which, on| {
        update_prefs(&p, |a| match which {
            0 => a.enabled = on,
            1 => a.word = on,
            2 => a.explain = on,
            _ => a.recap = on,
        })
    });
    let p = paths.clone();
    state.on_change_recap_days(move |d| {
        update_prefs(&p, |a| {
            a.recap_after_days = (a.recap_after_days as i32 + d).clamp(1, 30) as u32
        })
    });
    let p = paths.clone();
    state.on_set_provider(move |i| {
        let vendor = if i == 1 {
            AiVendor::Gemini
        } else {
            AiVendor::Claude
        };
        update_prefs(&p, |a| a.provider = vendor);
        with(AiService::provider_changed);
    });
    state.on_save_key(|key| {
        let key = key.trim().to_string();
        with(|s| {
            if key.is_empty() {
                return;
            }
            match livre_ai::key::mismatch(s.provider, &key) {
                Some(why) => {
                    if let Some(ui) = s.weak.upgrade() {
                        ui.global::<AiState>().set_key_status(why.into());
                    }
                }
                None => {
                    let _ = s.tx.send(Job::SaveKey(s.provider, key));
                }
            }
        });
    });
    state.on_remove_key(|| {
        with(|s| {
            let _ = s.tx.send(Job::RemoveKey(s.provider));
        });
    });
    state.on_clear_cache(|| send(Job::ClearCache));
}

fn provider(prefs: &AiPrefs) -> Provider {
    match prefs.provider {
        AiVendor::Claude => Provider::Claude,
        AiVendor::Gemini => Provider::Gemini,
    }
}

fn send(job: Job) {
    with(|s| {
        let _ = s.tx.send(job);
    });
}

fn show_prefs(state: &AiState<'_>, a: &AiPrefs) {
    let provider = provider(a);
    state.set_provider_index(provider as i32);
    state.set_provider_name(provider.name().into());
    state.set_enabled(a.enabled);
    state.set_word(a.word);
    state.set_explain(a.explain);
    state.set_recap(a.recap);
    state.set_recap_days(a.recap_after_days as i32);
}

fn update_prefs(paths: &AppPaths, change: impl FnOnce(&mut AiPrefs)) {
    let path = paths.settings_file();
    let mut settings = Settings::load(&path);
    change(&mut settings.ai);
    if let Err(err) = settings.save(&path) {
        tracing::error!(%err, "could not save AI settings");
    }
    let ai = settings.ai;
    with(|s| {
        if let Some(ui) = s.weak.upgrade() {
            show_prefs(&ui.global::<AiState>(), &ai);
        }
        if !ai.enabled {
            for slot in [Slot::Word, Slot::Explain, Slot::Recap] {
                s.cancel(slot);
            }
        }
    });
}

impl AiService {
    /// Whether `feature` may send text now: on in Settings, with a key.
    pub fn allowed(&self, feature: Feature) -> bool {
        let a = prefs(&self.paths);
        let on = match feature {
            Feature::Word | Feature::Sentence => a.word,
            Feature::Explain(_) => a.explain,
            Feature::Recap => a.recap,
        };
        a.enabled && on && self.has_key()
    }

    /// Another provider was chosen: look for its key.
    fn provider_changed(&mut self) {
        let now = provider(&prefs(&self.paths));
        if now == self.provider {
            return;
        }
        self.provider = now;
        self.key_checked = false;
        for slot in [Slot::Word, Slot::Explain, Slot::Recap] {
            self.cancel(slot);
        }
        if let Some(ui) = self.weak.upgrade() {
            let state = ui.global::<AiState>();
            state.set_has_key(false);
            state.set_key_status("".into());
        }
        let _ = self.tx.send(Job::CheckKey(now));
    }

    /// Whether `has_key` is known yet (the first keychain check is done).
    pub fn key_checked(&self) -> bool {
        self.key_checked
    }

    pub fn has_key(&self) -> bool {
        self.weak
            .upgrade()
            .is_some_and(|ui| ui.global::<AiState>().get_has_key())
    }

    /// Ask for `feature` about `input`; the answer streams into `slot`.
    pub fn ask(&mut self, slot: Slot, feature: Feature, input: &PromptInput, book_id: Option<i64>) {
        self.last[slot as usize] = Some((feature, input.clone(), book_id));
        self.next += 1;
        let token = self.next;
        self.live[slot as usize].store(token, Ordering::SeqCst);
        self.set_answer(slot, |a| {
            a.visible = true;
            a.busy = true;
            a.text = "".into();
            a.error = "".into();
        });
        let prompt = Box::new(Prompt::new(feature, input));
        let _ = self.tx.send(Job::Ask {
            slot,
            token,
            provider: self.provider,
            prompt,
            book_id,
        });
    }

    /// Show `slot` as working before the request is ready (the text is
    /// still being gathered); drops any older answer.
    pub fn pending(&mut self, slot: Slot) {
        self.last[slot as usize] = None;
        self.next += 1;
        self.live[slot as usize].store(self.next, Ordering::SeqCst);
        self.set_answer(slot, |a| {
            a.visible = true;
            a.busy = true;
            a.text = "".into();
            a.error = "".into();
        });
    }

    /// Show an error in `slot` without asking anything.
    pub fn fail(&mut self, slot: Slot, text: &str) {
        self.last[slot as usize] = None;
        self.live[slot as usize].store(0, Ordering::SeqCst);
        self.set_answer(slot, |a| {
            a.visible = true;
            a.busy = false;
            a.text = "".into();
            a.error = text.into();
        });
    }

    /// Stop `slot`'s request and hide its answer.
    pub fn cancel(&mut self, slot: Slot) {
        self.live[slot as usize].store(0, Ordering::SeqCst);
        self.set_answer(slot, |a| *a = AiAnswer::default());
    }

    fn set_answer(&self, slot: Slot, change: impl FnOnce(&mut AiAnswer)) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<AiState>();
        let mut a = match slot {
            Slot::Word => state.get_word_answer(),
            Slot::Explain => state.get_explain_answer(),
            Slot::Recap => state.get_recap_answer(),
        };
        change(&mut a);
        match slot {
            Slot::Word => {
                let parts: Vec<AiGloss> = livre_ai::glosses(&a.text, !a.busy)
                    .into_iter()
                    .map(|g| AiGloss {
                        term: g.term.into(),
                        text: g.text.into(),
                    })
                    .collect();
                state.set_word_parts(ModelRc::new(VecModel::from(parts)));
                state.set_word_answer(a);
            }
            Slot::Explain => state.set_explain_answer(a),
            Slot::Recap => state.set_recap_answer(a),
        }
    }

    fn receive(&mut self, slot: Option<(Slot, u64)>, event: Event) {
        if let Some((slot, token)) = slot
            && self.live[slot as usize].load(Ordering::SeqCst) != token
        {
            return; // a newer request, or closed
        }
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<AiState>();
        match (slot, event) {
            (Some((slot, _)), Event::Text(text)) => self.set_answer(slot, |a| {
                a.text = format!("{}{text}", a.text).into();
            }),
            (Some((slot, _)), Event::Done) => self.set_answer(slot, |a| {
                a.busy = false;
                a.text = a.text.trim().into();
            }),
            (Some((slot, _)), Event::Failed(text)) => self.set_answer(slot, |a| {
                a.busy = false;
                a.error = text.into();
            }),
            (
                _,
                Event::Key {
                    provider,
                    label,
                    status,
                },
            ) => {
                if provider != self.provider {
                    return; // switched away meanwhile
                }
                self.key_checked = true;
                state.set_has_key(label.is_some());
                state.set_key_label(label.unwrap_or_default().into());
                state.set_key_status(status.into());
            }
            (_, Event::Usage(text)) => state.set_usage(text.into()),
            _ => {}
        }
    }
}

fn post(slot: Option<(Slot, u64)>, event: Event) {
    let _ = slint::invoke_from_event_loop(move || {
        with(|s| s.receive(slot, event));
    });
}

fn month() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

fn usage_text(library: Option<&Library>) -> String {
    let Some(u) = library.and_then(|l| l.ai_usage(&month()).ok()) else {
        return String::new();
    };
    if u.requests == 0 {
        return "No requests this month.".into();
    }
    let k = |n: u64| {
        if n >= 1000 {
            format!("{:.1}k", n as f64 / 1000.0)
        } else {
            n.to_string()
        }
    };
    format!(
        "This month: {} request{} · {} tokens sent, {} received.",
        u.requests,
        if u.requests == 1 { "" } else { "s" },
        k(u.input_tokens),
        k(u.output_tokens)
    )
}

// --- The AI thread --------------------------------------------------------

fn run(rx: Receiver<Job>, live: Arc<[AtomicU64; 3]>, paths: AppPaths) {
    let library = Library::open(&paths)
        .map_err(|err| tracing::warn!(%err, "ai: no library (no cache)"))
        .ok();
    // The client for the current key.
    let mut client: Option<(Provider, String, Box<dyn AiProvider>)> = None;
    post(None, Event::Usage(usage_text(library.as_ref())));
    while let Ok(job) = rx.recv() {
        match job {
            Job::CheckKey(provider) => {
                let label = livre_ai::key::load(provider).map(|k| livre_ai::key::masked(&k));
                post(
                    None,
                    Event::Key {
                        provider,
                        label,
                        status: String::new(),
                    },
                );
            }
            Job::SaveKey(provider, key) => {
                let status = match livre_ai::key::save(provider, &key) {
                    Ok(()) => "Saved in your system keychain.".to_string(),
                    Err(err) => err.to_string(),
                };
                let label = livre_ai::key::load(provider).map(|k| livre_ai::key::masked(&k));
                post(
                    None,
                    Event::Key {
                        provider,
                        label,
                        status,
                    },
                );
            }
            Job::RemoveKey(provider) => {
                let status = match livre_ai::key::delete(provider) {
                    Ok(()) => "Key removed.".to_string(),
                    Err(err) => err.to_string(),
                };
                client = None;
                let label = livre_ai::key::load(provider).map(|k| livre_ai::key::masked(&k));
                post(
                    None,
                    Event::Key {
                        provider,
                        label,
                        status,
                    },
                );
            }
            Job::ClearCache => {
                if let Some(lib) = &library
                    && let Err(err) = lib.ai_clear_cache()
                {
                    tracing::warn!(%err, "could not clear the AI cache");
                }
            }
            Job::Ask {
                slot,
                token,
                provider,
                prompt,
                book_id,
            } => {
                let tag = Some((slot, token));
                let is_live = || live[slot as usize].load(Ordering::SeqCst) == token;
                if !is_live() {
                    continue;
                }
                let key = prompt.cache_key(provider);
                if let Some(hit) = library.as_ref().and_then(|l| l.ai_cached(&key).ok()?) {
                    tracing::debug!(feature = prompt.feature.name(), "ai: cached answer");
                    post(tag, Event::Text(hit.response));
                    post(tag, Event::Done);
                    continue;
                }
                // Debug builds: `LIVRE_AI_ANSWER=<file>` answers with the file,
                // sending nothing (to check how answers look).
                #[cfg(debug_assertions)]
                if let Some(text) = std::env::var_os("LIVRE_AI_ANSWER")
                    .and_then(|file| std::fs::read_to_string(file).ok())
                {
                    for piece in text.split_inclusive(' ') {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                        post(tag, Event::Text(piece.to_string()));
                    }
                    post(tag, Event::Done);
                    continue;
                }
                let Some(api_key) = livre_ai::key::load(provider) else {
                    post(
                        tag,
                        Event::Failed(format!(
                            "Add your {} API key in Settings first.",
                            provider.name()
                        )),
                    );
                    continue;
                };
                if client
                    .as_ref()
                    .is_none_or(|(p, k, _)| *p != provider || *k != api_key)
                {
                    match provider.client(&api_key) {
                        Ok(c) => client = Some((provider, api_key, c)),
                        Err(err) => {
                            post(tag, Event::Failed(err.describe(provider)));
                            continue;
                        }
                    }
                }
                let (_, _, ai) = client.as_ref().expect("client just made");
                let started = std::time::Instant::now();
                let answer = ai.ask(&prompt, &mut |text| {
                    if !is_live() {
                        return false;
                    }
                    post(tag, Event::Text(text.to_string()));
                    true
                });
                match answer {
                    Ok(answer) => {
                        tracing::info!(
                            feature = prompt.feature.name(),
                            model = %answer.model,
                            input = answer.input_tokens,
                            output = answer.output_tokens,
                            elapsed = ?started.elapsed(),
                            "ai answer"
                        );
                        if let Some(lib) = &library {
                            if !answer.text.is_empty()
                                && let Err(err) = lib.ai_store(
                                    &key,
                                    book_id,
                                    prompt.feature.name(),
                                    &answer.text,
                                    &answer.model,
                                )
                            {
                                tracing::warn!(%err, "could not cache the answer");
                            }
                            let _ = lib.ai_add_usage(
                                &month(),
                                answer.input_tokens,
                                answer.output_tokens,
                            );
                        }
                        post(tag, Event::Done);
                        post(None, Event::Usage(usage_text(library.as_ref())));
                    }
                    Err(AiError::Cancelled) => {}
                    Err(err) => post(tag, Event::Failed(err.describe(provider))),
                }
            }
        }
    }
}
