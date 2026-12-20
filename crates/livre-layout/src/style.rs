//! The style cascade: user-agent sheet → book sheets → `style` attributes,
//! with `!important`, specificity and source order, plus inheritance.
//!
//! Colors and publisher line heights are deliberately ignored: themes and the
//! reader's own settings own those.

use crate::css::{Declaration, PathEntry, Stylesheet, parse_declarations, parse_stylesheet};

/// Default styles for HTML elements, tuned for books.
pub const UA_CSS: &str = r#"
html, body, div, p, h1, h2, h3, h4, h5, h6, blockquote, ul, ol, li, section, article,
header, footer, nav, figure, figcaption, aside, main, pre, hr, table, thead, tbody, tfoot,
tr, caption, dl, dt, dd, address, center, hgroup, details, summary, fieldset, form { display: block }
head, script, style, title, meta, link, template, noscript { display: none }
li { display: list-item }
p { margin: 0.6em 0 }
h1 { font-size: 1.7em; font-weight: bold; margin: 1.4em 0 0.8em }
h2 { font-size: 1.4em; font-weight: bold; margin: 1.3em 0 0.7em }
h3 { font-size: 1.2em; font-weight: bold; margin: 1.2em 0 0.6em }
h4 { font-size: 1em; font-weight: bold; margin: 1.1em 0 0.5em }
h5 { font-size: 0.9em; font-weight: bold; margin: 1em 0 0.5em }
h6 { font-size: 0.85em; font-weight: bold; margin: 1em 0 0.5em }
blockquote { margin: 1em 2em }
figure { margin: 1em 0 }
ul, ol { margin: 0.8em 0; padding-left: 1.8em }
li ul, li ol { margin: 0 }
dd { margin-left: 2em }
em, i, cite, var, dfn, address { font-style: italic }
strong, b, th { font-weight: bold }
small { font-size: 0.83em }
sup { vertical-align: super; font-size: 0.75em }
sub { vertical-align: sub; font-size: 0.75em }
code, kbd, samp, tt, pre { font-family: monospace }
pre { white-space: pre; margin: 1em 0 }
center, figcaption, caption { text-align: center }
figcaption { font-size: 0.9em }
hr { margin: 1.2em 0 }
td, th { padding-right: 0.6em }
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    ListItem,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Start,
    Center,
    End,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    None,
    Upper,
    Lower,
    Capitalize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VAlign {
    Baseline,
    Super,
    Sub,
}

/// A length that may depend on the containing block's width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Len {
    Px(f32),
    Percent(f32),
    Auto,
}

