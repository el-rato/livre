//! Offline dictionary: Open English WordNet.
//!
//! The release zip (the classic WordNet database files: `data.*`, `index.*`,
//! `*.exc`) is turned once into a small SQLite file by [`build`]; after that
//! [`Dictionary`] looks words up, reducing inflected forms to their
//! dictionary form first ("ran" → run, "studies" → study).

mod context;

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

pub use context::{Definition, MAX_PARTS, Reading};

/// Where the data comes from (the app downloads it on first use).
pub const SOURCE_URL: &str = "https://github.com/globalwordnet/english-wordnet/releases/download/2026-edition/english-wordnet-2026.zip";
/// Shown while downloading.
pub const SOURCE_SIZE_MB: u32 = 10;
/// Bump when the database layout changes: older files are rebuilt.
pub const DB_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum DictError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("couldn't read the dictionary data: {0}")]
    Io(#[from] std::io::Error),
    #[error("couldn't read the dictionary archive: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("the dictionary archive has no {0}")]
    Missing(&'static str),
    #[error("the dictionary file is from another version")]
    Outdated,
}

pub type Result<T> = std::result::Result<T, DictError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pos {
    Noun,
    Verb,
    Adjective,
    Adverb,
}

impl Pos {
    const ALL: [Pos; 4] = [Pos::Noun, Pos::Verb, Pos::Adjective, Pos::Adverb];

    fn code(self) -> &'static str {
        match self {
            Pos::Noun => "n",
            Pos::Verb => "v",
            Pos::Adjective => "a",
            Pos::Adverb => "r",
        }
    }

    fn from_code(c: &str) -> Option<Pos> {
        match c {
            "n" => Some(Pos::Noun),
            "v" => Some(Pos::Verb),
            // Satellite adjectives are adjectives.
            "a" | "s" => Some(Pos::Adjective),
            "r" => Some(Pos::Adverb),
            _ => None,
        }
    }

    fn file(self) -> &'static str {
        match self {
            Pos::Noun => "noun",
            Pos::Verb => "verb",
            Pos::Adjective => "adj",
            Pos::Adverb => "adv",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Pos::Noun => "noun",
            Pos::Verb => "verb",
            Pos::Adjective => "adjective",
            Pos::Adverb => "adverb",
        }
    }

    /// Inflection endings and what replaces them (WordNet's "morphy" rules).
    fn suffixes(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Pos::Noun => &[
                ("s", ""),
                ("ses", "s"),
                ("xes", "x"),
                ("zes", "z"),
                ("ches", "ch"),
                ("shes", "sh"),
                ("men", "man"),
                ("ies", "y"),
            ],
            Pos::Verb => &[
                ("s", ""),
                ("ies", "y"),
                ("es", "e"),
                ("es", ""),
                ("ed", "e"),
                ("ed", ""),
                ("ing", "e"),
                ("ing", ""),
            ],
            Pos::Adjective => &[("er", ""), ("est", ""), ("er", "e"), ("est", "e")],
            Pos::Adverb => &[],
        }
    }
}

/// One meaning of a word.
#[derive(Debug, Clone, PartialEq)]
pub struct Sense {
    pub definition: String,
    pub examples: Vec<String>,
    /// Other words with this meaning.
    pub synonyms: Vec<String>,
    /// The word is a name in this meaning ("May", "Polish").
    pub proper: bool,
}

/// A dictionary form and its meanings as one part of speech.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub lemma: String,
    pub pos: Pos,
    pub senses: Vec<Sense>,
}

const SCHEMA: &str = r#"
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE synsets (
    id         INTEGER PRIMARY KEY,
    definition TEXT NOT NULL,
    examples   TEXT NOT NULL,
    words      TEXT NOT NULL
);
CREATE TABLE senses (
    lemma  TEXT    NOT NULL,
    pos    TEXT    NOT NULL,
    rank   INTEGER NOT NULL,
    synset INTEGER NOT NULL
);
CREATE INDEX senses_lemma ON senses(lemma);
CREATE TABLE exceptions (form TEXT NOT NULL, pos TEXT NOT NULL, lemma TEXT NOT NULL);
CREATE INDEX exceptions_form ON exceptions(form);
"#;

