use super::format;
use crate::revisions::{Edits, escape_xml, text_element};
use crate::xml_util::{W_NS, attr_w, child_w, is_w};
use roxmltree::{Document, Node, NodeId};
use std::collections::HashMap;
use std::ops::Range;

pub(super) enum Input<'a> {
    Text(&'a str),
    Field(usize),
}

pub(super) struct Field<'a> {
    pub input: Vec<Input<'a>>,
    pub span: Range<usize>,
    pub parent: Option<usize>,
    pub owner: Option<Node<'a, 'a>>,
    pub cached: String,
    marker: Node<'a, 'a>,
    first_text: Option<Node<'a, 'a>>,
    event_start: usize,
    event_end: usize,
    simple: bool,
    separate: bool,
    objects_in_cache: bool,
}

impl<'a> Field<'a> {
    fn new(node: Node<'a, 'a>, start: usize, parent: Option<usize>, simple: bool) -> Self {
        Self {
            input: if simple {
                attr_w(node, "instr").map(Input::Text).into_iter().collect()
            } else {
                Vec::new()
            },
            span: node.range(),
            parent,
            owner: node.ancestors().find(|n| is_w(*n, "tc")),
            cached: String::new(),
            marker: node,
            first_text: None,
            event_start: start,
            event_end: start,
            simple,
            separate: simple,
            objects_in_cache: false,
        }
    }

    pub fn has_cache(&self) -> bool {
        !self.cached.trim().is_empty() || self.objects_in_cache
    }

    pub fn dirty(&self) -> bool {
        matches!(attr_w(self.marker, "dirty"), Some("1" | "true" | "on"))
    }

    /// Complex TOC fields saved by Word with an explicit `separate` marker and
    /// without `w:dirty="true"` carry a frozen result even when that result is
    /// empty, so Word keeps them blank until explicitly refreshed.
    pub fn has_saved_toc_cache(&self) -> bool {
        self.has_cache() || (!self.simple && self.separate
            && (!self.dirty() || is_gallery_toc(self.marker)))
    }

    pub fn locked(&self) -> bool {
        matches!(attr_w(self.marker, "fldLock"), Some("1" | "true" | "on"))
    }

    pub fn russian(&self, default: bool) -> bool {
        let lang_in = |parent, properties| {
            child_w(parent, properties)
                .and_then(|prop| child_w(prop, "lang"))
                .and_then(|lang| attr_w(lang, "val"))
        };
        self.first_text
            .unwrap_or(self.marker)
            .ancestors()
            .find_map(|n| {
                if is_w(n, "r") {
                    lang_in(n, "rPr")
                } else if is_w(n, "p") {
                    child_w(n, "pPr").and_then(|prop| lang_in(prop, "rPr"))
                } else {
                    None
                }
            })
            .map_or(default, format::is_russian)
    }

    fn result_properties(&self) -> Option<Node<'a, 'a>> {
        self.first_text?
            .ancestors()
            .find(|n| is_w(*n, "r"))
            .and_then(|run| child_w(run, "rPr"))
    }
}

/// A bibliography or other content control can also contain a TOC field.
/// Only the TOC gallery owns the visible cached contents of its control.
pub(super) fn is_gallery_toc(marker: Node) -> bool {
    marker
        .ancestors()
        .filter(|&n| is_w(n, "sdt"))
        .any(|sdt| {
            child_w(sdt, "sdtPr")
                .and_then(|pr| child_w(pr, "docPartObj"))
                .and_then(|obj| child_w(obj, "docPartGallery"))
                .and_then(|gallery| attr_w(gallery, "val"))
                .is_some_and(|name| name.eq_ignore_ascii_case("Table of Contents"))
        })
}

pub(super) fn hidden(node: Node<'_, '_>) -> bool {
    is_w(node, "del") || is_w(node, "moveFrom")
}

/// Collect plain inline bookmark text from visible runs. A range spanning
/// multiple paragraphs or containing a drawing needs structured content.
pub(super) fn inline_bookmarks(doc: &Document) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for p in doc.descendants().filter(|&n| is_w(n, "p") && !n.ancestors().any(hidden)) {
        let mut text = String::new();
        let mut ranges = HashMap::new();
        let mut skip = 0;
        let mut objects = 0usize;
        for n in p.descendants().skip(1).filter(|n| n.is_element()) {
            if n.range().start < skip {
                continue;
            }
            if hidden(n) || is_w(n, "p") || is_w(n, "rPr") {
                skip = n.range().end;
            } else if is_w(n, "bookmarkStart") {
                if let (Some(id), Some(name)) = (attr_w(n, "id"), attr_w(n, "name")) {
                    ranges.insert(id, (name, text.len(), objects));
                }
            } else if is_w(n, "bookmarkEnd") {
                if let Some((name, start, at)) = attr_w(n, "id").and_then(|id| ranges.remove(id))
                    && at == objects
                {
                    values.entry(name.to_lowercase()).or_insert_with(|| text[start..].to_owned());
                }
            } else if is_w(n, "t") {
                text.push_str(n.text().unwrap_or(""));
            } else if is_w(n, "noBreakHyphen") {
                text.push('\u{2011}');
            } else if is_w(n, "drawing") || is_w(n, "object") || is_w(n, "pict")
                || is_w(n, "br") || is_w(n, "tab") || is_w(n, "cr")
                || is_w(n, "sym") || is_w(n, "footnoteReference") || is_w(n, "endnoteReference")
                || n.tag_name().name() == "oMath"
            {
                objects += 1;
                skip = n.range().end;
            }
        }
    }
    values
}

