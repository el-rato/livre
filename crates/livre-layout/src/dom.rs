//! A small owned DOM for book chapters.
//!
//! Chapters are XHTML, so they are parsed as XML first (exact, and handles
//! self-closing tags like `<a id="x"/>` that an HTML parser would misread).
//! Documents that are not well-formed XML fall back to html5ever.

use quick_xml::Reader;
use quick_xml::escape::resolve_html5_entity;
use quick_xml::events::{BytesStart, Event};

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Element(Element),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    /// Lower-case local name (`p`, `img`, ...). Namespace prefixes are dropped.
    pub tag: String,
    /// Attributes by lower-case local name (`epub:type` becomes `type`).
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn id(&self) -> Option<&str> {
        self.attr("id").filter(|v| !v.is_empty())
    }

    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or("").split_whitespace()
    }

    /// First descendant element with this tag (depth-first).
    pub fn find(&self, tag: &str) -> Option<&Element> {
        for child in &self.children {
            if let Node::Element(e) = child {
                if e.tag == tag {
                    return Some(e);
                }
                if let Some(found) = e.find(tag) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// All descendant elements with this tag, in document order.
    pub fn find_all<'a>(&'a self, tag: &str, out: &mut Vec<&'a Element>) {
        for child in &self.children {
            if let Node::Element(e) = child {
                if e.tag == tag {
                    out.push(e);
                }
                e.find_all(tag, out);
            }
        }
    }
}

/// Parse a chapter into its root element (normally `<html>`).
pub fn parse(source: &str) -> Element {
    parse_xml(source).unwrap_or_else(|| parse_html(source))
}

fn local(name: &[u8]) -> String {
    let name = match name.iter().rposition(|&b| b == b':') {
        Some(i) => &name[i + 1..],
        None => name,
    };
    String::from_utf8_lossy(name).to_ascii_lowercase()
}

fn xml_element(e: &BytesStart<'_>) -> Element {
    let attrs = e
        .attributes()
        .flatten()
        .filter_map(|a| {
            let value = a.unescape_value_with(resolve_html5_entity).ok()?;
            Some((local(a.key.as_ref()), value.into_owned()))
        })
        .collect();
    Element {
        tag: local(e.name().as_ref()),
        attrs,
        children: Vec::new(),
    }
}

fn parse_xml(source: &str) -> Option<Element> {
    let mut reader = Reader::from_str(source);
    let mut stack: Vec<Element> = vec![Element {
        tag: "#document".into(),
        ..Default::default()
    }];

    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => stack.push(xml_element(&e)),
            Event::Empty(e) => {
                let el = xml_element(&e);
                stack.last_mut()?.children.push(Node::Element(el));
            }
            Event::End(e) => {
                let el = stack.pop()?;
                if el.tag != local(e.name().as_ref()) || stack.is_empty() {
                    return None;
                }
                stack.last_mut()?.children.push(Node::Element(el));
            }
            Event::Text(t) => {
                let text = t.unescape_with(resolve_html5_entity).ok()?;
                push_text(stack.last_mut()?, &text);
            }
            Event::CData(t) => {
                let text = String::from_utf8_lossy(&t).into_owned();
                push_text(stack.last_mut()?, &text);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if stack.len() != 1 {
        return None;
    }
    let doc = stack.pop()?;
    doc.children.into_iter().find_map(|n| match n {
        Node::Element(e) => Some(e),
        Node::Text(_) => None,
    })
}

fn push_text(parent: &mut Element, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Node::Text(prev)) = parent.children.last_mut() {
        prev.push_str(text);
    } else {
        parent.children.push(Node::Text(text.to_string()));
    }
}

fn parse_html(source: &str) -> Element {
    use html5ever::tendril::TendrilSink;
    use markup5ever_rcdom::{Handle, NodeData, RcDom};

    fn convert(handle: &Handle, out: &mut Element) {
        for child in handle.children.borrow().iter() {
            match &child.data {
                NodeData::Element { name, attrs, .. } => {
                    let mut el = Element {
                        tag: name.local.to_string().to_ascii_lowercase(),
                        attrs: attrs
                            .borrow()
                            .iter()
                            .map(|a| {
                                (
                                    a.name.local.to_string().to_ascii_lowercase(),
                                    a.value.to_string(),
                                )
                            })
                            .collect(),
                        children: Vec::new(),
                    };
                    convert(child, &mut el);
                    out.children.push(Node::Element(el));
                }
                NodeData::Text { contents } => push_text(out, &contents.borrow()),
                _ => {}
            }
        }
    }

    let dom = html5ever::parse_document(RcDom::default(), Default::default())
        .from_utf8()
        .one(source.as_bytes());
    let mut doc = Element::default();
    convert(&dom.document, &mut doc);
    doc.children
        .into_iter()
        .find_map(|n| match n {
            Node::Element(e) if e.tag == "html" => Some(e),
            _ => None,
        })
        .unwrap_or_else(|| Element {
            tag: "html".into(),
            ..Default::default()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xhtml_with_entities_and_self_closing_tags() {
        let root = parse(
            r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="x">
<body><p class="a b">Hi&nbsp;there <a id="n1"/>&amp; <em>you</em></p><aside epub:type="footnote"/></body></html>"#,
        );
        assert_eq!(root.tag, "html");
        let p = root.find("p").unwrap();
        assert_eq!(p.classes().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(p.children[0], Node::Text("Hi\u{a0}there ".into()));
        assert!(
            matches!(&p.children[1], Node::Element(a) if a.id() == Some("n1") && a.children.is_empty())
        );
        assert_eq!(root.find("aside").unwrap().attr("type"), Some("footnote"));
    }

    #[test]
    fn malformed_markup_falls_back_to_html() {
        let root = parse("<html><body><p>One<p>Two <br> three</body></html>");
        let mut ps = Vec::new();
        root.find_all("p", &mut ps);
        assert_eq!(ps.len(), 2);
        assert!(root.find("br").is_some());
    }
}
