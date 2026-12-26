//! Livre core: domain types, settings, app paths, the book library and its
//! database. Knows nothing about the UI.

pub mod ai;
pub mod annotations;
pub mod catalogue;
pub mod db;
pub mod library;
pub mod locator;
pub mod paths;
pub mod settings;
pub mod stats;
pub mod textbooks;
pub mod watch;

pub use ai::{AiUsage, CachedAnswer};
pub use annotations::{Annotation, AnnotationKind, HighlightColor, NewAnnotation};
pub use catalogue::{Catalogue, FreeBook, Subject};
pub use library::{
    Book, Format, ImportOutcome, KEEP_REMOVED_DAYS, Library, LibraryError, Query, Shelf, Sort,
    Source, scan_folder,
};
pub use locator::Locator;
pub use paths::AppPaths;
pub use settings::{
    AiPrefs, AiVendor, CoverPrefs, PageTurn, QuotePrefs, ReaderPrefs, ReaderTheme, Settings,
    StatsPrefs, ThemeMode,
};
pub use stats::{Session, Streak, Totals};
pub use textbooks::{FIRST_TEXTBOOK, Textbook};
pub use watch::FolderWatcher;
