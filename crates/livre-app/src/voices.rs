//! The voices for reading aloud: natural ones (Piper) that are downloaded on
//! request into `<data>/voices`, or the system's own. Fills `VoiceState`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use livre_core::{AppPaths, Settings};
use livre_tts::{Event, NATURAL_ENGINE, NaturalVoice, Speaker, Voice};
use sha2::{Digest, Sha256};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::{AppWindow, VoiceRow, VoiceState};

/// A fixed state of the voices' repository, so the checksums stay true.
const VOICES: &str = "https://huggingface.co/rhasspy/piper-voices/resolve/6992629d6fdfcf57cbf19cae34e747a532a390f6/en";
/// The engine: a program of its own, made for this system.
const ENGINE: Option<(&str, &str)> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some((
        "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_x86_64.tar.gz",
        "a50cb45f355b7af1f6d758c1b360717877ba0a398cc8cbe6d2a7a3a26e225992",
    ))
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some((
        "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_windows_amd64.zip",
        "f3c58906402b24f3a96d92145f58acba6d86c9b5db896d207f78dc80811efcea",
    ))
} else {
    None
};
const ENGINE_BYTES: u64 = 26_000_000;
const MODEL_BYTES: u64 = 63_300_000;
const SAMPLE: &str = "This is how I sound when I read your books to you.";

/// A natural voice that can be downloaded. All are free to use: public
/// domain, CC0, CC BY or CC BY-SA (see README.md).
struct Natural {
    id: &'static str,
    name: &'static str,
    detail: &'static str,
    /// `en_US/kristin`
    place: &'static str,
    /// SHA-256 of the voice, its settings and its sample.
    model: &'static str,
    config: &'static str,
    sample: &'static str,
}

/// A few, not a catalogue.
const NATURAL: [Natural; 4] = [
    Natural {
        id: "kristin",
        name: "Kristin",
        detail: "American woman",
        place: "en_US/kristin",
        model: "5849957f929cbf720c258f8458692d6103fff2f0e3d3b19c8259474bb06a18d4",
        config: "5681426d4aead22195de70531eeeeddb46493cfaffc5764b2ea3db73428b651c",
        sample: "1dae7f1de1230ee75c89225af7a4dad4adb37097ae57c0e3ea8a812cab77f1e8",
    },
    Natural {
        id: "norman",
        name: "Norman",
        detail: "American man",
        place: "en_US/norman",
        model: "b9739443232a80a59c7d18810dd856899bf16a7964725f5ab81ea49b1351cb71",
        config: "6c2db7f558a4a8deb9fe822583c1c5105f6c4e834dd0f9de8ad17a888ee9fe1d",
        sample: "6875560f2e23e73733ecf7a992fbde6056e0a9589d0edac483e4ddd9f20b7ec9",
    },
    Natural {
        id: "cori",
        name: "Cori",
        detail: "British woman",
        place: "en_GB/cori",
        model: "2e0a55e140de672aa19b182602b407607bd2e6c35fc6020c0b1516053c02e995",
        config: "7204f5ead17759278419129290e51ebb414f09f7ac6cd0e567532592956bbbac",
        sample: "a6aaad8f95bedab7128b47ecf64c37090758c05f6c965bd3c58db40d8565d720",
    },
    Natural {
        id: "arthur",
        name: "Arthur",
        detail: "Northern English man",
        place: "en_GB/northern_english_male",
        model: "41199d55776c142c151e018cf77bea80ca5f01b7b834f81cd781df5b751bf2fb",
        config: "0159d481609238e47e31114496d004b86d7b49d1f95a81adfb6e5ff758d99013",
        sample: "778fab41f43037e86c9ec047777423a20073d3fe196b67efeb49d069d183b743",
    },
];

impl Natural {
    /// "natural:kristin", as saved in the settings.
    fn key(&self) -> String {
        format!("natural:{}", self.id)
    }

    fn file(&self) -> String {
        format!("{}.onnx", self.id)
    }

    /// The address of one of its files.
    fn url(&self, end: &str) -> String {
        let name = self.place.replace('/', "-");
        format!("{VOICES}/{}/medium/{name}-medium{end}", self.place)
    }

    fn is_here(&self, dir: &Path) -> bool {
        dir.join(self.file()).is_file()
            && dir.join(self.file() + ".json").is_file()
            && dir.join(NATURAL_ENGINE).is_file()
    }
}

fn natural(key: &str) -> Option<&'static Natural> {
    let id = key.strip_prefix("natural:")?;
    NATURAL.iter().find(|n| n.id == id)
}

