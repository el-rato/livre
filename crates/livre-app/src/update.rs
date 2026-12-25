//! Updating Livre from inside Livre (Settings → Updates).
//!
//! The newest GitHub release is looked up at start (if the reader left that
//! on) or on request. Nothing is downloaded until they ask. The download must
//! match the SHA-256 published with the release; then it takes the place of the
//! running program, and the next start (or "Restart") is the new version.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as Atomic};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use livre_core::{AppPaths, Settings};
use sha2::{Digest, Sha256};
use slint::{ComponentHandle, Weak};

use crate::{AppWindow, SystemState, UpdateStep};

/// The release pages. Not api.github.com: that one answers only 60 times an
/// hour for everyone behind the same internet address.
const RELEASES: &str = "https://github.com/el-rato/livre/releases";
const PAGE: &str = "https://github.com/el-rato/livre/releases/latest";
/// No release comes near this; anything larger is not ours.
const MAX_SIZE: u64 = 400 * 1024 * 1024;

/// The file made for this computer (see release.yml): its whole name, or what
/// follows `Livre-v<version>` in it.
const PACKAGE: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("-linux-x64.tar.gz")
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some("Livre.exe")
} else {
    None
};

/// The program's own file. Read once at start: on Linux the system's answer
/// changes after the file has been replaced.
static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
static FOUND: Mutex<Option<Release>> = Mutex::new(None);
/// A check or a download is running.
static BUSY: AtomicBool = AtomicBool::new(false);
static RESTART: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Release {
    version: String,
    url: String,
    sha256: String,
}

/// Debug builds only: another server to update from, for testing.
fn test_server() -> Option<String> {
    if cfg!(debug_assertions) {
        std::env::var("LIVRE_UPDATE_FROM").ok()
    } else {
        None
    }
}

/// `1.2.3` or `v1.2.3`. Anything else (a pre-release too) is `None`.
fn parse_version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut next = || parts.next()?.parse().ok();
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a.cmp(&b) == Ordering::Greater,
        _ => false,
    }
}

/// Find this computer's download in a release's `SHA256SUMS.txt`. Its first
/// line reads `# Livre 1.2.3`, the others `<sha256>  <file name>`.
fn read_release(sums: &str, package: &str, releases: &str) -> Result<Release, String> {
    let version = sums
        .lines()
        .find_map(|line| line.strip_prefix("# Livre "))
        .map(str::trim)
        .filter(|v| parse_version(v).is_some())
        .ok_or("GitHub's answer made no sense. Try again later.")?;
    let versioned = format!("Livre-v{version}{package}");
    sums.lines()
        .find_map(|line| {
            let (sha256, name) = line.split_once(' ')?;
            let name = name.trim_start_matches([' ', '*']).trim_end();
            let hex = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
            (hex && (name == package || name == versioned)).then(|| Release {
                url: format!("{releases}/download/v{version}/{name}"),
                sha256: sha256.to_lowercase(),
                version: version.to_string(),
            })
        })
        .ok_or_else(|| "The newest Livre has no download for this computer yet.".to_string())
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .https_only(test_server().is_none())
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .user_agent("Livre")
        .build()
}

fn offline(err: ureq::Error) -> String {
    tracing::warn!(%err, "update request failed");
    match err {
        ureq::Error::Status(403 | 429, _) => "GitHub is busy. Try again in a few minutes.".into(),
        ureq::Error::Status(404, _) => "There is no release to download yet.".into(),
        ureq::Error::Status(code, _) => format!("GitHub answered with an error ({code})."),
        ureq::Error::Transport(_) => "Couldn't reach GitHub. Are you online?".into(),
    }
}

fn latest() -> Result<Release, String> {
    let package = PACKAGE.ok_or("There are no downloads for this kind of computer.")?;
    let server = test_server();
    let releases = server.as_deref().unwrap_or(RELEASES);
    let sums = agent()
        .get(&format!("{releases}/latest/download/SHA256SUMS.txt"))
        .call()
        .map_err(offline)?
        .into_string()
        .map_err(|_| "The connection broke off. Try again.".to_string())?;
    read_release(&sums, package, releases)
}

