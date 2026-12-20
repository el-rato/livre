//! User settings, stored as `settings.json` in the data root.
//!
//! M0 keeps settings in a small JSON file. When SQLite arrives (M1) this can
//! move into the `settings` table without changing the `Settings` type.

use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// App-wide colour theme. Reading themes (Paper, Calm, OLED...) come in M2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the system light/dark mode.
    #[default]
    Auto,
    Original,
    Paper,
    Night,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeMode,
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("could not write settings: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not serialize settings: {0}")]
    Json(#[from] serde_json::Error),
}

impl Settings {
    /// Load settings. A missing or corrupt file falls back to defaults
    /// (logged), so a bad file never stops the app from starting.
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|err| {
                tracing::warn!(?path, %err, "settings file is invalid, using defaults");
                Self::default()
            }),
            Err(err) if err.kind() == ErrorKind::NotFound => Self::default(),
            Err(err) => {
                tracing::warn!(?path, %err, "could not read settings, using defaults");
                Self::default()
            }
        }
    }

    /// Save atomically: write a temp file, then rename over the old one.
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let settings = Settings {
            theme: ThemeMode::Paper,
        };
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
    }

    #[test]
    fn missing_or_corrupt_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let s: Settings = serde_json::from_str(r#"{"theme":"night","future":1}"#).unwrap();
        assert_eq!(s.theme, ThemeMode::Night);
    }
}
