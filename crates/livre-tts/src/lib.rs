//! Read-aloud: Windows speech synthesis (WinRT) and, on Linux, Speech Dispatcher.
//!
//! A [`Speaker`] owns a thread with the synthesizer and a media player. Each
//! [`Speaker::speak`] synthesizes one piece of text, plays it, and reports
//! the word being spoken (as a byte range of that text) and when it's done.

use std::ops::Range;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

/// What the speaker reports, for utterance `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The word at these bytes of the text is being spoken.
    Word(Range<usize>),
    /// The text has been spoken to the end.
    Finished,
    Failed(String),
}

enum Req {
    Speak { id: u64, text: String, rate: f64 },
    Pause,
    Resume,
    Stop,
}

/// Speech on its own thread; dropping it stops speaking.
pub struct Speaker {
    tx: Sender<Req>,
}

/// Byte offset of each UTF-16 index of `text` (one past the end included).
#[cfg(any(windows, test))]
fn utf16_to_bytes(text: &str) -> Vec<usize> {
    let mut map = Vec::with_capacity(text.len() + 1);
    for (i, c) in text.char_indices() {
        for _ in 0..c.len_utf16() {
            map.push(i);
        }
    }
    map.push(text.len());
    map
}

impl Speaker {
    /// `events(id, event)` is called on the speech thread.
    pub fn new(events: impl Fn(u64, Event) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("speech".into())
            .spawn(move || run(rx, &events));
        if let Err(err) = spawned {
            tracing::error!(%err, "could not start the speech thread");
        }
        Self { tx }
    }

    /// Speak `text` (replacing whatever is being spoken). `rate` is 1 for
    /// normal speed (0.5–3).
    pub fn speak(&self, id: u64, text: String, rate: f64) {
        let _ = self.tx.send(Req::Speak { id, text, rate });
    }

    pub fn pause(&self) {
        let _ = self.tx.send(Req::Pause);
    }

    pub fn resume(&self) {
        let _ = self.tx.send(Req::Resume);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Req::Stop);
    }
}

#[cfg(windows)]
fn run(rx: Receiver<Req>, events: &dyn Fn(u64, Event)) {
    let mut engine: Option<win::Engine> = None;
    let mut current: Option<(u64, win::Playing)> = None;
    loop {
        let req = if current.is_some() {
            match rx.recv_timeout(Duration::from_millis(30)) {
                Ok(req) => Some(req),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(req) => Some(req),
                Err(_) => break,
            }
        };
        match req {
            Some(Req::Speak { id, text, rate }) => {
                if let Some(e) = &engine {
                    e.stop();
                }
                current = None;
                if engine.is_none() {
                    match win::Engine::new() {
                        Ok(e) => engine = Some(e),
                        Err(err) => {
                            events(id, Event::Failed(format!("Speech isn't available: {err}")));
                            continue;
                        }
                    }
                }
                let Some(e) = &engine else { continue };
                match e.speak(&text, rate) {
                    Ok(playing) => current = Some((id, playing)),
                    Err(err) => events(
                        id,
                        Event::Failed(format!("Couldn't read this aloud: {err}")),
                    ),
                }
            }
            Some(Req::Pause) => {
                if let Some(e) = &engine {
                    e.pause();
                }
            }
            Some(Req::Resume) => {
                if let Some(e) = &engine {
                    e.resume();
                }
            }
            Some(Req::Stop) => {
                if let Some(e) = &engine {
                    e.stop();
                }
                current = None;
            }
            None => {}
        }
        // Follow the playback: the word under the play head, and the end.
        if let (Some(e), Some((id, playing))) = (&engine, current.as_mut()) {
            if let Some(word) = playing.word_at(e.position()) {
                events(*id, Event::Word(word));
            }
            if playing.ended() {
                let id = *id;
                current = None;
                events(id, Event::Finished);
            }
        }
    }
    if let Some(e) = &engine {
        e.stop();
    }
}

