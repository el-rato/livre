//! Watches folders for added, changed, moved and deleted books.
//!
//! Events are debounced (a big copy produces one batch, not hundreds of
//! events) and delivered on the watcher's own thread as a list of book paths.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{DebounceEventResult, Debouncer, new_debouncer};

use crate::library::Format;

pub struct FolderWatcher {
    debouncer: Debouncer<RecommendedWatcher>,
}

impl FolderWatcher {
    /// `on_change` receives the EPUB/PDF paths touched in each batch. A path
    /// that no longer exists means the book was moved away or deleted.
    pub fn new(
        on_change: impl Fn(Vec<PathBuf>) + Send + 'static,
    ) -> Result<Self, notify_debouncer_mini::notify::Error> {
        let debouncer = new_debouncer(
            Duration::from_millis(800),
            move |result: DebounceEventResult| match result {
                Ok(events) => {
                    let books: BTreeSet<PathBuf> = events
                        .into_iter()
                        .map(|e| e.path)
                        .filter(|p| is_relevant(p))
                        .collect();
                    if !books.is_empty() {
                        on_change(books.into_iter().collect());
                    }
                }
                Err(err) => tracing::warn!(%err, "folder watch error"),
            },
        )?;
        Ok(Self { debouncer })
    }

    pub fn watch(&mut self, dir: &Path) -> Result<(), notify_debouncer_mini::notify::Error> {
        self.debouncer
            .watcher()
            .watch(dir, RecursiveMode::Recursive)
    }

    pub fn unwatch(&mut self, dir: &Path) {
        if let Err(err) = self.debouncer.watcher().unwatch(dir) {
            tracing::debug!(%err, ?dir, "unwatch failed");
        }
    }
}

/// A book file, or something with no extension (a folder moved or deleted),
/// which may have held books.
fn is_relevant(path: &Path) -> bool {
    Format::from_path(path).is_some() || path.extension().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn relevance() {
        assert!(is_relevant(Path::new("a/b.EPUB")));
        assert!(is_relevant(Path::new("a/folder")));
        assert!(!is_relevant(Path::new("a/b.txt")));
    }

    #[test]
    fn reports_a_new_book() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut watcher = FolderWatcher::new(move |paths| {
            let _ = tx.send(paths);
        })
        .unwrap();
        watcher.watch(dir.path()).unwrap();

        let book = dir.path().join("new.epub");
        std::fs::write(&book, b"x").unwrap();
        std::fs::write(dir.path().join("ignored.txt"), b"x").unwrap();

        let paths = rx.recv_timeout(Duration::from_secs(10)).expect("no event");
        assert!(paths.iter().any(|p| p.ends_with("new.epub")), "{paths:?}");
        assert!(!paths.iter().any(|p| p.ends_with("ignored.txt")));
    }
}
