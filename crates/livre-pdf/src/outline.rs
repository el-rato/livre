//! The document outline (PDF "bookmarks"), flattened for the contents panel.

use std::collections::{HashMap, HashSet};

use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{Dict, Object, ObjectIdentifier};

use crate::OutlineEntry;
use crate::text;

/// Guards against malformed files: outlines that loop or never end.
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 32;

pub fn read(pdf: &Pdf) -> Vec<OutlineEntry> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(first) = root
        .get::<Dict<'_>>("Outlines")
        .and_then(|o| o.get::<Dict<'_>>("First"))
    else {
        return Vec::new();
    };
    let pages: HashMap<ObjectIdentifier, usize> = pdf
        .pages()
        .iter()
        .enumerate()
        .filter_map(|(i, p)| Some((p.raw().obj_id()?, i)))
        .collect();
    let mut walk = Walk {
        root,
        pages,
        page_count: pdf.pages().len(),
        named: None,
        seen: HashSet::new(),
        out: Vec::new(),
    };
    walk.siblings(first, 0);
    walk.out
}

struct Walk<'a> {
    root: Dict<'a>,
    pages: HashMap<ObjectIdentifier, usize>,
    page_count: usize,
    /// Named destinations, gathered on first use.
    named: Option<HashMap<Vec<u8>, Object<'a>>>,
    seen: HashSet<ObjectIdentifier>,
    out: Vec<OutlineEntry>,
}

impl<'a> Walk<'a> {
    fn siblings(&mut self, first: Dict<'a>, depth: usize) {
        let mut item = Some(first);
        while let Some(dict) = item {
            if self.out.len() >= MAX_ENTRIES || depth > MAX_DEPTH {
                return;
            }
            if let Some(id) = dict.obj_id()
                && !self.seen.insert(id)
            {
                return; // a loop
            }
            let title = dict
                .get::<hayro::hayro_syntax::object::String<'_>>("Title")
                .and_then(|t| text::decode_clean(t.as_bytes()))
                .unwrap_or_else(|| "Untitled".into());
            let page = self.item_page(&dict);
            self.out.push(OutlineEntry { title, depth, page });
            if let Some(child) = dict.get::<Dict<'a>>("First") {
                self.siblings(child, depth + 1);
            }
            item = dict.get::<Dict<'a>>("Next");
        }
    }

    fn item_page(&mut self, item: &Dict<'a>) -> Option<usize> {
        if let Some(dest) = item.get::<Object<'a>>("Dest") {
            return self.dest_page(dest, 0);
        }
        let action = item.get::<Dict<'a>>("A")?;
        let kind = action.get::<hayro::hayro_syntax::object::Name<'_>>("S")?;
        if kind.as_str() != "GoTo" {
            return None;
        }
        self.dest_page(action.get::<Object<'a>>("D")?, 0)
    }

    /// The page a destination points at: an explicit `[page /Fit ...]`
    /// array, a dictionary holding one under `/D`, or a name to look up.
    fn dest_page(&mut self, dest: Object<'a>, hops: u8) -> Option<usize> {
        if hops > 4 {
            return None;
        }
        match dest {
            Object::Array(array) => {
                let target = array.raw_iter().next()?;
                if let Some(r) = target.as_obj_ref() {
                    return self.pages.get(&ObjectIdentifier::from(r)).copied();
                }
                // Some writers put a page number where the reference goes.
                let n = array.iter::<Object<'a>>().next()?.into_number()?.as_i64();
                usize::try_from(n).ok().filter(|&n| n < self.page_count)
            }
            Object::Dict(dict) => self.dest_page(dict.get::<Object<'a>>("D")?, hops + 1),
            Object::Name(name) => self.named_page(name.as_ref(), hops),
            Object::String(s) => self.named_page(s.as_bytes(), hops),
            _ => None,
        }
    }

    fn named_page(&mut self, name: &[u8], hops: u8) -> Option<usize> {
        if self.named.is_none() {
            self.named = Some(named_destinations(&self.root));
        }
        let dest = self.named.as_ref()?.get(name)?.clone();
        self.dest_page(dest, hops + 1)
    }
}

/// Named destinations from the PDF 1.1 `/Dests` dictionary and the
/// `/Names /Dests` name tree.
fn named_destinations<'a>(root: &Dict<'a>) -> HashMap<Vec<u8>, Object<'a>> {
    let mut out = HashMap::new();
    if let Some(dests) = root.get::<Dict<'a>>("Dests") {
        for key in dests.keys() {
            if let Some(value) = dests.get::<Object<'a>>(key.as_ref()) {
                out.insert(key.as_ref().to_vec(), value);
            }
        }
    }
    if let Some(tree) = root
        .get::<Dict<'a>>("Names")
        .and_then(|n| n.get::<Dict<'a>>("Dests"))
    {
        let mut seen = HashSet::new();
        name_tree(tree, &mut out, &mut seen, 0);
    }
    out
}

fn name_tree<'a>(
    node: Dict<'a>,
    out: &mut HashMap<Vec<u8>, Object<'a>>,
    seen: &mut HashSet<ObjectIdentifier>,
    depth: usize,
) {
    if depth > MAX_DEPTH || out.len() > 100_000 {
        return;
    }
    if let Some(id) = node.obj_id()
        && !seen.insert(id)
    {
        return;
    }
    if let Some(names) = node.get::<hayro::hayro_syntax::object::Array<'a>>("Names") {
        let mut items = names.iter::<Object<'a>>();
        while let (Some(key), Some(value)) = (items.next(), items.next()) {
            if let Some(key) = key.into_string() {
                out.insert(key.as_bytes().to_vec(), value);
            }
        }
    }
    if let Some(kids) = node.get::<hayro::hayro_syntax::object::Array<'a>>("Kids") {
        for kid in kids.iter::<Dict<'a>>() {
            name_tree(kid, out, seen, depth + 1);
        }
    }
}