#[cfg(target_os = "linux")]
fn run(rx: Receiver<Req>, events: &dyn Fn(u64, Event)) {
    let mut conn: Option<spd::Conn> = None;
    // The utterance being spoken: our id, Speech Dispatcher's message id, and
    // the byte range of each word (indexed by its SSML mark).
    let mut current: Option<(u64, u64, Vec<Range<usize>>)> = None;
    loop {
        let req = if current.is_some() {
            match rx.recv_timeout(Duration::from_millis(30)) {
                Ok(req) => Some(req),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(req) => Some(req),
                Err(_) => break,
            }
        };
        match req {
            Some(Req::Speak { id, text, rate }) => {
                current = None;
                if conn.as_ref().is_some_and(|c| !c.alive()) {
                    conn = None;
                }
                if conn.is_none() {
                    match spd::Conn::open() {
                        Ok(c) => conn = Some(c),
                        Err(err) => {
                            events(id, Event::Failed(err));
                            continue;
                        }
                    }
                }
                let Some(c) = &mut conn else { continue };
                let (ssml, words) = spd::ssml_with_marks(&text);
                match c.speak(&ssml, rate) {
                    Ok(msg) => current = Some((id, msg, words)),
                    Err(err) => {
                        conn = None;
                        events(
                            id,
                            Event::Failed(format!("Couldn't read this aloud: {err}")),
                        );
                    }
                }
            }
            Some(Req::Pause) => {
                if let Some(c) = &mut conn {
                    let _ = c.command("PAUSE self");
                }
            }
            Some(Req::Resume) => {
                if let Some(c) = &mut conn {
                    let _ = c.command("RESUME self");
                }
            }
            Some(Req::Stop) => {
                if let Some(c) = &mut conn {
                    let _ = c.command("CANCEL self");
                }
                current = None;
            }
            None => {}
        }
        // Follow the speech: the word just reached, and the end.
        if let (Some(c), Some((id, msg, words))) = (&conn, current.as_ref()) {
            let (id, msg) = (*id, *msg);
            let mut done = None;
            for ev in c.events() {
                match ev {
                    spd::Ev::Mark { msg: m, mark } if m == msg => {
                        if let Some(word) = mark.parse::<usize>().ok().and_then(|i| words.get(i)) {
                            events(id, Event::Word(word.clone()));
                        }
                    }
                    spd::Ev::End { msg: m } if m == msg => done = Some(Event::Finished),
                    spd::Ev::Lost => {
                        done = Some(Event::Failed(
                            "Speech Dispatcher stopped responding.".into(),
                        ))
                    }
                    _ => {}
                }
            }
            if let Some(ev) = done {
                if matches!(ev, Event::Failed(_)) {
                    conn = None;
                }
                current = None;
                events(id, ev);
            }
        }
    }
    if let Some(c) = &mut conn {
        let _ = c.command("CANCEL self");
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn run(rx: Receiver<Req>, events: &dyn Fn(u64, Event)) {
    while let Ok(req) = rx.recv() {
        if let Req::Speak { id, .. } = req {
            events(
                id,
                Event::Failed("Reading aloud isn't available on this system.".into()),
            );
        }
    }
}

#[cfg(target_os = "linux")]
mod spd;

#[cfg(windows)]
mod win {
    use std::ops::Range;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Foundation::TypedEventHandler;
    use windows::Media::Core::{MediaSource, SpeechCue};
    use windows::Media::Playback::{MediaPlaybackState, MediaPlayer};
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    use windows::core::{HSTRING, Interface, Result};

    use super::utf16_to_bytes;

    pub struct Engine {
        synth: SpeechSynthesizer,
        player: MediaPlayer,
        ended: Arc<AtomicBool>,
    }

    /// One utterance being played: its words' start times (100 ns) and bytes.
    pub struct Playing {
        words: Vec<(i64, Range<usize>)>,
        last: Option<usize>,
        ended: Arc<AtomicBool>,
    }

    impl Engine {
        pub fn new() -> Result<Self> {
            let synth = SpeechSynthesizer::new()?;
            synth.Options()?.SetIncludeWordBoundaryMetadata(true)?;
            let player = MediaPlayer::new()?;
            player.SetAutoPlay(false)?;
            let ended = Arc::new(AtomicBool::new(false));
            let flag = ended.clone();
            player.MediaEnded(&TypedEventHandler::new(move |_, _| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }))?;
            Ok(Self {
                synth,
                player,
                ended,
            })
        }

        pub fn speak(&self, text: &str, rate: f64) -> Result<Playing> {
            self.synth
                .Options()?
                .SetSpeakingRate(rate.clamp(0.5, 3.0))?;
            let stream = self
                .synth
                .SynthesizeTextToStreamAsync(&HSTRING::from(text))?
                .join()?;
            let map = utf16_to_bytes(text);
            let byte = |i: i32| map.get(i.max(0) as usize).copied().unwrap_or(text.len());
            let mut words = Vec::new();
            let tracks = stream.TimedMetadataTracks()?;
            for t in 0..tracks.Size()? {
                let track = tracks.GetAt(t)?;
                if track.Id()? != "SpeechWord" {
                    continue;
                }
                let cues = track.Cues()?;
                for c in 0..cues.Size()? {
                    let Ok(cue) = cues.GetAt(c)?.cast::<SpeechCue>() else {
                        continue;
                    };
                    let (Ok(start), Ok(end)) = (
                        cue.StartPositionInInput().and_then(|v| v.Value()),
                        cue.EndPositionInInput().and_then(|v| v.Value()),
                    ) else {
                        continue;
                    };
                    let time = cue.StartTime()?.Duration;
                    // The end position is the word's last UTF-16 unit.
                    words.push((time, byte(start)..byte(end + 1)));
                }
            }
            words.sort_by_key(|w| w.0);
            let source = MediaSource::CreateFromStream(&stream, &stream.ContentType()?)?;
            self.ended.store(false, Ordering::SeqCst);
            self.player.SetSource(&source)?;
            self.player.Play()?;
            Ok(Playing {
                words,
                last: None,
                ended: self.ended.clone(),
            })
        }

        /// Play head, 100 ns units.
        pub fn position(&self) -> i64 {
            self.player
                .PlaybackSession()
                .and_then(|s| s.Position())
                .map_or(0, |p| p.Duration)
        }

        pub fn pause(&self) {
            let _ = self.player.Pause();
        }

        pub fn resume(&self) {
            let playing = self
                .player
                .PlaybackSession()
                .and_then(|s| s.PlaybackState())
                .is_ok_and(|s| s == MediaPlaybackState::Playing);
            if !playing {
                let _ = self.player.Play();
            }
        }

        pub fn stop(&self) {
            let _ = self.player.Pause();
            let _ = self.player.SetSource(None);
        }
    }

    impl Playing {
        /// The word at play head `t`, if it changed since the last call.
        pub fn word_at(&mut self, t: i64) -> Option<Range<usize>> {
            let i = self.words.partition_point(|w| w.0 <= t).checked_sub(1)?;
            if self.last == Some(i) {
                return None;
            }
            self.last = Some(i);
            Some(self.words[i].1.clone())
        }

        pub fn ended(&self) -> bool {
            self.ended.load(Ordering::SeqCst)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_utf16_positions_to_bytes() {
        let map = utf16_to_bytes("a€b😀c");
        // a=0, €=1 (3 bytes), b=4, 😀=5 (two UTF-16 units), c=9
        assert_eq!(map, [0, 1, 4, 5, 5, 9, 10]);
    }

    /// Speaks a sentence through the real synthesizer (silently skipped when
    /// `LIVRE_TTS_TEST` isn't set: it makes sound).
    #[test]
    fn speaks_and_reports_words() {
        if std::env::var("LIVRE_TTS_TEST").is_err() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let speaker = Speaker::new(move |id, e| {
            let _ = tx.send((id, e));
        });
        let text = "The lamp turned once every nine seconds.";
        speaker.speak(7, text.into(), 1.6);
        let mut words = Vec::new();
        loop {
            match rx
                .recv_timeout(Duration::from_secs(20))
                .expect("speech timed out")
            {
                (7, Event::Word(r)) => words.push(text[r].to_string()),
                (7, Event::Finished) => break,
                (_, Event::Failed(e)) => panic!("{e}"),
                _ => {}
            }
        }
        assert_eq!(words.first().map(String::as_str), Some("The"));
        assert!(words.iter().any(|w| w == "seconds"), "{words:?}");
    }
}
