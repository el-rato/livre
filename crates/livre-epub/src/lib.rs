//! EPUB container parsing.
//!
//! M1 provides metadata and cover extraction for the library. The spine, table of
//! contents, resources and CFI locators come in M2.

mod metadata;

pub use metadata::{Cover, EpubError, EpubMeta, read_metadata, read_metadata_from};
