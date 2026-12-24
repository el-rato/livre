//! Opening EPUBs and PDFs with Livre from the file manager.
//!
//! Linux: `livre.desktop` (from `install.sh`) lists the types; `xdg-mime` makes
//! Livre the default. Windows: Livre registers itself for the current user;
//! only the user can pick the default there, so Windows' own page is opened.

/// A kind of book file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Epub,
    Pdf,
}

/// Whether Livre opens `kind` now. `None` when this system can't say.
pub fn is_default(kind: Kind) -> Option<bool> {
    system::is_default(kind)
}

/// Make Livre open `kind`, or bring up the place to choose it. The message
/// is for the reader.
pub fn make_default(kind: Kind) -> Result<String, String> {
    system::make_default(kind)
}

#[cfg(target_os = "linux")]
mod system {
    use super::Kind;
    use std::process::Command;

    const DESKTOP_FILE: &str = "livre.desktop";

    fn mime(kind: Kind) -> &'static str {
        match kind {
            Kind::Epub => "application/epub+zip",
            Kind::Pdf => "application/pdf",
        }
    }

    pub fn is_default(kind: Kind) -> Option<bool> {
        let out = Command::new("xdg-mime")
            .args(["query", "default", mime(kind)])
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim() == DESKTOP_FILE)
    }

    /// Whether the app launcher entry is installed: without it the desktop
    /// can't start Livre.
    fn installed() -> bool {
        let home = std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".local/share"))
            });
        let system = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        home.into_iter()
            .chain(system.split(':').map(std::path::PathBuf::from))
            .any(|d| d.join("applications").join(DESKTOP_FILE).exists())
    }

    pub fn make_default(kind: Kind) -> Result<String, String> {
        if !installed() {
            return Err("Install Livre first: run install.sh from the download.".into());
        }
        let done = Command::new("xdg-mime")
            .args(["default", DESKTOP_FILE, mime(kind)])
            .status()
            .map_err(|err| format!("Couldn't run xdg-mime: {err}"))?;
        if done.success() && is_default(kind) == Some(true) {
            Ok(match kind {
                Kind::Epub => "EPUB books now open with Livre.".into(),
                Kind::Pdf => "PDFs now open with Livre.".into(),
            })
        } else {
            Err("Your desktop didn't accept the change.".into())
        }
    }
}

#[cfg(windows)]
mod system {
    use super::Kind;
    use windows_registry::{CURRENT_USER, Result};

    fn names(kind: Kind) -> (&'static str, &'static str, &'static str) {
        match kind {
            Kind::Epub => (".epub", "Livre.epub", "EPUB book"),
            Kind::Pdf => (".pdf", "Livre.pdf", "PDF document"),
        }
    }

    pub fn is_default(kind: Kind) -> Option<bool> {
        let (ext, id, _) = names(kind);
        let choice = CURRENT_USER
            .open(format!(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoice"
            ))
            .and_then(|k| k.get_string("ProgId"));
        Some(choice.is_ok_and(|c| c == id))
    }

    /// Tell Windows that Livre opens both types (this user only).
    fn register(exe: &str) -> Result<()> {
        let capabilities = CURRENT_USER.create(r"Software\Livre\Capabilities")?;
        capabilities.set_string("ApplicationName", "Livre")?;
        capabilities.set_string("ApplicationDescription", "Read EPUB books and PDFs")?;
        let types = capabilities.create("FileAssociations")?;
        for kind in [Kind::Epub, Kind::Pdf] {
            let (ext, id, name) = names(kind);
            let class = CURRENT_USER.create(format!(r"Software\Classes\{id}"))?;
            class.set_string("", name)?;
            class
                .create("DefaultIcon")?
                .set_string("", format!("\"{exe}\",0"))?;
            class
                .create(r"shell\open\command")?
                .set_string("", format!("\"{exe}\" \"%1\""))?;
            // Listed under "Open with", next to what's there.
            CURRENT_USER
                .create(format!(r"Software\Classes\{ext}\OpenWithProgids"))?
                .set_string(id, "")?;
            types.set_string(ext, id)?;
        }
        CURRENT_USER
            .create(r"Software\RegisteredApplications")?
            .set_string("Livre", r"Software\Livre\Capabilities")
    }

    pub fn make_default(_kind: Kind) -> std::result::Result<String, String> {
        let exe = std::env::current_exe().map_err(|err| err.to_string())?;
        register(&exe.to_string_lossy()).map_err(|err| format!("Windows refused: {err}"))?;
        std::process::Command::new("explorer.exe")
            .arg("ms-settings:defaultapps?registeredAppUser=Livre")
            .spawn()
            .map_err(|err| format!("Couldn't open Windows Settings: {err}"))?;
        Ok("Choose Livre for this file type in Windows Settings.".into())
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod system {
    use super::Kind;

    pub fn is_default(_: Kind) -> Option<bool> {
        None
    }

    pub fn make_default(_: Kind) -> Result<String, String> {
        Err("Not available on this system.".into())
    }
}
