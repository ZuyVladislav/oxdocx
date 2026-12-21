//! Вспомогательные функции работы с OOXML поверх roxmltree.
use roxmltree::Node;
use std::collections::HashMap;

pub const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
pub const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
pub const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
pub const M_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/math";
pub const WP_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing";
pub(crate) const WP14_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing";
pub const WPS_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";
pub const WPG_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingGroup";
pub const WPC_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas";
pub const C_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
pub const V_NS: &str = "urn:schemas-microsoft-com:vml";
pub const MC_NS: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
pub const O_NS: &str = "urn:schemas-microsoft-com:office:office";
pub const PKG_REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

pub const PIC_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/picture";
pub const CDR_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/chartDrawing";
pub const DGM_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/diagram";
pub(crate) const STRICT_BASE: &str = "http://purl.oclc.org/ooxml/";
pub(crate) const STRICT_W_NS: &str = "http://purl.oclc.org/ooxml/wordprocessingml/main";

/// ISO/IEC 29500-1 uses different URIs for these vocabularies. OPC, markup
/// compatibility, VML and the Microsoft shape extensions keep their own URIs.
pub(crate) fn strict_namespace(uri: &str) -> Option<&'static str> {
    Some(match uri.strip_prefix(STRICT_BASE)? {
        "wordprocessingml/main" => W_NS,
        "drawingml/main" => A_NS,
        "drawingml/wordprocessingDrawing" => WP_NS,
        "officeDocument/relationships" => R_NS,
        "officeDocument/math" => M_NS,
        "drawingml/chart" => C_NS,
        "drawingml/diagram" => DGM_NS,
        "drawingml/picture" => PIC_NS,
        "drawingml/chartDrawing" => CDR_NS,
        "drawingml/lockedCanvas" => "http://schemas.openxmlformats.org/drawingml/2006/lockedCanvas",
        "officeDocument/extendedProperties" => {
            "http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"
        }
        "officeDocument/customProperties" => {
            "http://schemas.openxmlformats.org/officeDocument/2006/custom-properties"
        }
        "officeDocument/docPropsVTypes" => {
            "http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"
        }
        "officeDocument/customXml" => "http://schemas.openxmlformats.org/officeDocument/2006/customXml",
        _ => return None,
    })
}

/// Convert the units of ISO/IEC 29500 ST_UniversalMeasure to points.
pub(crate) fn universal_measure_in_points(value: &str) -> Option<f64> {
    let value = value.trim();
    let boundary = value.len().checked_sub(2)?;
    let per_unit = match value.get(boundary..)? {
        "pt" => 1.0,
        "pc" | "pi" => 12.0,
        "in" => 72.0,
        "cm" => 72.0 / 2.54,
        "mm" => 72.0 / 25.4,
        _ => return None,
    };
    let length = value[..boundary].parse::<f64>().ok()? * per_unit;
    length.is_finite().then_some(length)
}

#[inline]
pub fn is_ns(node: Node, ns: &str, local: &str) -> bool {
    node.is_element() && node.tag_name().name() == local && node.tag_name().namespace() == Some(ns)
}

#[inline]
pub fn is_w(node: Node, local: &str) -> bool {
    is_ns(node, W_NS, local)
}

#[inline]
pub fn is_m(node: Node, local: &str) -> bool {
    is_ns(node, M_NS, local)
}

#[inline]
pub fn child_ns<'a, 'input>(node: Node<'a, 'input>, ns: &str, local: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|c| is_ns(*c, ns, local)).or_else(|| {
        if ns != WP_NS || !matches!(local, "positionH" | "positionV") || !is_ns(node, WP_NS, "anchor") {
            return None;
        }
        node.children()
            .filter(|child| is_ns(*child, MC_NS, "AlternateContent"))
            .filter_map(alternate_content_branch)
            .find_map(|branch| child_ns(branch, ns, local))
    })
}

/// Parse DrawingML percentages as fractions in either OOXML spelling.
pub(crate) fn drawing_percentage(value: &str) -> Option<f64> {
    let value = value.trim();
    let fraction = if let Some(percent) = value.strip_suffix('%') {
        percent.parse::<f64>().ok()? / 100.0
    } else {
        value.parse::<f64>().ok()? / 100_000.0
    };
    fraction.is_finite().then_some(fraction)
}

