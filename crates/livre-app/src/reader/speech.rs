//! Read aloud: Windows speech, a sentence group at a time, with the
//! sentence tinted and the word underlined, turning pages as it goes.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use livre_render::{Mark, MarkStyle};
use livre_tts::{Event, Speaker};
use slint::{ComponentHandle, TimerMode};

use super::{Cmd, Msg, Pos, Reader, Shared, Worker, with_reader};
use crate::ReaderState;

/// Speeds offered, as multiples of normal.
const RATES: [f32; 6] = [0.8, 1.0, 1.25, 1.5, 1.75, 2.0];
/// Sleep timer choices, minutes (0: off).
const SLEEP: [u64; 4] = [0, 15, 30, 60];
/// Roughly how much text is spoken at a time (bytes).
const CHUNK: usize = 280;

/// Utterance ids, unique across books (a closed book's last events may
/// still be on their way).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub(super) enum SpeechCmd {
    /// Start at the selection, or at the top of the page.
    Start,
    Pause,
    Resume,
    Stop,
    /// Back or on by sentences.
    Skip(i32),
    Rate(f32),
    /// From the speech thread.
    Event(u64, Event),
}

/// What is being read.
pub(super) struct Reading {
    id: u64,
    section: usize,
    chunk: Range<usize>,
    word: Option<Range<usize>>,
}

#[derive(Default)]
pub(super) struct Speech {
    speaker: Option<Speaker>,
    reading: Option<Reading>,
    rate: f32,
}

impl Worker {
    fn speaker(&mut self) -> &Speaker {
        if self.speech.speaker.is_none() {
            // Events go round by the UI thread to this book's worker (if it's
            // still open).
            self.speech.speaker = Some(Speaker::new(move |id, e| {
                let _ = slint::invoke_from_event_loop(move || {
                    with_reader(|me| me.send(Cmd::Speech(SpeechCmd::Event(id, e))));
                });
            }));
        }
        self.speech.speaker.as_ref().expect("just made")
    }

    /// The next piece to say from `from` in `section`: whole sentences, up to
    /// about `CHUNK` bytes, never past a paragraph's end.
    fn chunk_from(&mut self, section: usize, from: usize) -> Option<Range<usize>> {
        let chapter = self.source.text_chapter(section)?;
        let text = &chapter.text;
        let skip_space = |mut i: usize| {
            while i < text.len() && text[i..].starts_with(char::is_whitespace) {
                i += text[i..].chars().next().map_or(1, char::len_utf8);
            }
            i
        };
        let start = skip_space(from.min(text.len()));
        if start >= text.len() {
            return None;
        }
        let mut end = start;
        loop {
            let sentence = chapter.sentence_at(end);
            end = sentence.end.max(end + 1).min(text.len());
            if end >= text.len() || end - start >= CHUNK || text[end..].starts_with('\n') {
                break;
            }
            let next = skip_space(end);
            if next >= text.len() {
                break;
            }
            end = next;
        }
        Some(start..end)
    }

    /// Say `section`'s text from `from`, or the next chapter's if this one
    /// is done; stop at the end of the book.
    fn speak_from(&mut self, mut section: usize, mut from: usize) {
        let chunk = loop {
            if let Some(c) = self.chunk_from(section, from) {
                break c;
            }
            if self.source.text_chapter(section + 1).is_none() {
                self.stop_speech();
                return;
            }
            section += 1;
            from = 0;
        };
        let Some(chapter) = self.source.chapter_ready(section) else {
            return;
        };
        let text = chapter.text[chunk.clone()].replace('\n', " ");
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let rate = f64::from(if self.speech.rate > 0.0 {
            self.speech.rate
        } else {
            1.0
        });
        self.speech.reading = Some(Reading {
            id,
            section,
            chunk: chunk.clone(),
            word: None,
        });
        self.speaker().speak(id, text, rate);
        (self.send)(Msg::Speech {
            on: true,
            paused: false,
            error: None,
        });
    }

    fn stop_speech(&mut self) {
        if let Some(s) = &self.speech.speaker {
            s.stop();
        }
        if self.speech.reading.take().is_some() {
            self.cache.clear();
            self.send_frame();
        }
        (self.send)(Msg::Speech {
            on: false,
            paused: false,
            error: None,
        });
    }