/// Copy `from` to `to`, failing unless it is exactly the promised file.
/// `size` is what the server says it will send.
fn save_checked(
    from: &mut dyn Read,
    to: &Path,
    release: &Release,
    size: u64,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let mut file = File::create(to).map_err(|err| cannot_write(to, &err))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let (mut done, mut shown) = (0u64, 0.0f32);
    loop {
        let n = from
            .read(&mut buf)
            .map_err(|_| "The download stopped. Try again.".to_string())?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > size {
            break;
        }
        hash.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|err| cannot_write(to, &err))?;
        let part = done as f32 / size as f32;
        if part - shown >= 0.01 {
            shown = part;
            progress(part);
        }
    }
    file.sync_all().map_err(|err| cannot_write(to, &err))?;
    let sum: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if sum != release.sha256 {
        return Err("The download arrived damaged, so it wasn't used. Try again.".into());
    }
    Ok(())
}

fn cannot_write(path: &Path, err: &std::io::Error) -> String {
    tracing::warn!(%err, ?path, "could not write the update");
    if err.kind() == std::io::ErrorKind::StorageFull {
        return "There isn't enough disk space for the update.".into();
    }
    let folder = path.parent().unwrap_or(path).display();
    format!("Livre can't change its own file in {folder}. Use the download page instead.")
}

/// Take the program out of the release archive (Linux).
fn unpack(archive: &Path, to: &Path) -> Result<(), String> {
    let damaged = |_| "The update couldn't be unpacked.".to_string();
    let file = File::open(archive).map_err(damaged)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for entry in tar.entries().map_err(damaged)? {
        let mut entry = entry.map_err(damaged)?;
        let path = entry.path().map_err(damaged)?;
        let ours = path.file_name().is_some_and(|n| n == "livre");
        if ours && entry.header().entry_type().is_file() {
            let mut out = File::create(to).map_err(|err| cannot_write(to, &err))?;
            std::io::copy(&mut entry, &mut out).map_err(|err| cannot_write(to, &err))?;
            return out.sync_all().map_err(|err| cannot_write(to, &err));
        }
    }
    Err("The update has no program in it.".into())
}

/// `<program><suffix>`, next to the program: a rename there can't be left half done.
fn beside(program: &Path, suffix: &str) -> PathBuf {
    let mut name = program.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    program.with_file_name(name)
}

/// Put `new` in the place of `program`, which may be running.
fn swap(new: &Path, program: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755))?;
    }
    if cfg!(windows) {
        // A running program can't be overwritten there, but it can be renamed.
        let old = beside(program, ".old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(program, &old)?;
        std::fs::rename(new, program).inspect_err(|_| {
            let _ = std::fs::rename(&old, program);
        })
    } else {
        std::fs::rename(new, program)
    }
}

fn download_and_swap(
    release: &Release,
    program: &Path,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let part = beside(program, ".part");
    let new = beside(program, ".new");
    let result = (|| {
        let response = agent().get(&release.url).call().map_err(offline)?;
        let size = response
            .header("Content-Length")
            .and_then(|n| n.parse().ok())
            .unwrap_or(MAX_SIZE)
            .clamp(1, MAX_SIZE);
        save_checked(&mut response.into_reader(), &part, release, size, progress)?;
        if release.url.ends_with(".tar.gz") {
            unpack(&part, &new)?;
        } else {
            std::fs::rename(&part, &new).map_err(|err| cannot_write(&new, &err))?;
        }
        swap(&new, program).map_err(|err| cannot_write(program, &err))
    })();
    let _ = std::fs::remove_file(&part);
    let _ = std::fs::remove_file(&new);
    result
}

/// Show a step, from any thread.
fn show(weak: &Weak<AppWindow>, step: UpdateStep, message: String) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        let state = ui.global::<SystemState>();
        state.set_update_step(step);
        state.set_update_message(message.into());
    });
}

