//! A small Speech Dispatcher client: SSIP over the user's Unix socket, so Livre
//! needs no libspeechd at build or run time.
//!
//! Each word of the text gets an SSML `<mark/>`; Speech Dispatcher reports the
//! marks as they're reached (with output modules that support them, such as
//! espeak-ng), which is how the reader follows the word being spoken.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::ops::Range;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const INSTALL_HINT: &str = "Reading aloud needs Speech Dispatcher and a voice. Install the \
    speech-dispatcher and espeak-ng packages (for example `sudo apt install speech-dispatcher \
    espeak-ng` or `sudo pacman -S speech-dispatcher espeak-ng`), then try again.";

/// What Speech Dispatcher reports about a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ev {
    Mark {
        msg: u64,
        mark: String,
    },
    End {
        msg: u64,
    },
    /// The connection closed.
    Lost,
}

pub struct Conn {
    stream: UnixStream,
    replies: Receiver<(u16, Vec<String>)>,
    events: Receiver<Ev>,
    alive: Arc<AtomicBool>,
}

impl Conn {
    /// Connect to the user's Speech Dispatcher, starting it if needed (as
    /// libspeechd does), and turn on SSML and the events we follow.
    pub fn open() -> Result<Self, String> {
        let path = socket_path().ok_or_else(|| INSTALL_HINT.to_string())?;
        let stream = match UnixStream::connect(&path) {
            Ok(s) => s,
            Err(_) => {
                spawn_server()?;
                connect_soon(&path, Duration::from_secs(4))?
            }
        };
        let (reply_tx, replies) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let reading = stream.try_clone().map_err(|e| e.to_string())?;
        let flag = alive.clone();
        std::thread::Builder::new()
            .name("speechd".into())
            .spawn(move || {
                read_loop(reading, &reply_tx, &event_tx);
                flag.store(false, Ordering::SeqCst);
                let _ = event_tx.send(Ev::Lost);
            })
            .map_err(|e| e.to_string())?;
        let mut conn = Self {
            stream,
            replies,
            events,
            alive,
        };
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
        conn.command(&format!("SET self CLIENT_NAME {user}:livre:main"))?;
        conn.command("SET self SSML_MODE on")?;
        conn.command("SET self NOTIFICATION index_marks on")?;
        conn.command("SET self NOTIFICATION end on")?;
        tracing::info!(socket = %path.display(), "connected to Speech Dispatcher");
        Ok(conn)
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Send one command and wait for its reply. Errors are SSIP 3xx/4xx/5xx.
    pub fn command(&mut self, cmd: &str) -> Result<(u16, Vec<String>), String> {
        self.send(&format!("{cmd}\r\n"))?;
        self.reply()
    }

    /// Replace whatever is being spoken with `ssml`; returns its message id.
    pub fn speak(&mut self, ssml: &str, rate: f64) -> Result<u64, String> {
        self.command("CANCEL self")?;
        self.command(&format!("SET self RATE {}", ssip_rate(rate)))?;
        let (code, _) = self.command("SPEAK")?;
        if code != 230 {
            return Err(format!("unexpected reply {code} to SPEAK"));
        }
        // The SSML is one line (see `ssml_with_marks`), so it never needs the
        // leading-dot escape; a line holding just "." ends the message.
        self.send(&format!("{ssml}\r\n.\r\n"))?;
        let (_, lines) = self.reply()?;
        lines
            .first()
            .and_then(|id| id.trim().parse().ok())
            .ok_or_else(|| "Speech Dispatcher sent no message id".into())
    }

    /// Events received since the last call.
    pub fn events(&self) -> Vec<Ev> {
        self.events.try_iter().collect()
    }

    fn send(&mut self, data: &str) -> Result<(), String> {
        self.stream
            .write_all(data.as_bytes())
            .map_err(|e| format!("Speech Dispatcher connection: {e}"))
    }

    fn reply(&mut self) -> Result<(u16, Vec<String>), String> {
        let (code, lines) = self
            .replies
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "Speech Dispatcher didn't answer".to_string())?;
        if code >= 300 {
            let why = lines.last().cloned().unwrap_or_default();
            return Err(format!("Speech Dispatcher said {code} {why}"));
        }
        Ok((code, lines))
    }
}

/// `$SPEECHD_ADDRESS` (`unix_socket:<path>`), else the per-user default.
fn socket_path() -> Option<PathBuf> {
    if let Ok(addr) = std::env::var("SPEECHD_ADDRESS")
        && let Some(path) = addr.strip_prefix("unix_socket:")
    {
        return Some(PathBuf::from(path));
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime).join("speech-dispatcher/speechd.sock"))
}

/// Start the per-user server; it forks into the background and exits.
fn spawn_server() -> Result<(), String> {
    let status = Command::new("speech-dispatcher")
        .arg("--spawn")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(INSTALL_HINT.into()),
        Err(err) => Err(format!("Couldn't start Speech Dispatcher: {err}")),
    }
}

fn connect_soon(path: &PathBuf, wait: Duration) -> Result<UnixStream, String> {
    let deadline = Instant::now() + wait;
    loop {
        match UnixStream::connect(path) {
            Ok(s) => return Ok(s),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => return Err(INSTALL_HINT.into()),
        }
    }
}