#[derive(Default)]
pub(super) struct Story<'a> {
    pub fields: Vec<Field<'a>>,
    pub cells: HashMap<NodeId, Vec<usize>>,
    events: Vec<Node<'a, 'a>>,
}

impl<'a> Story<'a> {
    pub fn read(doc: &'a Document<'a>) -> Self {
        let mut result = Self::default();
        for paragraph in doc.descendants().filter(|n| is_w(*n, "p")) {
            if !paragraph.ancestors().any(hidden) {
                result.paragraph(paragraph);
            }
        }
        for (id, field) in result.fields.iter().enumerate() {
            if let Some(cell) = field.owner.filter(|_| field.parent.is_none()) {
                result.cells.entry(cell.id()).or_default().push(id);
            }
        }
        result
    }

    fn finish(&mut self, id: usize) {
        let Some(parent) = self.fields[id].parent else {
            return;
        };
        let (earlier, later) = self.fields.split_at_mut(id);
        let (parent, child) = (&mut earlier[parent], &later[0]);
        if parent.separate {
            parent.cached.push_str(&child.cached);
            parent.first_text = parent.first_text.or(child.first_text);
            parent.objects_in_cache |= child.objects_in_cache;
        } else {
            parent.input.push(Input::Field(id));
        }
    }

    fn paragraph(&mut self, paragraph: Node<'a, 'a>) {
        let (saved_fields, saved_events) = (self.fields.len(), self.events.len());
        let mut active: Vec<usize> = Vec::new();
        let mut skip_until = 0;
        for n in paragraph.descendants().skip(1).filter(|n| n.is_element()) {
            let at = n.range().start;
            if at < skip_until {
                continue;
            }
            while let Some(&id) = active.last() {
                if !self.fields[id].simple || self.fields[id].span.end > at {
                    break;
                }
                self.finish(id);
                active.pop();
            }
            if active.iter().any(|&id| {
                let field = &self.fields[id];
                field.simple && field.span.end <= at
            }) {
                self.fields.truncate(saved_fields);
                self.events.truncate(saved_events);
                return;
            }
            // A table in a drawing or a text box has its own paragraphs and field scopes.
            if hidden(n) || is_w(n, "p") || is_w(n, "rPr") {
                skip_until = n.range().end;
                continue;
            }
            let simple = is_w(n, "fldSimple");
            let marker = is_w(n, "fldChar")
                .then(|| attr_w(n, "fldCharType"))
                .flatten();
            if simple || marker == Some("begin") {
                if active.len() >= 64 {
                    self.fields.truncate(saved_fields);
                    self.events.truncate(saved_events);
                    return;
                }
                let id = self.fields.len();
                self.fields.push(Field::new(
                    n,
                    self.events.len(),
                    active.last().copied(),
                    simple,
                ));
                self.events.push(n);
                active.push(id);
                continue;
            }
            let Some(&id) = active.last() else { continue };
            let field = &mut self.fields[id];
            match marker {
                Some("separate") if !field.simple => {
                    field.separate = true;
                    self.events.push(n);
                }
                Some("end") if !field.simple => {
                    field.span.end = n.range().end;
                    field.event_end = self.events.len();
                    self.events.push(n);
                    active.pop();
                    self.finish(id);
                }
                _ if is_w(n, "instrText") || is_w(n, "delInstrText") => {
                    if !field.separate {
                        field.input.push(Input::Text(n.text().unwrap_or_default()));
                    }
                    self.events.push(n);
                }
                _ if is_w(n, "t") || is_w(n, "delText") => {
                    if field.separate {
                        field.first_text.get_or_insert(n);
                        field.cached.push_str(n.text().unwrap_or_default());
                    }
                    self.events.push(n);
                }
                _ if n.tag_name().namespace() == Some(W_NS)
                    && matches!(
                        n.tag_name().name(),
                        "drawing"
                            | "pict"
                            | "object"
                            | "sym"
                            | "tab"
                            | "br"
                            | "cr"
                            | "noBreakHyphen"
                            | "softHyphen"
                            | "footnoteReference"
                            | "endnoteReference"
                    ) =>
                {
                    field.objects_in_cache |= field.separate;
                    self.events.push(n);
                    skip_until = n.range().end;
                }
                _ => {}
            }
        }
        while let Some(id) = active.pop() {
            if !self.fields[id].simple {
                // Leave unmatched and cross-paragraph complex fields in their original form.
                self.fields.truncate(saved_fields);
                self.events.truncate(saved_events);
                return;
            }
            self.finish(id);
        }
    }