fn dir(paths: &AppPaths) -> PathBuf {
    paths.root().join("voices")
}

/// The voice saved as `key`; the system's own if that one isn't there.
pub fn voice(key: &str, paths: &AppPaths) -> Voice {
    let dir = dir(paths);
    match natural(key) {
        Some(n) if n.is_here(&dir) => Voice::Natural(NaturalVoice {
            model: n.file(),
            dir,
        }),
        _ => Voice::System,
    }
}

struct Voices {
    weak: Weak<AppWindow>,
    paths: AppPaths,
    /// Being downloaded, how far (0..1).
    coming: HashMap<&'static str, f32>,
    speaker: Option<Speaker>,
    /// The voice whose sample is playing, and its number.
    playing: Option<(String, u64)>,
    samples: u64,
}

thread_local! {
    static STATE: RefCell<Option<Voices>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Voices) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

pub fn install(ui: &AppWindow, paths: &AppPaths) {
    // What a program that was closed halfway left behind.
    let _ = std::fs::remove_dir_all(dir(paths).join("spoken"));
    // Engines from Livre 0.3.4 came without it.
    if dir(paths).join(NATURAL_ENGINE).is_file()
        && let Err(err) = add_runtime(&dir(paths).join("piper"))
    {
        tracing::warn!(%err, "could not add the C++ runtime");
    }
    STATE.with(|s| {
        *s.borrow_mut() = Some(Voices {
            weak: ui.as_weak(),
            paths: paths.clone(),
            coming: HashMap::new(),
            speaker: None,
            playing: None,
            samples: 0,
        });
    });
    with(|v| v.show());
    let state = ui.global::<VoiceState>();
    state.on_choose(|key| {
        with(|v| v.choose(&key));
    });
    state.on_sample(|key| {
        with(|v| v.sample(&key));
    });
    state.on_delete(|key| {
        with(|v| v.delete(&key));
    });
}

/// Stop a sample: a book is about to be read.
pub fn hush() {
    with(Voices::hush);
}

fn on_ui(f: impl FnOnce(&mut Voices) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        with(f);
    });
}

impl Voices {
    fn chosen(&self) -> String {
        Settings::load(&self.paths.settings_file())
            .reader
            .speech_voice
    }

    fn show(&self) {
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let dir = dir(&self.paths);
        let mut chosen = self.chosen();
        if natural(&chosen).is_none_or(|n| !n.is_here(&dir)) {
            chosen.clear(); // the system's, or its files are gone
        }
        let engine_here = dir.join(NATURAL_ENGINE).is_file();
        let is_playing = |key: &str| self.playing.as_ref().is_some_and(|p| p.0 == key);
        let mut naturals: Vec<VoiceRow> = NATURAL
            .iter()
            .filter(|_| ENGINE.is_some())
            .map(|n| {
                let (key, here) = (n.key(), n.is_here(&dir));
                VoiceRow {
                    name: n.name.into(),
                    detail: n.detail.into(),
                    ready: here,
                    // The first one brings the engine along.
                    size: if engine_here { "60 MB" } else { "90 MB" }.into(),
                    progress: self.coming.get(n.id).copied().unwrap_or(-1.0),
                    selected: chosen == key,
                    playing: is_playing(&key),
                    own: here,
                    id: key.into(),
                }
            })
            .collect();
        let system = VoiceRow {
            id: "".into(),
            name: "System voice".into(),
            detail: "The one your computer uses, in its language".into(),
            ready: true,
            size: "".into(),
            progress: -1.0,
            selected: chosen.is_empty(),
            playing: is_playing(""),
            own: false,
        };
        let current = naturals
            .iter()
            .chain([&system])
            .find(|v| v.selected)
            .map_or_else(|| "System voice".into(), |v| v.name.clone());
        let state = ui.global::<VoiceState>();
        naturals.push(system);
        state.set_voices(ModelRc::new(VecModel::from(naturals)));
        state.set_current(current);
    }

    fn error(&self, text: &str) {
        if let Some(ui) = self.weak.upgrade() {
            ui.global::<VoiceState>().set_error(text.into());
        }
    }

    fn hush(&mut self) {
        if self.playing.take().is_some() {
            if let Some(s) = &self.speaker {
                s.stop();
            }
            self.show();
        }
    }

    /// Runs with the voices borrowed: the reader must not call back into
    /// this module from `set_voice`.
    fn choose(&mut self, key: &str) {
        self.error("");
        if let Some(n) = natural(key).filter(|n| !n.is_here(&dir(&self.paths))) {
            self.download(n);
            return;
        }
        self.hush();
        crate::reader::set_voice(key);
        self.show();
    }

