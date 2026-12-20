//! EPUB container parsing: metadata and cover (library), plus the reading order,
//! table of contents and resources of an opened book (reader).

mod book;
mod metadata;
pub mod write;

pub use book::{EpubBook, ReadSeek, SpineItem, TocEntry};
pub use metadata::{Cover, EpubError, EpubMeta, read_metadata, read_metadata_from, resolve_path};
