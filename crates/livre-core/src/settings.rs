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
    /// White on black with strong edges.
    Contrast,
}

/// Page colours in the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReaderTheme {
    #[default]
    Original,
    Quiet,
    Paper,
    Calm,
    Focus,
    Night,
    Oled,
    /// White on black, for low vision.
    Contrast,
}

impl ReaderTheme {
    pub const ALL: [ReaderTheme; 8] = [
        ReaderTheme::Original,
        ReaderTheme::Quiet,
        ReaderTheme::Paper,
        ReaderTheme::Calm,
        ReaderTheme::Focus,
        ReaderTheme::Night,
        ReaderTheme::Oled,
        ReaderTheme::Contrast,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
}

/// How pages turn in the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageTurn {
    Slide,
    /// The sheet curls over; its back shows the text faintly mirrored.
    #[default]
    Curl,
}

/// Typography and page settings chosen in the reader's Aa panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderPrefs {
    pub theme: ReaderTheme,
    /// Font family name, or `None` for the publisher's fonts.
    pub font: Option<String>,
    /// Body text size in logical px.
    pub font_size: f32,
    /// Line height as a multiple of the font size.
    pub line_spacing: f32,
    /// Left/right page margin in logical px.
    pub margins: f32,
    pub justify: bool,
    pub page_turn: PageTurn,
    /// PDFs as printed pages instead of reflowed text.
    pub pdf_original: bool,
    /// Page view zoom, as a multiple of "fit".
    pub pdf_zoom: f32,
    /// Page view: Livre picks the size, so that the print can be read. `None`:
    /// never chosen (so not for those who had zoomed before this existed).
    pub pdf_auto: Option<bool>,
    /// Page view: two pages side by side when the window is wide.
    pub pdf_spread: bool,
    /// Page view: one continuous scrolling list instead of page turns.
    pub pdf_scroll: bool,
    /// Read-aloud speed (1 = normal).
    pub speech_rate: f32,
    /// Who reads aloud: `natural:<name>`, or empty for the system's voice.
    pub speech_voice: String,
}

impl ReaderPrefs {
    pub fn auto_zoom(&self) -> bool {
        self.pdf_auto.unwrap_or(self.pdf_zoom == 1.0)
    }
}

impl Default for ReaderPrefs {
    fn default() -> Self {
        Self {
            theme: ReaderTheme::Original,
            font: Some("Literata".into()),
            font_size: 19.0,
            line_spacing: 1.5,
            margins: 56.0,
            justify: true,
            page_turn: PageTurn::Curl,
            pdf_original: false,
            pdf_zoom: 1.0,
            pdf_auto: None,
            pdf_spread: true,
            pdf_scroll: false,
            speech_rate: 1.0,
            speech_voice: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeMode,
    pub reader: ReaderPrefs,
    pub ai: AiPrefs,
    pub stats: StatsPrefs,
    pub quote: QuotePrefs,
    pub updates: UpdatePrefs,
    pub covers: CoverPrefs,
}

/// Covers for books that come without one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoverPrefs {
    /// Ask Open Library for them.
    pub find: bool,
}

impl Default for CoverPrefs {
    fn default() -> Self {
        Self { find: true }
    }
}

/// Looking for new versions of Livre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatePrefs {
    /// Ask GitHub for a newer version at start.
    pub check: bool,
}

impl Default for UpdatePrefs {
    fn default() -> Self {
        Self { check: true }
    }
}

/// How quote images looked last time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotePrefs {
    /// 0 story · 1 portrait · 2 square.
    pub shape: usize,
    /// Name of the background; "Cover" for the book's cover.
    pub background: String,
    pub font: String,
    pub size: usize,
    pub italic: bool,
    pub centered: bool,
    pub mark: bool,
    /// Name the author and book.
    pub credit: bool,
    pub jpeg: bool,
}

impl Default for QuotePrefs {
    fn default() -> Self {
        Self {
            shape: 0,
            background: "Paper".into(),
            font: "Literata".into(),
            size: 4,
            italic: false,
            centered: true,
            mark: true,
            credit: true,
            jpeg: false,
        }
    }
}

/// Reading goal (spec §10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatsPrefs {
    /// Minutes to read each day.
    pub goal_minutes: u32,
}

impl Default for StatsPrefs {
    fn default() -> Self {
        Self { goal_minutes: 10 }
    }
}

/// Whose AI answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiVendor {
    #[default]
    Claude,
    Gemini,
}

/// AI features (spec §9). The API key itself is in the OS keychain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiPrefs {
    pub provider: AiVendor,
    /// Master switch: off sends nothing, ever.
    pub enabled: bool,
    /// Word meaning in context, under the dictionary entry.
    pub word: bool,
    /// Explain / simplify a passage.
    pub explain: bool,
    /// "Previously on…" when a book is reopened after a break.
    pub recap: bool,
    /// Days away before a book offers a recap on opening.
    pub recap_after_days: u32,
}

impl Default for AiPrefs {
    fn default() -> Self {
        Self {
            provider: AiVendor::Claude,
            enabled: false,
            word: true,
            explain: true,
            recap: true,
            recap_after_days: 3,
        }
    }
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
            reader: ReaderPrefs {
                font: None,
                font_size: 22.0,
                ..Default::default()
            },
            ai: AiPrefs {
                enabled: true,
                recap_after_days: 7,
                ..Default::default()
            },
            stats: StatsPrefs { goal_minutes: 25 },
            quote: QuotePrefs {
                shape: 2,
                ..QuotePrefs::default()
            },
            updates: UpdatePrefs { check: false },
            covers: CoverPrefs { find: false },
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
