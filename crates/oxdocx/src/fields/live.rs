use super::format::{Instruction, document};
use super::story::{Field, Input, hidden};
use crate::metrics::typst_font_expr;
use crate::numbering::ListLabel;
use crate::revisions::{Edits, apply_edits, escape_xml};
use crate::styles::{PPr, RPr};
use crate::xml_util::{W_NS, attr_w, child_w, is_w};
use roxmltree::Node;
use std::collections::{HashMap, HashSet};

const FIELD_NS: &str = "urn:directcore:fields";

/// A running page-number field can use leading tabs of a different size from
/// its displayed result. The tab stops position the result horizontally.
pub(crate) fn tabbed_page_number(paragraph: Node) -> bool {
    if !paragraph.descendants().any(|n| is_w(n, "tab") && n.parent().is_some_and(|p| is_w(p, "r"))) {
        return false;
    }
    let is_counter = |instr: &str| instr.split_whitespace().next().is_some_and(|cmd| {
        ["PAGE", "NUMPAGES", "SECTIONPAGES"].iter().any(|name| cmd.eq_ignore_ascii_case(name))
    });
    let mut instr = String::new();
    for node in paragraph.descendants() {
        if is_w(node, "fldSimple") && attr_w(node, "instr").is_some_and(is_counter) {
            return true;
        }
        if is_w(node, "instrText") {
            instr.push_str(node.text().unwrap_or_default());
        } else if is_w(node, "fldChar") {
            if is_counter(&instr) {
                return true;
            }
            instr.clear();
        }
    }
    is_counter(&instr)
}


#[derive(Default)]
pub(crate) struct LayoutFields {
    styles: HashSet<String>,
    names: HashMap<String, String>,
    toc: bool,
    hyperlink_styles: HashSet<String>,
}

impl LayoutFields {
    pub(super) fn load_style_names(&mut self, bytes: Option<&[u8]>) {
        let Some(doc) = bytes.and_then(document) else {
            return;
        };
        self.names
            .extend(doc.root_element().children().filter_map(|node| {
                if !is_w(node, "style") {
                    return None;
                }
                let id = attr_w(node, "styleId")?;
                let name = attr_w(child_w(node, "name")?, "val")?;
                // Leave ordinary link decoration to the hyperlink renderer. A customized
                // link face, size or emphasis must not displace the cached TOC level style.
                if attr_w(node, "type") == Some("character") && name.eq_ignore_ascii_case("Hyperlink")
                    && child_w(node, "rPr").is_some_and(|pr| pr.children().any(|child| {
                        ["rFonts", "sz", "szCs", "b", "bCs", "i", "iCs", "spacing",
                         "position", "w", "caps", "smallCaps", "vertAlign"]
                            .into_iter().any(|property| is_w(child, property))
                    }))
                {
                    self.hyperlink_styles.insert(id.to_owned());
                }
                (attr_w(node, "type") == Some("paragraph")).then(|| (id.to_owned(), style_key(name)))
            }));
    }

    pub(crate) fn active(&self) -> bool {
        self.toc || !self.styles.is_empty()
    }

