//! Natural voices: the Piper engine (a neural network, run on this computer)
//! as a separate program that turns each piece of text into a WAV file.
//!
//! Two threads: one keeps the engine running and makes the sound, the other
//! plays it, so pausing never waits. The next piece is made while one plays.

use std::io::{BufRead, BufReader, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use crate::Event;
use crate::player::Player;

/// The engine inside the voices folder.
pub const ENGINE: &str = if cfg!(windows) {
    "piper/piper.exe"
} else {
    "piper/piper"
};
const ENGINE_DATA: &str = "piper/espeak-ng-data";
/// Where the sound goes until it has been played.
const SPOKEN: &str = "spoken";

pub(crate) enum Req {
    Speak {
        id: u64,
        text: String,
        rate: f64,
        voice: NaturalVoice,
    },
    /// This will probably be spoken next.
    Prepare {
        text: String,
        rate: f64,
        voice: NaturalVoice,
    },
    /// Play a sound file as it is.
    Play {
        id: u64,
        file: PathBuf,
    },
    Pause,
    Resume,
    Stop,
}

/// A downloaded voice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NaturalVoice {
    /// The folder with the engine (`ENGINE`) and the voices.
    pub dir: PathBuf,
    /// The voice's file in it (`<model>.json` lies beside it).
    pub model: String,
}

/// What a clip is made from.
#[derive(Debug, Clone, PartialEq)]
struct Job {
    text: String,
    rate: f64,
    voice: NaturalVoice,
}

struct Clip {
    file: PathBuf,
    /// Start (100 ns) and place in the text of each word.
    words: Vec<(i64, Range<usize>)>,
}

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

/// The running engine: one voice at one speed.
struct Engine {
    child: Child,
    input: ChildStdin,
    /// It prints a line for every file it has finished.
    done: Receiver<String>,
    voice: NaturalVoice,
    rate: f64,
    next: u64,
}

impl Engine {
    fn start(voice: &NaturalVoice, rate: f64) -> Result<Self, String> {
        // All paths are relative to the folder: the engine can't open names
        // outside the system's code page on Windows.
        let spoken = voice.dir.join(SPOKEN);
        std::fs::create_dir_all(&spoken).map_err(|e| e.to_string())?;
        let mut command = Command::new(voice.dir.join(ENGINE));
        command
            .current_dir(&voice.dir)
            .args(["--model", &voice.model, "--json-input", "--quiet"])
            .args(["--espeak_data", ENGINE_DATA])
            .args(["--length_scale", &format!("{:.3}", 1.0 / rate)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("no connection to the voice".into());
        };
        let (tx, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("voice-output".into())
            .spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            child,
            input,
            done,
            voice: voice.clone(),
            rate,
            next: 0,
        })
    }