    fn download(&mut self, n: &'static Natural) {
        if self.coming.insert(n.id, 0.0).is_some() {
            return; // on its way
        }
        self.show();
        let dir = dir(&self.paths);
        let spawned = std::thread::Builder::new()
            .name("voice-download".into())
            .spawn(move || {
                let got = get_voice(n, &dir, &|part| {
                    on_ui(move |v| {
                        if let Some(p) = v.coming.get_mut(n.id) {
                            *p = part;
                            v.show();
                        }
                    });
                });
                on_ui(move |v| {
                    v.coming.remove(n.id);
                    match got {
                        Ok(()) => {
                            tracing::info!(voice = n.id, "voice downloaded");
                            v.choose(&n.key());
                        }
                        Err(err) => {
                            tracing::warn!(%err, voice = n.id, "voice download failed");
                            v.error(&err);
                            v.show();
                        }
                    }
                });
            });
        if let Err(err) = spawned {
            tracing::error!(%err, "could not start the download");
            self.coming.remove(n.id);
            self.show();
        }
    }

    fn delete(&mut self, key: &str) {
        let Some(n) = natural(key) else { return };
        if self.chosen() == key {
            return;
        }
        let dir = dir(&self.paths);
        for file in [n.file(), n.file() + ".json"] {
            if let Err(err) = std::fs::remove_file(dir.join(&file)) {
                tracing::warn!(%err, file, "could not delete the voice");
            }
        }
        self.show();
    }

    /// Play a sample, or stop the one that is playing.
    fn sample(&mut self, key: &str) {
        self.error("");
        if self.playing.take().is_some_and(|p| p.0 == key) {
            if let Some(s) = &self.speaker {
                s.stop();
            }
            self.show();
            return;
        }
        crate::reader::pause_speech();
        self.samples += 1;
        let number = self.samples;
        self.playing = Some((key.to_string(), number));
        self.show();
        let Some(n) = natural(key) else {
            let voice = voice(key, &self.paths);
            self.speaker()
                .speak(number, SAMPLE.to_string(), 1.0, &voice);
            return;
        };
        // The voice's own recording, so it can be heard before downloading.
        let file = dir(&self.paths)
            .join("samples")
            .join(format!("{}.mp3", n.id));
        if file.is_file() {
            self.speaker().play(number, file);
            return;
        }
        let _ = std::thread::Builder::new()
            .name("voice-sample".into())
            .spawn(move || {
                let url = format!("{VOICES}/{}/medium/samples/speaker_0.mp3", n.place);
                let got = fetch(&url, &file, n.sample, &mut |_| {});
                on_ui(move |v| {
                    if v.playing.as_ref().is_none_or(|p| p.1 != number) {
                        return; // no longer wanted
                    }
                    match got {
                        Ok(()) => v.speaker().play(number, file),
                        Err(err) => v.sample_over(number, Some(&err)),
                    }
                });
            });
    }

    fn sample_over(&mut self, number: u64, error: Option<&str>) {
        if self.playing.as_ref().is_some_and(|p| p.1 == number) {
            self.playing = None;
            if let Some(err) = error {
                self.error(err);
            }
            self.show();
        }
    }

    fn speaker(&mut self) -> &Speaker {
        self.speaker.get_or_insert_with(|| {
            Speaker::new(|number, event| match event {
                Event::Word(_) => {}
                Event::Finished => on_ui(move |v| v.sample_over(number, None)),
                Event::Failed(err) => on_ui(move |v| v.sample_over(number, Some(&err))),
            })
        })
    }
}

/// Download `n`, and the engine if it isn't there. `progress`: 0..1 of it all.
fn get_voice(n: &Natural, dir: &Path, progress: &dyn Fn(f32)) -> Result<(), String> {
    let (engine_url, engine_sum) = ENGINE.ok_or("There are no voices for this computer.")?;
    let engine = !dir.join(NATURAL_ENGINE).is_file();
    let total = MODEL_BYTES + if engine { ENGINE_BYTES } else { 0 };
    let (mut done, mut shown) = (0u64, 0.0f32);
    let mut more = |bytes: u64| {
        done += bytes;
        let part = (done as f32 / total as f32).min(0.99);
        if part - shown >= 0.01 {
            shown = part;
            progress(part);
        }
    };
    if engine {
        let archive = dir.join("engine.download");
        fetch(engine_url, &archive, engine_sum, &mut more)?;
        let unpacked = unpack_engine(&archive, dir);
        let _ = std::fs::remove_file(&archive);
        unpacked.map_err(|err| format!("The voice couldn't be unpacked: {err}"))?;
    }
    fetch(
        &n.url(".onnx.json"),
        &dir.join(n.file() + ".json"),
        n.config,
        &mut more,
    )?;
    fetch(&n.url(".onnx"), &dir.join(n.file()), n.model, &mut more)
}