/// Synsets are numbered per file: make the ids unique across parts of speech.
fn synset_id(pos: Pos, offset: i64) -> i64 {
    let k = Pos::ALL.iter().position(|&p| p == pos).unwrap_or(0) as i64;
    k * 100_000_000 + offset
}

/// A WordNet word as written: spaces for underscores, no syntax marker.
fn clean_word(w: &str) -> String {
    let w = match w.find('(') {
        Some(i) if w.ends_with(')') => &w[..i],
        _ => w,
    };
    w.replace('_', " ")
}

/// A gloss is "definition; "example"; "example"".
fn split_gloss(gloss: &str) -> (String, Vec<String>) {
    let gloss = gloss.trim();
    let mut examples = Vec::new();
    let split = gloss
        .find("; \"")
        .or_else(|| gloss.starts_with('"').then_some(0));
    let (def, rest) = match split {
        Some(i) => (&gloss[..i], &gloss[i..]),
        None => (gloss, ""),
    };
    let mut rest = rest;
    while let Some(a) = rest.find('"') {
        let after = &rest[a + 1..];
        let Some(b) = after.find('"') else { break };
        let ex = after[..b].trim();
        if !ex.is_empty() {
            examples.push(ex.to_string());
        }
        rest = &after[b + 1..];
    }
    (
        def.trim().trim_end_matches(';').trim().to_string(),
        examples,
    )
}

