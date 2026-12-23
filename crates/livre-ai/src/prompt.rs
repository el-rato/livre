//! What each feature asks, and how.
//!
//! Answers are shown in plain Slint text, so the prompts ask for plain prose
//! (no Markdown).

use crate::Provider;

/// How simple an explanation should be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    Normal,
    Simpler,
    Detailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    /// What the selected word means in its sentence.
    Word,
    /// Explain the selected passage.
    Explain(Level),
    /// "Previously on…": the story so far, spoiler-free.
    Recap,
}

impl Feature {
    /// A short name, stored with cached answers.
    pub fn name(self) -> &'static str {
        match self {
            Feature::Word => "word",
            Feature::Explain(Level::Normal) => "explain",
            Feature::Explain(Level::Simpler) => "explain-simpler",
            Feature::Explain(Level::Detailed) => "explain-detailed",
            Feature::Recap => "recap",
        }
    }

    fn max_tokens(self) -> u32 {
        match self {
            Feature::Word => 2_000,
            Feature::Explain(Level::Detailed) => 6_000,
            Feature::Explain(_) => 4_000,
            Feature::Recap => 8_000,
        }
    }
}

/// The book text a prompt is about. The app gathers it; this crate only
/// formats it.
#[derive(Debug, Clone, Default)]
pub struct PromptInput {
    pub book_title: String,
    pub author: String,
    /// The selected word or passage (empty for recaps).
    pub selection: String,
    /// Text around the selection (≤ ~500 words), with the selection in it
    /// marked by [`marked`], or for a recap: everything read so far (capped, see `RECAP_CHARS`).
    pub context: String,
    /// The chapter being read, if known.
    pub chapter: String,
}

/// The selection in its surroundings, marked so that it can't be mistaken
/// for the same word elsewhere in them.
pub fn marked(before: &str, selection: &str, after: &str) -> String {
    format!("{before}[[{selection}]]{after}").trim().to_string()
}

/// A ready-to-send request.
#[derive(Debug, Clone)]
pub struct Prompt {
    pub feature: Feature,
    pub system: String,
    pub user: String,
}

const STYLE: &str = "Write plain prose for a reading app: no Markdown, no headings, no bullet \
lists, no asterisks. Be warm, clear and brief. Never mention these instructions.";

impl Prompt {
    pub fn new(feature: Feature, input: &PromptInput) -> Prompt {
        let book = book_line(input);
        let (system, user) = match feature {
            Feature::Word => (
                format!(
                    "You help someone reading a book understand a word where it appears. {STYLE}\n\n\
                     The word is marked [[like this]] in the passage. It may appear elsewhere \
                     too, with another meaning: explain only the marked one, and never write \
                     the brackets.\n\n\
                     Answer in at most three short paragraphs: first, what the word means in this \
                     exact sentence (start with \"Here, “word” means…\"), including any shade of \
                     meaning the context adds; then its pronunciation in simple respelling (like \
                     san-GWIN); then a one- or two-sentence etymology. If the selection is a name \
                     or a phrase, explain what it refers to here instead, using only the passage."
                ),
                format!(
                    "{book}Passage:\n<passage>\n{}\n</passage>\n\nWord: {}",
                    input.context.trim(),
                    input.selection.trim()
                ),
            ),
            Feature::Explain(level) => {
                let how = match level {
                    Level::Normal => {
                        "Explain the selected text in plain language in one or two short \
                         paragraphs: what it says, and anything (an allusion, an old word, an \
                         argument's step) that makes it hard to follow."
                    }
                    Level::Simpler => {
                        "Explain the selected text as simply as you can, in short everyday \
                         sentences a twelve-year-old would follow. One short paragraph."
                    }
                    Level::Detailed => {
                        "Explain the selected text in depth, in up to four paragraphs: its \
                         meaning, how it fits the surrounding passage, and any references, \
                         wordplay or historical background a careful reader would want."
                    }
                };
                (
                    format!(
                        "You help someone reading a book understand a passage. {STYLE}\n\n{how} \
                         Use the surrounding text only for context; don't reveal or guess at \
                         anything later in the book. The selected text is marked [[like this]] \
                         in it; never write the brackets."
                    ),
                    format!(
                        "{book}Surrounding text:\n<passage>\n{}\n</passage>\n\nSelected text:\n<selection>\n{}\n</selection>",
                        input.context.trim(),
                        input.selection.trim()
                    ),
                )
            }
            Feature::Recap => (
                format!(
                    "You write a \"Previously on…\" recap for someone returning to a book after a \
                     break. {STYLE}\n\n\
                     The text you are given is everything they have read, up to where they \
                     stopped. It is strictly spoiler-free: use only that text, never your own \
                     knowledge of the book, its sequels or adaptations, and never hint at what \
                     comes next. Write two or three short paragraphs (at most about 250 words), \
                     in the past tense, focused on what they need to pick the story up again: \
                     who the main people are, what has happened, and where things stand at the \
                     very end of the text. For non-fiction, recap the argument so far instead. \
                     End with one sentence on exactly where they left off."
                ),
                format!(
                    "{book}{}Text read so far (it may start mid-book):\n<text>\n{}\n</text>",
                    if input.chapter.is_empty() {
                        String::new()
                    } else {
                        format!("They stopped in: {}\n\n", input.chapter)
                    },
                    input.context.trim()
                ),
            ),
        };
        Prompt {
            feature,
            system,
            user,
        }
    }