    pub fn replace(&self, id: usize, xml: &str, output: &str, edits: &mut Edits) {
        let text = if output.is_empty() {
            String::new()
        } else {
            text_element(output)
        };
        self.replace_xml(id, xml, &text, edits);
    }

    pub fn replace_xml(&self, id: usize, xml: &str, text: &str, edits: &mut Edits) {
        let f = &self.fields[id];
        if f.simple {
            edits.push((f.span.clone(), result_run(f, xml, text)));
            return;
        }
        let target = f.first_text.unwrap_or(self.events[f.event_end]).range();
        let mut skip_until = 0;
        for &node in &self.events[f.event_start..=f.event_end] {
            let range = node.range();
            if range.start < skip_until {
                continue;
            }
            let mut replacement = String::new();
            if range.start <= target.start && target.end <= range.end {
                replacement = if node.parent().is_some_and(|parent| is_w(parent, "r")) {
                    text.to_owned()
                } else {
                    result_run(f, xml, text)
                };
            }
            skip_until = range.end;
            edits.push((range, replacement));
        }
    }
}

fn result_run(field: &Field<'_>, xml: &str, text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut run = format!(r#"<dcf:r xmlns:dcf="{W_NS}""#);
    let properties = field.result_properties();
    if let Some(properties) = properties {
        for namespace in properties.namespaces() {
            match namespace.name() {
                Some("dcf" | "xml") => {}
                Some(prefix) => run.push_str(&format!(
                    r#" xmlns:{prefix}="{}""#,
                    escape_xml(namespace.uri())
                )),
                None => run.push_str(&format!(r#" xmlns="{}""#, escape_xml(namespace.uri()))),
            }
        }
    }
    run.push('>');
    if let Some(properties) = properties {
        run.push_str(&xml[properties.range()]);
    }
    run.push_str(text);
    run.push_str("</dcf:r>");
    run
}

#[derive(Clone, Copy, Default)]
pub(super) struct Statistics {
    pub words: usize,
    pub characters: usize,
}

impl Statistics {
    pub fn read(parts: &HashMap<String, Vec<u8>>) -> Self {
        let app = parts
            .get("docProps/app.xml")
            .and_then(|b| format::document(b));
        let count = |name| {
            app.as_ref()?
                .root_element()
                .children()
                .find(|n| n.is_element() && n.tag_name().name() == name)?
                .text()?
                .trim()
                .parse()
                .ok()
        };
        let words = count("Words");
        let characters = count("Characters");
        if let (Some(words), Some(characters)) = (words, characters) {
            return Self { words, characters };
        }
        let mut fallback = parts
            .get("word/document.xml")
            .and_then(|b| format::document(b))
            .map_or_else(Self::default, |doc| Self::from_body(&doc));
        fallback.words = words.unwrap_or(fallback.words);
        fallback.characters = characters.unwrap_or(fallback.characters);
        fallback
    }

    fn from_body(doc: &Document<'_>) -> Self {
        let mut excluded: Vec<_> = Story::read(doc)
            .fields
            .into_iter()
            .filter(|f| matches!(super::statement_head(f).as_str(), "NUMWORDS" | "NUMCHARS"))
            .map(|f| f.span)
            .collect();
        excluded.sort_unstable_by_key(|span| span.start);
        let mut count = Self::default();
        let mut text = String::new();
        for node in doc.descendants().filter(|n| n.is_element()) {
            if is_w(node, "p") {
                count.add_text(&text);
                text.clear();
            }
            let is_text = is_w(node, "t");
            if !(is_text || is_w(node, "tab") || is_w(node, "br")) || node.ancestors().any(hidden) {
                continue;
            }
            let offset = node.range().start;
            if excluded
                .iter()
                .take_while(|span| span.start <= offset)
                .any(|span| span.contains(&offset))
            {
                continue;
            }
            text.push_str(if is_text {
                node.text().unwrap_or_default()
            } else {
                " "
            });
        }
        count.add_text(&text);
        count
    }

    fn add_text(&mut self, text: &str) {
        self.words += text
            .split_whitespace()
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .count();
        self.characters += text.chars().filter(|c| !c.is_whitespace()).count();
    }
}