    pub(crate) fn preamble(&self) -> Option<&'static str> {
        self.active().then_some(include_str!("live.typ"))
    }

    pub(super) fn marker(&mut self, part: &str, field: &Field<'_>, force: bool) -> Option<String> {
        if field.locked() {
            return None;
        }
        let mut source = String::new();
        for input in &field.input {
            let Input::Text(value) = input else {
                return None;
            };
            source.push_str(value);
        }
        let instr = Instruction::parse(&source)?;
        if part == "word/document.xml" {
            return self.toc_marker(&instr, force, field.has_saved_toc_cache());
        }
        if instr.name != "STYLEREF"
            || !(part.starts_with("word/header") || part.starts_with("word/footer"))
        {
            return None;
        }
        let key = style_key(&instr.args.join(" "));
        if key.is_empty() {
            return None;
        }
        let node = format!(
            r#"<dcf:t xmlns:dcf="{W_NS}" xmlns:dfl="{FIELD_NS}" dfl:style="{}" dfl:last="{}" dfl:number="{}">{}</dcf:t>"#,
            escape_xml(&key),
            instr.has("l"),
            instr.has("n"),
            escape_xml(if field.cached.is_empty() {
                "\u{2060}"
            } else {
                &field.cached
            }),
        );
        self.styles.insert(key);
        Some(node)
    }

    fn toc_marker(
        &mut self,
        instr: &Instruction<'_>,
        force: bool,
        has_cache: bool,
    ) -> Option<String> {
        if instr.name != "TOC"
            || (!force && has_cache)
            || instr.has("a")
            || instr.has("c")
            || (!instr.has("o") && !instr.has("u") && (instr.has("t") || instr.has("f")))
        {
            return None;
        }
        let (min, max) = if let Some(levels) = instr.setting("o") {
            let (min, max) = levels.split_once('-').unwrap_or((levels, levels));
            (
                min.trim().parse::<i64>().ok()?,
                max.trim().parse::<i64>().ok()?,
            )
        } else {
            (1, 9)
        };
        if !(1..=9).contains(&min) || !(min..=9).contains(&max) {
            return None;
        }
        self.toc = true;
        Some(format!(
            r#"<dcf:t xmlns:dcf="{W_NS}" xmlns:dfl="{FIELD_NS}" dfl:toc-min="{min}" dfl:toc-max="{max}" dfl:links="{}">&#x2060;</dcf:t>"#,
            instr.has("h"),
        ))
    }

    pub(crate) fn heading(&self, p: Node, props: &PPr, list: Option<&ListLabel>) -> Option<String> {
        if !self.active() {
            return None;
        }
        let style = props.style_id.as_deref().unwrap_or_default();
        let id = style_key(style);
        let name = self.names.get(style).unwrap_or(&id);
        let level = props
            .outline_lvl
            .map(|level| level + 1)
            .or_else(|| heading_level(name))
            .or_else(|| heading_level(&id))
            .unwrap_or(0);
        if !(self.styles.contains(name)
            || self.styles.contains(&id)
            || self.toc && (1..=9).contains(&level))
        {
            return None;
        }
        let mut text = String::new();
        for node in p
            .descendants()
            .filter(|node| is_w(*node, "t") || is_w(*node, "tab") || is_w(*node, "br"))
        {
            if node
                .ancestors()
                .take_while(|n| *n != p)
                .any(|n| hidden(n) || is_w(n, "p"))
                || node.attribute((FIELD_NS, "toc-min")).is_some()
            {
                continue;
            }
            text.push_str(if is_w(node, "t") {
                node.text().unwrap_or_default()
            } else {
                " "
            });
        }
        let title = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            return None;
        }
        let number = list
            .filter(|list| !list.text.trim().is_empty())
            .map_or("", |list| list.text.trim());
        Some(format!(
            "#metadata((id: {id:?}, style: {name:?}, level: {level}, title: {title:?}, number: {number:?})) <dc-field-heading>"
        ))
    }

    pub(crate) fn toc(&self, node: Node) -> Option<String> {
        if !self.toc {
            return None;
        }
        let min = node.attribute((FIELD_NS, "toc-min"))?.parse::<u8>().ok()?;
        let max = node.attribute((FIELD_NS, "toc-max"))?.parse::<u8>().ok()?;
        let links = node.attribute((FIELD_NS, "links"))? == "true";
        Some(format!("#context dc-toc({min}, {max}, {links})"))
    }

    pub(crate) fn inline(&self, node: Node, rpr: &RPr) -> Option<String> {
        if self.styles.is_empty() {
            return None;
        }
        let style = node.attribute((FIELD_NS, "style"))?;
        if !self.styles.contains(style) {
            return None;
        }
        let fallback = node.text().filter(|s| *s != "\u{2060}").unwrap_or_default();
        let last = node.attribute((FIELD_NS, "last")) == Some("true");
        let number = node.attribute((FIELD_NS, "number")) == Some("true");
        let font = typst_font_expr(Some(&rpr.font), rpr.bold, rpr.italic);
        let size = rpr.size_pt;
        let weight = if rpr.bold { "bold" } else { "regular" };
        let slant = if rpr.italic { "italic" } else { "normal" };
        let fill = rpr
            .color
            .as_ref()
            .map_or_else(String::new, |color| format!(", fill: rgb({color:?})"));
        Some(format!(
            "#context text(font: {font}, size: {size:.2}pt, weight: {weight:?}, style: {slant:?}{fill}, dc-style-ref({style:?}, {last}, {number}, {fallback:?}))"
        ))
    }

    pub(super) fn rewrite_long_toc(
        &mut self,
        doc: &roxmltree::Document<'_>,
        force: bool,
    ) -> Option<Vec<u8>> {
        let body = child_w(doc.root_element(), "body")?;
        let mut depth = 0usize;
        let mut current: Option<LongField<'_>> = None;
        let mut nested_begin = None;
        let bookmarks = std::cell::OnceCell::new();
        let mut edits = Edits::new();
        for node in body.descendants().filter(|n| n.is_element()) {
            if !force && is_w(node, "rStyle")
                && attr_w(node, "val").is_some_and(|id| self.hyperlink_styles.contains(id))
                && node.ancestors().any(|n| is_w(n, "hyperlink") && attr_w(n, "anchor").is_some())
                && !node.ancestors().any(|n| hidden(n) || is_w(n, "txbxContent"))
            {
                if let Some(field) = current.as_mut().filter(|f| f.separate) {
                    field.link_styles.push(node.range());
                } else if node.ancestors().find(|n| is_w(*n, "fldSimple"))
                    .and_then(|n| attr_w(n, "instr")).is_some_and(hyperlinked_toc) {
                    edits.push((node.range(), String::new()));
                }
            }
            if !(is_w(node, "fldChar")
                || is_w(node, "instrText")
                || is_w(node, "t")
                || is_w(node, "drawing"))
                || node
                    .ancestors()
                    .any(|n| hidden(n) || is_w(n, "txbxContent"))
            {
                continue;
            }
            match attr_w(node, "fldCharType").filter(|_| is_w(node, "fldChar")) {
                Some("begin") => {
                    if depth == 0 {
                        current = Some(LongField::new(node));
                    } else if depth == 1 && !force {
                        nested_begin = Some(node);
                    }
                    depth += 1;
                }
                Some("separate") if depth == 1 => {
                    if let Some(field) = &mut current {
                        field.separate = true;
                    }
                }
                Some("end") if depth > 0 => {
                    depth -= 1;
                    if depth == 1
                        && let Some(begin) = nested_begin.take()
                        && let Some(field) = current.as_mut().filter(|field| field.separate)
                        && hyperlinked_toc(&field.source)
                        && !field_locked(field.begin)
                        && let Some((target, ranges)) = malformed_pageref_cache(begin, node)
                    {
                        let names = bookmarks.get_or_init(|| {
                            body.descendants().filter(|n| is_w(*n, "bookmarkStart"))
                                .filter(|n| !n.ancestors().any(|a| hidden(a) || is_w(a, "txbxContent")))
                                .filter_map(|n| attr_w(n, "name"))
                                .collect::<HashSet<_>>()
                        });
                        if names.contains(target.as_str()) {
                            field.pageref_cache.extend(ranges);
                        }
                    }
                    if depth == 0
                        && let Some(field) = current.take()
                    {
                        if !force && field.has_cache && hyperlinked_toc(&field.source) {
                            // Word prints each cached entry with its TOC paragraph style.
                            // Only the hyperlink character style is suppressed; direct run
                            // formatting and the hyperlink target belong to the saved result.
                            edits.extend(field.link_styles.into_iter().chain(field.pageref_cache)
                                .map(|range| (range, String::new())));
                        } else {
                            self.replace_long_toc(field, node, force, &mut edits);
                        }
                    }
                }
                _ => {
                    if let Some(field) = &mut current {
                        field.see(node, depth);
                    }
                }
            }
        }
        (!edits.is_empty()).then(|| apply_edits(doc.input_text(), edits).into_bytes())
    }

    fn replace_long_toc(
        &mut self,
        field: LongField<'_>,
        end: Node,
        force: bool,
        edits: &mut Edits,
    ) {
        let Some(instr) = Instruction::parse(&field.source).filter(|i| i.name == "TOC") else {
            return;
        };
        if field_locked(field.begin) {
            return;
        }
        let Some((first, start_run)) = field_boundary(field.begin) else {
            return;
        };
        let Some((last, end_run)) = field_boundary(end) else {
            return;
        };
        if first == last || first.parent() != last.parent() {
            return;
        }
        // Remove the cache only when the marker runs bound a sequence of sibling paragraphs.
        if first
            .next_siblings()
            .skip(1)
            .filter(|n| n.is_element())
            .take_while(|n| *n != last)
            .any(|n| !is_w(n, "p"))
        {
            return;
        }
        let dirty = matches!(attr_w(field.begin, "dirty"), Some("1" | "true" | "on"));
        let saved_cache = field.has_cache
            || (field.separate && (!dirty || super::story::is_gallery_toc(field.begin)));
        if let Some(marker) = self.toc_marker(&instr, force, saved_cache) {
            edits.push((
                start_run.range().start..end_run.range().end,
                format!(r#"<dcf:r xmlns:dcf="{W_NS}">{marker}</dcf:r>"#),
            ));
        }
    }
}

