//! A forgiving parser for the CSS subset books use.
//!
//! Supported selectors: type, `.class`, `#id`, `*`, `[attr]` / `[attr=value]` /
//! `[attr~=value]`, `:first-child`, and the descendant / child combinators.
//! Rules with anything else (other pseudo-classes, `+`, `~`) are dropped whole,
//! as are at-rules (`@media`, `@font-face`, ...). Nothing here ever fails: bad
//! input is skipped.

use crate::dom::Element;

#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    /// Lower-case property name.
    pub property: String,
    pub value: String,
    pub important: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub selector: Selector,
    pub declarations: Vec<Declaration>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq)]
enum AttrTest {
    Exists(String),
    Equals(String, String),
    Includes(String, String),
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrTest>,
    first_child: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Combinator {
    Descendant,
    Child,
}

/// A complex selector, stored right-to-left: `parts[0]` is the subject.
#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    parts: Vec<(Compound, Combinator)>,
}

/// One element on the path from the root to the element being styled.
pub struct PathEntry<'a> {
    pub element: &'a Element,
    pub is_first_child: bool,
}

impl Selector {
    /// (ids, classes + attributes + pseudo-classes, types).
    pub fn specificity(&self) -> (u32, u32, u32) {
        self.parts.iter().fold((0, 0, 0), |(a, b, c), (p, _)| {
            (
                a + p.id.is_some() as u32,
                b + p.classes.len() as u32 + p.attrs.len() as u32 + p.first_child as u32,
                c + p.tag.is_some() as u32,
            )
        })
    }

    /// Does this selector match the last element of `path`?
    pub fn matches(&self, path: &[PathEntry<'_>]) -> bool {
        let Some((subject, rest)) = path.split_last() else {
            return false;
        };
        let Some(((first, comb), others)) = self.parts.split_first() else {
            return false;
        };
        compound_matches(first, subject) && match_rest(others, *comb, rest)
    }
}

fn match_rest(
    parts: &[(Compound, Combinator)],
    comb: Combinator,
    ancestors: &[PathEntry<'_>],
) -> bool {
    let Some(((compound, next_comb), others)) = parts.split_first() else {
        return true;
    };
    match comb {
        Combinator::Child => match ancestors.split_last() {
            Some((parent, up)) => {
                compound_matches(compound, parent) && match_rest(others, *next_comb, up)
            }
            None => false,
        },
        Combinator::Descendant => (0..ancestors.len()).rev().any(|i| {
            compound_matches(compound, &ancestors[i])
                && match_rest(others, *next_comb, &ancestors[..i])
        }),
    }
}

fn compound_matches(c: &Compound, entry: &PathEntry<'_>) -> bool {
    let e = entry.element;
    if c.tag.as_deref().is_some_and(|t| t != e.tag) {
        return false;
    }
    if c.id.as_deref().is_some_and(|id| e.id() != Some(id)) {
        return false;
    }
    if c.first_child && !entry.is_first_child {
        return false;
    }
    if !c.classes.iter().all(|cls| e.classes().any(|x| x == cls)) {
        return false;
    }
    c.attrs.iter().all(|t| match t {
        AttrTest::Exists(name) => e.attr(name).is_some(),
        AttrTest::Equals(name, v) => e.attr(name) == Some(v.as_str()),
        AttrTest::Includes(name, v) => e
            .attr(name)
            .is_some_and(|a| a.split_whitespace().any(|w| w == v)),
    })
}

fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Parse a stylesheet (the contents of a `.css` file or a `<style>` element).
pub fn parse_stylesheet(src: &str) -> Stylesheet {
    let src = strip_comments(src);
    let bytes = src.as_bytes();
    let mut rules = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // Skip whitespace and stray semicolons.
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b';') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'@' {
            i = skip_at_rule(bytes, i);
            continue;
        }
        let Some(open) = src[i..].find('{').map(|o| i + o) else {
            break;
        };
        let close = match_block(bytes, open);
        let prelude = &src[i..open];
        let body = &src[open + 1..close.min(src.len())];
        let declarations = parse_declarations(body);
        if !declarations.is_empty() {
            for sel in prelude.split(',') {
                if let Some(selector) = parse_selector(sel.trim()) {
                    rules.push(Rule {
                        selector,
                        declarations: declarations.clone(),
                    });
                }
            }
        }
        i = close + 1;
    }
    Stylesheet { rules }
}

/// Index of the `}` matching the `{` at `open` (or the end of input).
fn match_block(bytes: &[u8], open: usize) -> usize {
    let mut depth = 0;
    let mut quote: Option<u8> = None;
    for (j, &b) in bytes.iter().enumerate().skip(open) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return j;
                    }
                }
                _ => {}
            },
        }
    }
    bytes.len()
}

fn skip_at_rule(bytes: &[u8], start: usize) -> usize {
    for j in start..bytes.len() {
        match bytes[j] {
            b';' => return j + 1,
            b'{' => return match_block(bytes, j) + 1,
            _ => {}
        }
    }
    bytes.len()
}

/// Parse `prop: value; prop2: value2 !important` (a rule body or a `style` attribute).
pub fn parse_declarations(body: &str) -> Vec<Declaration> {
    body.split(';')
        .filter_map(|decl| {
            let (prop, value) = decl.split_once(':')?;
            let property = prop.trim().to_ascii_lowercase();
            let mut value = value.trim();
            let important = match value.to_ascii_lowercase().rfind("!important") {
                Some(pos) => {
                    value = value[..pos].trim();
                    true
                }
                None => false,
            };
            (!property.is_empty() && !value.is_empty()).then(|| Declaration {
                property,
                value: value.to_string(),
                important,
            })
        })
        .collect()
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_' || c as u32 > 0x7f
}