/// Run `work` on its own thread unless a check or download is running.
fn start(work: impl FnOnce() + Send + 'static) {
    if BUSY.swap(true, Atomic::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("update".into())
        .spawn(move || {
            work();
            BUSY.store(false, Atomic::SeqCst);
        });
    if let Err(err) = spawned {
        BUSY.store(false, Atomic::SeqCst);
        tracing::error!(%err, "could not start the update thread");
    }
}

/// Look for a new version. `quiet`: at start, where only good news is shown,
/// and each version is announced once.
fn check(weak: Weak<AppWindow>, announced: PathBuf, quiet: bool) {
    start(move || {
        if !quiet {
            show(&weak, UpdateStep::Checking, String::new());
        }
        let release = match latest() {
            Ok(release) => release,
            Err(message) if !quiet => return show(&weak, UpdateStep::Failed, message),
            Err(_) => return,
        };
        if !is_newer(&release.version, env!("CARGO_PKG_VERSION")) {
            return show(&weak, UpdateStep::Current, String::new());
        }
        tracing::info!(version = release.version, "a new version is out");
        let version = release.version.clone();
        *FOUND.lock().unwrap_or_else(|e| e.into_inner()) = Some(release);
        let news = quiet
            && std::fs::read_to_string(&announced)
                .unwrap_or_default()
                .trim()
                != version;
        if news {
            let _ = std::fs::write(&announced, &version);
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let state = ui.global::<SystemState>();
            state.set_update_version(version.as_str().into());
            state.set_update_message("".into());
            state.set_update_step(UpdateStep::Available);
            if news {
                let text = format!("Livre {version} is out. You can update in Settings.");
                ui.invoke_show_toast(text.into());
            }
        });
    });
}

fn install_found(weak: Weak<AppWindow>) {
    let found = FOUND.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (Some(release), Some(program)) = (found, PROGRAM.get()) else {
        return;
    };
    if cfg!(debug_assertions) && test_server().is_none() {
        let message = "This is a development build: update it from its source code.";
        return show(&weak, UpdateStep::Failed, message.into());
    }
    start(move || {
        let progress = |part: f32| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.global::<SystemState>().set_update_progress(part);
            });
        };
        progress(0.0);
        show(&weak, UpdateStep::Downloading, String::new());
        match download_and_swap(&release, program, &progress) {
            Ok(()) => {
                tracing::info!(version = release.version, "update installed");
                show(&weak, UpdateStep::Ready, String::new());
            }
            Err(message) => show(&weak, UpdateStep::Failed, message),
        }
    });
}

