//! Where Livre keeps its files.
//!
//! Default root: `%LOCALAPPDATA%\Livre` on Windows, `$XDG_DATA_HOME/livre`
//! (`~/.local/share/livre`) on Linux. Override with the `LIVRE_DATA_DIR`
//! environment variable (used by tests and development runs).

use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error("could not determine the local app data directory")]
    NoDataDir,
    #[error("could not create directory {path}: {source}")]
    Create {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Folder name under the platform's local data dir (Linux convention is lowercase).
const APP_DIR_NAME: &str = if cfg!(windows) { "Livre" } else { "livre" };

#[derive(Debug, Clone)]
pub struct AppPaths {
    root: PathBuf,
}

impl AppPaths {
    /// Resolve the data root and make sure the standard folders exist.
    pub fn resolve() -> Result<Self, PathsError> {
        let root = match std::env::var_os("LIVRE_DATA_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => dirs::data_local_dir()
                .ok_or(PathsError::NoDataDir)?
                .join(APP_DIR_NAME),
        };
        Self::at(root)
    }

    /// Use an explicit root folder.
    pub fn at(root: impl Into<PathBuf>) -> Result<Self, PathsError> {
        let paths = Self { root: root.into() };
        for dir in [
            paths.root(),
            &paths.logs(),
            &paths.library(),
            &paths.covers(),
        ] {
            std::fs::create_dir_all(dir).map_err(|source| PathsError::Create {
                path: dir.to_path_buf(),
                source,
            })?;
        }
        Ok(paths)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Imported books are copied here (M1).
    pub fn library(&self) -> PathBuf {
        self.root.join("Library")
    }

    /// Cover thumbnails, named by the book's content hash.
    pub fn covers(&self) -> PathBuf {
        self.root.join("covers")
    }

    pub fn settings_file(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    pub fn database_file(&self) -> PathBuf {
        self.root.join("livre.db")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_standard_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(tmp.path().join("Livre")).unwrap();
        assert!(paths.logs().is_dir());
        assert!(paths.library().is_dir());
        assert_eq!(paths.settings_file().parent(), Some(paths.root()));
    }
}