fn read_entry(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Result<Option<String>> {
    let Some(index) = (0..zip.len()).find(|&i| {
        zip.name_for_index(i)
            .is_some_and(|n| n.rsplit('/').next() == Some(name))
    }) else {
        return Ok(None);
    };
    let mut text = String::new();
    zip.by_index(index)?.read_to_string(&mut text)?;
    Ok(Some(text))
}

/// Turn the WordNet release zip at `archive` into the database at `db`
/// (written beside it, then moved into place).
pub fn build(archive: &Path, db: &Path) -> Result<()> {
    let started = std::time::Instant::now();
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
    let tmp = db.with_extension("building");
    let _ = std::fs::remove_file(&tmp);
    let mut conn = Connection::open(&tmp)?;
    conn.execute_batch("PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;")?;
    conn.execute_batch(SCHEMA)?;
    let tx = conn.transaction()?;
    let mut synsets = 0usize;
    {
        let mut add_synset =
            tx.prepare("INSERT OR IGNORE INTO synsets (id, definition, examples, words) VALUES (?1, ?2, ?3, ?4)")?;
        let mut add_sense =
            tx.prepare("INSERT INTO senses (lemma, pos, rank, synset) VALUES (?1, ?2, ?3, ?4)")?;
        let mut add_exc =
            tx.prepare("INSERT INTO exceptions (form, pos, lemma) VALUES (?1, ?2, ?3)")?;
        for pos in Pos::ALL {
            let data = read_entry(&mut zip, &format!("data.{}", pos.file()))?
                .ok_or(DictError::Missing("data file"))?;
            for line in data.lines().filter(|l| !l.starts_with("  ")) {
                let Some((head, gloss)) = line.split_once(" | ") else {
                    continue;
                };
                let tokens: Vec<&str> = head.split_whitespace().collect();
                let (Some(offset), Some(count)) = (
                    tokens.first().and_then(|t| t.parse::<i64>().ok()),
                    tokens
                        .get(3)
                        .and_then(|t| usize::from_str_radix(t, 16).ok()),
                ) else {
                    continue;
                };
                let words: Vec<String> = (0..count)
                    .filter_map(|k| tokens.get(4 + 2 * k))
                    .map(|w| clean_word(w))
                    .collect();
                let (definition, examples) = split_gloss(gloss);
                add_synset.execute(params![
                    synset_id(pos, offset),
                    definition,
                    examples.join("\n"),
                    words.join("\n"),
                ])?;
                synsets += 1;
            }
            let index = read_entry(&mut zip, &format!("index.{}", pos.file()))?
                .ok_or(DictError::Missing("index file"))?;
            for line in index.lines().filter(|l| !l.starts_with("  ")) {
                let tokens: Vec<&str> = line.split_whitespace().collect();
                let Some(count) = tokens.get(2).and_then(|t| t.parse::<usize>().ok()) else {
                    continue;
                };
                let lemma = clean_word(tokens[0]).to_lowercase();
                let offsets = &tokens[tokens.len().saturating_sub(count)..];
                for (rank, off) in offsets.iter().enumerate() {
                    if let Ok(off) = off.parse::<i64>() {
                        add_sense.execute(params![
                            lemma,
                            pos.code(),
                            rank as i64,
                            synset_id(pos, off)
                        ])?;
                    }
                }
            }
            if let Some(exc) = read_entry(&mut zip, &format!("{}.exc", pos.file()))? {
                for line in exc.lines() {
                    let mut parts = line.split_whitespace();
                    let (Some(form), Some(lemma)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    add_exc.execute(params![clean_word(form), pos.code(), clean_word(lemma)])?;
                }
            }
        }
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('version', ?1)",
            [DB_VERSION.to_string()],
        )?;
    }
    tx.commit()?;
    conn.execute_batch("VACUUM")?;
    drop(conn);
    std::fs::rename(&tmp, db)?;
    tracing::info!(synsets, elapsed = ?started.elapsed(), "dictionary built");
    Ok(())
}

pub struct Dictionary {
    conn: Connection,
}

/// A word as selected in a book → as WordNet spells it.
fn normalize(word: &str) -> String {
    let word = word
        .replace(['’', '‘'], "'")
        .replace(['\u{2010}', '\u{2011}'], "-");
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    word.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// `stem` without its last letter, if it ends in a doubled consonant.
fn undouble(stem: &str) -> Option<&str> {
    let b = stem.as_bytes();
    let n = b.len();
    (n >= 3 && b[n - 1] == b[n - 2] && !b"aeiouls".contains(&b[n - 1])).then(|| &stem[..n - 1])
}

impl Dictionary {
    /// Open a database made by [`build`].
    pub fn open(db: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if version.as_deref() != Some(&DB_VERSION.to_string()) {
            return Err(DictError::Outdated);
        }
        Ok(Self { conn })
    }

    fn has_lemma(&self, lemma: &str, pos: Pos) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM senses WHERE lemma = ?1 AND pos = ?2 LIMIT 1")?
            .exists(params![lemma, pos.code()])?)
    }

    /// How many meanings `word` has as written: a stand-in for how common,
    /// and so how little telling, it is.
    fn sense_count(&self, word: &str) -> Result<i64> {
        Ok(self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM senses WHERE lemma = ?1")?
            .query_row([word], |r| r.get(0))?)
    }

    /// Whether `word`, in any form, can be a `pos`.
    fn can_be(&self, word: &str, pos: Pos) -> Result<bool> {
        Ok(self.lemmas(word)?.iter().any(|(_, p)| *p == pos))
    }

    /// The verbs `word` may be a form of ("gave" → give).
    fn verb_forms(&self, word: &str) -> Result<Vec<String>> {
        Ok(self
            .lemmas(word)?
            .into_iter()
            .filter(|(l, p)| *p == Pos::Verb && l != word)
            .map(|(l, _)| l)
            .collect())
    }

    /// Whether `form` is an irregular form of `lemma`.
    fn is_irregular(&self, form: &str, lemma: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM exceptions WHERE form = ?1 AND lemma = ?2 LIMIT 1")?
            .exists([form, lemma])?)
    }

    /// The dictionary forms `word` may be, as each part of speech.
    fn lemmas(&self, word: &str) -> Result<Vec<(String, Pos)>> {
        let mut out: Vec<(String, Pos)> = Vec::new();
        let push = |lemma: String, pos: Pos, out: &mut Vec<(String, Pos)>| {
            if !out.iter().any(|(l, p)| *l == lemma && *p == pos) {
                out.push((lemma, pos));
            }
        };
        // The word itself first, in every part of speech it has.
        for pos in Pos::ALL {
            if self.has_lemma(word, pos)? {
                push(word.to_string(), pos, &mut out);
            }
        }
        // Irregular forms.
        let mut stmt = self
            .conn
            .prepare_cached("SELECT pos, lemma FROM exceptions WHERE form = ?1")?;
        let irregular: Vec<(String, String)> = stmt
            .query_map([word], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(|r| r.ok())
            .collect();
        for (code, lemma) in irregular {
            if let Some(pos) = Pos::from_code(&code)
                && self.has_lemma(&lemma, pos)?
            {
                push(lemma, pos, &mut out);
            }
        }
        // Regular endings.
        for pos in Pos::ALL {
            for (ending, with) in pos.suffixes() {
                if let Some(stem) = word.strip_suffix(ending)
                    && !stem.is_empty()
                {
                    let lemma = format!("{stem}{with}");
                    if self.has_lemma(&lemma, pos)? {
                        push(lemma, pos, &mut out);
                    } else if with.is_empty()
                        && let Some(single) = undouble(&lemma)
                        && self.has_lemma(single, pos)?
                    {
                        // running → runn → run, bigger → bigg → big
                        push(single.to_string(), pos, &mut out);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Everything the dictionary has for `word` (as found in a book: any
    /// case, inflected, with punctuation around it).
    pub fn lookup(&self, word: &str) -> Result<Vec<Entry>> {
        let word = normalize(word);
        if word.is_empty() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.definition, s.examples, s.words FROM senses x JOIN synsets s ON s.id = x.synset \
             WHERE x.lemma = ?1 AND x.pos = ?2 ORDER BY x.rank",
        )?;
        for (lemma, pos) in self.lemmas(&word)? {
            let senses: Vec<Sense> = stmt
                .query_map(params![lemma, pos.code()], |r| {
                    let definition: String = r.get(0)?;
                    let examples: String = r.get(1)?;
                    let words: String = r.get(2)?;
                    Ok((definition, examples, words))
                })?
                .filter_map(|r| r.ok())
                .map(|(definition, examples, words)| Sense {
                    proper: words
                        .lines()
                        .find(|w| w.eq_ignore_ascii_case(&lemma))
                        .is_some_and(|w| w.starts_with(char::is_uppercase)),
                    definition,
                    examples: examples.lines().map(String::from).collect(),
                    synonyms: words
                        .lines()
                        .filter(|w| !w.eq_ignore_ascii_case(&lemma))
                        .map(String::from)
                        .collect(),
                })
                .collect();
            if !senses.is_empty() {
                entries.push(Entry { lemma, pos, senses });
            }
        }
        Ok(entries)
    }
}

/// Counts per part of speech, for logs and tests.
pub fn stats(dict: &Dictionary) -> Result<HashMap<&'static str, i64>> {
    let mut out = HashMap::new();
    for pos in Pos::ALL {
        let n: i64 = dict.conn.query_row(
            "SELECT COUNT(DISTINCT lemma) FROM senses WHERE pos = ?1",
            [pos.code()],
            |r| r.get(0),
        )?;
        out.insert(pos.label(), n);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A tiny WordNet in the release layout.
    fn sample_zip(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("wn.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        let files = [
            (
                "oewn/data.noun",
                "  1 license line\n\
                 00001000 04 n 01 bank 0 000 | sloping land beside a body of water; \"they pulled the canoe up on the bank\"  \n\
                 00002000 06 n 02 bank 1 depository_financial_institution 0 000 | a financial institution that accepts deposits; \"he cashed a check at the bank\"; \"that bank holds the mortgage\"  \n\
                 00003000 06 n 01 study 0 000 | a room used for reading and writing  \n",
            ),
            (
                "oewn/index.noun",
                "  1 license line\nbank n 2 0 2 0 00002000 00001000  \nstudy n 1 0 1 0 00003000  \n",
            ),
            (
                "oewn/data.verb",
                "00004000 31 v 01 run 0 000 01 + 02 00 | move fast by using one's feet; \"Don't run--you'll be out of breath\"  \n\
                 00005000 31 v 01 study 0 000 | be a student of a certain subject  \n",
            ),
            (
                "oewn/index.verb",
                "run v 1 0 1 0 00004000  \nstudy v 1 0 1 0 00005000  \n",
            ),
            (
                "oewn/data.adj",
                "00006000 00 a 01 able(p) 0 000 | having the necessary means or skill  \n",
            ),
            ("oewn/index.adj", "able a 1 0 1 0 00006000  \n"),
            ("oewn/data.adv", ""),
            ("oewn/index.adv", ""),
            ("oewn/verb.exc", "ran run\n"),
        ];
        for (name, body) in files {
            zip.start_file(name, opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn sample_dict() -> (tempfile::TempDir, Dictionary) {
        let dir = tempfile::tempdir().unwrap();
        let zip = sample_zip(dir.path());
        let db = dir.path().join("dict.db");
        build(&zip, &db).unwrap();
        let dict = Dictionary::open(&db).unwrap();
        (dir, dict)
    }

    #[test]
    fn splits_glosses_into_definition_and_examples() {
        let (def, ex) =
            split_gloss("a financial institution; \"he cashed a check\"; \"a bank holds it\"");
        assert_eq!(def, "a financial institution");
        assert_eq!(ex, ["he cashed a check", "a bank holds it"]);
        assert_eq!(split_gloss("only a definition").1.len(), 0);
    }

    #[test]
    fn looks_up_senses_in_frequency_order() {
        let (_dir, dict) = sample_dict();
        let found = dict.lookup("Bank,").unwrap();
        assert_eq!(found.len(), 1);
        let bank = &found[0];
        assert_eq!((bank.lemma.as_str(), bank.pos), ("bank", Pos::Noun));
        // The index lists the financial sense first.
        assert!(
            bank.senses[0]
                .definition
                .starts_with("a financial institution")
        );
        assert_eq!(bank.senses[0].examples.len(), 2);
        assert_eq!(
            bank.senses[0].synonyms,
            ["depository financial institution"]
        );
        assert_eq!(
            bank.senses[1].examples,
            ["they pulled the canoe up on the bank"]
        );
    }

    #[test]
    fn finds_dictionary_forms_of_inflected_words() {
        let (_dir, dict) = sample_dict();
        let ran = dict.lookup("ran").unwrap();
        assert_eq!(ran[0].lemma, "run");
        assert_eq!(ran[0].pos, Pos::Verb);
        assert_eq!(
            ran[0].senses[0].examples,
            ["Don't run--you'll be out of breath"]
        );

        let studies = dict.lookup("Studies").unwrap();
        let kinds: Vec<_> = studies.iter().map(|e| (e.lemma.as_str(), e.pos)).collect();
        assert_eq!(kinds, [("study", Pos::Noun), ("study", Pos::Verb)]);

        assert_eq!(dict.lookup("running").unwrap()[0].lemma, "run");
        assert_eq!(dict.lookup("able").unwrap()[0].pos, Pos::Adjective);
        assert!(dict.lookup("zzz").unwrap().is_empty());
        assert!(dict.lookup("  “”  ").unwrap().is_empty());
    }

    /// Against the real data, if `LIVRE_OEWN_ZIP` points at a release zip.
    #[test]
    fn real_wordnet_when_available() {
        let Ok(zip) = std::env::var("LIVRE_OEWN_ZIP") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("dict.db");
        build(Path::new(&zip), &db).unwrap();
        let dict = Dictionary::open(&db).unwrap();
        let counts = stats(&dict).unwrap();
        assert!(counts["noun"] > 80_000, "{counts:?}");
        let found = dict.lookup("Lighthouses").unwrap();
        assert_eq!(found[0].lemma, "lighthouse");
        let went = dict.lookup("went").unwrap();
        assert!(went.iter().any(|e| e.lemma == "go"), "{went:?}");
        let size = std::fs::metadata(&db).unwrap().len();
        eprintln!("dictionary: {size} bytes, {counts:?}");
    }

    #[test]
    fn the_sentence_picks_the_meaning() {
        let (_dir, dict) = sample_dict();
        let first =
            |sel: &str, before: &str, after: &str| match dict.define(sel, before, after).unwrap() {
                Definition::Term { entries, fits } => (
                    entries[0].pos,
                    entries[0].senses[0].definition.clone(),
                    fits,
                ),
                other => panic!("{other:?}"),
            };
        let (_, river, fits) = first(
            "bank",
            "They pulled the canoe out of the water onto the ",
            ".",
        );
        assert!(river.starts_with("sloping land") && fits, "{river}");
        let (_, money, _) = first("bank", "She cashed her check at the ", " before noon.");
        assert!(money.starts_with("a financial"), "{money}");
        assert_eq!(first("study", "He shut the door of the ", ".").0, Pos::Noun);
        assert_eq!(first("study", "She wanted to ", " law.").0, Pos::Verb);
        assert!(first("the bank,", "", "").1.starts_with("a financial"));
    }

    #[test]
    fn a_word_brings_its_sentence() {
        let (_dir, dict) = sample_dict();
        let r = dict
            .read(
                "bank",
                "He was able. She ran to the ",
                " to study. It rained.",
            )
            .unwrap();
        assert_eq!(r.sentence, "She ran to the bank to study.");
        let others: Vec<_> = r.others.iter().map(|e| (e.lemma.as_str(), e.pos)).collect();
        assert_eq!(others, [("run", Pos::Verb), ("study", Pos::Verb)]);
        assert!(r.others.iter().all(|e| e.senses.len() == 1));
        // Nothing around it: nothing more to say.
        let r = dict.read("bank", "", "").unwrap();
        assert!(r.sentence.is_empty() && r.others.is_empty());
    }

    #[test]
    fn long_selections_are_read_to_the_end() {
        let (_dir, dict) = sample_dict();
        let found = dict
            .define(
                "He ran and he ran, past the bank, and was able to study",
                "",
                "",
            )
            .unwrap();
        let Definition::Passage { parts, more } = found else {
            panic!("{found:?}")
        };
        let words: Vec<_> = parts.iter().map(|e| e.lemma.as_str()).collect();
        assert_eq!(words, ["run", "bank", "able", "study"]);
        assert_eq!(parts[3].pos, Pos::Verb);
        assert!(!more && parts.iter().all(|e| e.senses.len() == 1));
        assert!(matches!(
            dict.define(" “…” ", "", "").unwrap(),
            Definition::Term { entries, .. } if entries.is_empty()
        ));
    }

    /// Against a real dictionary, if `LIVRE_OEWN_DB` points at one: prints
    /// what sentences get, and holds the choices to a floor.
    #[test]
    fn real_sentences_when_available() {
        let Ok(db) = std::env::var("LIVRE_OEWN_DB") else {
            return;
        };
        let dict = Dictionary::open(Path::new(&db)).unwrap();
        // The word in [brackets], and a piece of the right definition.
        let cases = [
            (
                "They sat on the [bank] of the river and watched the water.",
                "sloping land",
            ),
            (
                "He put his money in the [bank] and took a loan.",
                "financial institution",
            ),
            ("He [saw] the ship come in.", "perceive by sight"),
            ("She [left] the room without a word.", "go away"),
            ("Turn to the [left] at the corner.", "left"),
            (
                "She was not [sanguine] about the outcome.",
                "confidently optimistic",
            ),
            ("At last he gave [up] smoking.", "give up"),
            ("You [may] go now.", "~month"),
            // Nothing here says which "give up": chance matches from the
            // sentences around mustn't claim to.
            (
                "He had put all his money in the bank and could not get it out again until Monday. She was not sanguine about the outcome, but at last he gave [up] smoking, and the novel idea of a quiet house surprised them all. He saw the captain strike a match and light the lamp.",
                "?give up",
            ),
            (
                "The [light] of the lamp fell across the page.",
                "electromagnetic|illuminat|visual",
            ),
            ("It was a [light] load, easy to carry.", "weight"),
            ("He struck a [match] and lit the candle.", "lighter|ignit"),
            (
                "The orchestra began to [play] the symphony.",
                "music|instrument",
            ),
            (
                "The [bark] of the old oak tree was rough.",
                "tough protective",
            ),
            ("The dog gave a loud [bark].", "sound|noise"),
            (
                "The ship's [crew] hauled the sails.",
                "vessel|ship|work|aircraft",
            ),
            ("She wore a [rose] in her hair.", "flower|shrub"),
            (
                "He [rose] from his chair and walked out.",
                "move upward|rise to one's feet|get up",
            ),
            (
                "The judge passed [sentence] on the prisoner.",
                "judgment|convict",
            ),
            (
                "The wind [bore] the scent of the sea.",
                "carry|transport|move|bear",
            ),
            ("The [novel] idea surprised them all.", "new|original"),
            ("She was reading a [novel] by the fire.", "fiction|prose"),
            (
                "The enemy laid down their [arms] and surrendered.",
                "weapon",
            ),
            (
                "There was a deep [spring] of cold water in the hills.",
                "ground water|flow of",
            ),
            ("He was [struck] by her beauty.", "impress|affect|strik"),
            (
                "The [captain] of the merchant ship ordered the crew aloft.",
                "ship",
            ),
            (
                "The [captain] saluted the major and led his company of soldiers forward.",
                "rank",
            ),
            (
                "The cat chased a [mouse] across the kitchen floor.",
                "rodent",
            ),
            (
                "He clicked the [mouse] and the computer screen lit up.",
                "electronic|cursor",
            ),
            (
                "She picked up her [pen] and wrote a letter in black ink.",
                "writing",
            ),
            (
                "The farmer drove the pigs back into the [pen].",
                "livestock|enclosure|animal",
            ),
            (
                "The [crane] lifted the steel beams onto the building.",
                "lift",
            ),
            (
                "A white [crane] waded through the marsh, a tall bird with long legs.",
                "bird",
            ),
            ("They ate [bass] caught that morning in the lake.", "fish"),
            (
                "He sang [bass] in the church choir.",
                "voice|sing|pitch|part",
            ),
            (
                "The [bat] flew out of the cave at dusk.",
                "mammal|nocturnal",
            ),
            (
                "He swung the [bat] and hit the ball over the fence.",
                "club|baseball|hit",
            ),
            (
                "The [plant] needs water and sunlight to grow.",
                "organism|living",
            ),
            (
                "Hundreds of workers lost their jobs when the [plant] closed.",
                "industrial|building",
            ),
            (
                "The [court] found him guilty of murder.",
                "law|judicial|judge",
            ),
            (
                "The king and his [court] rode out to hunt.",
                "sovereign|royal|king",
            ),
            ("The [scale] of the fish glittered.", "fish|plate|flake"),
            ("The nurse weighed the baby on the [scale].", "weigh"),
            (
                "The old man leaned on his [staff] as he walked up the hill.",
                "stick|rod",
            ),
            (
                "The hotel [staff] carried their bags upstairs.",
                "personnel|workers|assist",
            ),
        ];
        let mut right = 0;
        for (text, want) in cases {
            let (before, rest) = text.split_once('[').unwrap();
            let (word, after) = rest.split_once(']').unwrap();
            let started = std::time::Instant::now();
            let Definition::Term { entries, fits } = dict.define(word, before, after).unwrap()
            else {
                panic!("{text}")
            };
            let e = &entries[0];
            let got = format!("{} {}: {}", e.lemma, e.pos.label(), e.senses[0].definition);
            let ok = if let Some(unsure) = want.strip_prefix('?') {
                got.starts_with(unsure) && !fits
            } else if let Some(not) = want.strip_prefix('~') {
                !got.contains(not)
            } else {
                want.split('|').any(|w| got.contains(w))
            };
            right += usize::from(ok);
            eprintln!(
                "{} {text}\n     {got} [fits {fits}, {:?}]",
                if ok { "ok  " } else { "MISS" },
                started.elapsed()
            );
        }
        let started = std::time::Instant::now();
        let text = "It was the best of times, it was the worst of times, it was the age of wisdom, it was the age of foolishness, it was the epoch of belief, it was the epoch of incredulity";
        if let Definition::Passage { parts, .. } = dict.define(text, "", "").unwrap() {
            for e in parts {
                eprintln!(
                    "  {} {}: {}",
                    e.lemma,
                    e.pos.label(),
                    e.senses[0].definition
                );
            }
        }
        eprintln!(
            "{right}/{} right, passage {:?}",
            cases.len(),
            started.elapsed()
        );
        assert!(right * 100 >= cases.len() * 75, "{right}/{}", cases.len());
    }
}