    /// Where reading is (section, offset), or would start.
    fn speech_spot(&mut self) -> Option<(usize, usize)> {
        if let Some(r) = &self.speech.reading {
            let at = r.word.as_ref().map_or(r.chunk.start, |w| w.start);
            return Some((r.section, at));
        }
        let pos = self.pos?;
        let chapter = self.source.text_chapter(pos.0)?;
        Some((pos.0, chapter.page_range(pos.1).start))
    }

    pub(super) fn handle_speech(&mut self, cmd: SpeechCmd) {
        match &cmd {
            SpeechCmd::Event(_, Event::Word(_)) => {}
            other => tracing::debug!(cmd = ?other, "speech"),
        }
        match cmd {
            SpeechCmd::Start => {
                let start = match self.notes.selection.take() {
                    Some(sel) => {
                        (self.send)(Msg::Selection(None));
                        Some(sel.start())
                    }
                    None => self.speech_spot(),
                };
                if let Some((section, from)) = start {
                    self.speak_from(section, from);
                }
            }
            SpeechCmd::Pause => {
                if let Some(s) = &self.speech.speaker {
                    s.pause();
                }
                (self.send)(Msg::Speech {
                    on: self.speech.reading.is_some(),
                    paused: true,
                    error: None,
                });
            }
            SpeechCmd::Resume => {
                if let Some(s) = &self.speech.speaker {
                    s.resume();
                }
                (self.send)(Msg::Speech {
                    on: self.speech.reading.is_some(),
                    paused: false,
                    error: None,
                });
            }
            SpeechCmd::Stop => self.stop_speech(),
            SpeechCmd::Skip(d) => {
                let Some((section, at)) = self.speech_spot() else {
                    return;
                };
                let Some(chapter) = self.source.text_chapter(section) else {
                    return;
                };
                let here = chapter.sentence_at(at);
                let target = if d > 0 {
                    here.end
                } else if at > here.start + 12 || here.start == 0 {
                    // Partway in: back to its start.
                    here.start
                } else {
                    chapter.sentence_at(here.start.saturating_sub(2)).start
                };
                self.speak_from(section, target);
            }
            SpeechCmd::Rate(rate) => {
                self.speech.rate = rate;
                // Say the current sentence again at the new speed.
                if self.speech.reading.is_some()
                    && let Some((section, at)) = self.speech_spot()
                    && let Some(chapter) = self.source.text_chapter(section)
                {
                    let from = chapter.sentence_at(at).start;
                    self.speak_from(section, from);
                }
            }
            SpeechCmd::Event(id, event) => {
                let Some(reading) = &mut self.speech.reading else {
                    return;
                };
                if reading.id != id {
                    return;
                }
                match event {
                    Event::Word(r) => {
                        let word = reading.chunk.start + r.start..reading.chunk.start + r.end;
                        reading.word = Some(word.clone());
                        let section = reading.section;
                        self.follow_word(section, word.start);
                    }
                    Event::Finished => {
                        let (section, end) = (reading.section, reading.chunk.end);
                        self.speak_from(section, end);
                    }
                    Event::Failed(text) => {
                        self.speech.reading = None;
                        self.cache.clear();
                        self.send_frame();
                        (self.send)(Msg::Speech {
                            on: false,
                            paused: false,
                            error: Some(text),
                        });
                    }
                }
            }
        }
    }

    /// Show the page with the word being read, redrawn with the new marks.
    fn follow_word(&mut self, section: usize, offset: usize) {
        let Some(chapter) = self.source.chapter_ready(section) else {
            return;
        };
        let page: Pos = (section, chapter.page_for_offset(offset));
        if self.pos != Some(page) {
            self.go(page);
            return;
        }
        self.cache.retain(|(p, _)| *p != page);
        self.send_frame();
    }

    /// The sentence being read (tinted) and its word (underlined) on `pos`.
    pub(super) fn speech_marks(&self, pos: Pos) -> Vec<Mark> {
        let Some(reading) = &self.speech.reading else {
            return Vec::new();
        };
        if reading.section != pos.0 {
            return Vec::new();
        }
        let Some(chapter) = self.source.chapter_ready(pos.0) else {
            return Vec::new();
        };
        let at = reading
            .word
            .as_ref()
            .map_or(reading.chunk.start, |w| w.start);
        let sentence = chapter.sentence_at(at);
        let mut out = vec![Mark {
            rects: chapter.range_rects(pos.1, sentence),
            color: [90, 150, 255, 46],
            style: MarkStyle::Fill,
        }];
        if let Some(word) = &reading.word {
            out.push(Mark {
                rects: chapter.range_rects(pos.1, word.clone()),
                color: [70, 135, 255, 230],
                style: MarkStyle::Underline,
            });
        }
        out
    }
}

