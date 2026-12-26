//! Search inside the open book (Ctrl+F): every chapter's text, results by
//! chapter, matches tinted on the page.

use std::ops::Range;

use livre_layout::Rect;
use livre_render::{Mark, MarkStyle};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::text::PagedText;
use super::{Cmd, Msg, Pos, Reader, Shared, Worker};
use crate::{ReaderState, SearchRow};

/// More than this many matches: the rest aren't listed.
const MAX_HITS: usize = 500;
/// Characters of context before a match.
const BEFORE: usize = 32;
const AFTER: usize = 90;

pub(super) enum SearchCmd {
    Find {
        query: String,
        token: u64,
    },
    /// Go to match `i` of the last search.
    Show(usize),
    Clear,
}

/// One match, for the list.
pub(super) struct Found {
    chapter: String,
    before: String,
    matched: String,
    after: String,
}

/// Worker state: the matches of the last search.
#[derive(Default)]
pub(super) struct Search {
    query: String,
    hits: Vec<(usize, Range<usize>)>,
    current: Option<usize>,
}

/// Lowercase for matching, byte for byte (ASCII only, so offsets hold).
fn fold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '’' | '‘' => '\'',
            '“' | '”' => '"',
            c => c.to_ascii_lowercase(),
        })
        .map(|c| c.to_string())
        .collect()
}

fn floor_char(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Byte ranges where `query` occurs in `text`, ignoring ASCII case, curly
/// quotes and line breaks.
fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    // Fold per char, keeping a map from folded offsets back to the text.
    let mut folded = String::with_capacity(text.len());
    let mut back = Vec::with_capacity(text.len() + 1);
    for (i, c) in text.char_indices() {
        let f = match c {
            '’' | '‘' => '\'',
            '“' | '”' => '"',
            '\n' => ' ',
            c => c.to_ascii_lowercase(),
        };
        for _ in 0..f.len_utf8() {
            back.push(i);
        }
        folded.push(f);
    }
    back.push(text.len());
    let q = fold(query);
    if q.is_empty() {
        return Vec::new();
    }
    folded
        .match_indices(&q)
        .map(|(i, m)| back[i]..back[i + m.len()])
        .collect()
}

/// Text around a match, on one line.
fn context(text: &str, range: &Range<usize>) -> (String, String, String) {
    let one_line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let start = floor_char(text, range.start.saturating_sub(BEFORE * 2));
    let mut before = one_line(&text[start..range.start]);
    if before.chars().count() > BEFORE {
        let skip = before.chars().count() - BEFORE;
        let cut: String = before.chars().skip(skip).collect();
        // Start at a word.
        let cut = match cut.find(' ') {
            Some(i) if i < cut.len() / 2 => cut[i + 1..].to_string(),
            _ => cut,
        };
        before = format!("…{cut}");
    } else if start > 0 {
        before = format!("…{before}");
    }
    if text[..range.start].ends_with(char::is_whitespace) {
        before.push(' ');
    }
    let end = ceil_char(text, range.end + AFTER * 2);
    let after_raw = &text[range.end..end];
    let mut after: String = one_line(after_raw).chars().take(AFTER).collect();
    if after_raw.starts_with(char::is_whitespace) {
        after.insert(0, ' ');
    }
    (before, one_line(&text[range.clone()]), after)
}