/// Windows leaves the replaced program behind while it is still running.
fn remove_old_program(program: &Path) {
    let old = beside(program, ".old");
    if !cfg!(windows) || !old.exists() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("update-cleanup".into())
        .spawn(move || {
            for _ in 0..10 {
                if std::fs::remove_file(&old).is_ok() {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
}

/// Wire the controls. Call once, after the toast is installed.
pub fn install(ui: &AppWindow, paths: &AppPaths) {
    match std::env::current_exe() {
        Ok(program) => {
            remove_old_program(&program);
            let _ = PROGRAM.set(program);
        }
        Err(err) => tracing::warn!(%err, "can't tell where Livre is installed"),
    }
    let state = ui.global::<SystemState>();
    let automatic = Settings::load(&paths.settings_file()).updates.check;
    state.set_update_automatic(automatic);
    let announced = paths.root().join("update-announced");

    let (weak, file) = (ui.as_weak(), announced.clone());
    state.on_update_check(move || check(weak.clone(), file.clone(), false));
    let weak = ui.as_weak();
    state.on_update_install(move || install_found(weak.clone()));
    state.on_update_restart(|| {
        RESTART.store(true, Atomic::SeqCst);
        if let Err(err) = slint::quit_event_loop() {
            tracing::error!(%err, "could not close for the restart");
        }
    });
    state.on_update_page(|| {
        let open = if cfg!(windows) {
            "explorer.exe"
        } else {
            "xdg-open"
        };
        if let Err(err) = std::process::Command::new(open).arg(PAGE).spawn() {
            tracing::warn!(%err, "could not open the download page");
        }
    });
    let file = paths.settings_file();
    state.on_update_set_automatic(move |on| {
        let mut settings = Settings::load(&file);
        settings.updates.check = on;
        if let Err(err) = settings.save(&file) {
            tracing::error!(%err, "could not save settings");
        }
    });

    // Development builds don't ask on their own.
    if automatic && (!cfg!(debug_assertions) || test_server().is_some()) {
        check(ui.as_weak(), announced, true);
    }
}

/// Start the new version, if "Restart" closed this one. Call last in `main`.
pub fn restart_if_asked() {
    if !RESTART.load(Atomic::SeqCst) {
        return;
    }
    let Some(program) = PROGRAM.get() else { return };
    if let Err(err) = std::process::Command::new(program).spawn() {
        tracing::error!(%err, "could not start the new version");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn release(bytes: &[u8]) -> Release {
        Release {
            version: "1.2.3".into(),
            url: String::new(),
            sha256: sha(bytes),
        }
    }

    #[test]
    fn compares_versions_as_numbers() {
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(!is_newer("0.3.0", "0.3.0"));
        assert!(!is_newer("0.2.9", "0.3.0"));
        assert!(!is_newer("0.4.0-beta", "0.3.0"));
        assert!(!is_newer("nonsense", "0.3.0"));
    }

    #[test]
    fn finds_the_download_for_this_computer() {
        let (linux, windows) = (sha(b"linux"), sha(b"windows"));
        let sums = format!(
            "# Livre 1.2.3\r\n{linux}  Livre-v1.2.3-linux-x64.tar.gz\r\n{windows} *Livre.exe\n"
        );
        let read = |sums: &str, package| read_release(sums, package, RELEASES);
        let found = read(&sums, "-linux-x64.tar.gz").unwrap();
        assert_eq!(found.version, "1.2.3");
        assert_eq!(found.sha256, linux);
        assert_eq!(
            found.url,
            "https://github.com/el-rato/livre/releases/download/v1.2.3/Livre-v1.2.3-linux-x64.tar.gz"
        );
        let found = read(&sums, "Livre.exe").unwrap();
        assert_eq!(found.sha256, windows);
        assert!(found.url.ends_with("/download/v1.2.3/Livre.exe"));
        assert!(read(&sums, "-mac.dmg").is_err());
        assert!(read("<html>Not found</html>", "Livre.exe").is_err());
        assert!(read("# Livre 1.2.3\nabc  Livre.exe", "Livre.exe").is_err());
        assert!(read(&format!("{windows}  Livre.exe"), "Livre.exe").is_err());
        let elsewhere = format!("# Livre ../../x\n{windows}  Livre.exe");
        assert!(read(&elsewhere, "Livre.exe").is_err());
    }

    #[test]
    fn refuses_a_damaged_download() {
        let dir = tempfile::tempdir().unwrap();
        let to = dir.path().join("part");
        let good = release(b"hello");
        let save = |bytes: &[u8]| save_checked(&mut &bytes[..], &to, &good, 5, &|_| {});
        assert!(save(b"hello").is_ok());
        assert_eq!(std::fs::read(&to).unwrap(), b"hello");
        assert!(save(b"hellO").is_err());
        assert!(save(b"hell").is_err());
        assert!(save(b"hello!").is_err());
    }

    #[test]
    fn unpacks_and_replaces_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&archive).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        for (name, data) in [("L/livre.desktop", "entry"), ("L/livre", "new program")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();

        let program = dir.path().join("livre");
        std::fs::write(&program, "old program").unwrap();
        let new = beside(&program, ".new");
        unpack(&archive, &new).unwrap();
        swap(&new, &program).unwrap();
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "new program");
        assert!(!new.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&program).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }
}
