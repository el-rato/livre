//! Plays a sound file, and says where it is.

use std::path::Path;

#[cfg(target_os = "linux")]
pub use pipe::Player;
#[cfg(windows)]
pub use win::Player;

/// Linux: through the sound system's own command-line player, so Livre links
/// no sound library.
#[cfg(target_os = "linux")]
mod pipe {
    use super::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal, kill_process};

    /// PipeWire's, PulseAudio's, ALSA's.
    const PROGRAMS: [&str; 3] = ["pw-play", "paplay", "aplay"];

    #[derive(Default)]
    pub struct Player {
        child: Option<Child>,
        since: Option<Instant>, // playing since; `None`: paused
        before: Duration,       // played before that
    }

    impl Player {
        pub fn new() -> Result<Self, String> {
            Ok(Self::default())
        }

        pub fn play(&mut self, file: &Path) -> Result<(), String> {
            self.stop();
            for program in PROGRAMS {
                let started = Command::new(program)
                    .arg(file)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                match started {
                    Ok(child) => {
                        self.child = Some(child);
                        self.since = Some(Instant::now());
                        self.before = Duration::ZERO;
                        return Ok(());
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(format!("Couldn't play sound: {err}")),
                }
            }
            Err(
                "Livre plays sound with pw-play, paplay or aplay. Install pipewire, \
                 pulseaudio-utils or alsa-utils, then try again."
                    .into(),
            )
        }

        fn signal(&self, signal: Signal) {
            if let Some(pid) = self
                .child
                .as_ref()
                .and_then(|c| Pid::from_raw(c.id().cast_signed()))
            {
                let _ = kill_process(pid, signal);
            }
        }

        pub fn pause(&mut self) {
            if let Some(since) = self.since.take() {
                self.before += since.elapsed();
                self.signal(Signal::STOP);
            }
        }

        pub fn resume(&mut self) {
            if self.child.is_some() && self.since.is_none() {
                self.signal(Signal::CONT);
                self.since = Some(Instant::now());
            }
        }

        pub fn stop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.since = None;
        }

        /// Play head, 100 ns units.
        pub fn position(&self) -> i64 {
            let played = self.before + self.since.map_or(Duration::ZERO, |s| s.elapsed());
            (played.as_nanos() / 100) as i64
        }

        /// Played to the end? An error if it couldn't be played.
        pub fn ended(&mut self) -> Result<bool, String> {
            match self.child.as_mut().map(Child::try_wait) {
                Some(Ok(None)) => Ok(false),
                Some(Ok(Some(status))) if !status.success() => {
                    Err("Couldn't play sound. Is a speaker or headphones connected?".into())
                }
                _ => Ok(true),
            }
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(windows)]
mod win {
    use super::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Foundation::TypedEventHandler;
    use windows::Media::Core::MediaSource;
    use windows::Media::Playback::MediaPlayer;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    use windows::core::{HSTRING, Result};

    pub struct Player {
        player: MediaPlayer,
        ended: Arc<AtomicBool>,
        failed: Arc<AtomicBool>,
    }

    impl Player {
        pub fn new() -> std::result::Result<Self, String> {
            Self::make().map_err(|err| format!("Couldn't play sound: {err}"))
        }

        fn make() -> Result<Self> {
            let player = MediaPlayer::new()?;
            player.SetAutoPlay(false)?;
            let (ended, failed) = (Arc::new(AtomicBool::new(false)), Arc::default());
            let flag = ended.clone();
            player.MediaEnded(&TypedEventHandler::new(move |_, _| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }))?;
            let flag: Arc<AtomicBool> = Arc::clone(&failed);
            player.MediaFailed(&TypedEventHandler::new(move |_, _| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }))?;
            Ok(Self {
                player,
                ended,
                failed,
            })
        }

        pub fn play(&mut self, file: &Path) -> std::result::Result<(), String> {
            let bytes = std::fs::read(file).map_err(|err| err.to_string())?;
            let mp3 = file.extension().is_some_and(|e| e == "mp3");
            self.start(&bytes, if mp3 { "audio/mpeg" } else { "audio/wav" })
                .map_err(|err| format!("Couldn't play sound: {err}"))
        }

        fn start(&self, bytes: &[u8], kind: &str) -> Result<()> {
            let stream = InMemoryRandomAccessStream::new()?;
            let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0)?)?;
            writer.WriteBytes(bytes)?;
            writer.StoreAsync()?.join()?;
            writer.FlushAsync()?.join()?;
            writer.DetachStream()?;
            let source = MediaSource::CreateFromStream(&stream, &HSTRING::from(kind))?;
            self.ended.store(false, Ordering::SeqCst);
            self.failed.store(false, Ordering::SeqCst);
            self.player.SetSource(&source)?;
            self.player.Play()
        }

        pub fn pause(&mut self) {
            let _ = self.player.Pause();
        }

        pub fn resume(&mut self) {
            let _ = self.player.Play();
        }

        pub fn stop(&mut self) {
            let _ = self.player.Pause();
            let _ = self.player.SetSource(None);
        }

        /// Play head, 100 ns units.
        pub fn position(&self) -> i64 {
            self.player
                .PlaybackSession()
                .and_then(|s| s.Position())
                .map_or(0, |p| p.Duration)
        }

        /// Played to the end? An error if it couldn't be played.
        pub fn ended(&mut self) -> std::result::Result<bool, String> {
            if self.failed.load(Ordering::SeqCst) {
                return Err("Couldn't play sound. Is a speaker or headphones connected?".into());
            }
            Ok(self.ended.load(Ordering::SeqCst))
        }
    }
}

/// Elsewhere: no sound.
#[cfg(not(any(windows, target_os = "linux")))]
pub struct Player;

#[cfg(not(any(windows, target_os = "linux")))]
impl Player {
    pub fn new() -> Result<Self, String> {
        Err("Reading aloud isn't available on this system.".into())
    }
    pub fn play(&mut self, _: &Path) -> Result<(), String> {
        Ok(())
    }
    pub fn pause(&mut self) {}
    pub fn resume(&mut self) {}
    pub fn stop(&mut self) {}
    pub fn position(&self) -> i64 {
        0
    }
    pub fn ended(&mut self) -> Result<bool, String> {
        Ok(true)
    }
}
