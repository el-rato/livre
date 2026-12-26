//! AI features (spec §9): the provider trait, the Claude and Gemini clients,
//! prompts, cache keys and the API keys in the OS keychain.
//!
//! Everything here is blocking: the app calls it from its own "ai" thread.
//! The crate knows nothing about the UI or the database; the app caches
//! answers under [`Prompt::cache_key`].

mod claude;
mod gemini;
pub mod key;
mod prompt;

pub use claude::Claude;
pub use gemini::Gemini;
pub use prompt::{Feature, Gloss, Level, Prompt, PromptInput, glosses, marked};

/// Who answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    Claude,
    Gemini,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "Claude",
            Provider::Gemini => "Gemini",
        }
    }

    /// A fast model for word meanings and explanations, a stronger one for
    /// recaps.
    pub fn model(self, feature: Feature) -> &'static str {
        match (self, feature) {
            (Provider::Claude, Feature::Recap) => "claude-sonnet-5-5",
            (Provider::Claude, _) => "claude-haiku-5-5",
            (Provider::Gemini, _) => gemini::models(feature)[0],
        }
    }

    pub fn client(self, api_key: &str) -> Result<Box<dyn AiProvider>, AiError> {
        Ok(match self {
            Provider::Claude => Box::new(Claude::new(api_key)?),
            Provider::Gemini => Box::new(Gemini::new(api_key)?),
        })
    }
}

/// Both clients build rustls without a default provider (see Cargo.toml).
fn init_tls() {
    static TLS: std::sync::Once = std::sync::Once::new();
    TLS.call_once(|| {
        // ring has no post-quantum key exchange, hence the deprecation;
        // aws-lc would need cmake and NASM for the Windows build.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// At most this many words of book text go with a selection (spec §9.1).
pub const CONTEXT_WORDS: usize = 500;
/// A recap sends at most this many characters of the text read so far
/// (about 50k tokens: a few cents with the recap model).
pub const RECAP_CHARS: usize = 200_000;

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("The API key was rejected. Check it in Settings.")]
    BadKey,
    #[error("The AI is busy right now, or its free limit is used up. Try again in a moment.")]
    RateLimited,
    #[error("Today's questions to the AI are used up. They start again at midnight Pacific time.")]
    DayUsedUp,
    #[error("The account has no API credit left.")]
    NoCredit,
    #[error("Couldn't reach the AI. Check your internet connection.")]
    Offline,
    #[error("The AI took too long to answer.")]
    Timeout,
    #[error("The AI declined to answer this one.")]
    Refused,
    #[error("Stopped.")]
    Cancelled,
    #[error("The AI couldn't answer: {0}")]
    Other(String),
}

impl AiError {
    /// The message, naming who failed.
    pub fn describe(&self, provider: Provider) -> String {
        self.to_string()
            .replacen("The AI", provider.name(), 1)
            .replacen("the AI", provider.name(), 1)
    }
}

/// A finished answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Answer {
    pub text: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Something that answers prompts, streaming text as it's written.
pub trait AiProvider: Send {
    /// Answer `prompt`. `on_text` gets each piece of text as it arrives and
    /// returns `false` to stop (the answer is then [`AiError::Cancelled`]).
    fn ask(
        &self,
        prompt: &Prompt,
        on_text: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, AiError>;
}

/// The last `words` words of `text` (whole words, no leading fragment).
pub fn last_words(text: &str, words: usize) -> &str {
    if words == 0 {
        return "";
    }
    let mut count = 0;
    let mut in_word = false;
    for (i, c) in text.char_indices().rev() {
        if c.is_whitespace() {
            if in_word {
                count += 1;
                if count == words {
                    return text[i..].trim_start();
                }
            }
            in_word = false;
        } else {
            in_word = true;
        }
    }
    text
}

/// The first `words` words of `text`.
pub fn first_words(text: &str, words: usize) -> &str {
    if words == 0 {
        return "";
    }
    let mut count = 0;
    let mut in_word = false;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if in_word {
                count += 1;
                if count == words {
                    return text[..i].trim_end();
                }
            }
            in_word = false;
        } else {
            in_word = true;
        }
    }
    text
}

/// The last `chars` bytes of `text`, starting at a word boundary.
pub fn tail_chars(text: &str, chars: usize) -> &str {
    if text.len() <= chars {
        return text;
    }
    let mut start = text.len() - chars;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let rest = &text[start..];
    match rest.find(char::is_whitespace) {
        Some(i) => rest[i..].trim_start(),
        None => rest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_the_provider() {
        assert_eq!(
            AiError::Offline.describe(Provider::Gemini),
            "Couldn't reach Gemini. Check your internet connection."
        );
        assert_eq!(
            AiError::Refused.describe(Provider::Claude),
            "Claude declined to answer this one."
        );
    }

    #[test]
    fn word_windows() {
        let t = "one two  three four";
        assert_eq!(last_words(t, 2), "three four");
        assert_eq!(last_words(t, 9), t);
        assert_eq!(first_words(t, 2), "one two");
        assert_eq!(first_words(t, 9), t);
        assert_eq!(first_words(t, 0), "");
        assert_eq!(last_words(t, 0), "");
    }

    #[test]
    fn tail_starts_on_a_word() {
        assert_eq!(tail_chars("alpha beta gamma", 7), "gamma");
        assert_eq!(tail_chars("short", 70), "short");
        assert_eq!(tail_chars("ab ééé", 7), "ééé");
        // Never splits a character.
        assert_eq!(tail_chars("ééé ééé", 5), "éé");
    }
}
