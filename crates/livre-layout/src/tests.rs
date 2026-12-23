//! End-to-end layout tests (they use the system's fonts).

use crate::engine::{BlockKind, LayoutEngine, PageItem, ReadingStyle, Resources, Viewport};

struct FakeBook;

impl Resources for FakeBook {
    fn resolve(&self, _base: &str, href: &str) -> String {
        href.to_string()
    }
    fn stylesheet(&self, path: &str) -> Option<String> {
        (path == "book.css")
            .then(|| "p { text-indent: 1.5em; margin: 0 } h1 { page-break-before: always }".into())
    }
    fn image_size(&self, path: &str) -> Option<(u32, u32)> {
        (path == "pic.png").then_some((600, 400))
    }
}

fn chapter_html(paragraphs: usize) -> String {
    let mut html = String::from(
        r#"<html><head><link rel="stylesheet" href="book.css"/></head><body><h1 id="top">Chapter One</h1>"#,
    );
    for i in 0..paragraphs {
        html.push_str(&format!(
            "<p id=\"p{i}\">Paragraph {i}. The keeper climbed the stair as the light turned over the bay, \
             counting the steps the way his father had taught him, one breath to every turn.</p>"
        ));
    }
    html.push_str(r#"<p><img src="pic.png" alt=""/></p><hr/><p>The end.</p></body></html>"#);
    html
}

fn layout(paragraphs: usize, style: &ReadingStyle) -> crate::Chapter {
    LayoutEngine::new().layout_chapter(
        &chapter_html(paragraphs),
        "ch1.xhtml",
        &FakeBook,
        style,
        Viewport {
            width: 600.0,
            height: 800.0,
        },
    )
}

#[test]
fn paginates_text_images_and_rules() {
    let chapter = layout(60, &ReadingStyle::default());
    assert!(chapter.pages.len() > 3, "60 paragraphs should span pages");
    assert!(chapter.text.starts_with("Chapter One\nParagraph 0."));
    assert_eq!(chapter.anchor("top"), Some(0));

    let images = chapter
        .blocks
        .iter()
        .filter(|b| matches!(b.kind, BlockKind::Image { .. }))
        .count();
    assert_eq!(images, 1);
    let has_rule = chapter
        .pages
        .iter()
        .flat_map(|p| &p.items)
        .any(|i| matches!(i, PageItem::Rule { .. }));
    assert!(has_rule);

    // Page starts increase and every page fits the content box.
    let content_h = 800.0 - 2.0 * ReadingStyle::default().margin_y;
    for pair in chapter.pages.windows(2) {
        assert!(pair[0].start < pair[1].start);
    }
    for page in &chapter.pages {
        for item in &page.items {
            if let PageItem::Lines {
                block, lines, dy, ..
            } = item
            {
                let BlockKind::Text(layout) = &chapter.blocks[*block].kind else {
                    panic!("lines of a non-text block")
                };
                let last = layout.lines().nth(lines.end - 1).unwrap();
                assert!(dy + last.metrics().block_max_coord <= content_h + 1.0);
            }
        }
    }
}

#[test]
fn no_widows_or_orphans() {
    let chapter = layout(80, &ReadingStyle::default());
    for page in &chapter.pages {
        for item in &page.items {
            if let PageItem::Lines { block, lines, .. } = item {
                let BlockKind::Text(layout) = &chapter.blocks[*block].kind else {
                    continue;
                };
                let total = layout.len();
                if total >= 4 && lines.len() < total {
                    assert!(
                        lines.len() >= 2,
                        "a page holds a lone line of a split paragraph"
                    );
                }
            }
        }
    }
}

#[test]
fn locations_survive_a_font_size_change() {
    let small = layout(
        60,
        &ReadingStyle {
            font_size: 16.0,
            ..Default::default()
        },
    );
    let large = layout(
        60,
        &ReadingStyle {
            font_size: 26.0,
            ..Default::default()
        },
    );
    assert!(large.pages.len() > small.pages.len());
    assert_eq!(small.text, large.text);

    // The paragraph that starts page 3 of the small layout is found again.
    let offset = small.pages[3].start;
    let page = large.page_for_offset(offset);
    assert!(large.pages[page].start <= offset);
    assert!(
        large
            .pages
            .get(page + 1)
            .is_none_or(|next| next.start > offset)
    );
}

#[test]
fn hyphenation_keeps_locations_in_plain_text() {
    let narrow = |hyphenate| {
        layout(
            60,
            &ReadingStyle {
                font_size: 24.0,
                hyphenate,
                ..Default::default()
            },
        )
    };
    let plain = narrow(false);
    let hyphenated = narrow(true);
    // Soft hyphens live only in the layout; the chapter text is unchanged.
    assert_eq!(plain.text, hyphenated.text);
    assert!(!hyphenated.text.contains('\u{AD}'));
    let blocks_with_hyphens = hyphenated
        .blocks
        .iter()
        .filter(|b| !b.soft_hyphens.is_empty())
        .count();
    assert!(blocks_with_hyphens > 0, "body text was hyphenated");
    // Every page starts at a line start: a char boundary just after a break.
    for page in &hyphenated.pages[1..] {
        let at = page.start;
        assert!(hyphenated.text.is_char_boundary(at));
        let before = hyphenated.text[..at].chars().last();
        let after = hyphenated.text[at..].chars().next();
        let word_split =
            before.is_some_and(char::is_alphabetic) && after.is_some_and(char::is_alphabetic);
        let line_start = matches!(before, Some(' ' | '\n') | None) || word_split;
        assert!(line_start, "page starts mid-token at {at}");
    }
}

#[test]
fn points_and_ranges_round_trip() {
    let chapter = layout(8, &ReadingStyle::default());
    let range = chapter.page_range(0);
    // A word in the second paragraph.
    let at = chapter.text.find("Paragraph 1.").unwrap() + "Paragraph 1. The ".len();
    let word = chapter.word_at(at + 2);
    assert_eq!(chapter.slice(word.clone()), "keeper");
    assert!(range.contains(&word.start));

    let rects = chapter.range_rects(0, word.clone());
    assert_eq!(rects.len(), 1, "one word, one rectangle");
    let r = rects[0];
    assert!(r.w > 10.0 && r.h > 8.0, "{r:?}");
    // The middle of its rectangle hits the word again.
    let hit = chapter
        .offset_at(0, r.x + r.w / 2.0, r.y + r.h / 2.0)
        .unwrap();
    assert!(word.contains(&hit), "{hit} not in {word:?}");

    // A range over a line break gives a rectangle per line.
    let para = chapter.text.find("Paragraph 2.").unwrap();
    let long = para..para + 150;
    assert!(chapter.range_rects(0, long).len() >= 2);
    // Off the text, the nearest line still answers.
    assert!(chapter.offset_at(0, 5.0, 5.0).is_some());
    // The text's box holds the word; its paragraph holds it too, whole.
    let page = chapter.text_box(0).unwrap();
    assert!(page.contains(r.x, r.y + r.h / 2.0) && page.contains(r.x + r.w, r.y + r.h / 2.0));
    assert!(!page.contains(1.0, r.y));
    let par = chapter.paragraph_at(at);
    assert!(par.start <= at && at < par.end);
    assert!(!chapter.slice(par.clone()).contains('\n'));
    assert_eq!(chapter.slice(par.clone()).trim(), chapter.slice(par));
    let sentence = chapter.slice(chapter.sentence_at(at));
    assert!(sentence.starts_with("The keeper climbed"), "{sentence}");
    assert!(sentence.ends_with("every turn."), "{sentence}");
}