fn field_boundary<'a, 'doc>(mark: Node<'a, 'doc>) -> Option<(Node<'a, 'doc>, Node<'a, 'doc>)> {
    let run = mark.parent().filter(|n| is_w(*n, "r"))?;
    if run
        .children()
        .filter(|n| n.is_element())
        .any(|n| n != mark && !is_w(n, "rPr"))
    {
        return None;
    }
    Some((run.parent().filter(|n| is_w(*n, "p"))?, run))
}

fn field_locked(begin: Node) -> bool {
    matches!(attr_w(begin, "fldLock"), Some("1" | "true" | "on"))
}

/// Some TOC caches put the heading and its leader inside a page-number field's
/// result. Word replaces that entire result when resolving the page reference.
fn malformed_pageref_cache(begin: Node, end: Node) -> Option<(String, Vec<std::ops::Range<usize>>)> {
    let first = begin.parent().filter(|n| is_w(*n, "r"))?;
    let last = end.parent().filter(|n| is_w(*n, "r"))?;
    if field_locked(begin) || first.parent() != last.parent()
        || !first.parent().is_some_and(|n| is_w(n, "p") || is_w(n, "hyperlink"))
    {
        return None;
    }

    let mut source = String::new();
    let mut separated = false;
    let mut text = false;
    let mut tab = false;
    let mut ranges = Vec::new();
    let mut inside = false;
    for run in first.next_siblings().filter(|n| n.is_element()) {
        if !is_w(run, "r") {
            return None;
        }
        for item in run.children().filter(|n| n.is_element()) {
            if item == begin {
                inside = true;
            } else if item == end {
                if !(separated && text && tab) {
                    return None;
                }
                let mut words = source.split_whitespace();
                let command = words.next()?;
                let target = words.next()?.trim_matches('"');
                if command.eq_ignore_ascii_case("PAGEREF") && !target.is_empty()
                    && words.all(|word| word.eq_ignore_ascii_case(r"\h"))
                {
                    return Some((target.to_owned(), ranges));
                }
                return None;
            } else if !inside || is_w(item, "rPr") {
                continue;
            } else if !separated && is_w(item, "instrText") {
                source.push_str(item.text().unwrap_or_default());
            } else if !separated && is_w(item, "fldChar")
                && attr_w(item, "fldCharType") == Some("separate")
            {
                separated = true;
            } else if separated && is_w(item, "t") {
                text |= item.text().is_some_and(|value| !value.trim().is_empty());
                ranges.push(item.range());
            } else if separated && is_w(item, "tab") {
                tab = true;
                ranges.push(item.range());
            } else {
                return None;
            }
        }
        if run == last {
            break;
        }
    }
    None
}

