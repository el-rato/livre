//! Livre core: domain types, settings, app paths, the book library and its
//! database. Knows nothing about the UI.

pub mod annotations;
pub mod db;
pub mod library;
pub mod locator;
pub mod paths;
pub mod settings;
pub mod watch;

pub use annotations::{Annotation, AnnotationKind, HighlightColor, NewAnnotation};
pub use library::{
    Book, Format, ImportOutcome, Library, LibraryError, Query, Sort, Source, scan_folder,
};
pub use locator::Locator;
pub use paths::AppPaths;
pub use settings::{PageTurn, ReaderPrefs, ReaderTheme, Settings, ThemeMode};
pub use watch::FolderWatcher;