/// Put Microsoft's C++ runtime beside the engine, which can't start without
/// it: not every Windows has it.
#[cfg(livre_vcruntime)]
fn add_runtime(engine: &Path) -> std::io::Result<()> {
    macro_rules! dll {
        ($name:literal) => {
            (
                concat!($name, ".dll"),
                include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".z")).as_slice(),
            )
        };
    }
    for (name, packed) in [
        dll!("msvcp140"),
        dll!("vcruntime140"),
        dll!("vcruntime140_1"),
    ] {
        let to = engine.join(name);
        if to.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        flate2::read::ZlibDecoder::new(packed).read_to_end(&mut bytes)?;
        // Aside and renamed, so there is never half a file.
        let part = engine.join(format!("{name}.part"));
        std::fs::write(&part, &bytes)?;
        std::fs::rename(&part, &to)?;
    }
    Ok(())
}

#[cfg(not(livre_vcruntime))]
#[expect(clippy::unnecessary_wraps, reason = "the same as the one above")]
fn add_runtime(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Unpack beside its place and move it there whole.
fn unpack_engine(archive: &Path, dir: &Path) -> std::io::Result<()> {
    let part = dir.join("engine.part");
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(&part)?;
    let file = std::fs::File::open(archive)?;
    #[cfg(windows)]
    zip::ZipArchive::new(file)
        .and_then(|mut z| z.extract(&part))
        .map_err(std::io::Error::other)?;
    #[cfg(not(windows))]
    tar::Archive::new(flate2::read::GzDecoder::new(file)).unpack(&part)?;
    add_runtime(&part.join("piper"))?;
    let _ = std::fs::remove_dir_all(dir.join("piper"));
    std::fs::rename(part.join("piper"), dir.join("piper"))?;
    std::fs::remove_dir_all(&part)
}

/// Download `url` to `to`, which only appears once it matches `sha256`.
fn fetch(url: &str, to: &Path, sha256: &str, more: &mut dyn FnMut(u64)) -> Result<(), String> {
    let on_disk = |err: std::io::Error| {
        if err.kind() == std::io::ErrorKind::StorageFull {
            "There isn't enough disk space for this voice.".to_string()
        } else {
            format!("The voice couldn't be saved: {err}")
        }
    };
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(on_disk)?;
    }
    let mut name = to.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    let part = to.with_file_name(name);
    let result = (|| {
        let response = ureq::AgentBuilder::new()
            .https_only(true)
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .user_agent("Livre")
            .build()
            .get(url)
            .call()
            .map_err(|err| {
                tracing::warn!(%err, "voice request failed");
                "The voice couldn't be downloaded. Are you online?".to_string()
            })?;
        let mut from = response.into_reader();
        let mut file = std::fs::File::create(&part).map_err(on_disk)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = from
                .read(&mut buf)
                .map_err(|_| "The download stopped. Try again.".to_string())?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(on_disk)?;
            more(n as u64);
        }
        file.sync_all().map_err(on_disk)?;
        drop(file);
        let sum: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if sum != sha256 {
            return Err("The download arrived damaged, so it wasn't used. Try again.".into());
        }
        std::fs::rename(&part, to).map_err(on_disk)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_is_sound() {
        let sum = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        for n in &NATURAL {
            assert!(sum(n.model) && sum(n.config) && sum(n.sample), "{}", n.id);
            assert_eq!(natural(&n.key()).unwrap().id, n.id);
        }
        assert!(
            NATURAL[0]
                .url(".onnx")
                .ends_with("/en/en_US/kristin/medium/en_US-kristin-medium.onnx")
        );
    }

    #[test]
    fn a_missing_voice_gives_way_to_the_system() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(tmp.path()).unwrap();
        assert_eq!(voice("natural:kristin", &paths), Voice::System);
        assert_eq!(voice("", &paths), Voice::System);
        let dir = dir(&paths);
        std::fs::create_dir_all(dir.join("piper")).unwrap();
        for file in ["kristin.onnx", "kristin.onnx.json", NATURAL_ENGINE] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        assert!(
            matches!(voice("natural:kristin", &paths), Voice::Natural(v) if v.model == "kristin.onnx")
        );
    }
}