impl Worker {
    pub(super) fn handle_search(&mut self, cmd: SearchCmd) {
        match cmd {
            SearchCmd::Find { query, token } => {
                let started = std::time::Instant::now();
                self.search = Search {
                    query: query.trim().to_string(),
                    ..Search::default()
                };
                let mut found = Vec::new();
                let mut total = 0usize;
                let mut section = 0;
                while let Some(text) = self.source.search_text(section) {
                    let ranges = matches(&text, query.trim());
                    total += ranges.len();
                    let mut rows = Vec::new();
                    for r in ranges {
                        if self.search.hits.len() >= MAX_HITS {
                            break;
                        }
                        let (before, matched, after) = context(&text, &r);
                        let chapter = self.source.chapter_ready(section);
                        let page = chapter.map_or(0, |c| c.page_for_offset(r.start));
                        rows.push(((section, page), before, matched, after));
                        self.search.hits.push((section, r));
                    }
                    for (pos, before, matched, after) in rows {
                        let chapter = self.source.labels(pos).chapter_title;
                        found.push(Found {
                            chapter,
                            before,
                            matched,
                            after,
                        });
                    }
                    section += 1;
                }
                tracing::debug!(%query, total, elapsed = ?started.elapsed(), "searched");
                self.cache.clear();
                (self.send)(Msg::SearchResults {
                    token,
                    found,
                    total,
                });
                self.send_frame();
            }
            SearchCmd::Show(i) => {
                let Some((section, range)) = self.search.hits.get(i).cloned() else {
                    return;
                };
                self.search.current = Some(i);
                self.cache.clear();
                self.source.text_chapter(section);
                let Some(loc) = self.source.text_locator(section, range.start) else {
                    return;
                };
                self.jumped = true;
                self.drop_selection();
                self.locate_exact(loc);
                self.save_position();
                self.send_frame();
            }
            SearchCmd::Clear => {
                if !self.search.hits.is_empty() {
                    self.search = Search::default();
                    self.cache.clear();
                    self.send_frame();
                }
            }
        }
    }

    /// The sections aren't what they were: find the same matches again.
    pub(super) fn search_again(&mut self) {
        if self.search.hits.is_empty() {
            return;
        }
        let mut hits = Vec::new();
        let mut section = 0;
        while hits.len() < MAX_HITS
            && let Some(text) = self.source.search_text(section)
        {
            let found = matches(&text, &self.search.query);
            hits.extend(found.into_iter().map(|r| (section, r)));
            section += 1;
        }
        hits.truncate(MAX_HITS);
        self.search.hits = hits;
    }

    /// Search matches on page `pos`.
    pub(super) fn search_marks(&self, pos: Pos) -> Vec<Mark> {
        match self.source.chapter_ready(pos.0) {
            Some(chapter) => self.found_marks(chapter, pos),
            None => Vec::new(),
        }
    }

    pub(super) fn found_marks(&self, chapter: &dyn PagedText, pos: Pos) -> Vec<Mark> {
        let page = chapter.page_range(pos.1);
        let mut rects: Vec<Rect> = Vec::new();
        let mut current: Vec<Rect> = Vec::new();
        for (i, (s, r)) in self.search.hits.iter().enumerate() {
            if *s != pos.0 || r.start >= page.end || r.end <= page.start {
                continue;
            }
            let found = chapter.range_rects(pos.1, r.clone());
            if self.search.current == Some(i) {
                current.extend(found);
            } else {
                rects.extend(found);
            }
        }
        let mut out = Vec::new();
        if !rects.is_empty() {
            out.push(Mark {
                rects,
                color: [255, 159, 10, 90],
                style: MarkStyle::Fill,
            });
        }
        if !current.is_empty() {
            out.push(Mark {
                rects: current,
                color: [255, 159, 10, 190],
                style: MarkStyle::Fill,
            });
        }
        out
    }
}