pub(crate) fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [f64; 3] {
    let h = h.rem_euclid(1.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let component = |offset: f64| {
        let k = (offset + 12.0 * h).rem_euclid(12.0);
        l - chroma * 0.5 * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [component(0.0), component(8.0), component(4.0)]
}

pub(crate) fn rgb_to_hsl(rgb: [f64; 3]) -> (f64, f64, f64) {
    let [r, g, b] = rgb;
    let lo = r.min(g).min(b);
    let hi = r.max(g).max(b);
    let delta = hi - lo;
    let l = (hi + lo) / 2.0;
    if delta <= f64::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = delta / (1.0 - (2.0 * l - 1.0).abs());
    let h = if hi == r {
        (g - b) / delta
    } else if hi == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    (h.rem_euclid(6.0) / 6.0, s, l)
}

/// Font scale and remaining line spacing for DrawingML normal autofit.
pub(crate) fn drawing_text_scale(body: Option<Node>) -> (f64, f64) {
    let fit = body.and_then(|node| child_ns(node, A_NS, "normAutofit"));
    let fraction = |key| fit.and_then(|node| node.attribute(key)).and_then(drawing_percentage);
    let scale = fraction("fontScale").unwrap_or(1.0).clamp(0.01, 1.0);
    let reduction = fraction("lnSpcReduction").unwrap_or(0.0).clamp(0.0, 0.9);
    (scale, 1.0 - reduction)
}

pub(crate) fn alternate_content_branch<'a, 'input>(
    node: Node<'a, 'input>,
) -> Option<Node<'a, 'input>> {
    node.children()
        .filter(|child| is_ns(*child, MC_NS, "Choice"))
        .find(|choice| {
            // Some producers omit Requires. Their first choice has historically
            // been rendered as ordinary content.
            choice.attribute("Requires").is_none_or(|requires| {
                requires.split_ascii_whitespace().all(|prefix| {
                    choice.lookup_namespace_uri(Some(prefix)).is_some_and(|uri| {
                        matches!(
                            strict_namespace(uri).unwrap_or(uri),
                            W_NS | A_NS | WP_NS | WPS_NS | WPG_NS | WPC_NS | M_NS
                                | C_NS | DGM_NS | V_NS
                                | PIC_NS
                        )
                    })
                })
            })
        })
        .or_else(|| child_ns(node, MC_NS, "Fallback"))
}

/// Iterate one story level in reading order. Paragraphs, tables, rows, cells
/// and inline drawings are opaque. Only the selected compatibility branch
/// and content controls expose their children at the surrounding level.
pub(crate) struct StructuralElements<'a, 'input> {
    next: Option<Node<'a, 'input>>,
    boundary: Node<'a, 'input>,
}

pub(crate) fn structural_children<'a, 'input>(
    parent: Node<'a, 'input>,
) -> StructuralElements<'a, 'input> {
    StructuralElements { next: parent.first_element_child(), boundary: parent }
}

/// Expand a single item of a possibly non-contiguous block list.
pub(crate) fn structural_element<'a, 'input>(
    root: Node<'a, 'input>,
) -> StructuralElements<'a, 'input> {
    StructuralElements { next: root.is_element().then_some(root), boundary: root }
}

impl<'a, 'input> StructuralElements<'a, 'input> {
    fn advance(&self, mut node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
        while node != self.boundary {
            if let Some(next) = node.next_sibling_element() {
                return Some(next);
            }
            let part = node.parent()?;
            if part == self.boundary {
                break;
            }
            // Each wrapper exposes exactly one container. Resume after the
            // wrapper so an inactive branch cannot leak into the stream.
            node = part.parent()?;
        }
        None
    }
}

impl<'a, 'input> Iterator for StructuralElements<'a, 'input> {
    type Item = Node<'a, 'input>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(node) = self.next {
            let content = if is_w(node, "sdt") {
                child_w(node, "sdtContent")
            } else if is_ns(node, MC_NS, "AlternateContent") {
                alternate_content_branch(node)
            } else {
                self.next = self.advance(node);
                return Some(node);
            };
            self.next = content.and_then(|part| part.first_element_child())
                .or_else(|| self.advance(node));
        }
        None
    }
}

pub(crate) fn is_story_block(node: &Node) -> bool {
    is_w(*node, "p") || is_w(*node, "tbl")
}

/// The selected content shares its surrounding story's anchoring rectangle.
pub(crate) fn in_body_story(mut node: Node) -> bool {
    while let Some(part) = node.parent() {
        if is_w(part, "body") {
            return true;
        }
        let Some(wrapper) = part.parent() else { return false };
        if is_w(part, "sdtContent") && is_w(wrapper, "sdt")
            || is_ns(wrapper, MC_NS, "AlternateContent")
                && alternate_content_branch(wrapper) == Some(part)
        {
            node = wrapper;
        } else {
            return false;
        }
    }
    false
}

pub(crate) fn in_selected_alternate_content(node: Node) -> bool {
    node.ancestors().all(|branch| {
        branch
            .parent()
            .filter(|parent| is_ns(*parent, MC_NS, "AlternateContent"))
            .is_none_or(|parent| alternate_content_branch(parent) == Some(branch))
    })
}

fn normalize_posix(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

pub(crate) fn resolve_zip_target(base_part: &str, target: &str) -> String {
    let target_norm = target.replace('\\', "/");
    let target = target_norm.split(['?', '#']).next().unwrap_or_default();
    if target.is_empty() {
        return base_part.to_owned();
    }
    if let Some(stripped) = target.strip_prefix('/') {
        return normalize_posix(stripped);
    }
    let base_dir = base_part.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    if base_dir.is_empty() {
        normalize_posix(target)
    } else {
        normalize_posix(&format!("{base_dir}/{target}"))
    }
}

pub(crate) fn rels_path_for(part_path: &str) -> String {
    if let Some((d, b)) = part_path.rsplit_once('/') {
        format!("{d}/_rels/{b}.rels")
    } else {
        format!("_rels/{part_path}.rels")
    }
}

pub(crate) fn parse_rels(
    parts: &std::collections::HashMap<String, Vec<u8>>,
    rels_path: &str,
) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Some(raw) = parts.get(rels_path) else {
        return out;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return out;
    };
    let Ok(doc) = roxmltree::Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return out;
    };
    for rel in doc
        .root_element()
        .children()
        .filter(|c| is_ns(*c, PKG_REL_NS, "Relationship"))
    {
        let rid = rel.attribute("Id");
        let target = rel.attribute("Target");
        let mode = rel.attribute("TargetMode").unwrap_or("").to_ascii_lowercase();
        if let (Some(id), Some(t)) = (rid, target) {
            if !id.is_empty() && !t.is_empty() && mode != "external" {
                out.insert(id.to_string(), t.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn structural_markup_table_rows_and_cells_share_the_story_selection() {
        let xml = format!(r#"<w:body xmlns:w="{W_NS}" xmlns:mc="{MC_NS}" xmlns:a="{A_NS}">
          <mc:AlternateContent>
            <mc:Choice Requires="a"><w:sdt><w:sdtContent><w:tbl>
              <mc:AlternateContent>
                <mc:Choice Requires="future"><w:tr/></mc:Choice>
                <mc:Fallback><w:tr><w:sdt><w:sdtContent><w:tc><w:p/></w:tc></w:sdtContent></w:sdt></w:tr></mc:Fallback>
              </mc:AlternateContent>
            </w:tbl></w:sdtContent></w:sdt></mc:Choice>
            <mc:Fallback><w:tbl/></mc:Fallback>
          </mc:AlternateContent>
          <w:p><w:r><mc:AlternateContent><mc:Fallback><w:drawing/></mc:Fallback></mc:AlternateContent></w:r></w:p>
        </w:body>"#);
        let doc = Document::parse(&xml).unwrap();
        let body = doc.root_element();
        let blocks: Vec<_> = structural_children(body).collect();
        assert_eq!(blocks.len(), 2);
        assert!(in_body_story(blocks[0]) && in_body_story(blocks[1]));
        let inactive = body.descendants().filter(|n| is_w(*n, "tbl")).last().unwrap();
        assert!(!in_body_story(inactive));
        let rows: Vec<_> = structural_children(blocks[0]).collect();
        assert_eq!(rows.len(), 1);
        let cell = structural_children(rows[0]).next().unwrap();
        assert!(is_w(cell, "tc"));
        assert!(!in_body_story(structural_children(cell).next().unwrap()));
    }

    #[test]
    fn structural_markup_empty_choices_do_not_consume_siblings_or_use_fallback() {
        let xml = format!(r#"<w:body xmlns:w="{W_NS}" xmlns:mc="{MC_NS}">
          <w:sdt><w:sdtContent>
            <mc:AlternateContent><mc:Choice Requires="w"/><mc:Fallback><w:tbl/></mc:Fallback></mc:AlternateContent>
            <w:sdt/><w:p/>
          </w:sdtContent></w:sdt>
          <w:sectPr/>
        </w:body>"#);
        let doc = Document::parse(&xml).unwrap();
        let body = doc.root_element();
        let first = body.first_element_child().unwrap();
        assert_eq!(structural_element(first).count(), 1);
        let names: Vec<_> = structural_children(body).map(|n| n.tag_name().name()).collect();
        assert_eq!(names, ["p", "sectPr"]);
    }

    #[test]
    fn indentation_does_not_create_run_text_or_separate_adjacent_runs() {
        let xml = format!(r#"<p xmlns="{W_NS}" xmlns:a="{A_NS}" xmlns:m="{M_NS}">
            <pPr>
                <sectPr/>
            </pPr>
            <r>  <!-- empty -->  </r>
            <r><t>ab</t></r>
            <r><t>cd</t><t xml:space="preserve">  </t></r>
            <r><instrText> </instrText><t>e&#160;</t></r>
            <a:r><a:t> </a:t></a:r>
            <m:r><m:t> </m:t></m:r>
        </p>"#);
        let doc = Document::parse(&xml).unwrap();
        let p = doc.root_element();
        assert_eq!(iter_text(child_w(p, "pPr").unwrap()), "");
        assert_eq!(iter_text(child_w(p, "r").unwrap()), "");
        assert_eq!(iter_text(p), "abcd   e\u{a0}  ");
    }

    #[test]
    fn drawing_percentage_accepts_both_spellings_and_rejects_nonfinite_values() {
        for (explicit, integer) in [("45.5%", "45500"), ("66%", "66000"), ("95%", "95000")] {
            assert!(drawing_percentage(explicit).is_some());
            assert_eq!(drawing_percentage(explicit), drawing_percentage(integer));
        }
        assert_eq!(drawing_percentage(" -12.5% "), Some(-0.125));
        for invalid in ["NaN%", "inf", "50%%", ""] {
            assert_eq!(drawing_percentage(invalid), None);
        }
    }

    #[test]
    fn integer_attributes_recover_twips_lost_to_float_serialization() {
        let xml = format!(r#"<q:ind xmlns:q="{W_NS}" q:hanging="217.99999999999997"
            q:left="-390.9999999999998" q:right="385.9" q:firstLine="NaN"/>"#);
        let doc = Document::parse(&xml).unwrap();
        let ind = Some(doc.root_element());
        assert_eq!(int_attr(ind, "hanging"), Some(218));
        assert_eq!(int_attr(ind, "left"), Some(-391));
        assert_eq!(int_attr(ind, "right"), Some(385));
        assert_eq!(int_attr(ind, "firstLine"), None);
    }

    #[test]
    fn choice_requires_resolved_supported_namespaces() {
        let xml = format!(
            r#"<mc:AlternateContent xmlns:mc="{MC_NS}" xmlns:alias="{WPS_NS}" xmlns:new="urn:extension">
                <mc:Choice Requires="alias new" id="unsupported"/>
                <mc:Choice Requires="alias" id="supported"/>
                <mc:Fallback id="fallback"/>
            </mc:AlternateContent>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();
        let branch = alternate_content_branch(root).unwrap();
        assert_eq!(branch.attribute("id"), Some("supported"));
        assert!(in_selected_alternate_content(branch));
        assert!(!in_selected_alternate_content(child_ns(root, MC_NS, "Fallback").unwrap()));
    }

    #[test]
    fn reads_text_direction_in_both_iso_29500_spellings() {
        for (short, standard) in [
            ("tb", "lrTb"),
            ("rl", "tbRl"),
            ("lr", "btLr"),
            ("tbV", "lrTbV"),
            ("rlV", "tbRlV"),
            ("lrV", "tbLrV"),
        ] {
            for spelling in [short, standard] {
                let xml = format!(
                    r#"<textDirection xmlns="{W_NS}" xmlns:ns0="{W_NS}" ns0:val="{spelling}"/>"#
                );
                let doc = Document::parse(&xml).unwrap();
                assert_eq!(attr_w(doc.root_element(), "val"), Some(standard));
            }
        }
        let xml = format!(
            r#"<root xmlns:w="{W_NS}"><textDirection w:val="rl"/><w:textDirection val="rl"/><w:jc w:val="start"/><w:textDirection w:val="unknown"/></root>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let actual: Vec<_> = doc.root_element().children().map(|n| attr_w(n, "val")).collect();
        assert_eq!(actual, [Some("rl"), None, Some("start"), Some("unknown")]);
    }

    #[test]
    fn universal_measure_uses_all_six_schema_units() {
        for value in ["72pt", "6pc", "6pi", "1in", "2.54cm", "25.4mm"] {
            let points = universal_measure_in_points(value).unwrap();
            assert!((points - 72.0).abs() < 1e-10, "{value}: {points}");
        }
        assert_eq!(universal_measure_in_points(" -1.5pt "), Some(-1.5));
        for value in ["72", "22px", "NaNpt", "infcm", "1in!", "0.5%"] {
            assert_eq!(universal_measure_in_points(value), None, "{value}");
        }
    }

    #[test]
    fn unresolved_choice_prefix_selects_fallback() {
        let xml = format!(
            r#"<mc:AlternateContent xmlns:mc="{MC_NS}">
                <mc:Choice Requires="unbound"/><mc:Fallback/>
            </mc:AlternateContent>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let branch = alternate_content_branch(doc.root_element()).unwrap();
        assert!(is_ns(branch, MC_NS, "Fallback"));
    }
}

#[inline]
pub fn child_w<'a, 'input>(node: Node<'a, 'input>, local: &str) -> Option<Node<'a, 'input>> {
    child_ns(node, W_NS, local)
}

#[inline]
pub fn child_m<'a, 'input>(node: Node<'a, 'input>, local: &str) -> Option<Node<'a, 'input>> {
    child_ns(node, M_NS, local)
}

pub fn desc_ns<'a, 'input>(node: Node<'a, 'input>, ns: &str, local: &str) -> Option<Node<'a, 'input>> {
    node.descendants().skip(1).find(|c| is_ns(*c, ns, local))
}

#[inline]
pub fn attr_ns<'a>(node: Node<'a, '_>, ns: &str, local: &str) -> Option<&'a str> {
    node.attribute((ns, local))
}

/// Some exporters omit the property prefix together with the element
/// prefix. Never accept bare attributes from a foreign vocabulary.
#[inline]
pub(crate) fn property_attr<'a, 'input>(
    node: Node<'a, 'input>,
    ns: &str,
    local: &str,
) -> Option<roxmltree::Attribute<'a, 'input>> {
    node.attribute_node((ns, local)).or_else(|| {
        let bare = node.attribute_node(local)?;
        (node.tag_name().namespace() == Some(ns) && node.default_namespace() == Some(ns))
            .then_some(bare)
    })
}

#[inline]
pub fn attr_w<'a>(node: Node<'a, '_>, local: &str) -> Option<&'a str> {
    let value = property_attr(node, W_NS, local)?.value();
    if local == "val" && is_w(node, "textDirection") {
        // Use the ISO/IEC 29500-4 synonyms expected by the layout readers.
        return Some(match value {
            "tb" => "lrTb",
            "rl" => "tbRl",
            "lr" => "btLr",
            "tbV" => "lrTbV",
            "rlV" => "tbRlV",
            "lrV" => "tbLrV",
            _ => value,
        });
    }
    Some(value)
}

#[inline]
pub fn attr_m<'a>(node: Node<'a, '_>, local: &str) -> Option<&'a str> {
    Some(property_attr(node, M_NS, local)?.value())
}

pub fn onoff(node: Option<Node>, default: bool) -> bool {
    let Some(n) = node else {
        return default;
    };
    let Some(val) = attr_w(n, "val") else {
        return true;
    };
    !matches!(val.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off")
}

pub fn int_attr(node: Option<Node>, attr: &str) -> Option<i64> {
    let n = node?;
    let raw = attr_w(n, attr)?;
    let raw = raw.trim();
    if let Ok(value) = raw.parse::<i64>() {
        return Some(value);
    }
    let value = raw.parse::<f64>().ok().filter(|v| v.is_finite())?;
    // Some exporters serialize integer twips after floating-point unit
    // conversion. Correct round-off only, retaining truncation for fractions.
    let nearest = value.round();
    let tolerance = 8.0 * f64::EPSILON * value.abs();
    Some(if (value - nearest).abs() <= tolerance { nearest } else { value } as i64)
}

pub fn iter_text(node: Node) -> String {
    let mut out = String::new();
    for d in node.descendants().filter(Node::is_text) {
        let Some(t) = d.text() else { continue };
        // Whitespace between XML elements is indentation, even in an empty
        // run. Authored spaces inside text, instruction and value elements
        // still affect line metrics. Only XML whitespace is insignificant.
        if t.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            && !d.parent().is_some_and(|p| matches!(
                p.tag_name().name(),
                "t" | "instrText" | "delText" | "delInstrText" | "v" | "separator"
            ))
        {
            continue;
        }
        out.push_str(t);
    }
    out
}

pub fn parse_color(val: Option<&str>, theme_colors: Option<&HashMap<String, String>>) -> Option<String> {
    let v = val?.trim();
    if v.is_empty() {
        return None;
    }
    let low = v.to_ascii_lowercase();
    if matches!(low.as_str(), "auto" | "none" | "nil") {
        return None;
    }
    if v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("#{}", v.to_ascii_uppercase()));
    }
    if let Some(tc) = theme_colors {
        if let Some(found) = tc.get(v) {
            return Some(found.clone());
        }
    }
    None
}

pub(crate) fn preset_color_hex(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "black" => Some("#000000"),
        "white" => Some("#FFFFFF"),
        "red" => Some("#FF0000"),
        "green" => Some("#008000"),
        "lime" => Some("#00FF00"),
        "blue" => Some("#0000FF"),
        "yellow" => Some("#FFFF00"),
        "cyan" | "aqua" => Some("#00FFFF"),
        "magenta" | "fuchsia" => Some("#FF00FF"),
        "silver" => Some("#C0C0C0"),
        "gray" | "grey" => Some("#808080"),
        "darkgray" | "darkgrey" | "dkgray" => Some("#A9A9A9"),
        "lightgray" | "lightgrey" | "ltgray" => Some("#D3D3D3"),
        "dimgray" | "dimgrey" => Some("#696969"),
        "maroon" => Some("#800000"),
        "olive" => Some("#808000"),
        "purple" => Some("#800080"),
        "teal" => Some("#008080"),
        "navy" => Some("#000080"),
        "orange" => Some("#FFA500"),
        "gold" => Some("#FFD700"),
        "brown" => Some("#A52A2A"),
        "steelblue" => Some("#4682B4"),
        "cornflowerblue" => Some("#6495ED"),
        "darkblue" => Some("#00008B"),
        "darkred" => Some("#8B0000"),
        "darkgreen" => Some("#006400"),
        _ => None,
    }
}

pub(crate) use crate::smartart::drawing_color_rgba as resolve_drawing_color_rgba;

/// Извлекает HEX-цвет из DrawingML-контейнера (a:solidFill, a:fillRef, a:lnRef, a:fontRef).
pub fn resolve_drawing_color(
    container: Node,
    theme_colors: &HashMap<String, String>,
) -> Option<String> {
    resolve_drawing_color_rgba(container, theme_colors).map(|(hex, _)| hex)
}

/// Записывает определение SVG `<pattern id="..." patternUnits="userSpaceOnUse" ...>`
/// для пресета DrawingML `a:pattFill` (`ST_PresetPatternVal`).
pub(crate) fn write_svg_pattern_def(
    defs: &mut String,
    id: &str,
    preset: &str,
    fg_hex: &str,
    fg_alpha: f64,
    bg_hex: &str,
    bg_alpha: f64,
) {
    use std::fmt::Write;
    let fg_op = if fg_alpha < 0.999 {
        format!(r#" fill-opacity="{fg_alpha:.4}""#)
    } else {
        String::new()
    };
    let fg_sop = if fg_alpha < 0.999 {
        format!(r#" stroke-opacity="{fg_alpha:.4}""#)
    } else {
        String::new()
    };
    let bg_op = if bg_alpha < 0.999 {
        format!(r#" fill-opacity="{bg_alpha:.4}""#)
    } else {
        String::new()
    };

    // Базовый размер тайла в pt (канонический 8x8 px при 96 DPI = 6.0pt).
    let (tw, th) = match preset {
        "pct5" | "pct10" | "pct20" | "pct25" | "pct30" | "pct40" | "pct50" | "pct60" | "pct70"
        | "pct75" | "pct80" | "pct90" => (6.0, 6.0),
        "ltDnDiag" | "ltUpDiag" => (4.5, 4.5),
        "dkDnDiag" | "dkUpDiag" | "dnDiag" | "upDiag" | "diagCross" | "diagStripe" => (6.0, 6.0),
        "wdDnDiag" | "wdUpDiag" => (6.0, 6.0),
        "dashDnDiag" | "dashUpDiag" => (6.0, 6.0),
        "narHorz" | "narVert" => (3.0, 3.0),
        "ltHorz" | "ltVert" | "horz" | "vert" | "dkHorz" | "dkVert" | "dashHorz" | "dashVert" => {
            (6.0, 6.0)
        }
        "smGrid" | "cross" => (4.5, 4.5),
        "lgGrid" | "dotGrid" | "horzBrick" | "diagBrick" | "shingle" | "weave" | "plaid"
        | "trellis" | "zigZag" | "wave" | "sphere" | "divot" | "dotDmnd" | "openDmnd"
        | "solidDmnd" | "smConfetti" | "lgConfetti" => (6.0, 6.0),
        "smCheck" => (4.0, 4.0),
        "lgCheck" => (6.0, 6.0),
        _ => (6.0, 6.0),
    };

    let _ = write!(
        defs,
        r#"<pattern id="{id}" patternUnits="userSpaceOnUse" width="{tw:.2}" height="{th:.2}">"#
    );
    if bg_alpha > 1e-4 {
        let _ = write!(
            defs,
            r#"<rect width="{tw:.2}" height="{th:.2}" fill="{bg_hex}"{bg_op}/>"#
        );
    }

    if fg_alpha > 1e-4 {
        match preset {
            // Процентные точечные матрицы Office (8x8 в ячейке 6x6pt, шаг 0.75pt).
            "pct5" | "pct10" | "pct20" | "pct25" | "pct30" | "pct40" | "pct50" | "pct60"
            | "pct70" | "pct75" | "pct80" | "pct90" => {
                // Строковые битовые маски 8x8 для стандартных пресетов Office pct*.
                let mask: [u8; 8] = match preset {
                    "pct5" => [0x80, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00],
                    "pct10" => [0x88, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00],
                    "pct20" => [0x88, 0x00, 0x22, 0x00, 0x88, 0x00, 0x22, 0x00],
                    "pct25" => [0xAA, 0x00, 0x55, 0x00, 0xAA, 0x00, 0x55, 0x00],
                    "pct30" => [0xAA, 0x44, 0xAA, 0x11, 0xAA, 0x44, 0xAA, 0x11],
                    "pct40" => [0xAA, 0x55, 0xAA, 0x11, 0xAA, 0x55, 0xAA, 0x44],
                    "pct50" => [0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55],
                    "pct60" => [0xBB, 0x55, 0xEE, 0x55, 0xBB, 0x55, 0xEE, 0x55],
                    "pct70" => [0xDD, 0x77, 0xDD, 0xEE, 0xDD, 0x77, 0xDD, 0xEE],
                    "pct75" => [0x55, 0xFF, 0xAA, 0xFF, 0x55, 0xFF, 0xAA, 0xFF],
                    "pct80" => [0x77, 0xFF, 0xDD, 0xFF, 0x77, 0xFF, 0xDD, 0xFF],
                    "pct90" => [0x7F, 0xFF, 0xFF, 0xFF, 0xF7, 0xFF, 0xFF, 0xFF],
                    _ => [0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55],
                };
                let cell = tw / 8.0;
                let mut d = String::new();
                for (row, &bits) in mask.iter().enumerate() {
                    let y = row as f64 * cell;
                    let mut col = 0usize;
                    while col < 8 {
                        if (bits & (0x80 >> col)) != 0 {
                            let start = col;
                            while col < 8 && (bits & (0x80 >> col)) != 0 {
                                col += 1;
                            }
                            let x = start as f64 * cell;
                            let w = (col - start) as f64 * cell;
                            let _ = write!(d, "M{x:.2} {y:.2}h{w:.2}v{cell:.2}h-{w:.2}Z");
                        } else {
                            col += 1;
                        }
                    }
                }
                if !d.is_empty() {
                    let _ = write!(defs, r#"<path d="{d}" fill="{fg_hex}"{fg_op}/>"#);
                }
            }
            "ltDnDiag" | "dnDiag" => {
                let sw = if preset == "ltDnDiag" { 0.55 } else { 0.85 };
                let _ = write!(
                    defs,
                    r#"<path d="M-1 -1L{:.2} {:.2}M{:.2} -1L{:.2} {:.2}M-1 {:.2}L{:.2} {:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="{sw:.2}"/>"#,
                    tw + 1.0,
                    th + 1.0,
                    tw - 1.0,
                    tw * 2.0 + 1.0,
                    th + 1.0,
                    th - 1.0,
                    tw + 1.0,
                    th * 2.0 + 1.0
                );
            }
            "dkDnDiag" | "wdDnDiag" | "diagStripe" => {
                let sw = if preset == "wdDnDiag" { 2.0 } else { 1.4 };
                let _ = write!(
                    defs,
                    r#"<path d="M-1 -1L{:.2} {:.2}M{:.2} -1L{:.2} {:.2}M-1 {:.2}L{:.2} {:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="{sw:.2}"/>"#,
                    tw + 1.0,
                    th + 1.0,
                    tw - 1.0,
                    tw * 2.0 + 1.0,
                    th + 1.0,
                    th - 1.0,
                    tw + 1.0,
                    th * 2.0 + 1.0
                );
            }
            "ltUpDiag" | "upDiag" => {
                let sw = if preset == "ltUpDiag" { 0.55 } else { 0.85 };
                let _ = write!(
                    defs,
                    r#"<path d="M-1 {:.2}L{:.2} -1M-1 {:.2}L{:.2} {:.2}M{:.2} {:.2}L{:.2} {:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="{sw:.2}"/>"#,
                    th + 1.0,
                    tw + 1.0,
                    1.0,
                    1.0,
                    -1.0,
                    tw - 1.0,
                    th + 1.0,
                    tw + 1.0,
                    th - 1.0
                );
            }
            "dkUpDiag" | "wdUpDiag" => {
                let sw = if preset == "wdUpDiag" { 2.0 } else { 1.4 };
                let _ = write!(
                    defs,
                    r#"<path d="M-1 {:.2}L{:.2} -1M-1 {:.2}L{:.2} {:.2}M{:.2} {:.2}L{:.2} {:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="{sw:.2}"/>"#,
                    th + 1.0,
                    tw + 1.0,
                    1.0,
                    1.0,
                    -1.0,
                    tw - 1.0,
                    th + 1.0,
                    tw + 1.0,
                    th - 1.0
                );
            }
            "dashDnDiag" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0.5 0.5L3.0 3.0M3.5 3.5L5.5 5.5" stroke="{fg_hex}"{fg_sop} stroke-width="0.75"/>"#
                );
            }
            "dashUpDiag" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0.5 5.5L3.0 3.0M3.5 2.5L5.5 0.5" stroke="{fg_hex}"{fg_sop} stroke-width="0.75"/>"#
                );
            }
            "diagCross" | "trellis" => {
                let sw = if preset == "trellis" { 1.1 } else { 0.7 };
                let _ = write!(
                    defs,
                    r#"<path d="M0 0L{tw:.2} {th:.2}M{tw:.2} 0L0 {th:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="{sw:.2}"/>"#
                );
            }
            "ltHorz" | "narHorz" | "horz" | "dkHorz" => {
                let sw = match preset {
                    "dkHorz" => 1.5,
                    "horz" => 0.9,
                    _ => 0.6,
                };
                let y = th * 0.5;
                let _ = write!(
                    defs,
                    r#"<line x1="0" y1="{y:.2}" x2="{tw:.2}" y2="{y:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="{sw:.2}"/>"#
                );
            }
            "dashHorz" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0 1.5H3.0M3.0 4.5H6.0" stroke="{fg_hex}"{fg_sop} stroke-width="0.75"/>"#
                );
            }
            "ltVert" | "narVert" | "vert" | "dkVert" => {
                let sw = match preset {
                    "dkVert" => 1.5,
                    "vert" => 0.9,
                    _ => 0.6,
                };
                let x = tw * 0.5;
                let _ = write!(
                    defs,
                    r#"<line x1="{x:.2}" y1="0" x2="{x:.2}" y2="{th:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="{sw:.2}"/>"#
                );
            }
            "dashVert" => {
                let _ = write!(
                    defs,
                    r#"<path d="M1.5 0V3.0M4.5 3.0V6.0" stroke="{fg_hex}"{fg_sop} stroke-width="0.75"/>"#
                );
            }
            "smGrid" | "lgGrid" | "cross" => {
                let _ = write!(
                    defs,
                    r#"<path d="M{tw:.2} 0H0V{th:.2}" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
            "dotGrid" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0 0.4H6.0M0.4 0V6.0" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.6" stroke-dasharray="0.75 0.75"/>"#
                );
            }
            "smCheck" | "lgCheck" => {
                let hw = tw * 0.5;
                let hh = th * 0.5;
                let _ = write!(
                    defs,
                    r#"<path d="M0 0h{hw:.2}v{hh:.2}h-{hw:.2}ZM{hw:.2} {hh:.2}h{hw:.2}v{hh:.2}h-{hw:.2}Z" fill="{fg_hex}"{fg_op}/>"#
                );
            }
            "shingle" => {
                // OOXML shingle: черепица (диагонально-ступенчатые швы).
                let _ = write!(
                    defs,
                    r#"<path d="M0 1.5H3.0L4.5 3.0V6.0M3.0 1.5L4.5 0M0 4.5H1.5L3.0 6.0" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
            "horzBrick" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0 0.3H6.0M0 3.3H6.0M0.3 0V3.3M3.3 3.3V6.0" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
            "diagBrick" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0 6.0L6.0 0M0 0L3.0 3.0" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
            "weave" | "plaid" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0 3.0L3.0 0L6.0 3.0L3.0 6.0ZM0 1.5H6.0M1.5 0V6.0" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
            "zigZag" | "wave" => {
                let _ = write!(
                    defs,
                    r#"<path d="M0 2.0L1.5 0.5L3.0 2.0L4.5 0.5L6.0 2.0M0 5.0L1.5 3.5L3.0 5.0L4.5 3.5L6.0 5.0" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
            "solidDmnd" => {
                let _ = write!(
                    defs,
                    r#"<path d="M3.0 0L6.0 3.0L3.0 6.0L0 3.0Z" fill="{fg_hex}"{fg_op}/>"#
                );
            }
            "openDmnd" | "dotDmnd" => {
                let _ = write!(
                    defs,
                    r#"<path d="M3.0 0.4L5.6 3.0L3.0 5.6L0.4 3.0Z" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
            "sphere" => {
                let _ = write!(
                    defs,
                    r#"<circle cx="3.0" cy="3.0" r="2.2" fill="none" stroke="{fg_hex}"{fg_sop} stroke-width="0.7"/>"#
                );
            }
            _ => {
                // Универсальный диагональный штрих-фоллбэк для редких пресетов.
                let _ = write!(
                    defs,
                    r#"<path d="M0 0L{tw:.2} {th:.2}M{tw:.2} 0L0 {th:.2}" stroke="{fg_hex}"{fg_sop} stroke-width="0.65"/>"#
                );
            }
        }
    }
    defs.push_str("</pattern>");
}

#[cfg(test)]
mod color_and_pattern_tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn resolve_drawing_color_rgba_reads_alpha_mods_and_keeps_hex_api_stable() {
        let xml = format!(
            r#"<a:solidFill xmlns:a="{A_NS}"><a:srgbClr val="112233"><a:alpha val="40000"/><a:alphaMod val="50000"/><a:alphaOff val="10000"/></a:srgbClr></a:solidFill>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let theme = HashMap::new();
        let (hex, alpha) = resolve_drawing_color_rgba(doc.root_element(), &theme).unwrap();
        assert_eq!(hex, "#112233");
        assert!((alpha - 0.30).abs() < 1e-6);
        assert_eq!(
            resolve_drawing_color(doc.root_element(), &theme).as_deref(),
            Some("#112233")
        );
    }

    #[test]
    fn drawing_paint_uses_hsl_lightness_and_linear_rgb_in_both_spellings() {
        let theme = HashMap::from([
            ("accent6".to_owned(), "#FF0000".to_owned()),
            ("dk1".to_owned(), "#000000".to_owned()),
            ("lt2".to_owned(), "#FFFFFF".to_owned()),
        ]);
        for (half, quarter) in [("50%", "25%"), ("50000", "25000")] {
            for (slot, modifiers, expected) in [
                ("accent6", format!(r#"<lumMod val="{half}"/><lumOff val="{quarter}"/>"#), "#FF0000"),
                ("tx1", format!(r#"<tint val="{half}"/>"#), "#BCBCBC"),
                ("bg2", format!(r#"<shade val="{half}"/>"#), "#BCBCBC"),
            ] {
                let xml = format!(r#"<solidFill xmlns="{A_NS}"><schemeClr val="{slot}">
                    {modifiers}<alpha val="{half}"/><alphaMod val="{half}"/><alphaOff val="NaN%"/>
                </schemeClr></solidFill>"#);
                let doc = Document::parse(&xml).unwrap();
                let (hex, opacity) = resolve_drawing_color_rgba(doc.root_element(), &theme).unwrap();
                assert_eq!(hex, expected);
                assert_eq!(opacity, 0.25);
            }
        }
    }

    #[test]
    fn resolve_drawing_color_rgba_handles_zero_alpha_stop() {
        let xml = format!(
            r#"<a:gs xmlns:a="{A_NS}" pos="100000"><a:srgbClr val="FFFFFF"><a:alpha val="0"/></a:srgbClr></a:gs>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let (hex, alpha) = resolve_drawing_color_rgba(doc.root_element(), &HashMap::new()).unwrap();
        assert_eq!(hex, "#FFFFFF");
        assert_eq!(alpha, 0.0);
    }

    #[test]
    fn drawing_color_modifiers_follow_the_namespace_uri() {
        let xml = format!(
            r#"<solidFill xmlns="{A_NS}" xmlns:dml="{A_NS}" xmlns:other="urn:other">
                <dml:srgbClr val="112233">
                    <alpha val="40000"/>
                    <dml:alphaMod val="50000"/>
                    <other:alphaOff val="50000"/>
                </dml:srgbClr>
            </solidFill>"#,
        );
        let doc = Document::parse(&xml).unwrap();
        let (_, alpha) = resolve_drawing_color_rgba(doc.root_element(), &HashMap::new()).unwrap();
        assert_eq!(alpha, 0.2);
    }

    #[test]
    fn svg_pattern_def_emits_shingle_lt_dn_diag_and_pct75() {
        for preset in ["shingle", "ltDnDiag", "pct75"] {
            let mut defs = String::new();
            write_svg_pattern_def(&mut defs, "pat1", preset, "#404040", 1.0, "#FFFFFF", 1.0);
            assert!(defs.contains(r#"<pattern id="pat1" patternUnits="userSpaceOnUse""#));
            assert!(defs.ends_with("</pattern>"));
        }
    }
}