/// Split the socket into replies (to our commands) and events (7xx), each a
/// group of `NNN-…` lines ending with one `NNN …` line.
fn read_loop(stream: UnixStream, replies: &Sender<(u16, Vec<String>)>, events: &Sender<Ev>) {
    let mut group = Vec::new();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let Some((code, last, text)) = split_line(&line) else {
            continue;
        };
        group.push(text.to_owned());
        if !last {
            continue;
        }
        let lines = std::mem::take(&mut group);
        if (700..800).contains(&code) {
            if let Some(ev) = parse_event(code, &lines) {
                let _ = events.send(ev);
            }
        } else if replies.send((code, lines)).is_err() {
            break;
        }
    }
}

/// `"225-12"` → (225, false, "12"); `"225 OK MESSAGE QUEUED"` → (225, true, …).
fn split_line(line: &str) -> Option<(u16, bool, &str)> {
    let line = line.trim_end_matches('\r');
    let code = line.get(..3)?.parse().ok()?;
    match line.as_bytes().get(3) {
        Some(b'-') => Some((code, false, &line[4..])),
        Some(b' ') => Some((code, true, &line[4..])),
        None => Some((code, true, "")),
        _ => None,
    }
}

/// Events carry the message id, the client id, then (for marks) the mark name.
fn parse_event(code: u16, lines: &[String]) -> Option<Ev> {
    let msg = lines.first()?.trim().parse().ok()?;
    match code {
        700 => Some(Ev::Mark {
            msg,
            mark: lines.get(2)?.trim().to_owned(),
        }),
        702 => Some(Ev::End { msg }),
        _ => None,
    }
}

/// Livre's rate (1 = normal, 0.5–3) as SSIP's −100…100 (0 = normal).
fn ssip_rate(rate: f64) -> i32 {
    let rate = rate.clamp(0.5, 3.0);
    let r = if rate >= 1.0 {
        (rate - 1.0) / 2.0 * 100.0
    } else {
        (rate - 1.0) * 200.0
    };
    r.round() as i32
}

/// `text` as one line of SSML with `<mark name="i"/>` before word `i`, and the
/// byte range of each word in `text`.
pub fn ssml_with_marks(text: &str) -> (String, Vec<Range<usize>>) {
    let mut out = String::from("<speak>");
    let mut words = Vec::new();
    let mut done = 0;
    let mut start = None;
    let ends = text.char_indices().map(|(i, c)| (i, Some(c)));
    for (i, c) in ends.chain(std::iter::once((text.len(), None))) {
        let space = c.is_none_or(char::is_whitespace);
        match (start, space) {
            (None, false) => start = Some(i),
            (Some(s), true) => {
                push_escaped(&mut out, &text[done..s]);
                let _ = write!(out, "<mark name=\"{}\"/>", words.len());
                push_escaped(&mut out, &text[s..i]);
                words.push(word_core(text, s..i));
                done = i;
                start = None;
            }
            _ => {}
        }
    }
    push_escaped(&mut out, &text[done..]);
    out.push_str("</speak>");
    (out, words)
}

/// The word inside a whitespace-separated token, without the punctuation
/// around it ("seconds." → "seconds"), as Windows reports words. A token that
/// is all punctuation stays whole.
fn word_core(text: &str, token: Range<usize>) -> Range<usize> {
    let t = &text[token.clone()];
    let Some(first) = t.find(char::is_alphanumeric) else {
        return token;
    };
    let last = t
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_alphanumeric())
        .map_or(t.len(), |(i, c)| i + c.len_utf8());
    token.start + first..token.start + last
}

fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_each_word_and_escapes() {
        let text = "Fish & chips,\n<served>  hot.";
        let (ssml, words) = ssml_with_marks(text);
        assert_eq!(
            ssml,
            "<speak><mark name=\"0\"/>Fish <mark name=\"1\"/>&amp; <mark name=\"2\"/>chips, \
             <mark name=\"3\"/>&lt;served&gt;  <mark name=\"4\"/>hot.</speak>"
        );
        let spoken: Vec<_> = words.iter().map(|w| &text[w.clone()]).collect();
        assert_eq!(spoken, ["Fish", "&", "chips", "served", "hot"]);
        assert!(!ssml.contains('\n'));
    }

    #[test]
    fn marks_handle_unicode_and_empty_text() {
        let (_, words) = ssml_with_marks(" naïve café ");
        assert_eq!(words, [1..7, 8..13]);
        let text = "«Où?» l'été…";
        let (_, words) = ssml_with_marks(text);
        let spoken: Vec<_> = words.iter().map(|w| &text[w.clone()]).collect();
        assert_eq!(spoken, ["Où", "l'été"]);
        assert_eq!(ssml_with_marks("").0, "<speak></speak>");
    }

    #[test]
    fn maps_rates() {
        assert_eq!(ssip_rate(1.0), 0);
        assert_eq!(ssip_rate(3.0), 100);
        assert_eq!(ssip_rate(0.5), -100);
        assert_eq!(ssip_rate(2.0), 50);
        assert_eq!(ssip_rate(9.0), 100);
    }

    #[test]
    fn parses_replies_and_events() {
        assert_eq!(split_line("225-12\r"), Some((225, false, "12")));
        assert_eq!(
            split_line("225 OK MESSAGE QUEUED"),
            Some((225, true, "OK MESSAGE QUEUED"))
        );
        assert_eq!(split_line("hello"), None);
        let mark = [
            "12".to_string(),
            "3".into(),
            "7".into(),
            "INDEX MARK".into(),
        ];
        assert_eq!(
            parse_event(700, &mark),
            Some(Ev::Mark {
                msg: 12,
                mark: "7".into()
            })
        );
        let end = ["12".to_string(), "3".into(), "END".into()];
        assert_eq!(parse_event(702, &end), Some(Ev::End { msg: 12 }));
        assert_eq!(parse_event(701, &end), None);
    }
}
