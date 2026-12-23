//! Looking a selection up *where it appears*: which phrase it belongs to
//! ("gave **up**" → give up), and which of a word's meanings fits best.
//!
//! The choice is a light, offline one: the words beside it hint at the part
//! of speech, and meanings whose definition or examples share words with the
//! passage score higher (the Lesk method). It is a best guess, so every other
//! meaning is still listed.

use std::collections::HashMap;

use crate::{Dictionary, Entry, Pos, Result, Sense, normalize};

/// Words looked at on each side of the selection.
const WINDOW: usize = 60;
/// Longest phrase tried, in words.
const PHRASE: usize = 5;
/// Most words listed for a passage.
pub const MAX_PARTS: usize = 40;

/// What the dictionary has for a selection.
#[derive(Debug, Clone, PartialEq)]
pub enum Definition {
    /// One word or set phrase; the best-fitting meaning comes first.
    Term {
        entries: Vec<Entry>,
        /// The sentence really pointed to the first meaning (otherwise it's
        /// only the most common one).
        fits: bool,
    },
    /// A longer passage: its words and phrases in reading order, each with
    /// the meaning that fits best.
    Passage { parts: Vec<Entry>, more: bool },
}

#[derive(Debug, Clone)]
struct Token {
    /// As written, without a possessive 's.
    text: String,
    /// Lowercase, as the dictionary spells it.
    norm: String,
    /// Punctuation separates it from the word before.
    split: bool,
}

const DETERMINERS: &[&str] = &[
    "a", "an", "the", "my", "your", "his", "her", "its", "our", "their", "this", "that", "these",
    "those", "every", "each", "some", "any", "no", "another", "whose",
];
const SUBJECTS: &[&str] = &["i", "you", "he", "she", "it", "we", "they", "who"];
const BEFORE_VERB: &[&str] = &[
    "to",
    "will",
    "would",
    "can",
    "could",
    "may",
    "might",
    "must",
    "shall",
    "should",
    "do",
    "does",
    "did",
    "don't",
    "doesn't",
    "didn't",
    "won't",
    "wouldn't",
    "can't",
    "cannot",
    "couldn't",
    "shouldn't",
    "let's",
    "i'll",
    "you'll",
    "he'll",
    "she'll",
    "we'll",
    "they'll",
    "i'd",
    "he'd",
    "she'd",
    "we'd",
    "they'd",
];
const PREPOSITIONS: &[&str] = &[
    "of", "in", "on", "at", "by", "for", "with", "from", "into", "onto", "upon", "under", "over",
    "through", "between", "among", "against", "without", "within", "across", "behind", "beside",
    "beyond", "near", "toward", "towards", "during", "until", "about", "like",
];
const BE: &[&str] = &[
    "is", "are", "was", "were", "am", "be", "been", "being", "seemed", "seem", "seems", "felt",
    "became", "looked", "it's", "he's", "she's", "i'm", "they're", "we're", "you're", "wasn't",
    "isn't", "weren't", "aren't",
];
const SKIPPED: &[&str] = &["not", "never", "always", "still", "just", "also", "only"];
const DEGREE: &[&str] = &[
    "very", "so", "too", "more", "most", "quite", "rather", "less",
];
const OTHER_FUNCTION: &[&str] = &[
    "again",
    "ever",
    "never",
    "always",
    "get",
    "got",
    "put",
    "make",
    "made",
    "something",
    "someone",
    "and",
    "or",
    "but",
    "nor",
    "if",
    "then",
    "than",
    "as",
    "because",
    "while",
    "when",
    "where",
    "which",
    "what",
    "whom",
    "how",
    "why",
    "me",
    "him",
    "us",
    "them",
    "myself",
    "himself",
    "herself",
    "itself",
    "themselves",
    "yourself",
    "mine",
    "yours",
    "hers",
    "ours",
    "theirs",
    "has",
    "have",
    "had",
    "having",
    "not",
    "there",
    "here",
    "just",
    "also",
    "only",
    "up",
    "down",
    "out",
    "off",
    "all",
    "both",
    "such",
    "own",
    "i've",
    "we've",
    "they've",
    "you've",
    "hadn't",
    "haven't",
    "hasn't",
    "that's",
    "there's",
    "one",
    "now",
    "s",
    "t",
];

