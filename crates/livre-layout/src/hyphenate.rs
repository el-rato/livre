//! Hyphenation: soft hyphens (U+00AD) are inserted where words may break, so
//! justified lines don't have to stretch their spaces. The line breaker may
//! break after a soft hyphen; the renderer draws a hyphen when it does.
//!
//! Patterns are Knuth–Liang (TeX) dictionaries, embedded in the binary.

use std::collections::HashMap;

use hyphenation::{Hyphenator, Language, Load, Standard};

pub const SOFT_HYPHEN: char = '\u{AD}';
/// Byte length of a soft hyphen in UTF-8.
pub const SOFT_HYPHEN_LEN: usize = 2;
/// Words shorter than this are never split.
const MIN_WORD_CHARS: usize = 6;
/// Letters kept on each side of a break: "No-body" reads poorly.
const MIN_PART_CHARS: usize = 3;

/// Loaded dictionaries, one per language, loaded on first use.
#[derive(Default)]
pub struct Hyphenators {
    dicts: HashMap<Language, Option<Standard>>,
}

impl Hyphenators {
    /// The dictionary for a BCP 47 language tag (`None` if there is none).
    pub fn get(&mut self, tag: &str) -> Option<&Standard> {
        let lang = language(tag)?;
        self.dicts
            .entry(lang)
            .or_insert_with(|| match Standard::from_embedded(lang) {
                Ok(dict) => Some(dict),
                Err(err) => {
                    tracing::warn!(%err, ?lang, "no hyphenation dictionary");
                    None
                }
            })
            .as_ref()
    }
}

/// Map a book's language tag to a dictionary language.
pub fn language(tag: &str) -> Option<Language> {
    let tag = tag.trim().to_ascii_lowercase().replace('_', "-");
    if let Some(lang) = Language::try_from_code(&tag) {
        return Some(lang);
    }
    match tag.split('-').next()? {
        "" => None,
        "en" => Some(Language::EnglishUS),
        "de" => Language::try_from_code("de-1996"),
        "el" => Language::try_from_code("el-monoton"),
        "mn" => Language::try_from_code("mn-cyrl"),
        "sr" => Language::try_from_code("sr-cyrl"),
        "zh" => None,
        primary => Language::try_from_code(primary),
    }
}

/// Sorted byte offsets in `text` where a soft hyphen may be inserted.
pub fn break_points(dict: &Standard, text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut word_start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        if c.is_alphabetic() {
            word_start.get_or_insert(i);
            continue;
        }
        let Some(start) = word_start.take() else {
            continue;
        };
        // A soft hyphen already in the source means the author chose breaks.
        if c == SOFT_HYPHEN || text[..start].ends_with(SOFT_HYPHEN) {
            continue;
        }
        let word = &text[start..i];
        let chars = word.chars().count();
        // Skip short words and acronyms.
        if chars < MIN_WORD_CHARS || word.chars().all(char::is_uppercase) {
            continue;
        }
        out.extend(
            dict.hyphenate(word)
                .breaks
                .into_iter()
                .filter(|&b| {
                    let before = word[..b].chars().count();
                    before >= MIN_PART_CHARS && chars - before >= MIN_PART_CHARS
                })
                .map(|b| start + b),
        );
    }
    out
}

/// `text` with soft hyphens inserted at `points` (sorted byte offsets).
pub fn insert(text: &str, points: &[usize]) -> String {
    let mut out = String::with_capacity(text.len() + points.len() * SOFT_HYPHEN_LEN);
    let mut last = 0;
    for &p in points {
        out.push_str(&text[last..p]);
        out.push(SOFT_HYPHEN);
        last = p;
    }
    out.push_str(&text[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_from_book_tags() {
        assert_eq!(language("en"), Some(Language::EnglishUS));
        assert_eq!(language("en-GB"), Some(Language::EnglishGB));
        assert_eq!(language("fr-FR"), Some(Language::French));
        assert_eq!(language("de"), Some(Language::German1996));
        assert_eq!(language(""), None);
    }

    #[test]
    fn breaks_long_words_only() {
        let mut h = Hyphenators::default();
        let dict = h.get("en").expect("english dictionary");
        let text = "The lighthouse keeper remembered everything, NASA too. Nobody knew.";
        let points = break_points(dict, text);
        let hyphenated = insert(text, &points);
        let shown = hyphenated.replace(SOFT_HYPHEN, "-");
        assert!(shown.contains("light-house"), "{shown}");
        assert!(
            shown.contains("remem-bered"),
            "no two-letter \"re-\": {shown}"
        );
        assert!(
            shown.contains(" Nobody "),
            "two-letter parts are avoided: {shown}"
        );
        assert!(
            shown.starts_with("The light"),
            "short words stay whole: {shown}"
        );
        assert!(shown.contains("NASA"), "acronyms stay whole: {shown}");
        assert_eq!(hyphenated.replace(SOFT_HYPHEN, ""), text);
    }
}