fn parse_selector(src: &str) -> Option<Selector> {
    if src.is_empty() {
        return None;
    }
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut compounds: Vec<(Compound, Combinator)> = Vec::new();
    let mut pending = Combinator::Descendant;

    let read_ident = |i: &mut usize| -> String {
        let start = *i;
        while *i < chars.len() && (is_ident_char(chars[*i]) || chars[*i] == '\\') {
            *i += 1;
        }
        chars[start..*i].iter().collect::<String>()
    };

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '>' {
            pending = Combinator::Child;
            i += 1;
            continue;
        }
        if c == '+' || c == '~' {
            return None;
        }
        let mut compound = Compound::default();
        let mut any = false;
        while i < chars.len() {
            let c = chars[i];
            if c == '*' {
                i += 1;
                any = true;
            } else if is_ident_char(c) {
                // Type selectors may carry a namespace prefix (`epub|type`) – unsupported.
                compound.tag = Some(read_ident(&mut i).to_ascii_lowercase());
                any = true;
            } else if c == '.' {
                i += 1;
                compound.classes.push(read_ident(&mut i));
                any = true;
            } else if c == '#' {
                i += 1;
                compound.id = Some(read_ident(&mut i));
                any = true;
            } else if c == '[' {
                let end = chars[i..].iter().position(|&x| x == ']')? + i;
                let inner: String = chars[i + 1..end].iter().collect();
                compound.attrs.push(parse_attr_test(&inner)?);
                i = end + 1;
                any = true;
            } else if c == ':' {
                i += 1;
                if chars.get(i) == Some(&':') {
                    return None; // pseudo-elements (::first-letter) unsupported
                }
                match read_ident(&mut i).to_ascii_lowercase().as_str() {
                    "first-child" => compound.first_child = true,
                    _ => return None,
                }
                any = true;
            } else {
                break;
            }
        }
        if !any {
            return None;
        }
        compounds.push((compound, pending));
        pending = Combinator::Descendant;
    }
    if compounds.is_empty() {
        return None;
    }
    // Store right-to-left; each entry's combinator links it to the entry on its left.
    let n = compounds.len();
    let mut parts = Vec::with_capacity(n);
    for idx in (0..n).rev() {
        let comb = if idx > 0 {
            compounds[idx].1
        } else {
            Combinator::Descendant
        };
        parts.push((compounds[idx].0.clone(), comb));
    }
    Some(Selector { parts })
}

fn parse_attr_test(inner: &str) -> Option<AttrTest> {
    let unquote = |v: &str| v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
    let name_of = |n: &str| {
        let n = n.trim();
        let n = n.rsplit('|').next().unwrap_or(n);
        n.rsplit(':').next().unwrap_or(n).to_ascii_lowercase()
    };
    if let Some((n, v)) = inner.split_once("~=") {
        Some(AttrTest::Includes(name_of(n), unquote(v)))
    } else if let Some((n, v)) = inner.split_once('=') {
        if n.ends_with(['^', '$', '*', '|']) {
            return None;
        }
        Some(AttrTest::Equals(name_of(n), unquote(v)))
    } else {
        Some(AttrTest::Exists(name_of(inner)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse;

    fn path<'a>(chain: &[&'a Element]) -> Vec<PathEntry<'a>> {
        chain
            .iter()
            .map(|e| PathEntry {
                element: e,
                is_first_child: false,
            })
            .collect()
    }

    #[test]
    fn parses_rules_and_skips_at_rules_and_comments() {
        let sheet = parse_stylesheet(
            "@charset \"utf-8\"; /* c { x: y } */ @media print { p { color: red } }
             @font-face { font-family: X; src: url(a.ttf) }
             p, .x > em { text-indent: 1em; font-weight: bold !important }
             a:hover { color: blue } h1 + p { margin: 0 } div::first-letter { x: y }",
        );
        assert_eq!(sheet.rules.len(), 2);
        assert_eq!(sheet.rules[0].declarations[1].property, "font-weight");
        assert!(sheet.rules[0].declarations[1].important);
        assert_eq!(sheet.rules[0].declarations[1].value, "bold");
    }

    #[test]
    fn matching_and_specificity() {
        let root = parse(
            r#"<html><body><div class="chapter"><p id="first" class="noindent">x</p></div><blockquote><div><p>y</p></div></blockquote></body></html>"#,
        );
        let body = root.find("body").unwrap();
        let div = body.find("div").unwrap();
        let p = div.find("p").unwrap();
        let p_path = path(&[&root, body, div, p]);

        let sel = |s: &str| parse_selector(s).unwrap();
        assert!(sel("p").matches(&p_path));
        assert!(sel("div.chapter p").matches(&p_path));
        assert!(sel("body > div > p.noindent").matches(&p_path));
        assert!(sel("#first").matches(&p_path));
        assert!(sel("[class~=noindent]").matches(&p_path));
        assert!(!sel("body > p").matches(&p_path));
        assert!(!sel("blockquote p").matches(&p_path));
        assert_eq!(sel("div.chapter p#first").specificity(), (1, 1, 2));

        let bq = body.find("blockquote").unwrap();
        let inner_div = bq.find("div").unwrap();
        let p2 = inner_div.find("p").unwrap();
        assert!(sel("blockquote p").matches(&path(&[&root, body, bq, inner_div, p2])));
    }

    #[test]
    fn style_attribute_declarations() {
        let d = parse_declarations("margin-top: 2em ; ; text-align:center");
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].value, "center");
    }
}