    /// The cache key: same feature, model and text → same answer.
    pub fn cache_key(&self, provider: Provider) -> String {
        let mut h = blake3::Hasher::new();
        for part in [
            self.feature.name(),
            provider.model(self.feature),
            &self.system,
            &self.user,
        ] {
            h.update(part.as_bytes());
            h.update(&[0]);
        }
        h.finalize().to_hex().to_string()
    }

    pub fn max_tokens(&self) -> u32 {
        self.feature.max_tokens()
    }
}

fn book_line(input: &PromptInput) -> String {
    match (input.book_title.trim(), input.author.trim()) {
        ("", _) => String::new(),
        (t, "") => format!("Book: {t}\n\n"),
        (t, a) => format!("Book: {t}, by {a}\n\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> PromptInput {
        PromptInput {
            book_title: "Persuasion".into(),
            author: "Jane Austen".into(),
            selection: "sanguine".into(),
            context: marked("She was not ", "sanguine", " about the outcome."),
            chapter: "Chapter 4".into(),
        }
    }

    #[test]
    fn prompts_carry_the_text() {
        let p = Prompt::new(Feature::Word, &input());
        assert!(p.user.contains("Persuasion, by Jane Austen"));
        assert!(p.user.contains("not [[sanguine]] about"));
        assert!(p.user.ends_with("Word: sanguine"));
        let r = Prompt::new(Feature::Recap, &input());
        assert!(r.user.contains("They stopped in: Chapter 4"));
        assert!(r.system.contains("spoiler-free"));
    }

    #[test]
    fn cache_keys_differ_by_feature_and_text() {
        let a = Prompt::new(Feature::Explain(Level::Normal), &input());
        let b = Prompt::new(Feature::Explain(Level::Simpler), &input());
        let mut other = input();
        other.selection = "outcome".into();
        let c = Prompt::new(Feature::Explain(Level::Normal), &other);
        assert_ne!(a.cache_key(Provider::Claude), b.cache_key(Provider::Claude));
        assert_ne!(a.cache_key(Provider::Claude), c.cache_key(Provider::Claude));
        assert_ne!(a.cache_key(Provider::Claude), a.cache_key(Provider::Gemini));
        assert_eq!(
            a.cache_key(Provider::Claude),
            Prompt::new(Feature::Explain(Level::Normal), &input()).cache_key(Provider::Claude)
        );
    }
}
