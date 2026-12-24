//! Reading fonts that ship inside Livre (all SIL OFL, see `assets/fonts/*-OFL.txt`).
//!
//! They're registered in every [`crate::LayoutEngine`], so a book looks the same on
//! Windows and Linux whatever the system has installed. System fonts stay
//! available too (for "Original", i.e. the publisher's own choices).

use std::sync::{Arc, OnceLock};

use parley::FontContext;
use parley::fontique::Blob;

/// The default reading font, and the first fallback after the book's own fonts.
pub const DEFAULT_FAMILY: &str = "Literata";

/// Family names, in the order the Aa panel lists them.
pub const FAMILIES: [&str; 5] = [
    "Literata",
    "Source Serif 4",
    "EB Garamond",
    "Atkinson Hyperlegible",
    "Inter",
];

macro_rules! font {
    ($file:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/fonts/",
            $file
        )) as &[u8]
    };
}

static FILES: [&[u8]; 18] = [
    font!("Literata-Regular.ttf"),
    font!("Literata-Italic.ttf"),
    font!("Literata-SemiBold.ttf"),
    font!("Literata-Bold.ttf"),
    font!("Literata-BoldItalic.ttf"),
    font!("SourceSerif4-VF.ttf"),
    font!("SourceSerif4-Italic-VF.ttf"),
    font!("EBGaramond-VF.ttf"),
    font!("EBGaramond-Italic-VF.ttf"),
    font!("AtkinsonHyperlegible-Regular.ttf"),
    font!("AtkinsonHyperlegible-Italic.ttf"),
    font!("AtkinsonHyperlegible-Bold.ttf"),
    font!("AtkinsonHyperlegible-BoldItalic.ttf"),
    font!("Inter-Regular.ttf"),
    font!("Inter-Italic.ttf"),
    font!("Inter-SemiBold.ttf"),
    font!("Inter-Bold.ttf"),
    font!("Inter-BoldItalic.ttf"),
];

/// One blob per file, shared by all engines (cloning a blob is an `Arc` bump).
fn blobs() -> &'static [Blob<u8>] {
    static BLOBS: OnceLock<Vec<Blob<u8>>> = OnceLock::new();
    BLOBS.get_or_init(|| {
        FILES
            .iter()
            .map(|bytes| Blob::new(Arc::new(*bytes)))
            .collect()
    })
}

/// A font context with the bundled fonts, for laying out text outside a book.
pub fn context() -> FontContext {
    let mut fcx = FontContext::new();
    register(&mut fcx);
    fcx
}

/// Add the bundled fonts to `fcx`.
pub(crate) fn register(fcx: &mut FontContext) {
    for blob in blobs() {
        if fcx.collection.register_fonts(blob.clone(), None).is_empty() {
            tracing::warn!("a bundled font could not be read");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// System fonts are still found ("Original" relies on them): on Linux this
    /// means fontconfig was loaded at runtime (`fontconfig-dlopen`).
    #[test]
    fn system_fonts_are_found() {
        let mut fcx = FontContext::new();
        let system = fcx
            .collection
            .family_names()
            .filter(|name| !FAMILIES.contains(name))
            .count();
        assert!(system > 0, "no system font families found");
    }

    #[test]
    fn every_listed_family_is_bundled() {
        let mut fcx = FontContext::new();
        register(&mut fcx);
        for family in FAMILIES {
            assert!(
                fcx.collection.family_by_name(family).is_some(),
                "{family} is not registered"
            );
        }
    }
}