fn hyperlinked_toc(source: &str) -> bool {
    Instruction::parse(source).is_some_and(|instruction| instruction.name == "TOC" && instruction.has("h"))
}

struct LongField<'a> {
    begin: Node<'a, 'a>,
    source: String,
    separate: bool,
    has_cache: bool,
    link_styles: Vec<std::ops::Range<usize>>,
    pageref_cache: Vec<std::ops::Range<usize>>,
}

impl<'a> LongField<'a> {
    fn new(begin: Node<'a, 'a>) -> Self {
        Self {
            begin,
            source: String::new(),
            separate: false,
            has_cache: false,
            link_styles: Vec::new(),
            pageref_cache: Vec::new(),
        }
    }

    fn see(&mut self, node: Node, depth: usize) {
        if self.separate {
            self.has_cache |= is_w(node, "drawing")
                || (is_w(node, "t") && node.text().is_some_and(|s| !s.trim().is_empty()));
        } else if depth == 1 && is_w(node, "instrText") {
            self.source.push_str(node.text().unwrap_or_default());
        }
    }
}

fn heading_level(key: &str) -> Option<i64> {
    let number = key
        .strip_prefix("heading")
        .or_else(|| key.strip_prefix("заголовок"))
        .unwrap_or(key);
    let level = number.trim().parse::<i64>().ok()?;
    (1..=9).contains(&level).then_some(level)
}

fn style_key(style: &str) -> String {
    let name = style.trim().to_lowercase();
    heading_level(&name).map_or(name, |level| format!("heading{level}"))
}