pub(super) fn install(ui: &crate::AppWindow, reader: &Shared) {
    let state = ui.global::<ReaderState>();
    let r = reader.clone();
    state.on_search(move |query| {
        let mut me = r.borrow_mut();
        me.search_token += 1;
        let token = me.search_token;
        me.search_current = -1;
        if let Some(ui) = me.weak.upgrade() {
            let state = ui.global::<ReaderState>();
            state.set_search_current(-1);
            if query.trim().chars().count() < 2 {
                state.set_search_rows(ModelRc::default());
                state.set_search_status("".into());
                me.send(Cmd::Search(SearchCmd::Clear));
                return;
            }
            state.set_search_status("Searching…".into());
        }
        me.send(Cmd::Search(SearchCmd::Find {
            query: query.to_string(),
            token,
        }));
    });
    let r = reader.clone();
    state.on_search_show(move |i| {
        let mut me = r.borrow_mut();
        let count = me.search_count;
        if count == 0 {
            return;
        }
        let i = i.rem_euclid(count as i32);
        me.search_current = i;
        if let Some(ui) = me.weak.upgrade() {
            ui.global::<ReaderState>().set_search_current(i);
        }
        me.send(Cmd::Search(SearchCmd::Show(i as usize)));
    });
    let r = reader.clone();
    state.on_search_step(move |d| {
        let me = r.borrow();
        let next = me.search_current + d;
        if let Some(ui) = me.weak.upgrade() {
            drop(me);
            ui.global::<ReaderState>()
                .invoke_search_show(next.max(if d < 0 { -1 } else { 0 }));
        }
    });
    let r = reader.clone();
    state.on_close_search(move || {
        let mut me = r.borrow_mut();
        me.search_token += 1;
        me.search_count = 0;
        me.send(Cmd::Search(SearchCmd::Clear));
        if let Some(ui) = me.weak.upgrade() {
            let state = ui.global::<ReaderState>();
            state.set_search_rows(ModelRc::default());
            state.set_search_status("".into());
            state.set_search_current(-1);
            if state.get_panel() == 4 {
                state.set_panel(0);
            }
            ui.invoke_reader_focus();
        }
    });
    let r = reader.clone();
    state.on_search_selection(move || {
        let mut me = r.borrow_mut();
        let Some(text) = me.selected_text() else {
            return;
        };
        let query = text.split_whitespace().collect::<Vec<_>>().join(" ");
        me.close_popover();
        if let Some(ui) = me.weak.upgrade() {
            drop(me);
            let state = ui.global::<ReaderState>();
            state.set_search_query(query.clone().into());
            state.set_panel(4);
            state.invoke_search(query.into());
        }
    });
}

impl Reader {
    pub(super) fn receive_search(&mut self, token: u64, found: Vec<Found>, total: usize) {
        if token != self.search_token {
            return;
        }
        let Some(ui) = self.weak.upgrade() else {
            return;
        };
        let state = ui.global::<ReaderState>();
        self.search_count = found.len();
        let mut last: Option<String> = None;
        let rows: Vec<SearchRow> = found
            .into_iter()
            .map(|f| {
                let first = last.as_deref() != Some(f.chapter.as_str());
                last = Some(f.chapter.clone());
                SearchRow {
                    chapter: if first { f.chapter.into() } else { "".into() },
                    before: f.before.into(),
                    matched: f.matched.into(),
                    after: f.after.into(),
                }
            })
            .collect();
        state.set_search_status(match total {
            0 => "No matches".into(),
            1 => "1 match".into(),
            n if n > rows.len() => format!("{n} matches (first {})", rows.len()).into(),
            n => format!("{n} matches").into(),
        });
        state.set_search_rows(ModelRc::new(VecModel::from(rows)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_ignore_case_and_curly_quotes() {
        let text = "The Keeper’s log. the keeper's LOG\nkeeper";
        assert_eq!(matches(text, "keeper's").len(), 2);
        let found = matches(text, "the keeper");
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].clone()], "The Keeper");
        // A line break matches a space.
        assert_eq!(matches(text, "log keeper").len(), 1);
        assert!(matches(text, "").is_empty());
    }

    #[test]
    fn context_trims_to_words() {
        let text = "Far out in the uncharted backwaters of the unfashionable end of the western spiral arm of the Galaxy lies a small sun.";
        let r = matches(text, "galaxy")[0].clone();
        let (before, matched, after) = context(text, &r);
        assert_eq!(matched, "Galaxy");
        assert!(
            before.starts_with('…') && before.ends_with("of the "),
            "{before:?}"
        );
        assert_eq!(after, " lies a small sun.");
    }
}