pub(super) fn install(ui: &crate::AppWindow, reader: &Shared) {
    let state = ui.global::<ReaderState>();
    {
        let me = reader.borrow();
        state.set_speech_rate_label(rate_label(me.prefs.speech_rate).into());
        state.set_sleep_label("Off".into());
    }
    let r = reader.clone();
    state.on_read_aloud(move || {
        let mut me = r.borrow_mut();
        me.close_popover();
        let rate = me.prefs.speech_rate;
        me.send(Cmd::Speech(SpeechCmd::Rate(rate)));
        me.send(Cmd::Speech(SpeechCmd::Start));
    });
    let r = reader.clone();
    state.on_speak_selection(move || {
        let me = r.borrow();
        me.hide_popover();
        let rate = me.prefs.speech_rate;
        me.send(Cmd::Speech(SpeechCmd::Rate(rate)));
        me.send(Cmd::Speech(SpeechCmd::Start));
    });
    let r = reader.clone();
    state.on_speech_toggle(move || {
        let me = r.borrow();
        let paused = me
            .weak
            .upgrade()
            .is_some_and(|ui| ui.global::<ReaderState>().get_speech_paused());
        me.send(Cmd::Speech(if paused {
            SpeechCmd::Resume
        } else {
            SpeechCmd::Pause
        }));
    });
    let r = reader.clone();
    state.on_speech_stop(move || r.borrow_mut().stop_reading());
    let r = reader.clone();
    state.on_speech_skip(move |d| r.borrow().send(Cmd::Speech(SpeechCmd::Skip(d))));
    let r = reader.clone();
    state.on_speech_faster(move || {
        let mut me = r.borrow_mut();
        let i = RATES
            .iter()
            .position(|&x| (x - me.prefs.speech_rate).abs() < 0.01)
            .map_or(1, |i| (i + 1) % RATES.len());
        let rate = RATES[i];
        me.update_prefs(|p| p.speech_rate = rate);
        me.send(Cmd::Speech(SpeechCmd::Rate(rate)));
        if let Some(ui) = me.weak.upgrade() {
            ui.global::<ReaderState>()
                .set_speech_rate_label(rate_label(rate).into());
        }
    });
    let r = reader.clone();
    state.on_speech_sleep(move || Reader::cycle_sleep(&r));
}

fn rate_label(rate: f32) -> String {
    let s = format!("{rate:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s}×")
}

impl Reader {
    pub(super) fn receive_speech(&mut self, on: bool, paused: bool, error: Option<String>) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<ReaderState>();
        state.set_speaking(on);
        state.set_speech_paused(paused);
        if !on {
            self.sleep_timer.stop();
            self.sleep_index = 0;
            state.set_sleep_label("Off".into());
        }
        if let Some(text) = error {
            ui.invoke_show_toast(text.into());
        }
    }

    fn stop_reading(&mut self) {
        self.send(Cmd::Speech(SpeechCmd::Stop));
        self.sleep_timer.stop();
        self.sleep_index = 0;
    }

    fn cycle_sleep(this: &Shared) {
        let mut me = this.borrow_mut();
        me.sleep_index = (me.sleep_index + 1) % SLEEP.len();
        let minutes = SLEEP[me.sleep_index];
        if let Some(ui) = me.weak.upgrade() {
            ui.global::<ReaderState>().set_sleep_label(if minutes == 0 {
                "Off".into()
            } else {
                format!("{minutes} min").into()
            });
        }
        if minutes == 0 {
            me.sleep_timer.stop();
            return;
        }
        let r = this.clone();
        me.sleep_timer.start(
            TimerMode::SingleShot,
            Duration::from_secs(minutes * 60),
            move || {
                let mut me = r.borrow_mut();
                me.stop_reading();
                if let Some(ui) = me.weak.upgrade() {
                    ui.invoke_show_toast("Sleep timer: stopped reading".into());
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_labels() {
        assert_eq!(rate_label(1.0), "1×");
        assert_eq!(rate_label(1.25), "1.25×");
        assert_eq!(rate_label(0.8), "0.8×");
    }
}
