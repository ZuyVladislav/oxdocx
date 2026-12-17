//! Canonicalize Strict namespaces and measures at the ZIP-to-XML boundary.
//!
//! Layout works on the same representation for both conformance classes.
//! Edit only XML names and attributes, preserving literal URLs and story text.
use crate::xml_util::{
    A_NS, C_NS, CDR_NS, PKG_REL_NS, R_NS, STRICT_BASE, STRICT_W_NS, W_NS, WP_NS, WP14_NS, WPG_NS,
    WPS_NS, is_ns, property_attr, strict_namespace, universal_measure_in_points,
};
use regex::Regex;
use regex::bytes::Regex as BytesRegex;
use roxmltree::{Document, Node};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

const STRICT_DRAWING_NS: &str = "http://purl.oclc.org/ooxml/drawingml/main";
const STRICT_CHART_DRAWING_NS: &str = "http://purl.oclc.org/ooxml/drawingml/chartDrawing";
const STRICT_CHART_NS: &str = "http://purl.oclc.org/ooxml/drawingml/chart";
const STRICT_DRAWING_WP_NS: &str = "http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing";
const WORD_2006_NS: &str = "http://schemas.microsoft.com/office/word/2006/wordml";

// Both conformance classes can carry explicit units. Keep the fast path
// for parts with only integer measures and no cell or drawing markup.
fn has_explicit_measure(bytes: &[u8]) -> bool {
    static MEASURE: OnceLock<BytesRegex> = OnceLock::new();
    MEASURE.get_or_init(|| {
        BytesRegex::new(r#"(?:=\s*["']|>)\s*[+-]?[0-9.]+(?:%|pt|pc|pi|in|mm|cm)\s*["'<]"#).unwrap()
    }).is_match(bytes)
}

/// Normalize the part in place and report whether Strict OOXML was translated.
pub(crate) fn normalize_part(name: &str, bytes: &mut Vec<u8>) -> bool {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let is_xml = extension.eq_ignore_ascii_case("xml");
    if !is_xml && !extension.eq_ignore_ascii_case("rels") {
        return false;
    }

    static STRICT_MARKER: OnceLock<BytesRegex> = OnceLock::new();
    static TABLE_CELL: OnceLock<BytesRegex> = OnceLock::new();
    static WORD_SHAPE: OnceLock<BytesRegex> = OnceLock::new();
    let marker =
        STRICT_MARKER.get_or_init(|| BytesRegex::new(&regex::escape(STRICT_BASE)).unwrap());
    let word_xml = is_xml
        && stem
            .split(['/', '\\'])
            .find(|segment| !matches!(*segment, "" | "."))
            .is_some_and(|dir| dir.eq_ignore_ascii_case("word"));
    let cell = TABLE_CELL.get_or_init(|| BytesRegex::new(r"<(?:[^:/<>\s]+:)?tc[\s/>]").unwrap());
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    let (utf16_decoded, text) = match bytes.as_slice() {
        [0xff, 0xfe, data @ ..] => (true, decode_utf16(data, u16::from_le_bytes).map(Cow::Owned)),
        [0xfe, 0xff, data @ ..] => (true, decode_utf16(data, u16::from_be_bytes).map(Cow::Owned)),
        [b'<', 0, _, 0, ..] => (
            true,
            decode_utf16(bytes, u16::from_le_bytes).map(Cow::Owned),
        ),
        [0, b'<', 0, _, ..] => (
            true,
            decode_utf16(bytes, u16::from_be_bytes).map(Cow::Owned),
        ),
        _ if marker.is_match(bytes)
            || (word_xml && cell.is_match(bytes))
            || (is_xml && has_explicit_measure(bytes))
            || WORD_SHAPE
                .get_or_init(|| {
                    BytesRegex::new(&format!(
                        r#"uri\s*=\s*["'](?:{}|{})["']"#,
                        regex::escape(WPS_NS),
                        regex::escape(WPG_NS),
                    ))
                    .unwrap()
                })
                .is_match(bytes) =>
        {
            (false, std::str::from_utf8(bytes).ok().map(Cow::Borrowed))
        }
        _ => return false,
    };
    if let Some(text) = text {
        if let Some((normalized, translated_strict)) = normalize_xml(&text, word_xml) {
            *bytes = normalized.into_bytes();
            return translated_strict;
        }
        if utf16_decoded {
            // Ensure UTF-16 XML/rels parts become valid UTF-8 for downstream XML readers.
            *bytes = text.into_owned().into_bytes();
        }
    }
    false
}

fn decode_utf16(data: &[u8], order: fn([u8; 2]) -> u16) -> Option<String> {
    let (units, []) = data.as_chunks::<2>() else {
        return None;
    };
    String::from_utf16(&units.iter().copied().map(order).collect::<Vec<_>>()).ok()
}

fn opening_tag(xml: &str, start: usize) -> &str {
    let rest = &xml[start..];
    let mut delimiter = None;
    for (offset, byte) in rest.bytes().enumerate() {
        match (delimiter, byte) {
            (Some(quote), byte) if quote == byte => delimiter = None,
            (None, b'\'' | b'"') => delimiter = Some(byte),
            (None, b'>') => return &rest[..offset],
            _ => {}
        }
    }
    rest
}

fn normalize_xml(xml: &str, word_xml: bool) -> Option<(String, bool)> {
    let document = Document::parse(xml).ok()?;
    let explicit = has_explicit_measure(xml.as_bytes());
    let mut edits = if xml.contains(STRICT_BASE) || explicit {
        attribute_edits(xml, &document, word_xml && explicit)
    } else {
        Vec::new()
    };
    let translated_strict = edits.iter().any(|(range, _)| xml[range.clone()].starts_with(STRICT_BASE));
    let has_shapes = xml.contains(WPS_NS) || xml.contains(WPG_NS);
    if has_shapes {
        normalize_word_shapes(xml, &document, &mut edits);
    }
    if word_xml {
        discard_repeated_cell_paragraph_properties(&document, &mut edits);
    }
    if edits.is_empty() {
        return None;
    }
    let mut output = apply_edits(xml, edits);
    // Strict drawings can use the wordprocessingDrawing namespace for both
    // the anchor and shape properties. Lower once those names and measures
    // have been canonicalized.
    if (translated_strict || explicit)
        && has_shapes
        && let Ok(canonical) = Document::parse(&output)
    {
        let mut shape_edits = Vec::new();
        normalize_word_shapes(&output, &canonical, &mut shape_edits);
        if !shape_edits.is_empty() {
            output = apply_edits(&output, shape_edits);
        }
    }
    // A Transitional story can declare or actually use a Strict drawing
    // vocabulary. Translate that payload without changing the story layout.
    let strict = if document.root_element().has_tag_name((W_NS, "document")) {
        false
    } else {
        translated_strict
    };
    Some((output, strict))
}

fn apply_edits(xml: &str, mut edits: Vec<(Range<usize>, Cow<'_, str>)>) -> String {
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut start = 0;
    let mut output = String::with_capacity(xml.len());
    for (range, value) in edits {
        // A discarded property can contain pending Strict attribute edits.
        if range.start < start {
            continue;
        }
        output.push_str(&xml[start..range.start]);
        output.push_str(&value);
        start = range.end;
    }
    output.push_str(&xml[start..]);
    output
}

fn xml_attributes() -> &'static Regex {
    static ATTRIBUTES: OnceLock<Regex> = OnceLock::new();
    ATTRIBUTES
        .get_or_init(|| Regex::new(r#"\s+([^\s="'<>/]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap())
}

fn attribute_edits<'xml>(
    xml: &'xml str,
    document: &Document<'xml>,
    word_measures: bool,
) -> Vec<(Range<usize>, Cow<'xml, str>)> {
    let attributes = xml_attributes();
    let mut edits = Vec::new();
    for node in document.descendants().filter(Node::is_element) {
        let namespace = node.tag_name().namespace();
        let local = node.tag_name().name();
        if namespace == Some(STRICT_W_NS)
            && local == "object"
            && expose_drawing_preview(xml, node, &mut edits)
        {
            continue;
        }
        let start = node.range().start;
        let open = opening_tag(xml, start);
        if open.contains("xmlns") && open.contains(STRICT_BASE) {
            for capture in attributes.captures_iter(open) {
                let name = &capture[1];
                if name != "xmlns" && !name.starts_with("xmlns:") {
                    continue;
                }
                let value = capture.get(2).or_else(|| capture.get(3)).unwrap();
                if let Some(uri) = strict_namespace(value.as_str()) {
                    edits.push((
                        start + value.start()..start + value.end(),
                        Cow::Borrowed(uri),
                    ));
                }
            }
        }
        if matches!(namespace, Some(STRICT_DRAWING_NS | A_NS))
            && local == "graphicData"
            && let Some(uri) = node.attribute_node("uri")
            && let Some(canonical) = strict_namespace(uri.value())
        {
            edits.push((uri.range_value(), Cow::Borrowed(canonical)));
        }

        match (namespace, local) {
            (Some(PKG_REL_NS), "Relationship") => {
                if let Some(attr) = node.attribute_node("Type") {
                    if let Some(kind) = attr
                        .value()
                        .strip_prefix(STRICT_BASE)
                        .and_then(|value| value.strip_prefix("officeDocument/relationships/"))
                    {
                        edits.push((attr.range_value(), Cow::Owned(format!("{R_NS}/{kind}"))));
                    }
                }
            }
            (Some(STRICT_DRAWING_NS | A_NS), local)
            | (Some(STRICT_CHART_DRAWING_NS | CDR_NS), local @ "ext")
            | (Some(STRICT_DRAWING_WP_NS | WP_NS | WPS_NS), local @ "bodyPr") => {
                for attr in node.attributes().filter(|a| a.namespace().is_none()) {
                    if let Some(value) = normalize_drawing_measure(local, attr.name(), attr.value())
                    {
                        edits.push((attr.range_value(), Cow::Owned(value)));
                    }
                }
            }
            (Some(STRICT_CHART_NS | C_NS), local) => {
                if matches!(
                    local,
                    "gapWidth" | "gapDepth" | "overlap" | "holeSize" | "hPercent" | "depthPercent"
                        | "bubbleScale" | "lblOffset"
                )
                    && let Some(attr) = node.attribute_node("val")
                    && let Some(value) = normalize_percent(attr.value(), 1.0)
                {
                    edits.push((attr.range_value(), Cow::Owned(value)));
                }
            }
            (Some(WP14_NS), "pctPosHOffset" | "pctPosVOffset" | "pctWidth" | "pctHeight")
                if node.ancestors().any(|ancestor| {
                    matches!(
                        ancestor.tag_name().namespace(),
                        Some(STRICT_DRAWING_WP_NS | WP_NS | STRICT_W_NS | W_NS)
                    )
                }) =>
            {
                if let Some(text) = node.first_child().filter(Node::is_text)
                    && text.next_sibling().is_none()
                    && let Some(value) =
                        text.text().and_then(|value| normalize_percent(value, 1000.0))
                {
                    edits.push((text.range(), Cow::Owned(value)));
                }
            }
            (Some(STRICT_DRAWING_WP_NS | WP_NS), local) => {
                if local == "posOffset"
                    && let Some(text) = node.first_child().filter(Node::is_text)
                    && text.next_sibling().is_none()
                    && let Some(value) = text.text().and_then(universal_measure_to_emu)
                {
                    edits.push((text.range(), Cow::Owned(value)));
                }
                for attr in node.attributes().filter(|a| a.namespace().is_none()) {
                    if let Some(value) =
                        normalize_wp_drawing_measure(local, attr.name(), attr.value())
                    {
                        edits.push((attr.range_value(), Cow::Owned(value)));
                    }
                }
            }
            (Some(W_NS), _) if word_measures => {
                let default_word = node.default_namespace() == Some(W_NS);
                for attr in node.attributes().filter(|a| {
                    a.namespace() == Some(W_NS) || (default_word && a.namespace().is_none())
                }) {
                    word_measure_edit(xml, node, attr, default_word, &mut edits);
                }
            }
            (Some(STRICT_W_NS), local) => {
                // Canonicalize Strict `<w:start>` / `<w:end>` inside cell margins and
                // border containers to `<w:left>` / `<w:right>` when the sibling does
                // not already exist so downstream table/paragraph readers treat Strict
                // identically to Transitional.
                if matches!(local, "start" | "end")
                    && let Some(parent) = node.parent()
                    && parent.tag_name().namespace() == Some(STRICT_W_NS)
                    && matches!(
                        parent.tag_name().name(),
                        "tblCellMar" | "tcMar" | "tblBorders" | "tcBorders" | "pBdr"
                    )
                {
                    let canonical = if local == "start" { "left" } else { "right" };
                    let has_canonical = parent.children().any(|sibling| {
                        sibling.tag_name().namespace() == Some(STRICT_W_NS)
                            && sibling.tag_name().name() == canonical
                    });
                    if !has_canonical {
                        change_local_name(xml, node, canonical, &mut edits);
                    }
                }
                if local == "shd"
                    && let Some(fill) = property_attr(node, STRICT_W_NS, "fill")
                    && fill.value() == "auto"
                    && let Some(color) = automatic_cell_shading(node)
                {
                    edits.push((fill.range_value(), Cow::Owned(color)));
                }
                let canonicalize_edge_val = node.parent_element().is_some_and(|parent| {
                    if parent.tag_name().namespace() != Some(STRICT_W_NS) {
                        return false;
                    }
                    // Specialized layout paths use the Transitional tab names.
                    matches!(
                        (parent.tag_name().name(), local),
                        ("tabs", "tab") | ("tblPr" | "trPr", "jc")
                    )
                });
                let default_word = node.default_namespace() == Some(STRICT_W_NS);
                for attr in node.attributes().filter(|a| {
                    a.namespace() == Some(STRICT_W_NS) || (default_word && a.namespace().is_none())
                }) {
                    if canonicalize_edge_val && attr.name() == "val" {
                        let mapped = match attr.value().to_ascii_lowercase().as_str() {
                            "start" => Some("left"),
                            "end" => Some("right"),
                            _ => None,
                        };
                        if let Some(replacement) = mapped {
                            edits.push((attr.range_value(), Cow::Borrowed(replacement)));
                            continue;
                        }
                    }
                    word_measure_edit(xml, node, attr, default_word, &mut edits);
                }
            }
            _ => {}
        }
    }
    edits
}

fn word_measure_edit<'xml>(
    xml: &'xml str,
    node: Node,
    attr: roxmltree::Attribute<'_, '_>,
    default_word: bool,
    edits: &mut Vec<(Range<usize>, Cow<'xml, str>)>,
) {
    if attr.name() == "w"
        && is_table_width(node)
        && let Some(value) = normalize_percent(attr.value(), 50.0)
    {
        // Word gives the explicit percent sign priority over the type.
        // The Transitional integer needs pct to retain those units.
        if let Some(kind) = node
            .attribute_node((STRICT_W_NS, "type"))
            .or_else(|| node.attribute_node((W_NS, "type")))
            .or_else(|| node.attribute_node("type").filter(|_| default_word))
        {
            if kind.value() != "pct" {
                edits.push((kind.range_value(), Cow::Borrowed("pct")));
            }
        } else if attr.namespace().is_none() {
            let end = attr.range().end;
            edits.push((end..end, Cow::Borrowed(r#" type="pct""#)));
        } else if let Some((prefix, _)) =
            xml[attr.range().start..attr.range_value().start].split_once(':')
        {
            let end = attr.range().end;
            edits.push((end..end, Cow::Owned(format!(r#" {prefix}:type="pct""#))));
        }
        edits.push((attr.range_value(), Cow::Owned(value)));
    } else if let Some(value) = normalize_measure(node, attr.name(), attr.value()) {
        edits.push((attr.range_value(), Cow::Owned(value)));
    }
}

/// Strict stores a standalone DrawingML preview in a Word object wrapper.
/// Expose it as run content so it reaches the same renderer as other drawings.
fn expose_drawing_preview(
    xml: &str,
    object: Node,
    edits: &mut Vec<(Range<usize>, Cow<'_, str>)>,
) -> bool {
    let Some(drawing) = object.first_element_child().filter(|child| {
        child.has_tag_name((STRICT_W_NS, "drawing"))
            && child.next_siblings().skip(1).filter(Node::is_element).all(|sibling| {
                sibling.has_tag_name((STRICT_W_NS, "objectEmbed"))
                    || sibling.has_tag_name((STRICT_W_NS, "objectLink"))
            })
    }) else {
        return false;
    };
    if object.attributes().any(|attr| attr.namespace() == Some(crate::xml_util::MC_NS)) {
        return false;
    }

    let range = object.range();
    let wrapper = opening_tag(xml, range.start);
    let drawing_start = drawing.range().start;
    let drawing_tag = opening_tag(xml, drawing_start);
    let mut declarations = String::new();
    let attributes = xml_attributes();
    for capture in attributes.captures_iter(wrapper) {
        let name = &capture[1];
        if (name == "xmlns" || name.starts_with("xmlns:"))
            && !attributes.captures_iter(drawing_tag).any(|attr| &attr[1] == name)
        {
            let value = capture.get(2).or_else(|| capture.get(3)).unwrap();
            let canonical = strict_namespace(value.as_str());
            let full = capture.get(0).unwrap();
            if let Some(canonical) = canonical {
                declarations.push_str(&wrapper[full.start()..value.start()]);
                declarations.push_str(canonical);
                declarations.push_str(&wrapper[value.end()..full.end()]);
            } else {
                declarations.push_str(full.as_str());
            }
        }
    }
    if !declarations.is_empty() {
        let end = drawing_start + drawing_tag.trim_end_matches('/').len();
        edits.push((end..end, Cow::Owned(declarations)));
    }
    edits.push((range.start..range.start + wrapper.len() + 1, Cow::Borrowed("")));
    // The relationship metadata is irrelevant to the static preview.
    edits.push((drawing.range().end..range.end, Cow::Borrowed("")));
    true
}

fn normalize_word_shapes(
    xml: &str,
    document: &Document<'_>,
    edits: &mut Vec<(Range<usize>, Cow<'_, str>)>,
) {
    let mut group_elements = Vec::new();
    let mut shape_elements = Vec::new();
    let mut story_elements = Vec::new();
    for data in document
        .descendants()
        .filter(|node| {
            node.has_tag_name((STRICT_DRAWING_NS, "graphicData"))
                || node.has_tag_name((A_NS, "graphicData"))
        })
    {
        let mut shapes = Vec::new();
        match data.attribute("uri") {
            Some(WPS_NS) => {
                if let Some(shape) = data.first_element_child()
                    && shape.next_sibling_element().is_none()
                    && let Some(frame) = data
                        .parent_element()
                        .and_then(|graphic| graphic.parent_element())
                    && let Some(uri) = data.attribute_node("uri")
                    && let Some(lowered) = crate::smartart::drawing::word_shape::lower(shape, frame)
                {
                    edits.push((uri.range_value(), Cow::Borrowed(WPG_NS)));
                    let range = shape.range();
                    edits.push((range.start..range.start, Cow::Owned(lowered.group_start)));
                    if let Some((original, geometry)) = lowered.geometry {
                        edits.push((original.range(), Cow::Owned(geometry)));
                    }
                    edits.push((range.end..range.end, Cow::Borrowed(lowered.group_end)));
                }
                shapes.extend(data.children());
            }
            Some(WPG_NS) => {
                let mut groups: Vec<_> = data.children().filter(|node| is_word_group(*node)).collect();
                while let Some(group) = groups.pop() {
                    let namespace = group.tag_name().namespace();
                    if matches!(namespace, Some(STRICT_DRAWING_WP_NS | WP_NS)) {
                        group_elements.push(group);
                        group_elements.extend(group.children().filter(|node| {
                            node.tag_name().namespace() == namespace
                                && matches!(node.tag_name().name(), "cNvPr" | "cNvGrpSpPr" | "grpSpPr")
                        }));
                    }
                    for child in group.children().filter(Node::is_element) {
                        if is_word_group(child) {
                            groups.push(child);
                        } else if child.tag_name().name() == "wsp" {
                            if let Some((preset, geometry)) =
                                crate::smartart::drawing::word_shape::group_geometry(child)
                            {
                                edits.push((preset.range(), Cow::Owned(geometry)));
                            }
                            shapes.push(child);
                        }
                    }
                }
            }
            _ => continue,
        }
        for shape in shapes {
            let Some(ns @ (STRICT_DRAWING_WP_NS | WP_NS | WPS_NS)) = shape.tag_name().namespace() else {
                continue;
            };
            if !shape.has_tag_name((ns, "wsp")) {
                continue;
            }
            // The shape properties can share a namespace with the outer drawing anchor.
            // Relabel only the payload identified by graphicData.
            if ns != WPS_NS {
                shape_elements.push(shape);
                shape_elements.extend(shape.children().filter(|node| {
                    node.tag_name().namespace() == Some(ns)
                        && matches!(
                            node.tag_name().name(),
                            "cNvPr" | "cNvSpPr" | "cNvCnPr" | "spPr" | "style"
                                | "extLst" | "txbx" | "linkedTxbx" | "bodyPr"
                        )
                }));
            }
            if let Some(textbox) = shape.children().find(|node| node.has_tag_name((ns, "txbx"))) {
                story_elements.extend(textbox.children().filter(|node| {
                    node.has_tag_name((WORD_2006_NS, "txbxContent"))
                }));
            }
        }
    }
    let mut declarations = String::new();
    for (nodes, alias, namespace) in [
        (group_elements, "docautoGroup", WPG_NS),
        (shape_elements, "docautoShape", WPS_NS),
        (story_elements, "docautoStory", W_NS),
    ] {
        if nodes.is_empty() {
            continue;
        }
        // A prefix unused throughout the part cannot be shadowed in the
        // shape or in a nested textbox story.
        let mut prefix = alias.to_owned();
        while xml.contains(&format!("xmlns:{prefix}")) {
            prefix.push('_');
        }
        declarations.push_str(&format!(" xmlns:{prefix}=\"{namespace}\""));
        for node in nodes {
            change_name_prefix(xml, node, &prefix, edits);
        }
    }
    if !declarations.is_empty() {
        let root = document.root_element().range().start;
        let end = root + opening_tag(xml, root).len();
        edits.push((end..end, Cow::Owned(declarations)));
    }
}

fn is_word_group(node: Node) -> bool {
    node.is_element()
        && matches!(node.tag_name().namespace(), Some(STRICT_DRAWING_WP_NS | WP_NS | WPG_NS))
        && matches!(node.tag_name().name(), "wgp" | "grpSp")
}

fn change_name_prefix(
    xml: &str,
    node: Node,
    prefix: &str,
    edits: &mut Vec<(Range<usize>, Cow<'_, str>)>,
) {
    let span = node.range();
    let opening = opening_tag(xml, span.start);
    let name_len = opening[1..]
        .find(|c: char| c.is_ascii_whitespace() || c == '/')
        .unwrap_or(opening.len() - 1);
    let name = format!("{prefix}:{}", node.tag_name().name());
    if !opening.ends_with('/') {
        // roxmltree's range ends immediately after this element's closing tag.
        let end = span.start + xml[span.clone()].rfind("</").unwrap() + 2;
        edits.push((end..end + name_len, Cow::Owned(name.clone())));
    }
    let start = span.start + 1;
    edits.push((start..start + name_len, Cow::Owned(name)));
}

fn change_local_name(
    xml: &str,
    node: Node,
    new_local: &str,
    edits: &mut Vec<(Range<usize>, Cow<'_, str>)>,
) {
    let span = node.range();
    let opening = opening_tag(xml, span.start);
    let qname_len = opening[1..]
        .find(|c: char| c.is_ascii_whitespace() || c == '/')
        .unwrap_or(opening.len() - 1);
    let qname = &opening[1..1 + qname_len];
    let replacement = match qname.split_once(':') {
        Some((prefix, _)) => format!("{prefix}:{new_local}"),
        None => new_local.to_owned(),
    };
    if !opening.ends_with('/') {
        let end = span.start + xml[span.clone()].rfind("</").unwrap() + 2;
        edits.push((end..end + qname_len, Cow::Owned(replacement.clone())));
    }
    let start = span.start + 1;
    edits.push((start..start + qname_len, Cow::Owned(replacement)));
}

fn discard_repeated_cell_paragraph_properties(
    document: &Document<'_>,
    edits: &mut Vec<(Range<usize>, Cow<'_, str>)>,
) {
    for paragraph in document.descendants() {
        let Some(ns @ (W_NS | STRICT_W_NS)) = paragraph.tag_name().namespace() else {
            continue;
        };
        if !paragraph.has_tag_name((ns, "p"))
            || !paragraph.ancestors().any(|ancestor| ancestor.has_tag_name((ns, "tc")))
        {
            continue;
        }
        // Word uses the last pPr and, inside it, the last jc when producers
        // emit multiple instances of these singleton paragraph properties.
        let mut properties = paragraph
            .children()
            .rev()
            .filter(|node| node.has_tag_name((ns, "pPr")));
        if let Some(last) = properties.next() {
            edits.extend(properties.map(|node| (node.range(), Cow::Borrowed(""))));
            edits.extend(
                last.children()
                    .rev()
                    .filter(|node| node.has_tag_name((ns, "jc")))
                    .skip(1)
                    .map(|node| (node.range(), Cow::Borrowed(""))),
            );
        }
    }
}

fn automatic_cell_shading(node: Node) -> Option<String> {
    if !node
        .parent()
        .is_some_and(|parent| parent.has_tag_name((STRICT_W_NS, "tcPr")))
        || property_attr(node, STRICT_W_NS, "color").map(|attr| attr.value()) != Some("auto")
        || property_attr(node, STRICT_W_NS, "themeFill").map(|attr| attr.value()).is_some()
        || property_attr(node, STRICT_W_NS, "themeColor").map(|attr| attr.value()).is_some()
    {
        return None;
    }
    // Word's PDF output paints automatic percentage shading as a solid tint.
    // Supply that background to the table reader, which consumes the fill color.
    let percent = property_attr(node, STRICT_W_NS, "val")?.value()
        .strip_prefix("pct")?
        .parse::<u16>()
        .ok()?;
    if percent > 100 {
        return None;
    }
    let half_steps = 2 * percent + u16::from(matches!(percent, 12 | 37 | 62 | 87));
    let gray = (255 * (200 - half_steps) + 100) / 200;
    Some(format!("{gray:02X}{gray:02X}{gray:02X}"))
}

fn normalize_percent(value: &str, factor: f64) -> Option<String> {
    integer_value(value.trim().strip_suffix('%')?.parse::<f64>().ok()? * factor)
}

fn is_table_width(node: Node) -> bool {
    let name = node.tag_name().name();
    matches!(name, "tblW" | "tblInd" | "tcW" | "tblCellSpacing" | "wBefore" | "wAfter")
        || matches!(name, "top" | "bottom" | "start" | "end" | "left" | "right")
            && node.parent().is_some_and(|parent| {
                matches!(parent.tag_name().namespace(), Some(STRICT_W_NS | W_NS))
                    && matches!(parent.tag_name().name(), "tblCellMar" | "tcMar")
            })
}

fn normalize_measure(node: Node, name: &str, value: &str) -> Option<String> {
    let element = node.tag_name().name();
    if value.trim().ends_with('%') {
        return match (element, name) {
            ("w", "val") | ("zoom", "percent") => normalize_percent(value, 1.0),
            _ => None,
        };
    }
    let per_point = match (element, name) {
        ("sz" | "szCs" | "kern" | "position" | "hps" | "hpsBaseText" | "hpsRaise", "val") => 2.0,
        ("size", "val") if node.parent_element().is_some_and(|parent| {
            is_ns(parent, STRICT_W_NS, "checkBox") || is_ns(parent, W_NS, "checkBox")
        }) => 2.0,
        (
            "top" | "bottom" | "start" | "end" | "left" | "right" | "insideH" | "insideV"
            | "between" | "bar" | "tl2br" | "tr2bl",
            "sz",
        ) => 8.0,
        (
            "top" | "bottom" | "start" | "end" | "left" | "right" | "insideH" | "insideV"
            | "between" | "bar" | "tl2br" | "tr2bl",
            "space",
        ) => 1.0,
        ("pgSz", "w" | "h")
        | ("pgMar", "top" | "bottom" | "left" | "right" | "header" | "footer" | "gutter")
        | ("cols", "space")
        | ("col", "space" | "w")
        | ("tab", "pos")
        | ("spacing", "before" | "after" | "line" | "val")
        | ("ind", "start" | "end" | "left" | "right" | "firstLine" | "hanging")
        | ("framePr", "x" | "y" | "w" | "h" | "hSpace" | "vSpace")
        | (
            "tblpPr",
            "tblpX" | "tblpY" | "leftFromText" | "rightFromText" | "topFromText" | "bottomFromText",
        )
        | ("object", "dxaOrig" | "dyaOrig")
        | ("docGrid", "linePitch")
        | ("lnNumType", "distance")
        | (
            "defaultTabStop" | "trHeight" | "hyphenationZone" | "fitText"
            | "drawingGridHorizontalSpacing" | "drawingGridVerticalSpacing"
            | "drawingGridHorizontalOrigin" | "drawingGridVerticalOrigin"
            | "marLeft" | "marRight" | "marTop" | "marBottom",
            "val",
        )
        | ("tblW" | "tblInd" | "tcW" | "gridCol" | "tblCellSpacing" | "wBefore" | "wAfter", "w")
        | ("top" | "bottom" | "start" | "end" | "left" | "right", "w") => 20.0,
        _ => return None,
    };
    integer_value(universal_measure_in_points(value)? * per_point)
}

/// Convert Strict DrawingML (`ST_Percentage`, `ST_PositivePercentage`,
/// `ST_FixedPercentage`, and `ST_UniversalMeasure` coordinates) into the
/// Transitional integer units (1/1000 of 1% or EMU = 12700 per pt).
fn normalize_drawing_measure(element: &str, name: &str, value: &str) -> Option<String> {
    if value.trim().ends_with('%') {
        let is_pct_attr = matches!(
            (element, name),
            (
                "alpha" | "alphaMod" | "alphaOff" | "shade" | "tint" | "lumMod" | "lumOff"
                | "satMod" | "satOff" | "hueMod" | "red" | "green" | "blue"
                | "redMod" | "greenMod" | "blueMod" | "redOff" | "greenOff" | "blueOff"
                | "sat" | "lum" | "spcPct" | "buSzPct",
                "val"
            ) | ("gs", "pos")
                | ("normAutofit", "fontScale" | "lnSpcReduction")
                | ("srcRect" | "fillRect" | "fillToRect" | "tileRect", "l" | "t" | "r" | "b")
                | ("scrgbClr", "r" | "g" | "b")
                | ("hslClr", "sat" | "lum")
                | ("rPr" | "defRPr" | "endParaRPr", "baseline")
                | ("alphaBiLevel" | "biLevel", "thresh")
                | ("alphaModFix", "amt")
                | ("tile" | "outerShdw" | "reflection", "sx" | "sy")
                | ("reflection", "stA" | "stPos" | "endA" | "endPos")
                | ("ds", "d" | "sp")
                | ("miter", "lim")
        );
        if is_pct_attr {
            return normalize_percent(value, 1000.0);
        }
        return None;
    }
    // Text metrics use hundredths of a point. Body insets, tabs and
    // geometry use EMUs even when they occur inside the same text body.
    if matches!((element, name),
        ("rPr" | "defRPr" | "endParaRPr", "sz" | "kern" | "spc")
            | ("spcPts" | "buSzPts", "val")
    ) {
        return integer_value(universal_measure_in_points(value)? * 100.0);
    }
    let is_emu_attr = matches!(
        (element, name),
        ("ext" | "chExt", "cx" | "cy")
            | ("off" | "chOff" | "pt" | "pos", "x" | "y")
            | ("rect", "l" | "t" | "r" | "b")
            | ("arcTo", "wR" | "hR")
            | ("ln" | "lnL" | "lnR" | "lnT" | "lnB" | "lnTlToBr" | "lnBlToTr", "w")
            | ("tab", "pos")
            | ("glow" | "softEdge" | "blur", "rad")
            | ("bodyPr", "lIns" | "tIns" | "rIns" | "bIns" | "spcCol")
            | ("tile", "tx" | "ty")
            | ("outerShdw" | "innerShdw" | "prstShdw" | "reflection", "dist" | "blurRad")
            | ("pPr" | "defPPr" | "lvl1pPr" | "lvl2pPr" | "lvl3pPr" | "lvl4pPr"
                | "lvl5pPr" | "lvl6pPr" | "lvl7pPr" | "lvl8pPr" | "lvl9pPr",
                "marL" | "marR" | "indent" | "defTabSz")
    );
    if is_emu_attr {
        return universal_measure_to_emu(value);
    }
    None
}

fn normalize_wp_drawing_measure(element: &str, name: &str, value: &str) -> Option<String> {
    let is_emu_attr = matches!(
        (element, name),
        ("extent", "cx" | "cy")
            | ("effectExtent", "l" | "t" | "r" | "b")
            | ("inline" | "anchor" | "wrapSquare" | "wrapTight" | "wrapThrough" | "wrapTopAndBottom",
               "distT" | "distB" | "distL" | "distR")
            | ("simplePos", "x" | "y")
    );
    if is_emu_attr {
        return universal_measure_to_emu(value);
    }
    None
}

fn universal_measure_to_emu(value: &str) -> Option<String> {
    let rounded = (universal_measure_in_points(value)? * 12700.0).round();
    (rounded.is_finite() && rounded >= i64::MIN as f64 && rounded < -(i64::MIN as f64))
        .then(|| (rounded as i64).to_string())
}

fn integer_value(value: f64) -> Option<String> {
    let rounded = value.round();
    (rounded.is_finite() && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded))
        .then(|| (rounded as i32).to_string())
}

/// ECMA-376 Part 2 (OPC): parts linked by relationship type may carry arbitrary
/// filenames (e.g. `styles2.xml`, `settings2.xml`, `fontTable2.xml`,
/// `numbering2.xml`). Alias any missing canonical WordprocessingML part (and
/// its `.rels` sidecar, if present) from the package / main-document
/// relationships so all downstream readers resolve them uniformly.
pub(crate) fn alias_canonical_parts(parts: &mut HashMap<String, Vec<u8>>) {
    use crate::compiler::resolve_zip_target;

    normalize_package_paths(parts);
    let find_target = |rels_path: &str, base_part: &str, suffix: &str, map: &HashMap<String, Vec<u8>>| {
        let xml = map.get(rels_path).and_then(|b| std::str::from_utf8(b).ok())?;
        let doc = Document::parse(xml).ok()?;
        doc.root_element().children().find_map(|rel| {
            if !is_ns(rel, PKG_REL_NS, "Relationship")
                || rel
                    .attribute("TargetMode")
                    .is_some_and(|mode| mode.eq_ignore_ascii_case("external"))
                || rel.attribute("Type").and_then(|uri| uri.strip_prefix(R_NS)) != Some(suffix)
            {
                return None;
            }
            let target = rel.attribute("Target").filter(|t| !t.is_empty())?;
            let resolved = resolve_zip_target(base_part, target);
            map.contains_key(&resolved).then_some(resolved)
        })
    };

    if !parts.contains_key("word/document.xml") {
        let source = find_target("_rels/.rels", "", "/officeDocument", parts)
            .or_else(|| {
                unique_part_names(parts)
                    .get("word/document.xml")
                    .and_then(|path| *path)
                    .map(str::to_owned)
            });
        if let Some(resolved) = source {
            alias_part(parts, &resolved, "word/document.xml");
        }
    }

    const CANONICAL_DOC_PARTS: &[(&str, &str)] = &[
        ("/styles", "word/styles.xml"),
        ("/settings", "word/settings.xml"),
        ("/fontTable", "word/fontTable.xml"),
        ("/numbering", "word/numbering.xml"),
        ("/webSettings", "word/webSettings.xml"),
        ("/footnotes", "word/footnotes.xml"),
        ("/endnotes", "word/endnotes.xml"),
        ("/comments", "word/comments.xml"),
        ("/theme", "word/theme/theme1.xml"),
    ];

    let Some(rels_xml) = parts
        .get("word/_rels/document.xml.rels")
        .and_then(|b| std::str::from_utf8(b).ok())
        .map(str::to_owned)
    else {
        return;
    };
    let Ok(doc) = Document::parse(&rels_xml) else {
        return;
    };

    let mut aliases: Vec<(String, String)> = Vec::new();
    for rel in doc.root_element().children() {
        if !is_ns(rel, PKG_REL_NS, "Relationship")
            || rel
                .attribute("TargetMode")
                .is_some_and(|mode| mode.eq_ignore_ascii_case("external"))
        {
            continue;
        }
        let Some(suffix) = rel.attribute("Type").and_then(|uri| uri.strip_prefix(R_NS)) else {
            continue;
        };
        let Some(&(_, canon)) = CANONICAL_DOC_PARTS.iter().find(|&&(s, _)| s == suffix) else {
            continue;
        };
        if parts.contains_key(canon) || aliases.iter().any(|(c, _)| c == canon) {
            continue;
        }
        let Some(target) = rel.attribute("Target").filter(|t| !t.is_empty()) else {
            continue;
        };
        let resolved = resolve_zip_target("word/document.xml", target);
        if resolved != canon && parts.contains_key(&resolved) {
            aliases.push((canon.to_string(), resolved));
        }
    }

    for (canon, resolved) in aliases {
        alias_part(parts, &resolved, &canon);
    }
}

/// Keep exact names authoritative. A package with two distinct names that
/// differ only in case cannot supply an unambiguous case-insensitive match.
fn unique_part_names(parts: &HashMap<String, Vec<u8>>) -> HashMap<String, Option<&str>> {
    let mut names = HashMap::with_capacity(parts.len());
    for name in parts.keys() {
        names
            .entry(name.to_ascii_lowercase())
            .and_modify(|previous| *previous = None)
            .or_insert(Some(name.as_str()));
    }
    names
}

fn relationship_source(path: &str) -> Option<String> {
    let (directory, file) = path.rsplit_once('/')?;
    let (name, extension) = file.rsplit_once('.')?;
    if !extension.eq_ignore_ascii_case("rels") {
        return None;
    }
    let (parent, rels_dir) = directory.rsplit_once('/').unwrap_or(("", directory));
    if !rels_dir.eq_ignore_ascii_case("_rels") {
        return None;
    }
    if name.is_empty() {
        return parent.is_empty().then(String::new);
    }
    if parent.is_empty() {
        return Some(name.to_owned());
    }
    Some(format!("{parent}/{name}"))
}

fn normalize_package_paths(parts: &mut HashMap<String, Vec<u8>>) {
    use crate::compiler::rels_path_for;

    let names = unique_part_names(parts);
    let mut updated = Vec::new();
    for (path, rels) in parts.iter() {
        let Some(source) = relationship_source(path) else {
            continue;
        };
        let source = if parts.contains_key(&source) {
            source.as_str()
        } else {
            names
                .get(&source.to_ascii_lowercase())
                .and_then(|name| *name)
                .unwrap_or(&source)
        };
        let sidecar = if source.is_empty() {
            "_rels/.rels".to_owned()
        } else {
            rels_path_for(source)
        };
        // Add the sidecar spelling readers derive from the source part name.
        let alias = (sidecar != *path
            && !parts.contains_key(&sidecar)
            && names.get(&path.to_ascii_lowercase()) == Some(&Some(path.as_str())))
        .then_some(sidecar);
        let rewritten = normalize_relationship_targets(source, rels, parts, &names);
        if alias.is_some() || rewritten.is_some() {
            updated.push((path.clone(), alias, rewritten));
        }
    }
    for (path, alias, rewritten) in updated {
        if let Some(bytes) = rewritten {
            parts.insert(path.clone(), bytes);
        }
        if let Some(alias) = alias {
            parts.insert(alias, parts[&path].clone());
        }
    }
}

fn normalize_relationship_targets(
    source: &str,
    rels: &[u8],
    parts: &HashMap<String, Vec<u8>>,
    names: &HashMap<String, Option<&str>>,
) -> Option<Vec<u8>> {
    use crate::{compiler::resolve_zip_target, revisions::escape_xml};

    let xml = std::str::from_utf8(rels).ok()?;
    let document = Document::parse(xml).ok()?;
    let mut edits = Vec::new();
    for rel in document.root_element().children() {
        let Some(target) = internal_relationship_target(rel) else {
            continue;
        };
        let value = target.value();
        // Keep URI fragments and queries with the relationship. Only resolve
        // the path component against the package.
        let (path, suffix) = value.split_at(value.find(['#', '?']).unwrap_or(value.len()));
        let path = path.replace('\\', "/");
        if path.is_empty()
            || path
                .split('/')
                .next()
                .is_some_and(|head| head.contains(':'))
            || path.starts_with("//")
        {
            continue;
        }
        let resolved = resolve_zip_target(source, &path);
        let lookup = |path: &str| {
            parts
                .get_key_value(path)
                .map(|(key, _)| key.as_str())
                .or_else(|| names.get(&path.to_ascii_lowercase()).and_then(|name| *name))
        };
        let actual =
            lookup(&resolved).or_else(|| decode_part_path(&resolved).as_deref().and_then(lookup));
        if let Some(actual) = actual
            && (actual != resolved || value.contains('\\'))
        {
            let absolute = escape_xml(&format!("/{actual}{suffix}"));
            edits.push((target.range_value(), Cow::Owned(absolute)));
        }
    }
    (!edits.is_empty()).then(|| apply_edits(xml, edits).into_bytes())
}

pub(crate) fn decode_part_path(path: &str) -> Option<String> {
    if !path.contains('%') {
        return None;
    }
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let high = char::from(bytes.next()?).to_digit(16)? as u8;
        let low = char::from(bytes.next()?).to_digit(16)? as u8;
        let byte = (high << 4) | low;
        // An encoded delimiter must not become URI syntax or a ZIP separator.
        if byte.is_ascii_control() || matches!(byte, b'/' | b'\\' | b'#' | b'?') {
            return None;
        }
        decoded.push(byte);
    }
    let decoded = String::from_utf8(decoded).ok()?;
    (!decoded
        .split('/')
        .any(|segment| matches!(segment, "." | "..")))
    .then_some(decoded)
}

pub(crate) fn internal_relationship_target<'a, 'input>(
    rel: Node<'a, 'input>,
) -> Option<roxmltree::Attribute<'a, 'input>> {
    if !is_ns(rel, PKG_REL_NS, "Relationship")
        || rel
            .attribute("TargetMode")
            .is_some_and(|mode| mode.eq_ignore_ascii_case("external"))
    {
        return None;
    }
    rel.attribute_node("Target")
}

fn alias_part(parts: &mut HashMap<String, Vec<u8>>, source: &str, alias: &str) {
    use crate::compiler::rels_path_for;

    let Some(bytes) = parts.get(source).cloned() else {
        return;
    };
    parts.insert(alias.to_owned(), bytes);
    let alias_rels = rels_path_for(alias);
    if parts.contains_key(&alias_rels) {
        return;
    }
    if let Some(rels) = parts.get(&rels_path_for(source)) {
        let same_directory =
            source.rsplit_once('/').map(|(dir, _)| dir) == alias.rsplit_once('/').map(|(dir, _)| dir);
        let rebased = (!same_directory)
            .then(|| rebase_internal_relationships(source, rels))
            .flatten();
        parts.insert(alias_rels, rebased.unwrap_or_else(|| rels.clone()));
    }
}

fn rebase_internal_relationships(source: &str, rels: &[u8]) -> Option<Vec<u8>> {
    use crate::{compiler::resolve_zip_target, revisions::escape_xml};

    let xml = std::str::from_utf8(rels).ok()?;
    let document = Document::parse(xml).ok()?;
    let mut edits = Vec::new();
    for rel in document.root_element().children() {
        let Some(target) = internal_relationship_target(rel) else {
            continue;
        };
        let value = target.value();
        if value.is_empty()
            || value.starts_with('/')
            || value.split(['/', '?', '#']).next().is_some_and(|head| head.contains(':'))
        {
            continue;
        }
        // OPC resolves a relative internal target against the original source
        // part. A package-absolute target retains that identity at the alias.
        let (path, suffix) = value.split_at(value.find(['#', '?']).unwrap_or(value.len()));
        let resolved = if path.is_empty() {
            source.to_owned()
        } else {
            resolve_zip_target(source, path)
        };
        let absolute = escape_xml(&format!("/{resolved}{suffix}"));
        edits.push((target.range_value(), Cow::Owned(absolute)));
    }
    (!edits.is_empty()).then(|| apply_edits(xml, edits).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml_util::{DGM_NS, MC_NS, attr_w, child_ns, child_w, desc_ns};

    fn standalone_preset(kind: &str, textbox: &str) -> String {
        format!(
            r#"<w:drawing xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
              <wp:anchor simplePos="0">
                <wp:positionH relativeFrom="rightMargin"><wp:posOffset>-12700</wp:posOffset></wp:positionH>
                <wp:extent cx="914400" cy="635000"/><wp:wrapNone/>
                <a:graphic><a:graphicData uri="{WPS_NS}"><wps:wsp>
                  <wps:spPr>
                    <a:xfrm flipH="1"><a:off x="320" y="-240"/><a:ext cx="800000" cy="600000"/></a:xfrm>
                    <a:prstGeom prst="{kind}"><a:avLst/></a:prstGeom>
                    <a:solidFill><a:srgbClr val="BE8A20"/></a:solidFill>
                    <a:ln w="12700"><a:solidFill><a:srgbClr val="203040"/></a:solidFill></a:ln>
                  </wps:spPr>
                  {textbox}
                  <wps:bodyPr/>
                </wps:wsp></a:graphicData></a:graphic>
              </wp:anchor>
            </w:drawing>"#
        )
    }

    #[test]
    fn lowers_standalone_preset_geometry_without_moving_the_anchor() {
        for kind in ["star5", "bracketPair"] {
            let xml = standalone_preset(kind, "");
            let (normalized, translated_strict) = normalize_xml(&xml, true).unwrap();
            assert!(!translated_strict);
            assert!(normalize_xml(&normalized, true).is_none());
            let document = Document::parse(&normalized).unwrap();
            let root = document.root_element();
            let anchor = child_ns(root, WP_NS, "anchor").unwrap();
            let position = child_ns(anchor, WP_NS, "positionH").unwrap();
            assert_eq!(position.attribute("relativeFrom"), Some("rightMargin"));
            assert_eq!(child_ns(position, WP_NS, "posOffset").unwrap().text(), Some("-12700"));
            let data = desc_ns(anchor, A_NS, "graphicData").unwrap();
            assert_eq!(data.attribute("uri"), Some(WPG_NS));
            let group = child_ns(data, WPG_NS, "wgp").unwrap();
            let group_transform = desc_ns(group, A_NS, "xfrm").unwrap();
            assert_eq!(child_ns(group_transform, A_NS, "ext").unwrap().attribute("cx"), Some("914400"));
            assert_eq!(child_ns(group_transform, A_NS, "chOff").unwrap().attribute("y"), Some("-240"));
            let shape = child_ns(group, WPS_NS, "wsp").unwrap();
            let properties = child_ns(shape, WPS_NS, "spPr").unwrap();
            assert_eq!(child_ns(properties, A_NS, "xfrm").unwrap().attribute("flipH"), Some("1"));
            assert!(child_ns(properties, A_NS, "solidFill").is_some());
            assert!(child_ns(properties, A_NS, "ln").is_some());
            let custom = child_ns(properties, A_NS, "custGeom").unwrap();
            let path_list = child_ns(custom, A_NS, "pathLst").unwrap();
            let paths: Vec<_> = path_list.children().filter(Node::is_element).collect();
            assert_eq!(paths[0].attribute("w"), Some("800000"));
            if kind == "star5" {
                assert_eq!(paths.len(), 1);
                assert_eq!(paths[0].children().filter(|n| is_ns(*n, A_NS, "lnTo")).count(), 9);
            } else {
                assert_eq!(paths.len(), 2);
                assert_eq!(paths[0].attribute("stroke"), Some("false"));
                assert_eq!(paths[1].attribute("fill"), Some("none"));
                assert_eq!(paths[1].children().filter(|n| is_ns(*n, A_NS, "arcTo")).count(), 4);
                assert!(child_ns(paths[1], A_NS, "close").is_none());
            }
        }
    }

    #[test]
    fn lowers_strict_presets_after_canonicalizing_the_shape_and_frame() {
        let xml = standalone_preset("rightBrace", "")
            .replace(A_NS, STRICT_DRAWING_NS)
            .replace(WP_NS, STRICT_DRAWING_WP_NS)
            .replace("<wps:", "<wp:")
            .replace("</wps:", "</wp:")
            .replace(">-12700</wp:posOffset>", ">-1pt</wp:posOffset>")
            .replace(r#"cx="914400""#, r#"cx="72pt""#)
            .replace(r#"cx="800000""#, r#"cx="60pt""#);
        let (normalized, translated_strict) = normalize_xml(&xml, true).unwrap();
        assert!(translated_strict);
        assert!(normalize_xml(&normalized, true).is_none());
        let document = Document::parse(&normalized).unwrap();
        let anchor = child_ns(document.root_element(), WP_NS, "anchor").unwrap();
        let pos = desc_ns(anchor, WP_NS, "posOffset").unwrap();
        assert_eq!(pos.text(), Some("-12700"));
        assert_eq!(
            child_ns(anchor, WP_NS, "extent").unwrap().attribute("cx"),
            Some("914400")
        );
        let group = desc_ns(anchor, WPG_NS, "wgp").unwrap();
        let shape = child_ns(group, WPS_NS, "wsp").unwrap();
        let custom = desc_ns(shape, A_NS, "custGeom").unwrap();
        let paths = child_ns(custom, A_NS, "pathLst").unwrap();
        let stroke = paths.last_element_child().unwrap();
        assert_eq!(stroke.attribute("w"), Some("762000"));
        assert_eq!(stroke.attribute("fill"), Some("none"));
        assert_eq!(
            stroke
                .children()
                .filter(|n| is_ns(*n, A_NS, "arcTo"))
                .count(),
            4
        );
    }

    #[test]
    fn lowers_group_shapes_without_replacing_the_group_or_transform() {
        let xml = standalone_preset("parallelogram", "")
            .replace(
                &format!(r#"uri="{WPS_NS}"><wps:wsp>"#),
                &format!(r#"uri="{WPG_NS}"><wpg:wgp xmlns:wpg="{WPG_NS}"><wps:wsp>"#),
            )
            .replace("</wps:wsp>", "</wps:wsp></wpg:wgp>")
            .replace(
                "<a:avLst/>",
                r#"<a:avLst><a:gd name="adj" fmla="val 40000"/></a:avLst>"#,
            );
        let (normalized, translated_strict) = normalize_xml(&xml, true).unwrap();
        assert!(!translated_strict);
        let document = Document::parse(&normalized).unwrap();
        let root = document.root_element();
        let groups: Vec<_> = root
            .descendants()
            .filter(|n| is_ns(*n, WPG_NS, "wgp"))
            .collect();
        assert_eq!(groups.len(), 1);
        let shape = child_ns(groups[0], WPS_NS, "wsp").unwrap();
        let transform = desc_ns(shape, A_NS, "xfrm").unwrap();
        assert_eq!(transform.attribute("flipH"), Some("1"));
        let custom = desc_ns(shape, A_NS, "custGeom").unwrap();
        let start = desc_ns(custom, A_NS, "pt").unwrap();
        assert_eq!(
            (start.attribute("x"), start.attribute("y")),
            (Some("240000"), Some("0"))
        );
    }

    #[test]
    fn preserves_nonvector_preset_stories_and_existing_presets() {
        let story = "<wps:txbx><w:txbxContent><w:p><w:r><w:t>Caption</w:t></w:r></w:p></w:txbxContent></wps:txbx>";
        for xml in [standalone_preset("star5", story), standalone_preset("roundRect", "")] {
            assert!(normalize_xml(&xml, true).is_none());
        }
    }

    #[test]
    fn default_word_namespace_accepts_bare_measures_and_prefers_qualified_attributes() {
        let mut bytes = format!(r#"<document xmlns="{STRICT_W_NS}" xmlns:q="{STRICT_W_NS}">
            <body><pgMar left="1in"/><tblW w="70%"/><jc val="start" q:val="end"/>
            <b val="false"/><other xmlns="urn:other" val="plain"/></body></document>"#).into_bytes();
        assert!(normalize_part("word/document.xml", &mut bytes));
        let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let find = |name: &str| doc.descendants().find(|n| n.has_tag_name(name)).unwrap();
        use crate::xml_util::{attr_w, onoff};
        assert_eq!(attr_w(find("pgMar"), "left"), Some("1440"));
        assert_eq!(attr_w(find("tblW"), "w"), Some("3500"));
        assert_eq!(attr_w(find("tblW"), "type"), Some("pct"));
        assert_eq!(attr_w(find("jc"), "val"), Some("end"));
        assert!(!onoff(Some(find("b")), true));
        assert_eq!(attr_w(find("other"), "val"), None);
    }

    #[test]
    fn drawing_measures_follow_each_vocabulary_independently_of_the_story() {
        for (word, drawing) in [(W_NS, A_NS), (STRICT_W_NS, A_NS), (W_NS, STRICT_DRAWING_NS)] {
            let mut xml = format!(r#"<document xmlns="{word}" xmlns:frame="{WP_NS}"
                    xmlns:art="{drawing}" xmlns:foreign="urn:other">
                <body><pgMar left="1in"/><frame:anchor distT="1pt">
                <frame:positionV><frame:posOffset>-3pt</frame:posOffset></frame:positionV>
                <frame:extent cx="1in" cy="12.7mm"/><art:ext cx="1in" cy="12.7mm"/>
                <art:srcRect l="12.5%"/><art:alpha val="80%"/>
                <foreign:ext cx="2in"/><t>1in</t></frame:anchor></body>
                </document>"#).into_bytes();
            assert_eq!(normalize_part("word/document.xml", &mut xml), word == STRICT_W_NS);
            let doc = Document::parse(std::str::from_utf8(&xml).unwrap()).unwrap();
            let get = |ns, name| desc_ns(doc.root_element(), ns, name).unwrap();
            assert_eq!(attr_w(get(W_NS, "pgMar"), "left"), Some("1440"));
            assert_eq!(get(WP_NS, "anchor").attribute("distT"), Some("12700"));
            assert_eq!(get(WP_NS, "posOffset").text(), Some("-38100"));
            for ext in [get(WP_NS, "extent"), get(A_NS, "ext")] {
                assert_eq!(ext.attribute("cx"), Some("914400"));
                assert_eq!(ext.attribute("cy"), Some("457200"));
            }
            assert_eq!(get(A_NS, "srcRect").attribute("l"), Some("12500"));
            assert_eq!(get(A_NS, "alpha").attribute("val"), Some("80000"));
            assert_eq!(get("urn:other", "ext").attribute("cx"), Some("2in"));
            assert_eq!(get(W_NS, "t").text(), Some("1in"));
            let once = xml.clone();
            assert!(!normalize_part("word/document.xml", &mut xml));
            assert_eq!(xml, once);
        }
    }

    #[test]
    fn drawing_text_and_geometry_keep_distinct_units() {
        let mut bytes = format!(r#"<root xmlns="{STRICT_DRAWING_NS}" xmlns:wp="{STRICT_DRAWING_WP_NS}">
            <rPr sz="12pt" kern="0.5pt" spc="-.25pt"/><spcPts val="2pt"/><buSzPts val="11pt"/>
            <tab pos="1cm"/><ln w="0.5pt"><prstDash val="dashDot"/></ln><lnL w="1pt"/>
            <wp:effectExtent l="-0.5pt" t="1mm" r="0" b="0"/><off x="-1cm" y="1in"/>
            <glow rad="2pt"/><ext cx="1in" cy="50%"/><other sz="12pt"/>
        </root>"#).into_bytes();
        assert!(normalize_part("word/drawings/drawing.xml", &mut bytes));
        let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
        for (element, key, value) in [
            ("rPr", "sz", "1200"), ("rPr", "kern", "50"), ("rPr", "spc", "-25"),
            ("spcPts", "val", "200"), ("buSzPts", "val", "1100"), ("tab", "pos", "360000"),
            ("ln", "w", "6350"), ("lnL", "w", "12700"), ("prstDash", "val", "dashDot"),
            ("off", "x", "-360000"), ("glow", "rad", "25400"), ("other", "sz", "12pt"),
            ("ext", "cy", "50%"),
        ] {
            assert_eq!(desc_ns(doc.root_element(), A_NS, element).unwrap().attribute(key), Some(value));
        }
        let effects = desc_ns(doc.root_element(), WP_NS, "effectExtent").unwrap();
        assert_eq!(effects.attribute("l"), Some("-6350"));
        assert_eq!(effects.attribute("t"), Some("36000"));
    }

    #[test]
    fn unprefixed_chart_measures_and_offset_text_trigger_normalization() {
        for (ns, element, expected) in [
            (WP_NS, "<posOffset>2pt</posOffset>", "<posOffset>25400</posOffset>"),
            (CDR_NS, r#"<ext cx="1pc"/>"#, r#"<ext cx="152400"/>"#),
            (C_NS, r#"<gapWidth val="125%"/>"#, r#"<gapWidth val="125"/>"#),
            (W_NS, r#"<sz val="11pt"/>"#, r#"<sz val="22"/>"#),
        ] {
            let mut xml = format!(r#"<root xmlns="{ns}">{element}</root>"#).into_bytes();
            assert!(!normalize_part("word/part.xml", &mut xml));
            assert!(std::str::from_utf8(&xml).unwrap().contains(expected));
        }
    }

    #[test]
    fn embedded_drawing_namespaces_do_not_select_strict_story_layout() {
        for (ns, strict) in [(W_NS, false), (STRICT_W_NS, true)] {
            let mut xml = format!(r#"<document xmlns="{ns}" xmlns:d="{STRICT_DRAWING_NS}">
                <body><d:graphic><d:graphicData uri="{STRICT_BASE}drawingml/picture"/>
                </d:graphic></body></document>"#).into_bytes();
            assert_eq!(normalize_part("word/document.xml", &mut xml), strict);
            let doc = Document::parse(std::str::from_utf8(&xml).unwrap()).unwrap();
            let data = desc_ns(doc.root_element(), A_NS, "graphicData").unwrap();
            assert_eq!(data.attribute("uri"), strict_namespace(&format!("{STRICT_BASE}drawingml/picture")));
        }
    }

    #[test]
    fn normalizes_strict_tab_alignment_and_keeps_other_tab_properties() {
        let xml = format!(
            r#"<q:pPr xmlns:q="{STRICT_W_NS}" xmlns:other="urn:other">
              <q:tabs>
                <q:tab q:val="start" q:pos="36pt" q:leader="dot" other:val="end"/>
                <q:tab q:val="end" q:pos="72pt"/>
                <q:tab q:val="clear" q:pos="108pt"/>
              </q:tabs>
              <q:jc q:val="start"/>
            </q:pPr>"#
        );
        let mut bytes = xml.into_bytes();
        assert!(normalize_part("word/styles.xml", &mut bytes));
        let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let root = doc.root_element();
        let tabs: Vec<_> = child_w(root, "tabs")
            .unwrap()
            .children()
            .filter(roxmltree::Node::is_element)
            .collect();
        assert_eq!(attr_w(tabs[0], "val"), Some("left"));
        assert_eq!(attr_w(tabs[0], "pos"), Some("720"));
        assert_eq!(attr_w(tabs[0], "leader"), Some("dot"));
        assert_eq!(tabs[0].attribute(("urn:other", "val")), Some("end"));
        assert_eq!(attr_w(tabs[1], "val"), Some("right"));
        assert_eq!(attr_w(tabs[1], "pos"), Some("1440"));
        assert_eq!(attr_w(tabs[2], "val"), Some("clear"));
        assert_eq!(attr_w(child_w(root, "jc").unwrap(), "val"), Some("start"));
        let normalized = bytes.clone();
        assert!(!normalize_part("word/styles.xml", &mut bytes));
        assert_eq!(bytes, normalized);
    }

    #[test]
    fn decodes_bomless_word_parts_before_normalizing_measures() {
        let xml = format!(
            r#"<w:document xmlns:w="{STRICT_W_NS}"><w:pgSz w:w="210mm"/><w:t>R&amp;D</w:t></w:document>"#
        );
        for encode in [u16::to_le_bytes, u16::to_be_bytes] {
            let mut bytes: Vec<_> = xml.encode_utf16().flat_map(encode).collect();
            assert!(normalize_part("word/document.xml", &mut bytes));
            let normalized = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
            let root = normalized.root_element();
            assert_eq!(attr_w(child_w(root, "pgSz").unwrap(), "w"), Some("11906"));
            assert_eq!(child_w(root, "t").unwrap().text(), Some("R&D"));
        }
    }

    #[test]
    fn translates_scoped_namespaces_and_measures_without_touching_content() {
        let xml = r#"<doc xmlns='http://purl.oclc.org/ooxml/wordprocessingml/main'
            xmlns:alt='http://purl.oclc.org/ooxml/wordprocessingml/main'
            xmlns:mc='http://schemas.openxmlformats.org/markup-compatibility/2006'>
            <p data=" > xmlns:no='http://purl.oclc.org/ooxml/drawingml/main'">
              <t>http://purl.oclc.org/ooxml/wordprocessingml/main</t>
              <tab alt:pos='-0.5in' alt:val='start'/>
              <tcW alt:w='72.5%' alt:type='pct'/>
              <pgSz alt:w='21.59cm' alt:h='792pt'/>
              <shape xmlns='http://purl.oclc.org/ooxml/drawingml/main'/>
              <d:graphic xmlns:d='http://purl.oclc.org/ooxml/drawingml/diagram'/>
              <mc:AlternateContent/>
            </p>
            <!-- xmlns='http://purl.oclc.org/ooxml/drawingml/main' -->
        </doc>"#;
        let (converted, translated_strict) = normalize_xml(xml, true).unwrap();
        assert!(translated_strict);
        let tree = Document::parse(&converted).unwrap();
        let root = tree.root_element();
        assert_eq!(root.tag_name().namespace(), Some(W_NS));
        let paragraph = child_w(root, "p").unwrap();
        assert_eq!(
            attr_w(child_w(paragraph, "tab").unwrap(), "pos"),
            Some("-720")
        );
        assert_eq!(
            attr_w(child_w(paragraph, "tcW").unwrap(), "w"),
            Some("3625")
        );
        assert_eq!(
            attr_w(child_w(paragraph, "pgSz").unwrap(), "w"),
            Some("12240")
        );
        assert_eq!(child_w(paragraph, "t").unwrap().text(), Some(STRICT_W_NS));
        let names: Vec<_> = paragraph
            .children()
            .filter_map(|n| n.tag_name().namespace())
            .collect();
        assert!(names.contains(&A_NS));
        assert!(names.contains(&DGM_NS));
        assert!(names.contains(&MC_NS));
        assert!(converted.contains("xmlns:no='http://purl.oclc.org/ooxml/drawingml/main'"));
        assert!(converted.contains("<!-- xmlns='http://purl.oclc.org/ooxml/drawingml/main' -->"));
    }

    #[test]
    fn changes_relationship_type_only_and_leaves_binary_and_transitional_parts_alone() {
        let xml = format!(
            r#"<Relationships xmlns="{PKG_REL_NS}"><Relationship Type="{STRICT_BASE}officeDocument/relationships/image" Target="{STRICT_BASE}image"/></Relationships>"#,
        );
        let mut bytes = xml.as_bytes().to_vec();
        normalize_part("word/media/image.bin", &mut bytes);
        assert_eq!(bytes, xml.as_bytes());
        normalize_part("word/_rels/document.xml.rels", &mut bytes);
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains(&format!("Type=\"{R_NS}/image\"")));
        assert!(text.contains(&format!("Target=\"{STRICT_BASE}image\"")));
        let pointer = bytes.as_ptr();
        let before = bytes.clone();
        normalize_part("word/_rels/document.xml.rels", &mut bytes);
        assert_eq!(bytes, before);
        assert_eq!(bytes.as_ptr(), pointer);
    }

    #[test]
    fn normalizes_strict_shape_names_without_rebinding_drawing_namespaces() {
        let xml = format!(r#"<w:document xmlns:w="{STRICT_W_NS}" xmlns:a="{STRICT_DRAWING_NS}"
                xmlns:wp="{STRICT_DRAWING_WP_NS}" xmlns:wne="{WORD_2006_NS}"
                xmlns:wps="{WPS_NS}" xmlns:docautoShape="urn:existing-shape-prefix">
            <w:body><w:p><w:r><w:drawing><wp:anchor><a:graphic>
                <a:graphicData uri="{WPS_NS}">
                    <wp:wsp><wp:cNvSpPr txBox="1"/><wp:spPr><a:ln w="9525"/></wp:spPr>
                        <wp:txbx><wne:txbxContent><w:p><w:r>
                            <w:t>Shape &amp; story: wp:wsp</w:t>
                            <w:drawing><wp:inline/></w:drawing>
                        </w:r></w:p></wne:txbxContent></wp:txbx>
                        <wp:bodyPr lIns="91440"/>
                    </wp:wsp>
                </a:graphicData>
            </a:graphic></wp:anchor></w:drawing></w:r></w:p>
            <a:graphicData uri="{WPS_NS}"><wps:wsp><wps:txbx>
                <wne:txbxContent><w:p><w:r><w:t>Canonical shape</w:t></w:r></w:p></wne:txbxContent>
            </wps:txbx></wps:wsp></a:graphicData>
            <a:graphicData uri="urn:other-payload"><wp:wsp><wp:txbx>
                <wne:txbxContent/>
            </wp:txbx></wp:wsp></a:graphicData>
            <docautoShape:keep/>
            </w:body></w:document>"#);
        let mut bytes = xml.into_bytes();
        assert!(normalize_part("word/document.xml", &mut bytes));
        let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let root = doc.root_element();
        let anchor = desc_ns(root, WP_NS, "anchor").unwrap();
        let shape = desc_ns(anchor, WPS_NS, "wsp").unwrap();
        let visual = desc_ns(shape, WPS_NS, "spPr").unwrap();
        let line = desc_ns(visual, A_NS, "ln").unwrap();
        let body = desc_ns(shape, WPS_NS, "bodyPr").unwrap();
        assert_eq!(line.attribute("w"), Some("9525"));
        assert_eq!(body.attribute("lIns"), Some("91440"));
        let textbox = desc_ns(shape, WPS_NS, "txbx").unwrap();
        let story = child_w(textbox, "txbxContent").unwrap();
        assert_eq!(
            desc_ns(story, W_NS, "t").unwrap().text(),
            Some("Shape & story: wp:wsp")
        );
        assert!(desc_ns(story, WP_NS, "inline").is_some());
        assert_eq!(
            root.descendants()
                .filter(|node| node.has_tag_name((W_NS, "txbxContent")))
                .count(),
            2
        );
        let other = desc_ns(root, WP_NS, "wsp").unwrap();
        assert!(desc_ns(other, WORD_2006_NS, "txbxContent").is_some());
        assert!(desc_ns(root, "urn:existing-shape-prefix", "keep").is_some());
        assert!(!normalize_part("word/document.xml", &mut bytes));
    }

    #[test]
    fn normalizes_nested_strict_group_payloads_without_rebinding_wp_anchor() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{STRICT_DRAWING_WP_NS}" xmlns:a="{STRICT_DRAWING_NS}"
                         xmlns:pic="http://purl.oclc.org/ooxml/drawingml/picture">
                <a:graphic><a:graphicData uri="{WPG_NS}">
                    <wp:wgp><wp:grpSpPr><a:xfrm/></wp:grpSpPr>
                        <wp:grpSp><wp:cNvGrpSpPr/><wp:wsp><wp:spPr/></wp:wsp>
                          <pic:pic><pic:spPr/></pic:pic></wp:grpSp>
                    </wp:wgp>
                </a:graphicData></a:graphic>
            </wp:anchor>"#
        );
        let (normalized, translated) = normalize_xml(&xml, false).unwrap();
        assert!(translated);
        let doc = Document::parse(&normalized).unwrap();
        assert!(doc.root_element().has_tag_name((crate::xml_util::WP_NS, "anchor")));
        for (ns, local) in [
            (WPG_NS, "wgp"), (WPG_NS, "grpSp"), (WPG_NS, "grpSpPr"),
            (WPS_NS, "wsp"), (WPS_NS, "spPr"),
            ("http://schemas.openxmlformats.org/drawingml/2006/picture", "pic"),
        ] {
            assert!(doc.descendants().any(|node| node.has_tag_name((ns, local))), "{ns} {local}");
        }
    }

    #[test]
    fn exposes_standalone_strict_object_previews_to_the_drawing_reader() {
        let xml = format!(
            r#"<w:r xmlns:w="{STRICT_W_NS}" xmlns:a="{STRICT_DRAWING_NS}">
                <w:object xmlns:wp="{STRICT_DRAWING_WP_NS}"
                          xmlns:r="{STRICT_BASE}officeDocument/relationships">
                    <w:drawing><wp:inline><wp:extent cx="1in" cy="2in"/>
                        <a:blip r:embed="preview"/>
                    </wp:inline></w:drawing>
                    <w:objectEmbed r:id="embedded-object"/>
                </w:object>
                <w:object xmlns:v="urn:schemas-microsoft-com:vml">
                    <v:shape/><w:drawing/>
                </w:object>
            </w:r>"#
        );
        let (normalized, translated) = normalize_xml(&xml, false).unwrap();
        assert!(translated);
        let document = Document::parse(&normalized).unwrap();
        let run = document.root_element();
        let drawing = child_ns(run, W_NS, "drawing").unwrap();
        let inline = child_ns(drawing, WP_NS, "inline").unwrap();
        assert_eq!(child_ns(inline, WP_NS, "extent").unwrap().attribute("cx"), Some("914400"));
        assert_eq!(child_ns(inline, A_NS, "blip").unwrap().attribute((R_NS, "embed")), Some("preview"));
        assert!(child_ns(run, W_NS, "object").is_some());
    }

    #[test]
    fn normalizes_anchor_percentages_and_measures_in_both_mc_branches() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{STRICT_DRAWING_WP_NS}" xmlns:mc="{MC_NS}"
                    xmlns:ext="{WP14_NS}" xmlns:w="{STRICT_W_NS}">
              <mc:AlternateContent>
                <mc:Choice Requires="ext"><wp:positionH relativeFrom="page">
                  <ext:pctPosHOffset>45.5%</ext:pctPosHOffset>
                </wp:positionH></mc:Choice>
                <mc:Fallback><wp:positionH relativeFrom="page">
                  <wp:posOffset>36pt</wp:posOffset>
                </wp:positionH></mc:Fallback>
              </mc:AlternateContent>
              <mc:AlternateContent>
                <mc:Choice Requires="ext"><wp:positionV relativeFrom="page">
                  <ext:pctPosVOffset>66%</ext:pctPosVOffset>
                </wp:positionV></mc:Choice>
                <mc:Fallback><wp:positionV relativeFrom="page">
                  <wp:posOffset>72pt</wp:posOffset>
                </wp:positionV></mc:Fallback>
              </mc:AlternateContent>
              <ext:sizeRelH relativeFrom="page"><ext:pctWidth>95%</ext:pctWidth></ext:sizeRelH>
              <ext:sizeRelV relativeFrom="page"><ext:pctHeight>95%</ext:pctHeight></ext:sizeRelV>
              <w:pPr><w:spacing w:before="40pt" w:after="24pt"/>
                <w:ind w:start="108pt" w:hanging="18pt"/></w:pPr>
            </wp:anchor>"#
        );
        let (normalized, translated) = normalize_xml(&xml, false).unwrap();
        assert!(translated);
        let doc = Document::parse(&normalized).unwrap();
        let anchor = doc.root_element();
        for (local, expected) in [
            ("pctPosHOffset", "45500"), ("pctPosVOffset", "66000"),
            ("pctWidth", "95000"), ("pctHeight", "95000"),
        ] {
            assert_eq!(desc_ns(anchor, WP14_NS, local).unwrap().text(), Some(expected));
        }
        let alternates = anchor.children().filter(|node| is_ns(*node, MC_NS, "AlternateContent"));
        for (alternate, (axis, expected)) in
            alternates.zip([("positionH", "457200"), ("positionV", "914400")])
        {
            let fallback = crate::xml_util::alternate_content_branch(alternate).unwrap();
            assert!(is_ns(fallback, MC_NS, "Fallback"));
            let position = child_ns(fallback, WP_NS, axis).unwrap();
            assert_eq!(child_ns(position, WP_NS, "posOffset").unwrap().text(), Some(expected));
        }
        let spacing = desc_ns(anchor, W_NS, "spacing").unwrap();
        assert_eq!(spacing.attribute((W_NS, "before")), Some("800"));
        assert_eq!(spacing.attribute((W_NS, "after")), Some("480"));
        let ind = desc_ns(anchor, W_NS, "ind").unwrap();
        assert_eq!(ind.attribute((W_NS, "start")), Some("2160"));
        assert_eq!(ind.attribute((W_NS, "hanging")), Some("360"));
    }

    #[test]
    fn normalizes_mixed_word_shape_payload_and_strict_chart_measures() {
        let xml = format!(
            r#"<root xmlns:wp="{STRICT_DRAWING_WP_NS}" xmlns:a="{A_NS}"
                    xmlns:sa="{STRICT_DRAWING_NS}" xmlns:c="{STRICT_CHART_NS}" xmlns:mc="{MC_NS}">
              <mc:AlternateContent>
                <mc:Choice Requires="wp"><wp:inline><a:graphic>
                  <a:graphicData uri="{WPS_NS}"><wp:wsp><wp:spPr/>
                    <wp:bodyPr lIns="0.1in"/>
                  </wp:wsp></a:graphicData>
                </a:graphic></wp:inline></mc:Choice>
                <mc:Fallback><c:gapWidth val="175%"/><c:overlap val="-25%"/>
                  <sa:normAutofit fontScale="85%" lnSpcReduction="10%"/>
                  <sa:buSzPct val="75%"/>
                  <sa:scrgbClr r="25%" g="50%" b="100%"/>
                  <sa:tile sx="75%" sy="25%" tx="1pt" ty="-1pt"/>
                  <sa:alphaModFix amt="60%"/>
                  <wp:positionH relativeFrom="page"><wp:posOffset>-0.1in</wp:posOffset></wp:positionH>
                  <a:graphicData uri="{STRICT_DRAWING_NS}"/>
                </mc:Fallback>
              </mc:AlternateContent>
            </root>"#
        );
        let (normalized, translated) = normalize_xml(&xml, false).unwrap();
        assert!(translated);
        let doc = Document::parse(&normalized).unwrap();
        let root = doc.root_element();
        let alternate = desc_ns(root, MC_NS, "AlternateContent").unwrap();
        let choice = crate::xml_util::alternate_content_branch(alternate).unwrap();
        let inline = child_ns(choice, WP_NS, "inline").unwrap();
        assert!(desc_ns(inline, WPS_NS, "wsp").is_some());
        assert_eq!(desc_ns(root, C_NS, "gapWidth").unwrap().attribute("val"), Some("175"));
        assert_eq!(desc_ns(root, C_NS, "overlap").unwrap().attribute("val"), Some("-25"));
        let autofit = desc_ns(root, A_NS, "normAutofit").unwrap();
        assert_eq!(autofit.attribute("fontScale"), Some("85000"));
        assert_eq!(autofit.attribute("lnSpcReduction"), Some("10000"));
        assert_eq!(desc_ns(root, A_NS, "buSzPct").unwrap().attribute("val"), Some("75000"));
        assert_eq!(desc_ns(inline, WPS_NS, "bodyPr").unwrap().attribute("lIns"), Some("91440"));
        assert_eq!(desc_ns(root, A_NS, "scrgbClr").unwrap().attribute("r"), Some("25000"));
        let tile = desc_ns(root, A_NS, "tile").unwrap();
        assert_eq!(tile.attribute("sx"), Some("75000"));
        assert_eq!(tile.attribute("ty"), Some("-12700"));
        assert_eq!(desc_ns(root, A_NS, "alphaModFix").unwrap().attribute("amt"), Some("60000"));
        assert_eq!(desc_ns(root, WP_NS, "posOffset").unwrap().text(), Some("-91440"));
        assert!(root.descendants().any(|n| n.has_tag_name((A_NS, "graphicData"))
            && n.attribute("uri") == Some(A_NS)));
    }

    #[test]
    fn transitional_word_shape_aliases_keep_the_anchor_and_foreign_content() {
        let xml = format!(
            r#"<root xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:w="{W_NS}" xmlns:old="{WORD_2006_NS}">
              <wp:inline><a:graphic><a:graphicData uri="{WPS_NS}">
                <wp:wsp><wp:spPr/><wp:txbx><old:txbxContent>
                  <w:p><w:r><w:t>Label</w:t></w:r></w:p>
                </old:txbxContent></wp:txbx></wp:wsp>
              </a:graphicData></a:graphic></wp:inline>
              <wp:wsp/><old:txbxContent/>
            </root>"#
        );
        let mut part = xml.into_bytes();
        assert!(!normalize_part("word/document.xml", &mut part));
        let doc = Document::parse(std::str::from_utf8(&part).unwrap()).unwrap();
        let root = doc.root_element();
        let inline = child_ns(root, WP_NS, "inline").unwrap();
        let shape = desc_ns(inline, WPS_NS, "wsp").unwrap();
        assert!(child_ns(shape, WPS_NS, "spPr").is_some());
        let story = desc_ns(shape, W_NS, "txbxContent").unwrap();
        assert_eq!(desc_ns(story, W_NS, "t").and_then(|node| node.text()), Some("Label"));
        assert!(child_ns(root, WP_NS, "wsp").is_some());
        assert!(child_ns(root, WORD_2006_NS, "txbxContent").is_some());
    }

    #[test]
    fn strict_shape_paths_convert_measures_and_keep_guide_references() {
        let xml = format!(
            r#"<a:custGeom xmlns:a="{STRICT_DRAWING_NS}">
                <a:rect l="-0.1in" t="t" r="r" b="12pt"/>
                <a:pathLst><a:path><a:moveTo><a:pt x="2pt" y="vc"/></a:moveTo>
                  <a:arcTo wR="1in" hR="hd2" stAng="cd4" swAng="5400000"/>
                </a:path></a:pathLst>
            </a:custGeom>"#
        );
        let (xml, translated) = normalize_xml(&xml, false).unwrap();
        assert!(translated);
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();
        let rect = child_ns(root, A_NS, "rect").unwrap();
        assert_eq!(rect.attribute("l"), Some("-91440"));
        assert_eq!(rect.attribute("b"), Some("152400"));
        assert_eq!(rect.attribute("r"), Some("r"));
        let pt = desc_ns(root, A_NS, "pt").unwrap();
        assert_eq!(pt.attribute("x"), Some("25400"));
        assert_eq!(pt.attribute("y"), Some("vc"));
        let arc = desc_ns(root, A_NS, "arcTo").unwrap();
        assert_eq!(arc.attribute("wR"), Some("914400"));
        assert_eq!(arc.attribute("hR"), Some("hd2"));
        assert_eq!(arc.attribute("stAng"), Some("cd4"));
    }

    #[test]
    fn normalizes_default_namespace_shading_diagonals_and_math_properties() {
        let xml = format!(r#"<tc xmlns="{STRICT_W_NS}"><tcPr>
            <shd val="pct10" fill="auto" color="auto"/>
            <tcBorders><tl2br sz="2pt" space="1pt"/><tr2bl sz="0.5pt"/></tcBorders>
            </tcPr><p><oMath xmlns="{STRICT_BASE}officeDocument/math">
            <grow val="false"/><begChr val="["/></oMath></p></tc>"#);
        let (xml, _) = normalize_xml(&xml, true).unwrap();
        let doc = Document::parse(&xml).unwrap();
        let get = |name| desc_ns(doc.root(), W_NS, name).unwrap();
        assert_eq!(attr_w(get("shd"), "fill"), Some("E6E6E6"));
        assert_eq!(attr_w(get("tl2br"), "sz"), Some("16"));
        assert_eq!(attr_w(get("tl2br"), "space"), Some("1"));
        assert_eq!(attr_w(get("tr2bl"), "sz"), Some("4"));
        for (name, value) in [("grow", "false"), ("begChr", "[")] {
            let item = desc_ns(doc.root(), crate::xml_util::M_NS, name).unwrap();
            assert_eq!(crate::xml_util::attr_m(item, "val"), Some(value));
        }
    }

    #[test]
    fn materializes_only_automatic_percentage_shading_for_cells() {
        let xml = format!(
            r#"<w:tr xmlns:w="{STRICT_W_NS}">
                <w:tc><w:tcPr><w:shd w:val="pct10" w:color="auto" w:fill="auto"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:shd w:val="pct10" w:color="auto" w:fill="auto" w:themeFill="accent1"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:shd w:val="pct10" w:color="auto" w:fill="123456"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:shd w:val="clear" w:color="auto" w:fill="auto"/></w:tcPr>
                    <w:p><w:pPr><w:shd w:val="pct10" w:color="auto" w:fill="auto"/></w:pPr></w:p>
                </w:tc>
            </w:tr>"#
        );
        let (normalized, translated) = normalize_xml(&xml, false).unwrap();
        assert!(translated);
        let doc = Document::parse(&normalized).unwrap();
        let fills: Vec<_> = doc
            .descendants()
            .filter(|node| node.has_tag_name((W_NS, "shd")))
            .map(|node| attr_w(node, "fill").unwrap())
            .collect();
        assert_eq!(fills, ["E6E6E6", "auto", "123456", "auto", "auto"]);
    }

    #[test]
    fn recovers_repeated_table_paragraph_properties_in_word_order() {
        for (ns, before, superseded) in [(W_NS, "200", "100"), (STRICT_W_NS, "10pt", "5pt")] {
            let xml = format!(r#"<w:document xmlns:w="{ns}"><w:body>
                <w:tbl><w:tr><w:tc>
                    <w:p><w:pPr><w:jc w:val="center"/><w:spacing w:before="{superseded}"/></w:pPr>
                        <w:pPr><w:jc w:val="start"/><w:spacing w:before="{before}"/>
                        <w:pStyle w:val="Caption"/></w:pPr><w:r><w:t>Title</w:t></w:r>
                    </w:p>
                    <w:p><w:pPr><w:jc w:val="right"/><w:keepNext/><w:jc w:val="center"/>
                        </w:pPr><w:r><w:t>Cell</w:t></w:r></w:p>
                </w:tc></w:tr></w:tbl>
                <w:p><w:pPr><w:jc w:val="left"/><w:jc w:val="right"/></w:pPr></w:p>
            </w:body></w:document>"#);
            let mut bytes = xml.into_bytes();
            assert_eq!(normalize_part("word/document.xml", &mut bytes), ns == STRICT_W_NS);
            let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
            let body = child_w(doc.root_element(), "body").unwrap();
            let row = child_w(child_w(body, "tbl").unwrap(), "tr").unwrap();
            let cell = child_w(row, "tc").unwrap();
            let mut paragraphs = cell.children().filter(|node| node.has_tag_name((W_NS, "p")));
            let caption = paragraphs.next().unwrap();
            let caption_pr = child_w(caption, "pPr").unwrap();
            let count = |parent: Node, name| {
                parent.children().filter(|node| node.has_tag_name((W_NS, name))).count()
            };
            assert_eq!(count(caption, "pPr"), 1);
            assert_eq!(attr_w(child_w(caption_pr, "jc").unwrap(), "val"), Some("start"));
            assert_eq!(attr_w(child_w(caption_pr, "spacing").unwrap(), "before"), Some("200"));
            assert_eq!(attr_w(child_w(caption_pr, "pStyle").unwrap(), "val"), Some("Caption"));
            let cell_pr = child_w(paragraphs.next().unwrap(), "pPr").unwrap();
            assert_eq!(count(cell_pr, "jc"), 1);
            assert_eq!(attr_w(child_w(cell_pr, "jc").unwrap(), "val"), Some("center"));
            assert!(child_w(cell_pr, "keepNext").is_some());
            let body_pr = child_w(child_w(body, "p").unwrap(), "pPr").unwrap();
            assert_eq!(count(body_pr, "jc"), 2);

            let pointer = bytes.as_ptr();
            assert!(!normalize_part("word/document.xml", &mut bytes));
            assert_eq!(bytes.as_ptr(), pointer);
        }
    }

    #[test]
    fn strict_graphic_payload_uses_its_canonical_namespace_identifier() {
        let picture = format!("{STRICT_BASE}drawingml/picture");
        let xml = format!(r#"<a:graphic xmlns:a="{STRICT_DRAWING_NS}">
            <a:graphicData uri="{picture}" title="{picture}"/>
            <a:graphicData uri="urn:vendor:custom"/></a:graphic>"#);
        let (normalized, strict) = normalize_xml(&xml, false).unwrap();
        assert!(strict);
        let tree = Document::parse(&normalized).unwrap();
        let mut data = tree.root_element().children().filter(Node::is_element);
        let first = data.next().unwrap();
        assert_eq!(first.attribute("uri"), strict_namespace(&picture));
        assert_eq!(first.attribute("title"), Some(picture.as_str()));
        assert_eq!(data.next().unwrap().attribute("uri"), Some("urn:vendor:custom"));
    }

    #[test]
    fn normalizes_utf16_strict_parts() {
        let input = format!("<r xmlns='{STRICT_W_NS}'/>");
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(input.encode_utf16().flat_map(u16::to_le_bytes));
        normalize_part("word/document.xml", &mut utf16);
        assert_eq!(
            String::from_utf8(utf16).unwrap(),
            format!("<r xmlns='{W_NS}'/>")
        );
    }

    #[test]
    fn docx_compiler_resolves_strict_story_relationships() {
        use std::io::{Cursor, Write};
        use zip::{ZipWriter, write::SimpleFileOptions};

        let rels_ns = format!("{STRICT_BASE}officeDocument/relationships");
        let main = format!(
            r#"<w:document xmlns:w="{STRICT_W_NS}" xmlns:r="{rels_ns}"><w:body>
            <w:p><w:r><w:t>Strict body</w:t></w:r></w:p>
            <w:sectPr><w:headerReference w:type="default" r:id="rId7"/>
            <w:pgSz w:w="612pt" w:h="792pt"/></w:sectPr></w:body></w:document>"#,
        );
        let rels = format!(
            r#"<Relationships xmlns="{PKG_REL_NS}"><Relationship Id="rId7" Type="{rels_ns}/header" Target="header1.xml"/></Relationships>"#,
        );
        let header = format!(
            r#"<w:hdr xmlns:w="{STRICT_W_NS}"><w:p><w:r><w:t>Strict header</w:t></w:r></w:p></w:hdr>"#,
        );
        for directory in ["word", "stories"] {
            let main_path = format!("{directory}/document.xml");
            let package_rels = format!(
                r#"<Relationships xmlns="{PKG_REL_NS}"><Relationship Id="main" Type="{rels_ns}/officeDocument" Target="{main_path}"/></Relationships>"#,
            );
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            for (path, xml) in [
                ("_rels/.rels".to_owned(), package_rels.as_str()),
                (main_path, main.as_str()),
                (format!("{directory}/_rels/document.xml.rels"), rels.as_str()),
                (format!("{directory}/header1.xml"), header.as_str()),
            ] {
                zip.start_file(path, SimpleFileOptions::default()).unwrap();
                zip.write_all(xml.as_bytes()).unwrap();
            }
            let docx = zip.finish().unwrap().into_inner();
            let source = crate::compile_docx_bytes_to_typst(&docx)
                .unwrap()
                .typst_source;
            assert!(source.contains("Strict body"), "{directory}");
            assert!(source.contains("Strict header"), "{directory}");
            assert!(source.contains("612.00pt"), "{directory}");
        }
    }

    #[test]
    fn aliases_nonstandard_opc_parts_and_rels_sidecars() {
        let rels = format!(
            r#"<Relationships xmlns="{PKG_REL_NS}">
              <Relationship Id="r1" Type="{R_NS}/styles" Target="styles2.xml"/>
              <Relationship Id="r2" Type="{R_NS}/settings" Target="settings2.xml"/>
              <Relationship Id="r3" Type="{R_NS}/fontTable" Target="fontTable2.xml"/>
              <Relationship Id="r4" Type="{R_NS}/numbering" Target="numbering2.xml"/>
              <Relationship Id="r5" Type="{R_NS}/webSettings" Target="webSettings2.xml"/>
            </Relationships>"#
        );
        let mut parts = HashMap::from([
            ("word/_rels/document.xml.rels".into(), rels.into_bytes()),
            ("word/styles2.xml".into(), b"<w:styles/>".to_vec()),
            ("word/settings2.xml".into(), b"<w:settings/>".to_vec()),
            ("word/fontTable2.xml".into(), b"<w:fonts/>".to_vec()),
            ("word/_rels/fontTable2.xml.rels".into(), b"<Relationships/>".to_vec()),
            ("word/numbering2.xml".into(), b"<w:numbering/>".to_vec()),
            ("word/webSettings2.xml".into(), b"<w:webSettings/>".to_vec()),
            // Existing canonical part must not be overwritten.
            ("word/styles.xml".into(), b"<w:styles existing='1'/>".to_vec()),
        ]);
        alias_canonical_parts(&mut parts);
        assert_eq!(parts["word/styles.xml"], b"<w:styles existing='1'/>");
        assert_eq!(parts["word/settings.xml"], b"<w:settings/>");
        assert_eq!(parts["word/fontTable.xml"], b"<w:fonts/>");
        assert_eq!(parts["word/_rels/fontTable.xml.rels"], b"<Relationships/>");
        assert_eq!(parts["word/numbering.xml"], b"<w:numbering/>");
        assert_eq!(parts["word/webSettings.xml"], b"<w:webSettings/>");
    }

    #[test]
    fn relocated_parts_keep_their_relationship_bases() {
        let rels = |body: &str| format!(r#"<rels:Relationships xmlns:rels="{PKG_REL_NS}">{body}</rels:Relationships>"#);
        let mut parts = HashMap::from([
            ("_rels/.rels".to_owned(), rels(&format!(
                r#"<rels:Relationship Id="main" Type="{R_NS}/officeDocument" Target="stories/main.xml"/>"#,
            )).into_bytes()),
            ("stories/main.xml".to_owned(), b"<document/>".to_vec()),
            ("stories/_rels/main.xml.rels".to_owned(), rels(&format!(
                r#"<rels:Relationship Id="notes" Type="{R_NS}/footnotes" Target="../notes/story.xml"/>
                   <rels:Relationship Id="header" Type="{R_NS}/header" Target="headers/title.xml"/>
                   <rels:Relationship Id="link" Type="{R_NS}/hyperlink" Target="outside?x=1&amp;y=2" TargetMode="External"/>
                   <rels:Relationship Id="legacyLink" Type="{R_NS}/hyperlink" Target="https://example.test/x"/>"#,
            )).into_bytes()),
            ("notes/story.xml".to_owned(), b"<footnotes/>".to_vec()),
            ("notes/_rels/story.xml.rels".to_owned(), rels(&format!(
                r##"<rels:Relationship Id="image" Type="{R_NS}/image" Target='media/a&amp;b.png'/>
                   <rels:Relationship Id="chart" Type="{R_NS}/chart" Target="/charts/chart.xml"/>
                   <rels:Relationship Id="asset" Type="{R_NS}/image" Target="media/foo.png?src=x/y#view"/>
                   <rels:Relationship Id="fragment" Type="{R_NS}/hyperlink" Target="#note/a/../b"/>"##,
            )).into_bytes()),
        ]);
        let original_rels = parts["stories/_rels/main.xml.rels"].clone();
        alias_canonical_parts(&mut parts);
        assert_eq!(parts["word/document.xml"], b"<document/>");
        assert_eq!(parts["word/footnotes.xml"], b"<footnotes/>");
        assert_eq!(parts["stories/_rels/main.xml.rels"], original_rels);

        let main_rels = crate::compiler::parse_rels(&parts, "word/_rels/document.xml.rels");
        assert_eq!(main_rels["notes"], "/notes/story.xml");
        assert_eq!(main_rels["header"], "/stories/headers/title.xml");
        let links = crate::compiler::parse_external_hyperlinks(&parts, "word/_rels/document.xml.rels");
        assert_eq!(links["link"], "outside?x=1&y=2");
        assert_eq!(links["legacyLink"], "https://example.test/x");

        let notes_rels = crate::compiler::parse_rels(&parts, "word/_rels/footnotes.xml.rels");
        assert_eq!(notes_rels["image"], "/notes/media/a&b.png");
        assert_eq!(notes_rels["chart"], "/charts/chart.xml");
        assert_eq!(notes_rels["fragment"], "/notes/story.xml#note/a/../b");
        assert_eq!(notes_rels["asset"], "/notes/media/foo.png?src=x/y#view");
        let entry = |uri| crate::compiler::resolve_zip_target("word/footnotes.xml", uri);
        assert_eq!(entry(&notes_rels["asset"]), "notes/media/foo.png");
        assert_eq!(entry("#note"), "word/footnotes.xml");
        assert_eq!(entry("../media/foo%23bar.png#view"), "media/foo%23bar.png");
        let once = parts.clone();
        alias_canonical_parts(&mut parts);
        assert_eq!(parts, once);
    }

    #[test]
    fn normalizes_strict_drawingml_percentages_emu_word_measures_and_cell_margins() {
        let xml = format!(
            r#"<w:document xmlns:w="{STRICT_W_NS}" xmlns:a="{STRICT_DRAWING_NS}" xmlns:wp="{STRICT_DRAWING_WP_NS}">
              <w:body>
                <w:tbl>
                  <w:tblPr>
                    <w:tblCellMar>
                      <w:top w:w="0pt" w:type="dxa"/>
                      <w:start w:w="5.40pt" w:type="dxa"/>
                      <w:bottom w:w="0pt" w:type="dxa"/>
                      <w:end w:w="8.25pt" w:type="dxa"/>
                    </w:tblCellMar>
                  </w:tblPr>
                  <w:tr><w:tc>
                    <w:tcPr><w:tcMar><w:start w:w="0pt" w:type="dxa"/></w:tcMar></w:tcPr>
                    <w:p><w:r>
                      <w:rPr><w:fitText w:val="144pt"/></w:rPr>
                      <w:ruby><w:rubyPr>
                        <w:hps w:val="7pt"/><w:hpsBaseText w:val="22"/><w:hpsRaise w:val="0.5cm"/>
                      </w:rubyPr></w:ruby>
                      <w:fldChar><w:ffData><w:checkBox><w:size w:val="10pt"/></w:checkBox></w:ffData></w:fldChar>
                      <w:drawing><wp:inline distL="0pt"><wp:extent cx="1in" cy="2cm"/>
                        <a:graphic><a:graphicData uri="{STRICT_BASE}drawingml/picture">
                          <a:blipFill><a:srcRect b="39.047%" t="2.667%"/></a:blipFill>
                          <a:solidFill><a:schemeClr val="accent1"><a:tint val="67%"/><a:lumMod val="105%"/><a:alpha val="35%"/></a:schemeClr></a:solidFill>
                          <a:gradFill><a:gsLst><a:gs pos="50%"/></a:gsLst></a:gradFill>
                          <a:ln w="1.5pt"><a:miter lim="800%"/></a:ln>
                        </a:graphicData></a:graphic>
                      </wp:inline></w:drawing>
                    </w:r></w:p>
                  </w:tc></w:tr>
                </w:tbl>
                <w:settings>
                  <w:hyphenationZone w:val="21.25pt"/>
                  <w:drawingGridHorizontalSpacing w:val="6pt"/>
                  <w:drawingGridVerticalSpacing w:val="8.15pt"/>
                </w:settings>
              </w:body>
            </w:document>"#
        );
        let (converted, translated) = normalize_xml(&xml, true).unwrap();
        assert!(translated);
        let doc = Document::parse(&converted).unwrap();
        let root = doc.root_element();
        let tbl_mar = desc_ns(root, W_NS, "tblCellMar").unwrap();
        assert_eq!(attr_w(child_w(tbl_mar, "left").unwrap(), "w"), Some("108"));
        assert_eq!(attr_w(child_w(tbl_mar, "right").unwrap(), "w"), Some("165"));
        let tc_mar = desc_ns(root, W_NS, "tcMar").unwrap();
        assert_eq!(attr_w(child_w(tc_mar, "left").unwrap(), "w"), Some("0"));
        assert_eq!(attr_w(desc_ns(root, W_NS, "fitText").unwrap(), "val"), Some("2880"));
        for (tag, half_points) in [("hps", "14"), ("hpsBaseText", "22"), ("hpsRaise", "28"), ("size", "20")] {
            assert_eq!(attr_w(desc_ns(root, W_NS, tag).unwrap(), "val"), Some(half_points));
        }
        assert_eq!(attr_w(desc_ns(root, W_NS, "hyphenationZone").unwrap(), "val"), Some("425"));
        assert_eq!(attr_w(desc_ns(root, W_NS, "drawingGridHorizontalSpacing").unwrap(), "val"), Some("120"));
        assert_eq!(attr_w(desc_ns(root, W_NS, "drawingGridVerticalSpacing").unwrap(), "val"), Some("163"));
        let src_rect = desc_ns(root, A_NS, "srcRect").unwrap();
        assert_eq!(src_rect.attribute("b"), Some("39047"));
        assert_eq!(src_rect.attribute("t"), Some("2667"));
        assert_eq!(desc_ns(root, A_NS, "tint").unwrap().attribute("val"), Some("67000"));
        assert_eq!(desc_ns(root, A_NS, "lumMod").unwrap().attribute("val"), Some("105000"));
        assert_eq!(desc_ns(root, A_NS, "alpha").unwrap().attribute("val"), Some("35000"));
        assert_eq!(desc_ns(root, A_NS, "gs").unwrap().attribute("pos"), Some("50000"));
        assert_eq!(desc_ns(root, A_NS, "miter").unwrap().attribute("lim"), Some("800000"));
        assert_eq!(desc_ns(root, A_NS, "ln").unwrap().attribute("w"), Some("19050"));
        let extent = desc_ns(root, WP_NS, "extent").unwrap();
        assert_eq!(extent.attribute("cx"), Some("914400"));
        assert_eq!(extent.attribute("cy"), Some("720000"));
    }

    #[test]
    fn decodes_utf16_transitional_xml_and_aliases_theme_part() {
        let input = format!("<w:settings xmlns:w='{W_NS}'/>");
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(input.encode_utf16().flat_map(u16::to_le_bytes));
        assert!(!normalize_part("word/settings.xml", &mut utf16));
        assert_eq!(String::from_utf8(utf16).unwrap(), input);

        let rels = format!(
            r#"<Relationships xmlns="{PKG_REL_NS}">
              <Relationship Id="r1" Type="{R_NS}/theme" Target="theme/theme2.xml"/>
            </Relationships>"#
        );
        let mut parts = HashMap::from([
            ("word/_rels/document.xml.rels".into(), rels.into_bytes()),
            ("word/theme/theme2.xml".into(), b"<a:theme/>".to_vec()),
        ]);
        alias_canonical_parts(&mut parts);
        assert_eq!(parts["word/theme/theme1.xml"], b"<a:theme/>");
    }

    #[test]
    fn canonicalizes_strict_table_alignment_tabs_borders_and_measures() {
        let xml = format!(
            r#"<w:document xmlns:w="{STRICT_W_NS}">
              <w:body>
                <w:tbl>
                  <w:tblPr>
                    <w:jc w:val="end"/>
                    <w:tblW w:w="50%"/>
                    <w:tblBorders>
                      <w:start w:val="single" w:sz="4" w:space="0" w:color="auto"/>
                      <w:end w:val="single" w:sz="8" w:space="0" w:color="auto"/>
                    </w:tblBorders>
                    <w:tblCellMar>
                      <w:top w:w="2.85pt" w:type="dxa"/>
                      <w:start w:w="5.40pt" w:type="dxa"/>
                    </w:tblCellMar>
                  </w:tblPr>
                  <w:tr>
                    <w:trPr><w:jc w:val="start"/></w:trPr>
                    <w:tc>
                      <w:tcPr>
                        <w:tcW w:w="50%" w:type="dxa"/>
                        <w:tcBorders><w:start w:val="single" w:sz="6"/></w:tcBorders>
                      </w:tcPr>
                      <w:p>
                        <w:pPr>
                          <w:spacing w:line="18pt" w:lineRule="auto"/>
                          <w:ind w:start="17pt"/>
                          <w:tabs>
                            <w:tab w:val="start" w:pos="72pt"/>
                            <w:tab w:val="end" w:pos="432pt"/>
                          </w:tabs>
                          <w:pBdr><w:start w:val="single" w:sz="4"/></w:pBdr>
                        </w:pPr>
                      </w:p>
                    </w:tc>
                  </w:tr>
                </w:tbl>
                <w:sectPr><w:pgSz w:w="595.30pt" w:h="841.90pt"/></w:sectPr>
              </w:body>
            </w:document>"#
        );
        let (converted, translated) = normalize_xml(&xml, true).unwrap();
        assert!(translated);
        let doc = Document::parse(&converted).unwrap();
        let root = doc.root_element();
        let tbl_pr = desc_ns(root, W_NS, "tblPr").unwrap();
        assert_eq!(attr_w(child_w(tbl_pr, "jc").unwrap(), "val"), Some("right"));
        let table_width = child_w(tbl_pr, "tblW").unwrap();
        assert_eq!(attr_w(table_width, "w"), Some("2500"));
        assert_eq!(attr_w(table_width, "type"), Some("pct"));
        let tbl_bdr = child_w(tbl_pr, "tblBorders").unwrap();
        assert!(child_w(tbl_bdr, "left").is_some());
        assert!(child_w(tbl_bdr, "right").is_some());
        let tbl_mar = child_w(tbl_pr, "tblCellMar").unwrap();
        assert_eq!(attr_w(child_w(tbl_mar, "top").unwrap(), "w"), Some("57"));
        assert_eq!(attr_w(child_w(tbl_mar, "left").unwrap(), "w"), Some("108"));

        let tr_pr = desc_ns(root, W_NS, "trPr").unwrap();
        assert_eq!(attr_w(child_w(tr_pr, "jc").unwrap(), "val"), Some("left"));
        let tc_width = desc_ns(root, W_NS, "tcW").unwrap();
        assert_eq!(attr_w(tc_width, "w"), Some("2500"));
        assert_eq!(attr_w(tc_width, "type"), Some("pct"));
        let tc_bdr = desc_ns(root, W_NS, "tcBorders").unwrap();
        assert!(child_w(tc_bdr, "left").is_some());

        let spacing = desc_ns(root, W_NS, "spacing").unwrap();
        assert_eq!(attr_w(spacing, "line"), Some("360"));
        assert_eq!(attr_w(spacing, "lineRule"), Some("auto"));
        let ind = desc_ns(root, W_NS, "ind").unwrap();
        assert_eq!(attr_w(ind, "start"), Some("340"));
        let tabs = desc_ns(root, W_NS, "tabs").unwrap();
        let tab_vals: Vec<_> = tabs
            .children()
            .filter(|n| n.has_tag_name((W_NS, "tab")))
            .map(|n| (attr_w(n, "val"), attr_w(n, "pos")))
            .collect();
        assert_eq!(
            tab_vals,
            vec![(Some("left"), Some("1440")), (Some("right"), Some("8640"))]
        );
        let pbdr = desc_ns(root, W_NS, "pBdr").unwrap();
        assert!(child_w(pbdr, "left").is_some());
        let pg_sz = desc_ns(root, W_NS, "pgSz").unwrap();
        assert_eq!(attr_w(pg_sz, "w"), Some("11906"));
        assert_eq!(attr_w(pg_sz, "h"), Some("16838"));
    }

    #[test]
    fn resolves_mixed_case_and_escaped_zip_parts_through_the_compiler() {
        use std::io::{Cursor, Write};
        use zip::{ZipWriter, write::SimpleFileOptions};

        let relations = format!("{STRICT_BASE}officeDocument/relationships");
        let root = format!(
            r#"<opc:Relationships xmlns:opc="{PKG_REL_NS}"><opc:Relationship Id="main" Type="{relations}/officeDocument" Target="/./word\document.xml"/></opc:Relationships>"#,
        );
        let main = format!(
            r#"<document xmlns="{STRICT_W_NS}" xmlns:wml="{STRICT_W_NS}" xmlns:links="{relations}">
              <body><p><r><t>Body with default namespace</t></r></p>
                <sectPr><headerReference wml:type="default" links:id="header"/>
                  <pgSz wml:w="8.5in" wml:h="11in"/></sectPr>
              </body>
            </document>"#,
        );
        let main_rels = format!(
            r#"<Relationships xmlns="{PKG_REL_NS}"><Relationship Id="header" Type="{relations}/header" Target=".\stories\..\page%20header.xml"/></Relationships>"#,
        );
        let header = format!(
            r#"<ns0:hdr xmlns:ns0="{STRICT_W_NS}"><ns0:p><ns0:r><ns0:t>Header from ZIP</ns0:t></ns0:r></ns0:p></ns0:hdr>"#,
        );
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (path, xml) in [
            ("_RELS/.RELS", root),
            ("word/Document.XML", main),
            ("word/_rels/document.xml.RELS", main_rels),
            ("word/Page Header.XML", header),
        ] {
            zip.start_file(path, SimpleFileOptions::default()).unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
        }
        let docx = zip.finish().unwrap().into_inner();
        let source = crate::compile_docx_bytes_to_typst(&docx)
            .unwrap()
            .typst_source;
        assert!(source.contains("Body with default namespace"));
        assert!(source.contains("Header from ZIP"));
        assert!(source.contains("612.00pt"));
    }

    #[test]
    fn normalizes_internal_targets_in_all_relationship_sidecars() {
        use crate::compiler::{rels_path_for, resolve_zip_target};

        let relation = format!("{STRICT_BASE}officeDocument/relationships/image");
        let mut parts = HashMap::from([
            ("Media/Caf\u{e9} & Tea.PNG".to_owned(), vec![1]),
            ("Media/Literal%20Name.PNG".to_owned(), vec![2]),
            ("Media/Literal Name.PNG".to_owned(), vec![3]),
            ("Media/Clash.png".to_owned(), vec![4]),
            ("media/clash.png".to_owned(), vec![5]),
        ]);
        let sources = [
            "word/header1.xml",
            "word/footer1.xml",
            "word/footnotes.xml",
            "word/endnotes.xml",
            "word/comments.xml",
            "word/charts/chart1.xml",
            "word/diagrams/drawing1.xml",
        ];
        for source in sources {
            let path = rels_path_for(source);
            let mut xml = format!(
                r##"<r:Relationships xmlns:r="{PKG_REL_NS}">
                  <r:Relationship Id="image" Type="{relation}" Target='/media/caf%C3%A9%20%26%20tea.png'/>
                  <r:Relationship Id="external" Type="{relation}" Target='/media/caf%C3%A9%20%26%20tea.png' TargetMode='External'/>
                  <r:Relationship Id="exact" Type="{relation}" Target='/media/clash.png'/>
                  <r:Relationship Id="ambiguous" Type="{relation}" Target='/MEDIA/CLASH.PNG'/>
                  <r:Relationship Id="literal" Type="{relation}" Target='/Media/Literal%20Name.PNG'/>
                  <r:Relationship Id="separator" Type="{relation}" Target='/media%2Fclash.png'/>
                  <r:Relationship Id="fragment" Type="{relation}" Target='/media/caf%C3%A9%20%26%20tea.png#mark'/>
                </r:Relationships>"##,
            ).into_bytes();
            assert!(normalize_part(&path, &mut xml));
            parts.insert(source.to_owned(), Vec::new());
            parts.insert(path, xml);
        }
        alias_canonical_parts(&mut parts);
        for source in sources {
            let path = rels_path_for(source);
            let doc = Document::parse(std::str::from_utf8(&parts[&path]).unwrap()).unwrap();
            let check = |id| {
                let relation = doc
                    .root_element()
                    .children()
                    .find(|node| node.attribute("Id") == Some(id))
                    .unwrap();
                assert_eq!(
                    relation.attribute("Type"),
                    Some(format!("{R_NS}/image").as_str())
                );
                relation.attribute("Target").unwrap()
            };
            let image = check("image");
            assert_eq!(image, "/Media/Caf\u{e9} & Tea.PNG");
            assert_eq!(parts[&resolve_zip_target(source, image)], [1]);
            assert_eq!(check("external"), "/media/caf%C3%A9%20%26%20tea.png");
            assert_eq!(check("exact"), "/media/clash.png");
            assert_eq!(check("ambiguous"), "/MEDIA/CLASH.PNG");
            assert_eq!(check("literal"), "/Media/Literal%20Name.PNG");
            assert_eq!(check("separator"), "/media%2Fclash.png");
            assert_eq!(check("fragment"), "/Media/Caf\u{e9} & Tea.PNG#mark");
        }
        let once = parts.clone();
        alias_canonical_parts(&mut parts);
        assert_eq!(parts, once);
    }

    #[test]
    fn converts_strict_line_number_distance_to_twips() {
        let xml = format!(
            r#"<q:sectPr xmlns:q="{STRICT_W_NS}">
                <q:lnNumType q:countBy="5" q:distance="12.7mm" q:start="0" q:restart="newPage"/>
            </q:sectPr>"#,
        );
        let mut bytes = xml.into_bytes();
        assert!(normalize_part("word/document.xml", &mut bytes));
        let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let numbers = child_w(doc.root_element(), "lnNumType").unwrap();
        assert_eq!(attr_w(numbers, "distance"), Some("720"));
        assert_eq!(attr_w(numbers, "countBy"), Some("5"));
        assert_eq!(attr_w(numbers, "start"), Some("0"));
        assert_eq!(attr_w(numbers, "restart"), Some("newPage"));
    }

    #[test]
    fn word_measures_have_the_same_units_in_both_conformance_classes() {
        for ns in [W_NS, STRICT_W_NS] {
            let xml = format!(
                r#"<document xmlns="{ns}" xmlns:s="{ns}" xmlns:x="urn:other">
                    <tbl><tblPr><tblW s:w="62.5%" s:type="auto"/><tblInd s:w="-1pc" s:type="dxa"/>
                      <tblCellMar><top s:w="2.54mm" s:type="dxa"/></tblCellMar></tblPr>
                      <tblGrid><gridCol s:w="1in"/></tblGrid>
                      <tr><trPr><wAfter s:w="10%" s:type="pct"/></trPr>
                        <tc><tcPr><tcW s:w='25%'/></tcPr><p/></tc></tr>
                    </tbl>
                    <x:tcW s:w="25%"/><tcW x:w="30%"/><t>50% 1in</t>
                </document>"#,
            );
            let mut bytes = xml.into_bytes();
            assert_eq!(normalize_part("word/document.xml", &mut bytes), ns == STRICT_W_NS);
            let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
            let root = doc.root_element();
            let get = |name| desc_ns(root, W_NS, name).unwrap();
            for (name, width) in [("tblW", "3125"), ("tcW", "1250"), ("wAfter", "500")] {
                assert_eq!(attr_w(get(name), "w"), Some(width));
                assert_eq!(attr_w(get(name), "type"), Some("pct"));
            }
            assert_eq!(attr_w(get("gridCol"), "w"), Some("1440"));
            assert_eq!(attr_w(get("tblInd"), "w"), Some("-240"));
            assert_eq!(attr_w(get("top"), "w"), Some("144"));
            assert_eq!(attr_w(desc_ns(root, "urn:other", "tcW").unwrap(), "w"), Some("25%"));
            assert_eq!(child_w(root, "tcW").unwrap().attribute(("urn:other", "w")), Some("30%"));
            assert_eq!(get("t").text(), Some("50% 1in"));
            let once = bytes.clone();
            assert!(!normalize_part("word/document.xml", &mut bytes));
            assert_eq!(bytes, once);
        }
    }

    #[test]
    fn explicit_units_in_transitional_defaults_do_not_mark_the_document_strict() {
        let xml = format!(
            r#"<s:styles xmlns:s="{W_NS}"><s:docDefaults>
                <s:pPrDefault><s:pPr><s:ind s:start = '12.7mm' s:end="240"/>
                  <s:spacing s:before="0.5pc" s:line="240"/></s:pPr></s:pPrDefault>
                <s:rPrDefault><s:rPr><s:sz s:val="10.5pt"/><s:w s:val="80%"/></s:rPr></s:rPrDefault>
            </s:docDefaults></s:styles>"#,
        );
        let mut bytes = xml.into_bytes();
        assert!(!normalize_part("word/styles.xml", &mut bytes));
        let doc = Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let get = |name| desc_ns(doc.root_element(), W_NS, name).unwrap();
        assert_eq!(attr_w(get("ind"), "start"), Some("720"));
        assert_eq!(attr_w(get("ind"), "end"), Some("240"));
        assert_eq!(attr_w(get("spacing"), "before"), Some("120"));
        assert_eq!(attr_w(get("spacing"), "line"), Some("240"));
        assert_eq!(attr_w(get("sz"), "val"), Some("21"));
        assert_eq!(attr_w(get("w"), "val"), Some("80"));
    }

    #[test]
    fn converts_strict_percentages_and_legacy_dimensions_under_arbitrary_prefixes() {
        let xml = format!(
            r#"<document xmlns="{STRICT_W_NS}" xmlns:ns0="{STRICT_W_NS}" xmlns:dml="{STRICT_DRAWING_NS}">
                <object ns0:dxaOrig="2.54cm" ns0:dyaOrig="25.4mm"/>
                <rPr><w ns0:val="88%"/><position ns0:val="-0.5pt"/><sz ns0:val="1pc"/></rPr>
                <dml:hslClr hue="5400000" sat="60.25%" lum="8.5%"><dml:sat val="12%"/><dml:lum val="85%"/></dml:hslClr>
                <dml:defRPr baseline="-17.5%"/>
                <dml:endParaRPr baseline="33%"/>
                <dml:biLevel thresh="50%"/>
                <namespace xmlns:dml="urn:other"><dml:hslClr sat="22%" lum="56%"/></namespace>
            </document>"#,
        );
        let mut bytes = xml.into_bytes();
        assert!(normalize_part("word/Document.XML", &mut bytes));
        let output = std::str::from_utf8(&bytes).unwrap();
        let doc = Document::parse(output).unwrap();
        let root = doc.root_element();
        let attr = |element, name| attr_w(desc_ns(root, W_NS, element).unwrap(), name);
        assert_eq!(attr("object", "dxaOrig"), Some("1440"));
        assert_eq!(attr("object", "dyaOrig"), Some("1440"));
        assert_eq!(attr("w", "val"), Some("88"));
        assert_eq!(attr("position", "val"), Some("-1"));
        assert_eq!(attr("sz", "val"), Some("24"));
        let draw = |element, name| desc_ns(root, A_NS, element).unwrap().attribute(name);
        assert_eq!(draw("hslClr", "hue"), Some("5400000"));
        assert_eq!(draw("hslClr", "sat"), Some("60250"));
        assert_eq!(draw("hslClr", "lum"), Some("8500"));
        assert_eq!(draw("sat", "val"), Some("12000"));
        assert_eq!(draw("lum", "val"), Some("85000"));
        assert_eq!(draw("defRPr", "baseline"), Some("-17500"));
        assert_eq!(draw("endParaRPr", "baseline"), Some("33000"));
        assert_eq!(draw("biLevel", "thresh"), Some("50000"));
        assert_eq!(
            desc_ns(root, "urn:other", "hslClr")
                .unwrap()
                .attribute("sat"),
            Some("22%")
        );
        let once = bytes.clone();
        assert!(!normalize_part("word/Document.XML", &mut bytes));
        assert_eq!(bytes, once);
    }
}
