//! Livre's book layout engine.
//!
//! Pipeline: XHTML → DOM ([`dom`]) → CSS subset cascade ([`css`], [`style`]) →
//! blocks of parley paragraphs, images and rules → pages ([`engine`]).
//! The output is a display list per page; drawing it is `livre-render`'s job.

pub mod css;
pub mod dom;
pub mod engine;
pub mod fonts;
pub mod hyphenate;
pub mod select;
pub mod style;

pub use engine::{
    BRUSH_LINK, BRUSH_TEXT, Block, BlockKind, Brush, Chapter, LayoutEngine, Page, PageItem,
    ReadingStyle, Resources, Viewport,
};
pub use select::Rect;

#[cfg(test)]
mod tests;