fn is_function(w: &str) -> bool {
    [
        DETERMINERS,
        SUBJECTS,
        BEFORE_VERB,
        PREPOSITIONS,
        BE,
        DEGREE,
        OTHER_FUNCTION,
    ]
    .iter()
    .any(|list| list.contains(&w))
}

fn tokens(text: &str) -> Vec<Token> {
    let inner = |c: char| matches!(c, '\'' | '’' | '-' | '\u{2010}' | '\u{2011}');
    let mut out: Vec<Token> = Vec::new();
    let mut split = false;
    let mut word = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let joins =
            inner(c) && !word.is_empty() && chars.peek().is_some_and(|n| n.is_alphanumeric());
        if c.is_alphanumeric() || joins {
            word.push(c);
            continue;
        }
        push_token(&mut out, &mut word, &mut split);
        split |= !c.is_whitespace() || c == '\n';
    }
    push_token(&mut out, &mut word, &mut split);
    out
}

fn push_token(out: &mut Vec<Token>, word: &mut String, split: &mut bool) {
    if word.is_empty() {
        return;
    }
    let written = std::mem::take(word);
    let mut norm = normalize(&written);
    let mut text = written;
    // "the captain's" → captain, but keep contractions we know ("it's").
    if let Some(stem) = norm.strip_suffix("'s")
        && !is_function(&norm)
    {
        norm = stem.to_string();
        text = text.chars().take(norm.chars().count()).collect();
    }
    out.push(Token {
        text,
        norm,
        split: std::mem::take(split),
    });
}

/// A rough stem, so "deposits" and "deposited" meet. Only for comparing.
fn stem(word: &str) -> String {
    let mut w = word;
    for end in ["ing", "ied", "ies", "ed", "es", "ly", "s"] {
        if let Some(s) = w.strip_suffix(end)
            && s.chars().count() >= 3
            && !(end == "s" && s.ends_with('s'))
        {
            w = s;
            break;
        }
    }
    let w = w
        .strip_suffix(['e', 'y', 'i'])
        .filter(|s| s.len() >= 3)
        .unwrap_or(w);
    let b = w.as_bytes();
    let n = b.len();
    if n > 3 && b[n - 1] == b[n - 2] && b[n - 1].is_ascii_alphabetic() {
        return w[..n - 1].to_string();
    }
    w.to_string()
}

/// The passage around a selection, ready for scoring.
struct Passage<'a> {
    dict: &'a Dictionary,
    tokens: Vec<Token>,
    stems: Vec<String>,
    /// How telling each word is, by index: rare words say more.
    weights: HashMap<usize, f32>,
}