    /// The engine has quit: say how.
    fn why_it_stopped(&mut self) -> String {
        for _ in 0..20 {
            if let Ok(Some(status)) = self.child.try_wait() {
                return stopped(status.code());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        stopped(None)
    }

    fn make(&mut self, text: &str) -> Result<Clip, String> {
        static RUN: AtomicU64 = AtomicU64::new(0);
        self.next += 1;
        let name = format!(
            "{SPOKEN}/{}-{}.wav",
            std::process::id(),
            RUN.fetch_add(1, Ordering::Relaxed)
        );
        let line = format!(
            "{{\"text\":\"{}\",\"output_file\":\"{name}\"}}\n",
            json_escaped(text)
        );
        self.input
            .write_all(line.as_bytes())
            .and_then(|()| self.input.flush())
            .map_err(|_| self.why_it_stopped())?;
        match self.done.recv_timeout(Duration::from_secs(60)) {
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => return Err("the voice took too long".into()),
            Err(RecvTimeoutError::Disconnected) => return Err(self.why_it_stopped()),
        }
        let file = self.voice.dir.join(name);
        let seconds = wav_seconds(&file).ok_or("the voice made no sound")?;
        Ok(Clip {
            words: timed_words(text, seconds),
            file,
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn stopped(code: Option<i32>) -> String {
    // Windows: a library it needs isn't there.
    const DLL_NOT_FOUND: u32 = 0xc000_0135;
    match code.map(i32::cast_unsigned) {
        Some(DLL_NOT_FOUND) => {
            "the voice needs Microsoft's Visual C++ runtime, which this computer doesn't have"
                .into()
        }
        Some(code) => format!("the voice stopped working (error {code:x})"),
        None => "the voice stopped working".into(),
    }
}

/// `text` for inside a JSON string.
fn json_escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// How long a WAV file plays.
fn wav_seconds(file: &Path) -> Option<f64> {
    let mut head = Vec::new();
    std::fs::File::open(file)
        .ok()?
        .take(4096)
        .read_to_end(&mut head)
        .ok()?;
    if head.get(..4)? != b"RIFF" || head.get(8..12)? != b"WAVE" {
        return None;
    }
    let number = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(head.get(at..at + 4)?.try_into().ok()?))
    };
    let (mut at, mut bytes_per_second) = (12, 0);
    loop {
        let size = number(at + 4)?;
        match head.get(at..at + 4)? {
            b"fmt " => bytes_per_second = number(at + 16)?,
            b"data" if bytes_per_second > 0 => {
                return Some(f64::from(size) / f64::from(bytes_per_second)).filter(|s| *s > 0.0);
            }
            _ => {}
        }
        at += 8 + size as usize + (size as usize & 1);
    }
}

/// When each word is spoken. The engine doesn't tell, so the time is shared
/// out by the words' length, with a pause at punctuation.
fn timed_words(text: &str, seconds: f64) -> Vec<(i64, Range<usize>)> {
    let mut spans = Vec::new();
    let mut at = 0.0;
    for token in crate::tokens(text) {
        let word = crate::word_core(text, token.clone());
        spans.push((at, word));
        let written = &text[token];
        let letters: f64 = written
            .chars()
            .map(|c| match c {
                '0'..='9' => 3.0, // a digit is a whole word when spoken
                c if c.is_alphanumeric() => 1.0,
                _ => 0.0,
            })
            .sum();
        let pause = match written
            .trim_end_matches(['"', '\u{201d}', '\u{2019}', ')'])
            .chars()
            .last()
        {
            Some('.' | '!' | '?' | '\u{2026}') => 6.0,
            Some(',' | ';' | ':' | '\u{2014}') => 3.5,
            _ => 0.0,
        };
        at += letters + 1.4 + pause;
    }
    if at <= 0.0 {
        return Vec::new();
    }
    spans
        .into_iter()
        .map(|(start, word)| ((start / at * seconds * 1e7) as i64, word))
        .collect()
}

/// Makes clips; `live` is the newest request, older ones are skipped.
fn make_clips(
    jobs: &Receiver<(u64, Job)>,
    live: &AtomicU64,
    out: &Sender<(Job, Result<Clip, String>)>,
) {
    let mut engine: Option<Engine> = None;
    loop {
        // An engine nobody has asked anything for a while gives its memory back.
        let (turn, job) = match jobs.recv_timeout(Duration::from_secs(120)) {
            Ok(next) => next,
            Err(RecvTimeoutError::Timeout) => {
                engine = None;
                match jobs.recv() {
                    Ok(next) => next,
                    Err(_) => return,
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if turn < live.load(Ordering::SeqCst) {
            continue;
        }
        if engine
            .as_ref()
            .is_some_and(|e| e.voice != job.voice || e.rate != job.rate)
        {
            engine = None;
        }
        let made = match &mut engine {
            Some(e) => e.make(&job.text),
            None => Engine::start(&job.voice, job.rate).and_then(|mut e| {
                let clip = e.make(&job.text)?;
                engine = Some(e);
                Ok(clip)
            }),
        };
        if let Err(err) = &made {
            tracing::warn!(%err, voice = job.voice.model, "natural voice failed");
            engine = None;
        }
        if out.send((job, made)).is_err() {
            return;
        }
    }
}

struct Playing {
    id: u64,
    /// Not for sounds played as they are.
    clip: Option<Clip>,
    last: Option<usize>,
}

pub(crate) fn run(rx: &Receiver<Req>, events: &dyn Fn(u64, Event)) {
    let live = Arc::new(AtomicU64::new(0));
    let (jobs, job_rx) = mpsc::channel::<(u64, Job)>();
    let (clip_tx, clips) = mpsc::channel();
    let turn = live.clone();
    let maker = std::thread::Builder::new()
        .name("voice".into())
        .spawn(move || make_clips(&job_rx, &turn, &clip_tx));
    if let Err(err) = maker {
        tracing::error!(%err, "could not start the voice thread");
        return;
    }

    let mut player: Option<Player> = None;
    let mut playing: Option<Playing> = None;
    // Asked for, and not there yet.
    let mut waiting: Option<(u64, Job)> = None;
    // Made or being made ahead of time.
    let mut ahead: Option<(Job, Option<Clip>)> = None;
    let mut paused = false;
    loop {
        let busy =
            playing.is_some() || waiting.is_some() || ahead.as_ref().is_some_and(|a| a.1.is_none());
        let req = if busy {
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
        let quiet = |player: &mut Option<Player>, playing: &mut Option<Playing>| {
            if let Some(p) = player {
                p.stop();
            }
            *playing = None;
        };
        // A clip that is ready to be played.
        let mut start: Option<(u64, Clip)> = None;
        match req {
            Some(Req::Speak {
                id,
                text,
                rate,
                voice,
            }) => {
                quiet(&mut player, &mut playing);
                paused = false;
                let job = Job { text, rate, voice };
                match ahead.take() {
                    Some((ready, Some(clip))) if ready == job => start = Some((id, clip)),
                    Some((coming, None)) if coming == job => waiting = Some((id, job)),
                    _ => {
                        let turn = live.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = jobs.send((turn, job.clone()));
                        waiting = Some((id, job));
                    }
                }
            }
            Some(Req::Prepare { text, rate, voice }) => {
                let job = Job { text, rate, voice };
                let _ = jobs.send((live.load(Ordering::SeqCst), job.clone()));
                ahead = Some((job, None));
            }
            Some(Req::Play { id, file }) => {
                quiet(&mut player, &mut playing);
                (waiting, paused) = (None, false);
                match play(&mut player, &file) {
                    Ok(()) => {
                        playing = Some(Playing {
                            id,
                            clip: None,
                            last: None,
                        })
                    }
                    Err(err) => events(id, Event::Failed(err)),
                }
            }
            Some(Req::Pause) => {
                paused = true;
                if let Some(p) = &mut player {
                    p.pause();
                }
            }
            Some(Req::Resume) => {
                paused = false;
                if let Some(p) = &mut player
                    && playing.is_some()
                {
                    p.resume();
                }
            }
            Some(Req::Stop) => {
                quiet(&mut player, &mut playing);
                live.fetch_add(1, Ordering::SeqCst);
                (waiting, ahead, paused) = (None, None, false);
            }
            None => {}
        }
        for (job, made) in clips.try_iter() {
            if waiting.as_ref().is_some_and(|w| w.1 == job) {
                let Some((id, _)) = waiting.take() else {
                    continue;
                };
                match made {
                    Ok(clip) => start = Some((id, clip)),
                    Err(err) => {
                        events(
                            id,
                            Event::Failed(format!("Couldn't read this aloud: {err}.")),
                        );
                    }
                }
            } else if let Some(a) = ahead.as_mut().filter(|a| a.0 == job && a.1.is_none()) {
                match made {
                    Ok(clip) => a.1 = Some(clip),
                    // It is tried again when it is needed.
                    Err(_) => ahead = None,
                }
            }
        }
        if let Some((id, clip)) = start {
            match play(&mut player, &clip.file) {
                Ok(()) => {
                    if paused && let Some(p) = &mut player {
                        p.pause(); // paused while it was being made
                    }
                    playing = Some(Playing {
                        id,
                        clip: Some(clip),
                        last: None,
                    });
                }
                Err(err) => events(id, Event::Failed(err)),
            }
        }
        // Follow the playback: the word under the play head, and the end.
        if let (Some(p), Some(now)) = (&mut player, playing.as_mut()) {
            if let Some(clip) = &now.clip {
                let t = p.position();
                let i = clip.words.partition_point(|w| w.0 <= t).checked_sub(1);
                if i.is_some() && i != now.last {
                    now.last = i;
                    events(now.id, Event::Word(clip.words[i.unwrap_or(0)].1.clone()));
                }
            }
            match p.ended() {
                Ok(false) => {}
                Ok(true) => {
                    let id = now.id;
                    playing = None;
                    events(id, Event::Finished);
                }
                Err(err) => {
                    tracing::warn!(%err, "could not play sound");
                    let id = now.id;
                    playing = None;
                    events(id, Event::Failed(err));
                }
            }
        }
    }
    if let Some(p) = &mut player {
        p.stop();
    }
}

fn play(player: &mut Option<Player>, file: &Path) -> Result<(), String> {
    if player.is_none() {
        *player = Some(Player::new()?);
    }
    match player {
        Some(p) => p.play(file),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(data: u32, rate: u32) -> Vec<u8> {
        let mut b = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        b.extend(16u32.to_le_bytes());
        b.extend([1, 0, 1, 0]);
        b.extend(rate.to_le_bytes());
        b.extend((rate * 2).to_le_bytes());
        b.extend([2, 0, 16, 0]);
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        b
    }

    #[test]
    fn reads_how_long_a_wav_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.wav");
        std::fs::write(&file, wav(44_100 * 3, 22_050)).unwrap();
        assert_eq!(wav_seconds(&file), Some(3.0));
        std::fs::write(&file, b"not a sound").unwrap();
        assert_eq!(wav_seconds(&file), None);
        std::fs::write(&file, wav(0, 22_050)).unwrap();
        assert_eq!(wav_seconds(&file), None);
    }

    #[test]
    fn words_share_out_the_time() {
        let text = "Yes, \u{201c}extraordinary\u{201d} he said.";
        let words = timed_words(text, 2.0);
        let spoken: Vec<_> = words.iter().map(|w| &text[w.1.clone()]).collect();
        assert_eq!(spoken, ["Yes", "extraordinary", "he", "said"]);
        assert_eq!(words[0].0, 0);
        assert!(words.windows(2).all(|w| w[0].0 < w[1].0));
        // The long word takes longest.
        assert!(words[2].0 - words[1].0 > words[1].0);
        assert!(words[3].0 < 20_000_000);
        assert!(timed_words("  ", 1.0).is_empty());
    }

    #[test]
    fn json_keeps_the_text_in_one_line() {
        assert_eq!(
            json_escaped("a \"b\"\\\nc\u{e9}"),
            "a \\\"b\\\"\\\\ c\u{e9}"
        );
    }

    #[test]
    fn says_why_the_engine_stopped() {
        assert!(stopped(Some(0xc000_0135_u32.cast_signed())).contains("Visual C++"));
        assert_eq!(stopped(Some(1)), "the voice stopped working (error 1)");
        assert_eq!(stopped(None), "the voice stopped working");
    }

    /// The real engine makes a sound file (silent). Same variables as below.
    #[test]
    fn makes_a_clip_with_a_real_voice() {
        let (Ok(dir), Ok(model)) = (std::env::var("LIVRE_VOICES"), std::env::var("LIVRE_VOICE"))
        else {
            return;
        };
        let voice = NaturalVoice {
            dir: dir.into(),
            model,
        };
        let mut engine = Engine::start(&voice, 1.0).unwrap();
        for text in ["The lamp turned once.", "\u{201c}Oh,\u{201d} caf\u{e9}."] {
            let clip = engine.make(text).unwrap();
            assert!(wav_seconds(&clip.file).unwrap() > 0.3);
        }
    }

    /// Speaks with a real voice (makes sound):
    /// `LIVRE_VOICES=<folder with piper/> LIVRE_VOICE=<model.onnx>`.
    #[test]
    fn speaks_with_a_real_voice() {
        let (Ok(dir), Ok(model)) = (std::env::var("LIVRE_VOICES"), std::env::var("LIVRE_VOICE"))
        else {
            return;
        };
        let voice = NaturalVoice {
            dir: dir.into(),
            model,
        };
        let (tx, rx) = mpsc::channel();
        let speaker = crate::Speaker::new(move |id, e| {
            let _ = tx.send((std::time::Instant::now(), id, e));
        });
        let voice = crate::Voice::Natural(voice);
        let (one, two) = (
            "The lamp turned once every nine seconds.",
            "\"Oh,\" she said, caf\u{e9}.",
        );
        let began = std::time::Instant::now();
        speaker.speak(1, one.into(), 1.5, &voice);
        speaker.prepare(two.into(), 1.5, &voice);
        let mut words = Vec::new();
        let mut finished = None;
        loop {
            let (at, id, event) = rx.recv_timeout(Duration::from_secs(60)).expect("no speech");
            match (id, event) {
                (1, Event::Word(r)) => words.push(one[r].to_string()),
                (1, Event::Finished) => {
                    println!("first piece done after {:?}", began.elapsed());
                    finished = Some(at);
                    speaker.speak(2, two.into(), 1.5, &voice);
                }
                (2, Event::Word(r)) if two[r.clone()] == *"Oh" => {
                    let gap = at - finished.unwrap();
                    println!("gap between pieces: {gap:?}");
                    assert!(gap < Duration::from_millis(600));
                }
                (2, Event::Finished) => break,
                (_, Event::Failed(e)) => panic!("{e}"),
                _ => {}
            }
        }
        assert_eq!(words.first().map(String::as_str), Some("The"));
        assert_eq!(words.last().map(String::as_str), Some("seconds"));
    }
}