impl Len {
    pub fn resolve(self, container: f32) -> f32 {
        match self {
            Len::Px(v) => v,
            Len::Percent(p) => container * p / 100.0,
            Len::Auto => 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    // Inherited.
    pub font_family: String,
    pub font_size: f32,
    pub font_weight: f32,
    pub italic: bool,
    pub small_caps: bool,
    pub text_align: TextAlign,
    pub text_indent: Len,
    pub letter_spacing: f32,
    pub transform: Transform,
    pub preserve_whitespace: bool,
    pub link: bool,
    pub underline: bool,
    // Not inherited.
    pub display: Display,
    pub margin: [Len; 4], // top, right, bottom, left
    pub padding: [Len; 4],
    pub break_before: bool,
    pub break_after: bool,
    pub valign: VAlign,
    pub width: Len,
    pub max_width: Len,
    pub height: Len,
}

impl ComputedStyle {
    /// The root style. `base_size` is the reader's chosen body text size in px.
    pub fn root(base_size: f32, family: &str) -> Self {
        Self {
            font_family: family.to_string(),
            font_size: base_size,
            font_weight: 400.0,
            italic: false,
            small_caps: false,
            text_align: TextAlign::Start,
            text_indent: Len::Px(0.0),
            letter_spacing: 0.0,
            transform: Transform::None,
            preserve_whitespace: false,
            link: false,
            underline: false,
            display: Display::Block,
            margin: [Len::Px(0.0); 4],
            padding: [Len::Px(0.0); 4],
            break_before: false,
            break_after: false,
            valign: VAlign::Baseline,
            width: Len::Auto,
            max_width: Len::Auto,
            height: Len::Auto,
        }
    }

    /// Start a child's style: inherited properties copied, the rest reset.
    fn inherit(&self) -> Self {
        let mut s = Self::root(self.font_size, &self.font_family);
        s.font_weight = self.font_weight;
        s.italic = self.italic;
        s.small_caps = self.small_caps;
        s.text_align = self.text_align;
        s.text_indent = self.text_indent;
        s.letter_spacing = self.letter_spacing;
        s.transform = self.transform;
        s.preserve_whitespace = self.preserve_whitespace;
        s.link = self.link;
        s.underline = self.underline;
        s.display = Display::Inline;
        s
    }
}

/// Cascade order: (important, origin rank, specificity, source order).
type Priority = (bool, u32, (u32, u32, u32), usize);

/// All stylesheets that apply to one chapter, in cascade order.
pub struct Cascade {
    sheets: Vec<Stylesheet>,
    /// Publisher px/pt sizes are scaled by this so the reader's size setting
    /// still applies to books that use absolute units (`reader size / 16`).
    pub size_scale: f32,
    pub root_size: f32,
}

impl Cascade {
    pub fn new(book_sheets: Vec<Stylesheet>, root_size: f32) -> Self {
        let mut sheets = vec![parse_stylesheet(UA_CSS)];
        sheets.extend(book_sheets);
        Self {
            sheets,
            size_scale: root_size / 16.0,
            root_size,
        }
    }

    /// Compute the style of the last element in `path`.
    pub fn compute(&self, path: &[PathEntry<'_>], parent: &ComputedStyle) -> ComputedStyle {
        let element = path.last().expect("non-empty path").element;
        // (important, origin rank, specificity, order) for stable sorting.
        let mut matched: Vec<(Priority, &Declaration)> = Vec::new();
        let mut order = 0usize;
        for (rank, sheet) in self.sheets.iter().enumerate() {
            for rule in &sheet.rules {
                order += 1;
                if rule.selector.matches(path) {
                    let spec = rule.selector.specificity();
                    for d in &rule.declarations {
                        matched.push(((d.important, rank.min(1) as u32, spec, order), d));
                    }
                }
            }
        }
        let inline = element
            .attr("style")
            .map(parse_declarations)
            .unwrap_or_default();
        for d in &inline {
            order += 1;
            matched.push(((d.important, 2, (1, 0, 0), order), d));
        }
        matched.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut style = parent.inherit();
        if element.attr("hidden").is_some() {
            style.display = Display::None;
        }
        // font-size first: em-based lengths below depend on it.
        for (_, d) in matched.iter().filter(|(_, d)| d.property == "font-size") {
            if let Some(size) = self.font_size(&d.value, parent.font_size) {
                style.font_size = size;
            }
        }
        for (_, d) in &matched {
            self.apply(&mut style, parent, d);
        }
        if element.tag == "a" && element.attr("href").is_some() {
            style.link = true;
        }
        style
    }

    fn font_size(&self, value: &str, parent: f32) -> Option<f32> {
        let v = value.trim().to_ascii_lowercase();
        let keyword = match v.as_str() {
            "xx-small" => Some(0.6),
            "x-small" => Some(0.75),
            "small" => Some(0.89),
            "medium" => Some(1.0),
            "large" => Some(1.2),
            "x-large" => Some(1.5),
            "xx-large" => Some(2.0),
            "smaller" => return Some(parent * 0.83),
            "larger" => return Some(parent * 1.2),
            _ => None,
        };
        if let Some(k) = keyword {
            return Some(self.root_size * k);
        }
        match self.length(&v, parent)? {
            Len::Px(px) => Some(px.clamp(4.0, 400.0)),
            Len::Percent(p) => Some(parent * p / 100.0),
            Len::Auto => None,
        }
    }

    /// Parse a CSS length relative to `em` (the element's font size).
    fn length(&self, value: &str, em: f32) -> Option<Len> {
        let v = value.trim().to_ascii_lowercase();
        if v == "auto" {
            return Some(Len::Auto);
        }
        let split = v
            .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
            .unwrap_or(v.len());
        let (num, unit) = v.split_at(split);
        let n: f32 = num.parse().ok()?;
        let s = self.size_scale;
        Some(match unit.trim() {
            "" if n == 0.0 => Len::Px(0.0),
            "" => Len::Px(n * em), // unitless: treat as em (lenient)
            "px" => Len::Px(n * s),
            "pt" => Len::Px(n * 4.0 / 3.0 * s),
            "pc" => Len::Px(n * 16.0 * s),
            "in" => Len::Px(n * 96.0 * s),
            "cm" => Len::Px(n * 96.0 / 2.54 * s),
            "mm" => Len::Px(n * 96.0 / 25.4 * s),
            "em" => Len::Px(n * em),
            "rem" => Len::Px(n * self.root_size),
            "ex" | "ch" => Len::Px(n * em * 0.5),
            "%" => Len::Percent(n),
            "vw" | "vh" => Len::Percent(n),
            _ => return None,
        })
    }

    fn box_sides(&self, value: &str, em: f32) -> Option<[Len; 4]> {
        let parts: Vec<Len> = value
            .split_whitespace()
            .map(|p| self.length(p, em))
            .collect::<Option<_>>()?;
        Some(match parts.as_slice() {
            [a] => [*a; 4],
            [v, h] => [*v, *h, *v, *h],
            [t, h, b] => [*t, *h, *b, *h],
            [t, r, b, l, ..] => [*t, *r, *b, *l],
            [] => return None,
        })
    }

    fn apply(&self, s: &mut ComputedStyle, parent: &ComputedStyle, d: &Declaration) {
        let em = s.font_size;
        let v = d.value.trim();
        let lower = v.to_ascii_lowercase();
        let side = |name: &str| match name {
            "top" => Some(0),
            "right" => Some(1),
            "bottom" => Some(2),
            "left" => Some(3),
            _ => None,
        };
        match d.property.as_str() {
            "display" => {
                s.display = match lower.as_str() {
                    "none" => Display::None,
                    "inline" | "inline-block" => Display::Inline,
                    "list-item" => Display::ListItem,
                    _ => Display::Block, // block, table, table-row, flex, ...
                }
            }
            "font-family" => s.font_family = v.to_string(),
            "font-weight" => {
                s.font_weight = match lower.as_str() {
                    "normal" => 400.0,
                    "bold" => 700.0,
                    "bolder" => (parent.font_weight + 300.0).min(900.0),
                    "lighter" => (parent.font_weight - 300.0).max(100.0),
                    n => n.parse().unwrap_or(s.font_weight),
                }
            }
            "font-style" => s.italic = lower == "italic" || lower == "oblique",
            "font-variant" | "font-variant-caps" => s.small_caps = lower.contains("small-caps"),
            "font" => {
                // Shorthand: only pick up style and weight keywords.
                for word in lower.split_whitespace() {
                    match word {
                        "italic" | "oblique" => s.italic = true,
                        "bold" => s.font_weight = 700.0,
                        "small-caps" => s.small_caps = true,
                        _ => {}
                    }
                }
            }
            "text-align" => {
                s.text_align = match lower.as_str() {
                    "center" => TextAlign::Center,
                    "right" | "end" => TextAlign::End,
                    "justify" => TextAlign::Justify,
                    _ => TextAlign::Start,
                }
            }
            "text-indent" => {
                if let Some(l) = self.length(v, em) {
                    s.text_indent = l;
                }
            }
            "letter-spacing" => {
                s.letter_spacing = match self.length(v, em) {
                    Some(Len::Px(px)) => px,
                    _ => 0.0,
                }
            }
            "text-transform" => {
                s.transform = match lower.as_str() {
                    "uppercase" => Transform::Upper,
                    "lowercase" => Transform::Lower,
                    "capitalize" => Transform::Capitalize,
                    _ => Transform::None,
                }
            }
            "text-decoration" | "text-decoration-line" => s.underline = lower.contains("underline"),
            "white-space" => s.preserve_whitespace = lower.starts_with("pre"),
            "vertical-align" => {
                s.valign = match lower.as_str() {
                    "super" | "top" | "text-top" => VAlign::Super,
                    "sub" | "bottom" | "text-bottom" => VAlign::Sub,
                    _ => VAlign::Baseline,
                }
            }
            "margin" => {
                if let Some(m) = self.box_sides(v, em) {
                    s.margin = m;
                }
            }
            "padding" => {
                if let Some(p) = self.box_sides(v, em) {
                    s.padding = p;
                }
            }
            "page-break-before" | "break-before" => {
                s.break_before = matches!(
                    lower.as_str(),
                    "always" | "page" | "left" | "right" | "recto" | "verso"
                )
            }
            "page-break-after" | "break-after" => {
                s.break_after = matches!(
                    lower.as_str(),
                    "always" | "page" | "left" | "right" | "recto" | "verso"
                )
            }
            "width" => s.width = self.length(v, em).unwrap_or(Len::Auto),
            "max-width" => s.max_width = self.length(v, em).unwrap_or(Len::Auto),
            "height" => s.height = self.length(v, em).unwrap_or(Len::Auto),
            p => {
                if let Some(rest) = p.strip_prefix("margin-")
                    && let (Some(i), Some(l)) = (side(rest), self.length(v, em))
                {
                    s.margin[i] = l;
                } else if let Some(rest) = p.strip_prefix("padding-")
                    && let (Some(i), Some(l)) = (side(rest), self.length(v, em))
                {
                    s.padding[i] = l;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse;

    #[test]
    fn cascade_order_inheritance_and_units() {
        let root = parse(
            r#"<html><body><p class="x" style="text-align: right">a <em>b</em></p></body></html>"#,
        );
        let body = root.find("body").unwrap();
        let p = body.find("p").unwrap();
        let em_el = p.find("em").unwrap();
        let sheet = parse_stylesheet(
            "p { text-indent: 2em; font-size: 12pt; text-align: center }
             .x { font-weight: bold } body p { margin-top: 0 !important } p { margin: 3em }",
        );
        let cascade = Cascade::new(vec![sheet], 20.0);
        let rootstyle = ComputedStyle::root(20.0, "serif");
        let entry = |e| PathEntry {
            element: e,
            is_first_child: true,
        };
        let s_html = cascade.compute(&[entry(&root)], &rootstyle);
        let s_body = cascade.compute(&[entry(&root), entry(body)], &s_html);
        let s_p = cascade.compute(&[entry(&root), entry(body), entry(p)], &s_body);

        assert_eq!(s_p.display, Display::Block);
        assert_eq!(s_p.font_size, 20.0); // 12pt = 16px, scaled by 20/16
        assert_eq!(s_p.text_indent, Len::Px(40.0));
        assert_eq!(s_p.font_weight, 700.0);
        assert_eq!(s_p.text_align, TextAlign::End); // inline style wins
        assert_eq!(s_p.margin[0], Len::Px(0.0)); // !important wins over later rule
        assert_eq!(s_p.margin[2], Len::Px(60.0));

        let s_em = cascade.compute(&[entry(&root), entry(body), entry(p), entry(em_el)], &s_p);
        assert!(s_em.italic);
        assert_eq!(s_em.display, Display::Inline);
        assert_eq!(s_em.font_weight, 700.0); // inherited
        assert_eq!(s_em.margin[2], Len::Px(0.0)); // not inherited
    }
}