impl Passage<'_> {
    fn norm(&self, i: usize) -> &str {
        self.tokens.get(i).map_or("", |t| t.norm.as_str())
    }

    /// The word before `i`, unless punctuation comes between. Looks past
    /// "not" and the like: "was not sanguine" is "was sanguine" here.
    fn before(&self, mut i: usize) -> &str {
        while i > 0 && !self.tokens[i].split {
            i -= 1;
            if !SKIPPED.contains(&self.norm(i)) {
                return self.norm(i);
            }
        }
        ""
    }

    fn after(&self, i: usize) -> &str {
        match self.tokens.get(i + 1) {
            Some(t) if !t.split => &t.norm,
            _ => "",
        }
    }

    fn weight(&mut self, i: usize) -> Result<f32> {
        if let Some(w) = self.weights.get(&i) {
            return Ok(*w);
        }
        let n = self.dict.sense_count(&self.tokens[i].norm)?;
        let w = 1.0 / (1.0 + (n.max(1) as f32).ln());
        self.weights.insert(i, w);
        Ok(w)
    }

    /// How well each part of speech fits the word at `at..end`.
    fn pos_fit(&self, at: usize, end: usize, pos: Pos) -> Result<f32> {
        let prev = self.before(at);
        let next = self.after(end - 1);
        let has = |w: &str, p: Pos| -> Result<bool> {
            Ok(!w.is_empty() && !is_function(w) && self.dict.can_be(w, p)?)
        };
        let is = |list: &[&str], w: &str| list.contains(&w);
        let mut fit = 0.0;
        let noun_next = has(next, Pos::Noun)?;
        if is(DETERMINERS, prev) {
            fit += match pos {
                Pos::Noun if noun_next => 1.0,
                Pos::Noun => 2.0,
                Pos::Adjective if noun_next => 1.8,
                Pos::Adjective => 0.3,
                _ => -1.0,
            };
        } else if is(BEFORE_VERB, prev) {
            fit += if pos == Pos::Verb { 2.0 } else { 0.0 };
        } else if is(SUBJECTS, prev) {
            fit += match pos {
                Pos::Verb => 2.0,
                Pos::Adverb => 0.8,
                _ => -0.5,
            };
        } else if is(BE, prev) || is(DEGREE, prev) {
            fit += match pos {
                Pos::Adjective => 1.5,
                Pos::Adverb => 0.6,
                Pos::Verb if self.norm(end - 1).ends_with("ing") => 1.6,
                Pos::Verb if self.norm(end - 1).ends_with("ed") => 1.0,
                _ => 0.0,
            };
        } else if is(PREPOSITIONS, prev) {
            fit += match pos {
                Pos::Noun if noun_next => 0.8,
                Pos::Noun => 1.4,
                Pos::Adjective if noun_next => 1.0,
                Pos::Verb if self.norm(end - 1).ends_with("ing") => 0.8,
                _ => 0.0,
            };
        } else if has(prev, Pos::Adjective)? && at >= 2 {
            // "the old bank"
            let first = self.before(at - 1);
            if is(DETERMINERS, first) || is(PREPOSITIONS, first) || is(BE, first) {
                fit += if pos == Pos::Noun { 1.2 } else { 0.0 };
            }
        }
        if next == "of" {
            fit += if pos == Pos::Noun { 0.8 } else { 0.0 };
        } else if is(DETERMINERS, next) || is(&["him", "them", "me", "us", "it"], next) {
            fit += if pos == Pos::Verb { 1.0 } else { 0.0 };
        } else if is(BE, next) || is(&["has", "had", "have"], next) {
            fit += if pos == Pos::Noun { 0.6 } else { 0.0 };
        } else if noun_next && pos == Pos::Adjective {
            fit += 0.4;
        }
        Ok(fit)
    }

    /// How much a meaning's own words turn up around `at..end`.
    fn overlap(&mut self, at: usize, end: usize, sense: &Sense) -> Result<f32> {
        let mut own: Vec<String> = Vec::new();
        let texts = std::iter::once(&sense.definition)
            .chain(&sense.examples)
            .chain(&sense.synonyms);
        for text in texts {
            for t in tokens(text) {
                if !is_function(&t.norm) {
                    own.push(stem(&t.norm));
                }
            }
        }
        let target: Vec<String> = self.stems[at..end].to_vec();
        let mut seen: Vec<String> = Vec::new();
        let mut score = 0.0;
        for i in 0..self.tokens.len() {
            let s = &self.stems[i];
            if (at..end).contains(&i)
                || s.len() < 3
                || is_function(&self.tokens[i].norm)
                || target.contains(s)
                || seen.contains(s)
                || !own.contains(s)
            {
                continue;
            }
            seen.push(s.clone());
            let far = at.abs_diff(i).min(end.abs_diff(i));
            let near = if far <= 12 { 2.0 } else { 0.5 };
            score += self.weight(i)? * near;
        }
        Ok(score.min(3.0))
    }

    /// Put the meaning that fits `at..end` first. True when something in the
    /// passage speaks for that very meaning, not just how common it is.
    fn rank(&mut self, at: usize, end: usize, entries: &mut Vec<Entry>) -> Result<bool> {
        let word = self.tokens[at..end]
            .iter()
            .map(|t| t.norm.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let capital = self.tokens[at].text.starts_with(char::is_uppercase);
        let prev = self.before(at).to_string();
        // After "to" or "would" the plain form is meant; after "he" the past
        // ("he saw" is see, "to saw" is saw).
        let plain = BEFORE_VERB.contains(&prev.as_str());
        let mut scored: Vec<(f32, f32, usize, Vec<usize>)> = Vec::new();
        for (e, entry) in entries.iter().enumerate() {
            let mut fit = self.pos_fit(at, end, entry.pos)?;
            let other_form = entry.lemma != word && self.dict.is_irregular(&word, &entry.lemma)?;
            if entry.pos == Pos::Verb && other_form {
                fit += if plain { -1.0 } else { 0.7 };
            }
            let mut senses: Vec<(f32, f32, usize)> = Vec::new();
            for (rank, sense) in entry.senses.iter().enumerate() {
                let shared = self.overlap(at, end, sense)?;
                let common = -0.22 * (rank as f32).min(6.0);
                // "may" isn't the month, "Polish" may well be the people.
                let name = if sense.proper && !capital { -4.0 } else { 0.0 };
                senses.push((fit + shared + common + name, shared, rank));
            }
            senses.sort_by(|a, b| b.0.total_cmp(&a.0));
            let Some(&(best, reason, _)) = senses.first() else {
                continue;
            };
            // Only the best is moved up: the rest stay in order of use.
            let first = senses[0].2;
            let order = std::iter::once(first)
                .chain((0..entry.senses.len()).filter(|&i| i != first))
                .collect();
            scored.push((best, reason, e, order));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        // Words shared with the passage point at one meaning; the part of
        // speech alone only does when it leaves (almost) no choice.
        let fits = match scored.as_slice() {
            [] => false,
            [best, others @ ..] => {
                let clear = others.first().is_some_and(|o| best.0 - o.0 >= 1.0);
                best.1 >= 0.7 || (clear && best.3.len() <= 2)
            }
        };
        *entries = scored
            .into_iter()
            .map(|(_, _, e, order)| {
                let entry = &entries[e];
                Entry {
                    lemma: entry.lemma.clone(),
                    pos: entry.pos,
                    senses: order.into_iter().map(|i| entry.senses[i].clone()).collect(),
                }
            })
            .collect();
        Ok(fits)
    }

    /// The dictionary's entries for the words `at..end` as one term.
    fn term(&self, at: usize, end: usize) -> Result<Vec<Entry>> {
        let words: Vec<&str> = self.tokens[at..end]
            .iter()
            .map(|t| t.norm.as_str())
            .collect();
        let mut entries = self.dict.lookup(&words.join(" "))?;
        if entries.is_empty() && words.len() > 1 {
            // "gave up" → give up
            for lemma in self.dict.verb_forms(words[0])? {
                let phrase = format!("{lemma} {}", words[1..].join(" "));
                entries = self.dict.lookup(&phrase)?;
                if !entries.is_empty() {
                    break;
                }
            }
        }
        if entries.is_empty() && words.len() == 1 && words[0].contains('-') {
            for with in [" ", ""] {
                entries = self.dict.lookup(&words[0].replace('-', with))?;
                if !entries.is_empty() {
                    break;
                }
            }
        }
        if words.len() > 1 {
            // "a white house" isn't the White House.
            let capital = self.tokens[at].text.starts_with(char::is_uppercase);
            for e in &mut entries {
                e.senses.retain(|s| capital || !s.proper);
            }
            entries.retain(|e| !e.senses.is_empty());
        }
        Ok(entries)
    }

    /// Whether punctuation falls inside `at..end`.
    fn broken(&self, at: usize, end: usize) -> bool {
        self.tokens[at + 1..end].iter().any(|t| t.split)
    }

    /// The longest set phrase around the single word `i`.
    fn phrase_around(&self, i: usize) -> Result<Option<(usize, usize, Vec<Entry>)>> {
        for len in (2..=PHRASE).rev() {
            for at in (i + 1).saturating_sub(len)..=i {
                let end = at + len;
                if end > self.tokens.len() || self.broken(at, end) {
                    continue;
                }
                let entries = self.term(at, end)?;
                if !entries.is_empty() {
                    return Ok(Some((at, end, entries)));
                }
            }
        }
        Ok(None)
    }
}

impl Dictionary {
    /// What `selection` means between `before` and `after`, the text around
    /// it in the book (either may be empty).
    pub fn define(&self, selection: &str, before: &str, after: &str) -> Result<Definition> {
        let mut all = tokens(before);
        all.drain(..all.len().saturating_sub(WINDOW));
        let mut start = all.len();
        // Punctuation right before the selection still separates.
        let ends_split = |s: &str| {
            s.trim_end_matches(' ')
                .ends_with(|c: char| !c.is_alphanumeric())
        };
        let selected = tokens(selection);
        let mut end = start + selected.len();
        all.extend(selected);
        if let Some(t) = all.get_mut(start) {
            t.split |= ends_split(before);
        }
        let mut rest = tokens(after);
        rest.truncate(WINDOW);
        if let Some(t) = rest.first_mut() {
            t.split |= ends_split(selection);
        }
        all.extend(rest);
        let stems = all.iter().map(|t| stem(&t.norm)).collect();
        let mut p = Passage {
            dict: self,
            tokens: all,
            stems,
            weights: HashMap::new(),
        };
        let none = Definition::Term {
            entries: Vec::new(),
            fits: false,
        };
        if start == end {
            return Ok(none);
        }

        // The whole selection as one phrase.
        if end - start > 1 && end - start <= PHRASE + 3 {
            let mut entries = p.term(start, end)?;
            if !entries.is_empty() {
                let fits = p.rank(start, end, &mut entries)?;
                return Ok(Definition::Term { entries, fits });
            }
        }
        // "the bank," → bank
        while end - start > 1 && DETERMINERS.contains(&p.norm(start)) {
            start += 1;
        }
        if end - start > 1 {
            let mut entries = if end - start <= PHRASE + 3 {
                p.term(start, end)?
            } else {
                Vec::new()
            };
            if !entries.is_empty() {
                let fits = p.rank(start, end, &mut entries)?;
                return Ok(Definition::Term { entries, fits });
            }
            return self.passage(&mut p, start, end);
        }
        end = start + 1;

        // One word: the phrase it is part of, then the word itself.
        let phrase = p.phrase_around(start)?;
        let mut entries = p.term(start, end)?;
        let mut fits = p.rank(start, end, &mut entries)?;
        if let Some((a, b, mut found)) = phrase {
            fits = p.rank(a, b, &mut found)?;
            found.append(&mut entries);
            entries = found;
        }
        Ok(Definition::Term { entries, fits })
    }

    /// The words and phrases of a longer selection, one meaning each.
    fn passage(&self, p: &mut Passage, start: usize, end: usize) -> Result<Definition> {
        let mut parts: Vec<Entry> = Vec::new();
        let mut more = false;
        let mut i = start;
        while i < end {
            let mut step = 1;
            for len in (1..=PHRASE.min(end - i)).rev() {
                let to = i + len;
                if len > 1 && p.broken(i, to) || len == 1 && is_function(p.norm(i)) {
                    continue;
                }
                let mut entries = p.term(i, to)?;
                if entries.is_empty() {
                    continue;
                }
                p.rank(i, to, &mut entries)?;
                step = len;
                let mut best = entries.swap_remove(0);
                best.senses.truncate(1);
                if !parts.contains(&best) {
                    if parts.len() == MAX_PARTS {
                        more = true;
                    } else {
                        parts.push(best);
                    }
                }
                break;
            }
            if more {
                break;
            }
            i += step;
        }
        Ok(Definition::Passage { parts, more })
    }
}
