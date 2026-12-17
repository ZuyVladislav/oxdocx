use super::SectCfg;
use crate::metrics::{compute_typst_leading, get_font_metrics};
use crate::styles::{PPr, RPr, StyleResolver};
use crate::xml_util::{
    A_NS, MC_NS, PIC_NS, WP_NS, WP14_NS, WPG_NS, WPS_NS, alternate_content_branch, attr_w, child_ns,
    child_w, desc_ns, drawing_percentage, in_selected_alternate_content, is_ns, is_w, onoff,
};
use roxmltree::Node;

pub(super) const BODY_ANCHOR_BASELINE_PT: f64 = 8.5;

pub(super) fn header_inline_wraps(paragraph: Node, props: &PPr, content_width: f64) -> Option<usize> {
    if props.bidi || props.num_id.is_some() {
        return None;
    }
    let width = content_width - props.ind_left_pt - props.ind_right_pt;
    let mut limit = width - props.ind_first_pt + props.ind_hanging_pt;
    if width <= 0.0 || limit <= 0.0 {
        return None;
    }
    // Inline objects followed by a manual break can already span several
    // lines. A rule with no height still uses its authored horizontal extent.
    let mut used = 0.0;
    let mut wraps = 0;
    let items = paragraph.descendants().filter(|item| {
        item.ancestors().find(|node| is_w(*node, "p")) == Some(paragraph)
            && in_selected_alternate_content(*item)
    });
    for item in items {
        if is_w(item, "cr") || (is_w(item, "br")
            && attr_w(item, "type").unwrap_or("textWrapping") == "textWrapping")
        {
            return Some(wraps);
        }
        if is_w(item, "tab") || is_w(item, "sym") || is_w(item, "instrText")
            || (is_w(item, "t") && item.text().is_some_and(|text| !text.trim().is_empty()))
        {
            return None;
        }
        if is_ns(item, WP_NS, "inline") {
            let extent = child_ns(item, WP_NS, "extent")?;
            let advance = extent.attribute("cx")?.parse::<i64>().ok()? as f64 / 12700.0;
            if advance <= 0.0 {
                continue;
            }
            if used > 0.0 && used + advance > limit + 0.5 {
                wraps += 1;
                used = 0.0;
                limit = width;
            }
            used += advance;
        }
    }
    Some(wraps)
}

pub(super) fn oversized_inline_picture_in_exact_line(paragraph: Node, props: &PPr) -> bool {
    let Some(line) = props.line_val.filter(|&line| line > 0.0) else { return false; };
    if !props.borders.is_empty() || props.bg.is_some() {
        return false;
    }
    let exact = props.line_rule.as_deref() == Some("exact");
    let compressed_auto = matches!(props.line_rule.as_deref(), None | Some("auto"))
        && line < 240.0;
    // A standalone horizontal rule needs its paragraph mark's line slot
    // even when its drawing extent has no height of its own.
    if (exact || compressed_auto)
        && body_story_paragraph(paragraph)
        && horizontal_inline_rule(paragraph)
    {
        return true;
    }
    if !exact {
        return false;
    }
    let mut runs = paragraph.children().filter(|node| node.is_element() && !is_w(*node, "pPr"));
    let Some(run) = runs.next().filter(|node| is_w(*node, "r")) else { return false; };
    if runs.next().is_some() {
        return false;
    }
    let mut items = run.children().filter(|node| node.is_element() && !is_w(*node, "rPr"));
    let Some(item) = items.next() else { return false; };
    if items.next().is_some() {
        return false;
    }
    let drawing = if is_w(item, "drawing") {
        item
    } else if is_ns(item, MC_NS, "AlternateContent") {
        let Some(branch) = alternate_content_branch(item) else { return false; };
        let Some(d) = child_w(branch, "drawing") else { return false; };
        d
    } else {
        return false;
    };
    let Some(inline) = child_ns(drawing, WP_NS, "inline") else { return false; };
    (desc_ns(inline, PIC_NS, "pic").is_some()
        || desc_ns(inline, WPG_NS, "wgp").is_some())
        && child_ns(inline, WP_NS, "extent").and_then(|extent| extent.attribute("cy"))
            .and_then(|value| value.parse::<f64>().ok())
            .is_some_and(|height| height / 12700.0 > line / 20.0)
}

// A tab-indented inline rule still owns its full exact-height line box.
// Measuring the stroke as the only content loses the font's vertical extent.
pub(super) fn horizontal_inline_rule(paragraph: Node) -> bool {
    let children = paragraph.children().filter(Node::is_element);
    let mut items = children.filter(|node| is_w(*node, "r"))
        .flat_map(|run| run.children())
        .filter(|item| item.is_element() && !is_w(*item, "rPr")
            && !is_w(*item, "tab") && !is_w(*item, "lastRenderedPageBreak"));
    if paragraph.children().filter(Node::is_element).any(|node| {
        !is_w(node, "pPr") && !is_w(node, "r")
    }) {
        return false;
    }
    let Some(item) = items.next().filter(|_| items.next().is_none()) else {
        return false;
    };
    let drawing = if is_ns(item, MC_NS, "AlternateContent") {
        alternate_content_branch(item).and_then(|branch| child_w(branch, "drawing"))
    } else {
        Some(item).filter(|node| is_w(*node, "drawing"))
    };
    let Some(inline) = drawing.and_then(|node| child_ns(node, WP_NS, "inline")) else {
        return false;
    };
    let shape = crate::smartart::drawing::graphic(inline);
    shape.filter(|node| is_ns(*node, WPS_NS, "wsp"))
        .and_then(|node| child_ns(node, WPS_NS, "spPr"))
        .and_then(|props| child_ns(props, A_NS, "prstGeom"))
        .and_then(|geom| geom.attribute("prst")) == Some("line")
        && child_ns(inline, WP_NS, "extent").is_some_and(|extent| {
            let width = extent.attribute("cx").and_then(|n| n.parse::<u32>().ok());
            let height = extent.attribute("cy").and_then(|n| n.parse::<u32>().ok());
            matches!((width, height), (Some(w), Some(h)) if h <= 12_700 && w > h)
        })
}

// A paragraph-relative floating rule can share the anchor's exact line
// when its wrap rectangle stays inside that line and there is no text to wrap.
pub(super) fn rule_within_exact_anchor_line(
    anchor: Node,
    props: &PPr,
    styles: &StyleResolver,
    (width, height): (f64, f64),
    stroke: f64,
    column_width: f64,
) -> Option<(f64, f64)> {
    if props.line_rule.as_deref() != Some("exact") || props.bidi
        || props.num_id.is_some() || !props.borders.is_empty() || props.bg.is_some()
        || width <= 2.0 || !(0.0..=1.0).contains(&height)
        || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || matches!(anchor.attribute("hidden"), Some("1" | "true"))
        || child_ns(anchor, WP_NS, "wrapSquare").is_none()
    {
        return None;
    }
    let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    let drawing = anchor.parent()?;
    if !body_story_paragraph(para) || !para.children().filter(Node::is_element).all(|node| {
        if ["pPr", "bookmarkStart", "bookmarkEnd", "proofErr"].iter().any(|tag| is_w(node, tag)) {
            return true;
        }
        is_w(node, "r") && node.children().filter(Node::is_element).all(|item| {
            if is_w(item, "rPr") || item == drawing {
                return true;
            }
            if is_ns(item, MC_NS, "AlternateContent") {
                return alternate_content_branch(item).is_some_and(|branch| {
                    branch.children().filter(Node::is_element).eq(std::iter::once(drawing))
                });
            }
            if is_w(item, "t") && item.text().is_none_or(|text| text.bytes().all(|c| c == b' ')) {
                let run = styles.resolve_run(node, &props.rpr);
                return !run.underline && !run.strike && run.bg.is_none() && run.highlight.is_none();
            }
            false
        })
    }) {
        return None;
    }

    let offset = |tag, relative| {
        let pos = child_ns(anchor, WP_NS, tag).filter(|p| p.attribute("relativeFrom") == Some(relative))?;
        let emu = child_ns(pos, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?;
        Some(emu as f64 / 12_700.0)
    };
    let dist = |name| anchor.attribute(name).and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0) as f64 / 12_700.0;
    let x = offset("positionH", "column")?;
    let y = offset("positionV", "paragraph")?;
    let effect = child_ns(anchor, WP_NS, "effectExtent");
    let extent = |side| {
        let emu = effect.and_then(|e| e.attribute(side)).and_then(|v| v.parse::<i64>().ok());
        (emu.unwrap_or(0) as f64 / 12_700.0).max(stroke / 2.0)
    };
    let line_height = props.line_val? / 20.0;
    (x >= dist("distL") + extent("l")
        && x + width + dist("distR") + extent("r") <= column_width
        && y >= dist("distT") + extent("t")
        && y + height + dist("distB") + extent("b") <= line_height)
        .then_some((x, y))
}

pub(super) enum GroupLayer {
    Vector(Vec<String>),
    Content(String),
}

pub(super) fn group_vector_layer(layers: &mut Vec<GroupLayer>) -> &mut Vec<String> {
    if !matches!(layers.last(), Some(GroupLayer::Vector(_))) {
        layers.push(GroupLayer::Vector(Vec::new()));
    }
    match layers.last_mut() {
        Some(GroupLayer::Vector(shapes)) => shapes,
        _ => unreachable!("the last group layer is vector content"),
    }
}

pub(super) fn place_group_on_page_axis(anchor: Node, art: &str, (x, y): (f64, f64)) -> Option<String> {
    let axis_kind = |position| -> Option<&str> {
        let pos = child_ns(anchor, WP_NS, position)?;
        let rel = pos.attribute("relativeFrom")?;
        (matches!(rel, "page" | "margin") && child_ns(pos, WP_NS, "posOffset").is_some())
            .then_some(rel)
    };
    let hx = axis_kind("positionH");
    let vy = axis_kind("positionV");
    if hx.is_none() && vy.is_none() {
        let inset = square_group_left_indent(anchor, x)?;
        return Some(format!(
            "#box(width: 0pt, height: 0pt)[#place(top + left, dx: {:.2}pt, dy: {y:.2}pt)[{art}]]",
            x - inset,
        ));
    }
    let dx = match hx {
        Some("page") => format!("{x:.2}pt - p.x"),
        Some("margin") => format!("(if type(page.margin) == dictionary {{ page.margin.left }} else {{ page.margin }}).length + {x:.2}pt - p.x"),
        _ => format!("{x:.2}pt"),
    };
    let dy = match vy {
        Some("page") => format!("{y:.2}pt - p.y"),
        Some("margin") => format!("(if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length + {y:.2}pt - p.y"),
        _ => format!("{y:.2}pt"),
    };
    Some(format!(
        "#box(width: 0pt, height: 0pt)[#context {{ let p = here().position(); place(top + left, dx: {dx}, dy: {dy})[{art}] }}]"
    ))
}

// The inline fallback retains the correct baseline, but its X origin is the
// first line's indentation. A square-wrapped rule inside that indent is
// positioned from the column edge, even in a later column.
fn square_group_left_indent(anchor: Node, x: f64) -> Option<f64> {
    if child_ns(anchor, WP_NS, "wrapSquare")?.attribute("wrapText") != Some("bothSides")
        || child_ns(anchor, WP_NS, "positionH")?.attribute("relativeFrom") != Some("column")
        || child_ns(anchor, WP_NS, "positionV")?.attribute("relativeFrom") != Some("paragraph")
        || matches!(anchor.attribute("simplePos"), Some("1" | "true" | "on"))
        || !anchor.children().any(|node| is_ns(node, WP_NS, "positionH")
            && child_ns(node, WP_NS, "posOffset").is_some())
        || x < 0.0
    {
        return None;
    }
    let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    if !body_story_paragraph(para) || !anchor_precedes_paragraph_content(para, anchor) {
        return None;
    }
    let props = child_w(para, "pPr")?;
    if child_w(props, "bidi").is_some()
        || child_w(props, "numPr").is_some()
        || child_w(props, "jc").and_then(|node| attr_w(node, "val"))
            .is_some_and(|align| !matches!(align, "left" | "start" | "both"))
    {
        return None;
    }
    let indentation = child_w(props, "ind")?;
    if ["leftChars", "startChars", "firstLineChars", "hangingChars"]
        .into_iter().any(|key| attr_w(indentation, key).is_some())
    {
        return None;
    }
    let twips = |key| attr_w(indentation, key).and_then(|value| value.parse::<i32>().ok());
    let left = f64::from(twips("start").or_else(|| twips("left"))?) / 20.0;
    let first = (f64::from(twips("firstLine").unwrap_or(0))
        - f64::from(twips("hanging").unwrap_or(0))) / 20.0;
    let inset = left + first;
    let extent = child_ns(anchor, WP_NS, "extent")?;
    let width = extent.attribute("cx")?.parse::<u32>().ok()? as f64 / 12_700.0;
    (width > 0.0 && x + width <= inset).then_some(inset)
}

/// Positions a body-level `wrapNone` drawing (`wps:wsp` textbox/shape or `wpg:wgp`
/// group) anchored relative to `paragraph` vertically and `column`/`margin`/`page`
/// horizontally outside the paragraph's horizontal indents and text baseline.
pub(super) fn body_paragraph_wrap_none(
    anchor: Node,
    art: &str,
    box_w: f64,
    col_w: f64,
    margin_left: f64,
    page_w: f64,
    mirror_margins: bool,
) -> Option<String> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || child_ns(anchor, WP_NS, "wrapNone").is_none()
    {
        return None;
    }
    let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    if !body_story_paragraph(para)
        || anchor
            .ancestors()
            .take_while(|node| *node != para)
            .any(|node| is_w(node, "txbxContent"))
    {
        return None;
    }
    let pos_v = child_ns(anchor, WP_NS, "positionV")?;
    if pos_v.attribute("relativeFrom") != Some("paragraph") {
        return None;
    }
    let mut raw_dy = if let Some(off) = child_ns(pos_v, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        off as f64 / 12700.0
    } else if matches!(
        child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim),
        Some("top")
    ) {
        0.0
    } else {
        return None;
    };

    // An anchor appearing after an explicit `<w:br w:type="page"/>` inside the
    // same `<w:p>` belongs to the page opened by that break. Emitting
    // `/*PARA_FLOAT*/` would hoist it ahead of the break onto the previous page;
    // keep it inline inside a zero-sized box so it lands on the post-break page.
    let after_page_break = para
        .descendants()
        .take_while(|node| *node != anchor)
        .any(|node| {
            is_w(node, "br")
                && attr_w(node, "type") == Some("page")
                && !node
                    .ancestors()
                    .take_while(|a| *a != para)
                    .any(|a| is_w(a, "txbxContent"))
        });

    // Word measures paragraph-relative text boxes from the paragraph's
    // origin before its leading spacing. That spacing may disappear when
    // the paragraph is laid out at the beginning of a page.
    let mut before_gap = 0.0;
    if !after_page_break
        && desc_ns(anchor, crate::xml_util::W_NS, "txbxContent").is_some()
        && let Some(ppr) = child_w(para, "pPr")
        && !onoff(child_w(ppr, "pageBreakBefore"), false)
        && let Some(before_pt) = child_w(ppr, "spacing")
            .and_then(|sp| attr_w(sp, "before"))
            .and_then(|v| v.parse::<f64>().ok())
            .map(|tw| tw / 20.0)
            .filter(|&pt| pt >= 6.0)
        && let Some(prev_p) = para
            .prev_siblings()
            .skip(1)
            .filter(Node::is_element)
            .find(|n| !is_w(*n, "bookmarkStart") && !is_w(*n, "bookmarkEnd"))
            .filter(|n| is_w(*n, "p"))
    {
        let prev_breaks = child_w(prev_p, "pPr").and_then(|pr| child_w(pr, "sectPr")).is_some()
            || prev_p
                .descendants()
                .any(|n| is_w(n, "br") && attr_w(n, "type") == Some("page"));
        if !prev_breaks {
            let prev_after_pt = child_w(prev_p, "pPr")
                .and_then(|pr| child_w(pr, "spacing"))
                .and_then(|sp| attr_w(sp, "after"))
                .and_then(|v| v.parse::<f64>().ok())
                .map_or(0.0, |tw| tw / 20.0);
            let eff_before = (before_pt - prev_after_pt).max(0.0);
            if eff_before >= 6.0 {
                if is_anchor_only_paragraph(para) {
                    raw_dy -= eff_before;
                } else {
                    before_gap = eff_before;
                }
            }
        }
    }

    let pos_h = child_ns(anchor, WP_NS, "positionH")?;
    let rel_h = pos_h.attribute("relativeFrom")?;
    let geom = frame_section_geometry(para, margin_left);
    let margin_right = if geom.columns > 1 {
        geom.margin_right
    } else {
        (page_w - margin_left - col_w).max(0.0)
    };
    let margin_width = (page_w - margin_left - margin_right).max(0.0);

    let (box_w, ext_h, art) = size_relative_wrap_none(
        anchor, art, box_w, page_w, margin_width, geom,
    );
    let art = art.as_ref();
    let offset = child_ns(pos_h, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|emu| emu as f64 / 12700.0);
    let align = child_ns(pos_h, WP_NS, "align").and_then(|n| n.text()).map(str::trim);
    let axis_val = |ref_w: f64, even: bool| -> Option<f64> {
        if let Some(offset) = offset {
            return Some(offset);
        }
        match (align?, even) {
            ("left", _) | ("inside", false) | ("outside", true) => Some(0.0),
            ("center", _) => Some((ref_w - box_w) * 0.5),
            ("right", _) | ("outside", false) | ("inside", true) => Some(ref_w - box_w),
            _ => None,
        }
    };
    let auto_fit = desc_ns(anchor, A_NS, "spAutoFit").is_some();
    let opening_margin = geom.has_authored_top_margin
        && !after_page_break
        && is_anchor_only_paragraph(para);
    let clamped_place = |outer_dx: &str, inner_dx: &str| -> String {
        let wrap_place = |body: String| -> String {
            if after_page_break {
                // Wrap in a content block `#[...]` so a subsequent `<w:br w:type="page"/>`
                // in the same paragraph cannot hoist this post-break anchor into
                // `pre_pagebreak_floats` ahead of the preceding leading pagebreak.
                format!("#[#box(width: 0pt, height: 0pt)[{body}]]")
            } else if anchor.attribute("relativeHeight").is_some() {
                let z = anchor_z_prefix(anchor);
                format!("/*PARA_FLOAT*/{z}{body}")
            } else {
                format!("/*PARA_FLOAT*/{body}")
            }
        };
        let align_kw = if after_page_break { "top + left" } else { "left" };
        if raw_dy > 0.0 || before_gap > 0.0 || opening_margin {
            let (paragraph_origin, offset, positive) = if opening_margin {
                // A float at the start of the body has no text ascent. Keep
                // the effective origin when a running header occupies it.
                (format!(
                    "let _margin = page.margin; \
                     let _top = if type(_margin) == dictionary {{ _margin.at(\"top\", default: auto) }} else {{ _margin }}; \
                     let _physical = {:.3}pt; \
                     let _off = {raw_dy:.3}pt + if page.header in (auto, none) and _top != auto \
                       and _top.length > _physical and calc.abs(_p.y - _top.length) < 0.05pt {{ _physical - _p.y }} else {{ 0pt }}; ",
                    geom.margin_top
                ), "_off".to_string(), "_off > 0pt and ")
            } else if before_gap > 0.0 {
                (format!(
                    "let _off = if _p.y >= (if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length + {before_gap:.3}pt \
                     {{ {raw_dy:.3}pt - {before_gap:.3}pt }} else {{ {raw_dy:.3}pt }}; "
                ), "_off".to_string(), "_off > 0pt and ")
            } else {
                (String::new(), format!("{raw_dy:.3}pt"), "")
            };
            let h_expr = if ext_h > 0.0 && !auto_fit {
                format!("let _h = {ext_h:.3}pt;")
            } else if ext_h > 0.0 {
                format!(
                    "let _mh = measure([{art}]).height; \
                     let _h = if _mh > 0pt {{ _mh }} else {{ {ext_h:.3}pt }};"
                )
            } else {
                format!("let _h = measure([{art}]).height;")
            };
            let resolved_dy = if raw_dy > 0.0 || before_gap > 0.0 {
                format!(
                    "{h_expr} let _ph = page.height; \
                     let _dy = if {positive}_ph != auto and _h > 0pt and _h < _ph * 0.5 {{ \
                     let _over = _p.y + {offset} + _h - (_ph - 1.0pt); \
                     if _over > 0pt and _over <= 36.0pt {{ calc.max(-_p.y, {offset} - _over) }} else {{ {offset} }} \
                     }} else {{ {offset} }};"
                )
            } else {
                format!("let _dy = {offset};")
            };
            wrap_place(format!(
                "#place({align_kw}{outer_dx})[#context {{ \
                 let _p = here().position(); {paragraph_origin}{resolved_dy} \
                 place(top + left{inner_dx}, dy: _dy)[{art}] }}]"
            ))
        } else if inner_dx.is_empty() {
            wrap_place(format!("#place({align_kw}{outer_dx}, dy: {raw_dy:.3}pt)[{art}]"))
        } else {
            wrap_place(format!(
                "#place({align_kw}{outer_dx})[#context {{ \
                 let _p = here().position(); \
                 place(top + left{inner_dx}, dy: {raw_dy:.3}pt)[{art}] }}]"
            ))
        }
    };
    // Resolve inside/outside on the physical sheet. Mirroring swaps the
    // margin widths on even sheets, while the page edges stay in place.
    let absolute_x = |even| {
        let (left, right) = if even && mirror_margins {
            (margin_right, margin_left)
        } else {
            (margin_left, margin_right)
        };
        let (origin, width) = match rel_h {
            "column" => (0.0, col_w),
            "page" => (0.0, page_w),
            "margin" => (left, margin_width),
            "leftMargin" => (0.0, left),
            "rightMargin" => (page_w - right, right),
            "insideMargin" if !even => (0.0, left),
            "outsideMargin" if even => (0.0, left),
            "insideMargin" | "outsideMargin" => (page_w - right, right),
            _ => return None,
        };
        Some(origin + axis_val(width, even)?)
    };
    let odd_x = absolute_x(false)?;
    let even_x = absolute_x(true)?;
    if (odd_x - even_x).abs() > 0.01 {
        let x = format!("(if calc.even(_p.page) {{ {even_x:.3}pt }} else {{ {odd_x:.3}pt }})");
        let origin = if rel_h == "column" { "" } else { " - _p.x" };
        Some(clamped_place("", &format!(", dx: {x}{origin}")))
    } else if rel_h == "column" || (rel_h == "page" && !mirror_margins && geom.columns == 1) {
        let dx = if rel_h == "column" { odd_x } else { odd_x - margin_left };
        Some(clamped_place(&format!(", dx: {dx:.3}pt"), ""))
    } else {
        Some(clamped_place("", &format!(", dx: {odd_x:.3}pt - _p.x")))
    }
}

pub(super) fn cover_page_drawing(anchor: Node) -> bool {
    anchor.ancestors().find(|node| is_w(*node, "p")).is_some_and(cover_page_carrier)
}

pub(super) fn cover_page_carrier(paragraph: Node) -> bool {
    let Some(content) = paragraph.parent().filter(|node| is_w(*node, "sdtContent")) else {
        return false;
    };
    let Some(control) = content.parent().filter(|node| is_w(*node, "sdt")) else {
        return false;
    };
    control.parent().is_some_and(|node| is_w(node, "body"))
        && content.first_element_child() == Some(paragraph)
        && child_w(control, "sdtPr")
            .and_then(|props| child_w(props, "docPartObj"))
            .and_then(|object| child_w(object, "docPartGallery"))
            .and_then(|gallery| attr_w(gallery, "val")) == Some("Cover Pages")
        && is_anchor_only_paragraph(paragraph)
        && paragraph.descendants().any(|node| {
            is_ns(node, WP_NS, "anchor") && in_selected_alternate_content(node)
        })
}

pub(super) fn relative_art_extent(
    anchor: Node,
    (width, height): (f64, f64),
    (page_width, page_height): (f64, f64),
    (margin_width, margin_height): (f64, f64),
) -> (f64, f64) {
    // Ordinary text boxes retain their authored extent. The dedicated cover
    // sheet lays out its drawing canvas against the active page geometry.
    if desc_ns(anchor, crate::xml_util::W_NS, "txbxContent").is_some()
        && !cover_page_drawing(anchor)
    {
        return (width, height);
    }
    let dimension = |size_tag, pct_tag, page, margins| {
        let size = child_ns(anchor, WP14_NS, size_tag)?;
        let base = match size.attribute("relativeFrom")? {
            "page" => page,
            "margin" => margins,
            _ => return None,
        };
        let fraction = drawing_percentage(child_ns(size, WP14_NS, pct_tag)?.text()?)?;
        let target: f64 = base * fraction;
        (target.is_finite() && target > 0.0).then_some(target)
    };
    (
        dimension("sizeRelH", "pctWidth", page_width, margin_width).unwrap_or(width),
        dimension("sizeRelV", "pctHeight", page_height, margin_height).unwrap_or(height),
    )
}

fn size_relative_wrap_none<'a>(
    anchor: Node, art: &'a str, width: f64, page_width: f64, margin_width: f64,
    geometry: FrameSectionGeometry,
) -> (f64, f64, std::borrow::Cow<'a, str>) {
    let height = child_ns(anchor, WP_NS, "extent")
        .and_then(|node| node.attribute("cy"))
        .and_then(|value| value.trim().parse::<i64>().ok())
        .map_or(0.0, |emu| emu.max(0) as f64 / 12700.0);
    if width <= 0.0 || height <= 0.0 {
        return (width, height, art.into());
    }
    let text_height = (geometry.page_h - geometry.margin_top - geometry.margin_bottom).max(0.0);
    let (resized_w, resized_h) = relative_art_extent(
        anchor, (width, height), (page_width, geometry.page_h), (margin_width, text_height),
    );
    if (resized_w - width).abs() < 0.01 && (resized_h - height).abs() < 0.01 {
        return (width, height, art.into());
    }
    let scale_x = resized_w / width * 100.0;
    let scale_y = resized_h / height * 100.0;
    (
        resized_w,
        resized_h,
        format!("#scale(x: {scale_x:.6}%, y: {scale_y:.6}%, origin: top + left, reflow: true)[{art}]").into(),
    )
}

/// Positions a body-level paragraph-anchored picture in its declared horizontal coordinate space:
/// - `relativeFrom="margin"` uses the page margin (`margin_left` / `margin_right`),
///   preventing second-column anchors from being displaced past the page edge;
/// - `relativeFrom="page"` uses the physical page edge (`0pt`);
/// - `relativeFrom="column"` strips the enclosing paragraph's left indent so
///   the picture starts from the active column edge rather than the indented text.
pub(super) fn paragraph_picture_place(
    anchor: Node,
    art: &str,
    vis_w: f64,
    margin_left: f64,
    margin_right: f64,
    page_w: f64,
    col_w: f64,
    column_from_margin: bool,
    mirror_margins: bool,
    ind_left_pt: f64,
    dy_eff: f64,
) -> Option<String> {
    let pos_h = child_ns(anchor, WP_NS, "positionH")?;
    let rel_h = match pos_h.attribute("relativeFrom")? {
        // In one column, use the page margin when paragraph alignment
        // places the inline marker away from the column origin.
        "column" if column_from_margin => "margin",
        other => other,
    };
    let axis_val = |span: f64| -> Option<f64> {
        if let Some(off) = child_ns(pos_h, WP_NS, "posOffset")
            .and_then(|n| n.text())
            .and_then(|s| s.trim().parse::<i64>().ok())
        {
            Some(off as f64 / 12_700.0)
        } else {
            match child_ns(pos_h, WP_NS, "align")?.text()?.trim() {
                "left" | "inside" => Some(0.0),
                "center" => Some((span - vis_w) * 0.5),
                "right" | "outside" => Some(span - vis_w),
                _ => None,
            }
        }
    };
    match rel_h {
        "margin" => {
            let text_w = (page_w - margin_left - margin_right).max(1.0);
            let rel_x = axis_val(text_w)?;
            let odd_x = margin_left + rel_x;
            let even_x = margin_right + rel_x;
            let x_expr = if mirror_margins && (odd_x - even_x).abs() > 0.01 {
                format!(
                    "(if calc.even(p.page) {{ {even_x:.3}pt }} else {{ {odd_x:.3}pt }})"
                )
            } else {
                format!("{odd_x:.3}pt")
            };
            Some(format!(
                "#box(width: 0pt, height: 0pt)[#context {{ let p = here().position(); \
                 place(top + left, dx: {x_expr} - p.x, dy: {dy_eff:.2}pt)[{art}] }}]"
            ))
        }
        "page" => {
            let page_x = axis_val(page_w)?;
            Some(format!(
                "#box(width: 0pt, height: 0pt)[#context {{ let p = here().position(); \
                 place(top + left, dx: {page_x:.3}pt - p.x, dy: {dy_eff:.2}pt)[{art}] }}]"
            ))
        }
        "column" => {
            let rel_x = axis_val(col_w)?;
            let dx_eff = rel_x - ind_left_pt;
            Some(format!(
                "#box(width: 0pt, height: 0pt)[#place(top + left, dx: {dx_eff:.2}pt, dy: {dy_eff:.2}pt)[{art}]]"
            ))
        }
        _ => None,
    }
}

pub(super) fn picture_before_page_break(
    drawing: Node,
    anchor: Node,
    render_picture: impl FnOnce() -> String,
) -> Option<String> {
    let paragraph = drawing.parent().filter(|run| is_w(*run, "r"))?.parent()?;
    if !is_w(paragraph, "p")
        || !paragraph.parent().is_some_and(|body| is_w(body, "body"))
        || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || paragraph.children().any(|node| node.is_element() && !is_w(node, "pPr") && !is_w(node, "r"))
    {
        return None;
    }
    let mut content = paragraph.children().filter(|node| is_w(*node, "r"))
        .flat_map(|run| run.children())
        .filter(|node| node.is_element() && !is_w(*node, "rPr") && !is_w(*node, "lastRenderedPageBreak"));
    if content.next() != Some(drawing)
        || !content.next().is_some_and(|node| is_w(node, "br") && attr_w(node, "type") == Some("page"))
        || content.next().is_some()
    {
        return None;
    }
    let offset = |position| {
        let emu = child_ns(position, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?;
        Some(emu as f64 / 12_700.0)
    };
    let horizontal = child_ns(anchor, WP_NS, "positionH")?;
    let vertical = child_ns(anchor, WP_NS, "positionV")?;
    let x = offset(horizontal)?;
    let y = offset(vertical)?;
    if vertical.attribute("relativeFrom") != Some("paragraph") {
        return None;
    }
    // The hard break ends the text flow on this page. Keep the picture at
    // the anchor's position without reserving a separate flow block.
    let art = match horizontal.attribute("relativeFrom")? {
        "page" => format!("#context {{ place(dx: {x:.4}pt - here().position().x)[{}] }}", render_picture()),
        "column" => format!("#place(dx: {x:.4}pt)[{}]", render_picture()),
        _ => return None,
    };
    Some(format!("#place(left, dy: {y:.4}pt)[{art}]"))
}

/// Clearance from a rectangular wrap boundary, including drawing effects.
pub(super) fn rectangular_wrap_clearance(anchor: Node, wrap: Node, distance: &str, edge: &str) -> f64 {
    let points = |node: Node, attr| {
        node.attribute(attr)?.trim().parse::<i64>().ok().map(|emu| emu as f64 / 12_700.0)
    };
    let padding = points(wrap, distance).or_else(|| points(anchor, distance)).unwrap_or(0.0);
    let extent = child_ns(wrap, WP_NS, "effectExtent")
        .or_else(|| child_ns(anchor, WP_NS, "effectExtent"))
        .and_then(|effect| points(effect, edge))
        .unwrap_or(0.0);
    (padding.max(0.0) + extent).max(0.0)
}

pub(super) fn picture_wrap_in_blank_paragraphs(
    anchor: Node,
    paragraph: Node,
    ppr: &PPr,
    styles: &StyleResolver,
    (width, height): (f64, f64),
    content_width: f64,
) -> Option<(f64, f64)> {
    if !paragraph.parent().is_some_and(|body| is_w(body, "body"))
        || ppr.bidi
        || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
    {
        return None;
    }
    let allowed_sides = |wrap: &Node| wrap.attribute("wrapText") == Some("bothSides");
    let square = child_ns(anchor, WP_NS, "wrapSquare").filter(|wrap| {
        allowed_sides(wrap) && ppr.align == "center"
            && ppr.ind_left_pt == 0.0 && ppr.ind_right_pt == 0.0
    });
    let tight = child_ns(anchor, WP_NS, "wrapTight").filter(|wrap| {
        allowed_sides(wrap)
            && ppr.line_rule.as_deref() == Some("exact")
            && ppr.line_val.is_some()
            && ppr.num_id.is_none_or(|id| id == 0)
    });
    let offset = |axis, relative_to: &[&str]| {
        let pos = child_ns(anchor, WP_NS, axis)?;
        if !relative_to.contains(&pos.attribute("relativeFrom")?) {
            return None;
        }
        let emu = child_ns(pos, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?;
        Some(emu as f64 / 12700.0)
    };
    // This path is only called for single-column body paragraphs.
    let x = offset("positionH", &["margin", "column"])?;
    let y = offset("positionV", &["paragraph"])?;
    let wrap = square.or(tight)?;
    let (wrap_right, wrap_bottom) = if square.is_some() {
        (width, height)
    } else {
        let [_, _, right, bottom] = rectangular_picture_contour(wrap)?;
        (right * width, bottom * height)
    };
    let right = x + wrap_right + rectangular_wrap_clearance(anchor, wrap, "distR", "r");
    if x < 0.0 || y < 0.0 || right > content_width {
        return None;
    }
    let occupied = y + wrap_bottom + rectangular_wrap_clearance(anchor, wrap, "distB", "b");
    let line = |props: &PPr| {
        let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
        compute_typst_leading(
            Some(&mark.font), mark.size_pt, props.line_val, props.line_rule.as_deref(),
            mark.bold, mark.italic,
        ).1
    };
    let mut room = line(ppr);
    let mut previous = ppr.clone();
    let mut next = paragraph.next_sibling_element();
    while let Some(blank) = next {
        if !is_w(blank, "p") || blank.children().any(|node| node.is_element() && !is_w(node, "pPr"))
            || child_w(blank, "pPr").and_then(|node| child_w(node, "sectPr")).is_some()
        {
            break;
        }
        let current = styles.resolve_paragraph(blank, None, None);
        let numbered = if tight.is_some() { current.num_id.is_some_and(|id| id > 0) } else { current.num_id.is_some() };
        if current.page_break_before || current.frame.is_some() || numbered
            || current.contextual_spacing || previous.contextual_spacing
        {
            break;
        }
        room += previous.space_after_pt.max(current.space_before_pt) + line(&current);
        if room + current.space_after_pt >= occupied {
            return Some((x, y));
        }
        previous = current;
        next = blank.next_sibling_element();
    }
    None
}

/// Returns `true` when a page/margin-anchored wrapped picture (`wrapThrough`,
/// `wrapTight`, or `wrapSquare`) sits in a standalone anchor paragraph at the
/// start of a page/section and the anchor paragraph together with its trailing
/// blank paragraphs already clear the picture's bottom wrap exclusion.
///
/// In MS Word, such a cover/banner picture is placed at its page-relative
/// coordinates without inflating the anchor paragraph's line height.
pub(super) fn page_wrap_picture_in_blank_paragraphs(
    anchor: Node,
    paragraph: Node,
    ppr: &PPr,
    styles: &StyleResolver,
    (_width, height): (f64, f64),
    margin_top: f64,
    margin_bottom: f64,
    page_height: f64,
) -> bool {
    if !paragraph.parent().is_some_and(|body| is_w(body, "body"))
        || ppr.bidi
        || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
    {
        return false;
    }
    // Only apply at the top of a page/section (first body child, or immediately
    // preceded by a section/page break) where the body top equals `margin_top`.
    let at_page_start = match paragraph.prev_sibling_element() {
        None => true,
        Some(prev) => {
            ppr.page_break_before
                || child_w(prev, "pPr")
                    .and_then(|pp| child_w(pp, "sectPr"))
                    .is_some()
                || prev.descendants().any(|n| {
                    is_w(n, "br") && matches!(attr_w(n, "type"), Some("page"))
                })
        }
    };
    if !at_page_start {
        return false;
    }
    // Paragraph must contain only the anchor drawing and non-printing markers.
    let drawing = anchor.parent();
    let only_this_anchor = paragraph.children().filter(Node::is_element).all(|node| {
        is_w(node, "pPr")
            || is_w(node, "bookmarkStart")
            || is_w(node, "bookmarkEnd")
            || is_w(node, "proofErr")
            || (is_w(node, "r")
                && node.children().filter(Node::is_element).all(|child| {
                    is_w(child, "rPr")
                        || Some(child) == drawing
                        || is_w(child, "lastRenderedPageBreak")
                }))
    });
    if !only_this_anchor {
        return false;
    }
    let wrap = child_ns(anchor, WP_NS, "wrapThrough")
        .or_else(|| child_ns(anchor, WP_NS, "wrapTight"))
        .or_else(|| child_ns(anchor, WP_NS, "wrapSquare"));
    if wrap.is_none() {
        return false;
    }
    let Some(pos_v) = child_ns(anchor, WP_NS, "positionV") else {
        return false;
    };
    let Some(rel_v) = pos_v.attribute("relativeFrom") else {
        return false;
    };
    let (origin_y, span_y) = match rel_v {
        "page" => (0.0, page_height),
        "margin" => (margin_top, (page_height - margin_top - margin_bottom).max(0.0)),
        "topMargin" => (0.0, margin_top),
        _ => return false,
    };
    let y_page = if let Some(off) = child_ns(pos_v, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        origin_y + off as f64 / 12_700.0
    } else if let Some(al) = child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()) {
        match al.trim() {
            "top" => origin_y,
            "center" => origin_y + (span_y - height) * 0.5,
            "bottom" => origin_y + span_y - height,
            _ => return false,
        }
    } else {
        return false;
    };
    let emu_attr = |node: Node, attr: &str| {
        node.attribute(attr)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0) as f64
            / 12_700.0
    };
    let dist_b = emu_attr(anchor, "distB");
    let effect_b = child_ns(anchor, WP_NS, "effectExtent")
        .map_or(0.0, |ee| emu_attr(ee, "b"));
    let occupied_in_body = y_page + height + dist_b + effect_b - margin_top;
    if occupied_in_body <= 0.0 {
        return true;
    }
    let line_adv = |props: &PPr| {
        let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
        compute_typst_leading(
            Some(&mark.font),
            mark.size_pt,
            props.line_val,
            props.line_rule.as_deref(),
            mark.bold,
            mark.italic,
        )
        .1
    };
    let mut room = ppr.space_before_pt + line_adv(ppr);
    let mut previous = ppr.clone();
    let mut next = paragraph.next_sibling_element();
    while let Some(blank) = next {
        if room + previous.space_after_pt >= occupied_in_body {
            return true;
        }
        let is_blank = is_w(blank, "p")
            && blank.children().filter(Node::is_element).all(|node| {
                is_w(node, "pPr")
                    || is_w(node, "bookmarkStart")
                    || is_w(node, "bookmarkEnd")
            })
            && child_w(blank, "pPr")
                .and_then(|node| child_w(node, "sectPr"))
                .is_none();
        if !is_blank {
            break;
        }
        let current = styles.resolve_paragraph(blank, None, None);
        if current.page_break_before
            || current.frame.is_some()
            || current.num_id.is_some_and(|id| id > 0)
            || current.contextual_spacing
            || previous.contextual_spacing
        {
            break;
        }
        room += previous.space_after_pt.max(current.space_before_pt) + line_adv(&current);
        previous = current;
        next = blank.next_sibling_element();
    }
    room + previous.space_after_pt >= occupied_in_body
}

pub(super) fn inline_group_rule_width(drawing: Node) -> Option<f64> {
    let inline = child_ns(drawing, WP_NS, "inline")?;
    desc_ns(inline, WPG_NS, "wgp")?;
    let extent = child_ns(inline, WP_NS, "extent")?;
    let width = extent.attribute("cx")?.parse::<f64>().ok()? / 12700.0;
    let height = extent.attribute("cy")?.parse::<f64>().ok()? / 12700.0;
    // Wide groups such as segmented form rules need the shaped tab advance
    // even when their individual strokes are vertically separated.
    (0.0..=4.0_f64.max(width / 32.0)).contains(&height).then_some(width)
}

pub(super) fn measure_default_tabs_before_rule(
    prefix: &[String],
    tabs: usize,
    step: f64,
    indent: f64,
    width: f64,
    rule_width: f64,
) -> Option<(usize, String)> {
    // Wide inline rules following a label and plain tabs use the shaped
    // label advance. Replacing the gap preserves the rule's authored extent.
    if tabs == 0 || !(width * 0.5..width).contains(&rule_width) {
        return None;
    }
    let start = prefix.len().checked_sub(tabs)?;
    let (label, spaces) = prefix.split_at(start);
    if label.is_empty() || !label.iter().all(|token| token.starts_with("#text("))
        || !spaces.iter().all(|token| token.starts_with("#h("))
    {
        return None;
    }
    let label = label.concat();
    let spaces = spaces.concat();
    let room = width - rule_width;
    let gap = format!(
        "#context {{ let pos = {indent:.3}pt + measure([{label}]).width; let step = {step:.3}pt; \
         let next = (calc.floor(pos / step) + {tabs}) * step; \
         if next <= {room:.3}pt {{ h(next - pos) }} \
         else if pos <= {room:.3}pt {{ h(calc.min({room:.3}pt - pos, measure([{spaces}]).width)) }} \
         else {{ [{spaces}] }} }}"
    );
    Some((start, gap))
}

/// Replaces an estimated default tab stop before inline drawings/rules (e.g.
/// `Date of birth <tab/> Day [line] Month [line] Year [line]`) with an exact
/// `measure(...)`-based advance whenever the exact stop keeps the line within
/// `width`, avoiding spurious wraps from estimated text widths.
pub(super) fn measure_default_tab_before_inline_content(
    tokens: &[String],
    step: f64,
    indent: f64,
    width: f64,
) -> Option<(usize, String)> {
    if tokens.len() < 3
        || tokens.iter().any(|t| {
            t == "\\ "
                || t.contains("#linebreak(")
                || t.contains("#place(")
                || t.contains("#footnote(")
        })
    {
        return None;
    }
    let tab_idx = tokens.iter().position(|t| t.starts_with("#h("))?;
    if tab_idx == 0 || tab_idx + 1 >= tokens.len() {
        return None;
    }
    let prefix = &tokens[..tab_idx];
    let tail = &tokens[tab_idx + 1..];
    if !prefix.iter().all(|t| t.starts_with("#text("))
        || tail.iter().any(|t| t.starts_with("#h("))
        || !tail.iter().any(|t| t.contains("#image("))
    {
        return None;
    }
    let label = prefix.concat();
    let tail_code = tail.concat();
    let original = &tokens[tab_idx];
    let gap = format!(
        "#context {{ let pos = {indent:.3}pt + measure([{label}]).width; let step = {step:.3}pt; \
         let next = (calc.floor((pos + 0.5pt) / step) + 1) * step; \
         if next + measure([{tail_code}]).width <= {width:.3}pt {{ h(next - pos) }} \
         else {{ [{original}] }} }}"
    );
    Some((tab_idx, gap))
}

/// Returns `(dx_pt, dy_pt)` for a compact column/paragraph-anchored `wrapSquare`
/// drawing (e.g. a floating inline formula fragment or corner badge, `h <= 36pt`)
/// anchored to a text paragraph so it places at its authored coordinates without
/// inflating the anchor paragraph's line height as an inline box.
pub(super) fn compact_column_wrap_square(
    anchor: Node,
    paragraph: Node,
    vis_w: f64,
    vis_h: f64,
    content_width_pt: f64,
) -> Option<(f64, f64)> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || vis_h <= 0.0
        || vis_h > 36.0
        || vis_w <= 0.0
        || vis_w >= content_width_pt * 0.50
    {
        return None;
    }
    let wrap = child_ns(anchor, WP_NS, "wrapSquare")?;
    if !matches!(wrap.attribute("wrapText"), None | Some("bothSides" | "largest")) {
        return None;
    }
    let pos_h = child_ns(anchor, WP_NS, "positionH")?;
    if pos_h.attribute("relativeFrom") != Some("column") {
        return None;
    }
    let dx_pt = child_ns(pos_h, WP_NS, "posOffset")?
        .text()?
        .trim()
        .parse::<f64>()
        .ok()?
        / 12_700.0;
    if dx_pt < 36.0 || dx_pt + vis_w > content_width_pt + 6.0 {
        return None;
    }
    let pos_v = child_ns(anchor, WP_NS, "positionV")?;
    if pos_v.attribute("relativeFrom") != Some("paragraph") {
        return None;
    }
    let dy_pt = child_ns(pos_v, WP_NS, "posOffset")?
        .text()?
        .trim()
        .parse::<f64>()
        .ok()?
        / 12_700.0;
    if !(-30.0..=6.0).contains(&dy_pt) {
        return None;
    }
    let has_text = paragraph.descendants().any(|n| {
        is_w(n, "t")
            && !n.ancestors().any(|a| is_w(a, "txbxContent"))
            && !n.text().unwrap_or("").trim().is_empty()
    });
    has_text.then_some((dx_pt, dy_pt))
}

#[derive(Clone, Copy)]
pub(super) struct TopMarginWrap {
    pub(super) paragraph_id: roxmltree::NodeId,
    pub(super) anchor_id: roxmltree::NodeId,
    pub(super) x_pt: f64,
    pub(super) y_pt: f64,
    pub(super) height_pt: f64,
    pub(super) baseline_pt: f64,
}

pub(super) fn first_margin_wrap(
    p: Node,
    cfg: &SectCfg,
    page_top: f64,
    avail_h: f64,
    styles: &StyleResolver,
) -> Option<TopMarginWrap> {
    if !is_w(p, "p") || !p.parent().is_some_and(|node| is_w(node, "body")) {
        return None;
    }
    // The first anchor-only paragraph can stay on the page and reserve the
    // wrapped area before its paragraph mark. Other floats would require
    // laying out and merging their exclusion areas.
    let mut candidate = None;
    for run in p
        .children()
        .filter(|node| node.is_element() && !is_w(*node, "pPr"))
    {
        if !is_w(run, "r") {
            return None;
        }
        for item in run
            .children()
            .filter(|node| node.is_element() && !is_w(*node, "rPr"))
        {
            let drawing = if is_ns(item, MC_NS, "AlternateContent") {
                let choice = alternate_content_branch(item)?;
                let mut children = choice.children().filter(Node::is_element);
                let drawing = children.next()?;
                if children.next().is_some() {
                    return None;
                }
                drawing
            } else {
                item
            };
            if !is_w(drawing, "drawing") || child_ns(drawing, WP_NS, "inline").is_some() {
                return None;
            }
            let anchor = child_ns(drawing, WP_NS, "anchor")?;
            desc_ns(anchor, WPS_NS, "wsp")?;
            if child_ns(anchor, WP_NS, "wrapNone").is_none() && candidate.replace(anchor).is_some()
            {
                return None;
            }
        }
    }
    let anchor = candidate?;
    let wrap = child_ns(anchor, WP_NS, "wrapTopAndBottom")?;
    let wsp = desc_ns(anchor, WPS_NS, "wsp")?;
    desc_ns(wsp, crate::xml_util::W_NS, "txbxContent")?;
    let body = child_ns(wsp, WPS_NS, "bodyPr")?;
    child_ns(body, A_NS, "noAutofit")?;
    if matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || !matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
        || desc_ns(wsp, A_NS, "blip").is_some()
        || anchor.children().any(|node| {
            matches!(node.tag_name().name(), "sizeRelH" | "sizeRelV")
                && node
                    .children()
                    .filter(Node::is_element)
                    .any(|pct| pct.text().map(str::trim) != Some("0"))
        })
    {
        return None;
    }
    let margin_offset = |axis| {
        let position = child_ns(anchor, WP_NS, axis)?;
        if position.attribute("relativeFrom") != Some("margin") {
            return None;
        }
        let emu = child_ns(position, WP_NS, "posOffset")?
            .text()?
            .trim()
            .parse::<i64>()
            .ok()?;
        Some(emu as f64 / 12700.0)
    };
    let x_pt = margin_offset("positionH")?;
    let top = cfg.margin_top + margin_offset("positionV")?;
    let points = |node: Node, key| {
        node.attribute(key)?
            .parse::<i64>()
            .ok()
            .map(|emu| emu as f64 / 12700.0)
    };
    let extent = child_ns(anchor, WP_NS, "extent")?;
    let width = points(extent, "cx")?;
    let height = points(extent, "cy")?;
    let effects =
        child_ns(wrap, WP_NS, "effectExtent").or_else(|| child_ns(anchor, WP_NS, "effectExtent"));
    let text_distance = |side| {
        points(wrap, side)
            .or_else(|| points(anchor, side))
            .unwrap_or(0.0)
    };
    let effect = |side| effects.and_then(|node| points(node, side)).unwrap_or(0.0);
    let exclusion_top = top - text_distance("distT") - effect("t");
    let exclusion_end = top + height + text_distance("distB") + effect("b");
    let left = cfg.margin_left + x_pt;
    if width <= 6.0
        || height <= 4.0
        || height > avail_h
        || left + width <= cfg.margin_left
        || left >= cfg.width_pt - cfg.margin_right
        || exclusion_top > cfg.margin_top
        || exclusion_end <= page_top
    {
        return None;
    }

    let props = styles.resolve_paragraph(p, None, None);
    let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
    if props.page_break_before
        || mark.vanish
        || props.num_id.unwrap_or(0) > 0
        || !matches!(props.align.as_str(), "left" | "start")
        || !props.borders.is_empty()
        || props.ind_left_pt != 0.0
        || props.ind_first_pt != 0.0
        || props.ind_hanging_pt != 0.0
        || props.line_rule.as_deref().unwrap_or("auto") != "auto"
        || props.line_val.unwrap_or(240.0) < 240.0
    {
        return None;
    }
    let metrics = get_font_metrics(Some(&mark.font), mark.bold, mark.italic);
    let height_pt = exclusion_end - page_top + metrics.typst_box_ratio * mark.size_pt;
    if height_pt > avail_h {
        return None;
    }
    Some(TopMarginWrap {
        paragraph_id: p.id(),
        anchor_id: anchor.id(),
        x_pt,
        y_pt: top - page_top,
        height_pt,
        // Wrap-none anchors still refer to the line before text is excluded.
        baseline_pt: (cfg.margin_top - page_top + BODY_ANCHOR_BASELINE_PT).max(0.0),
    })
}

/// A side picture in the first centered header line has a column-relative
/// horizontal origin and a paragraph-relative vertical origin.
pub(super) fn header_side_picture(anchor: Node, width: f64, column: f64) -> Option<(f64, f64)> {
    let header = anchor.document().root_element();
    let para = anchor.ancestors().find(|n| is_w(*n, "p"))?;
    if !is_w(header, "hdr")
        || para.parent() != Some(header)
        || header.children().find(|n| n.is_element()) != Some(para)
        || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || !["wrapSquare", "wrapTight"].into_iter().any(|name| child_ns(anchor, WP_NS, name).is_some())
    {
        return None;
    }
    let offset = |axis, relative_from| {
        let pos = child_ns(anchor, WP_NS, axis)?;
        (pos.attribute("relativeFrom") == Some(relative_from)).then_some(())?;
        let emu = child_ns(pos, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?;
        Some(emu as f64 / 12700.0)
    };
    let x = offset("positionH", "column")?;
    let y = offset("positionV", "paragraph")?;
    // Scope this to margin pictures whose exclusion stays out of the central line.
    (y <= 0.0 && (-width..=column).contains(&x)
        && (x + width <= 0.25 * column || x >= 0.75 * column)).then_some((x, y))
}

pub(super) fn center_header_between_pictures(para: Node, column: f64, code: &str) -> Option<String> {
    let header = para.parent().filter(|node| is_w(*node, "hdr"))?;
    let first = header.children().find(Node::is_element).filter(|node| is_w(*node, "p"))?;
    let points = |node: Node, attr| {
        node.attribute(attr)?.parse::<i64>().ok().map(|emu| emu as f64 / 12700.0)
    };
    let mut lefts = vec!["0pt".to_string()];
    let mut rights = vec!["0pt".to_string()];
    for anchor in first.descendants().filter(|node| {
        is_ns(*node, WP_NS, "anchor")
            && crate::xml_util::in_selected_alternate_content(*node)
            && desc_ns(*node, A_NS, "blip").is_some()
    }) {
        let Some(extent) = child_ns(anchor, WP_NS, "extent") else { continue };
        let (Some(w), Some(h)) = (points(extent, "cx"), points(extent, "cy")) else { continue };
        let Some((x, y)) = header_side_picture(anchor, w, column) else { continue };
        let wrap = child_ns(anchor, WP_NS, "wrapTight").or_else(|| child_ns(anchor, WP_NS, "wrapSquare"))?;
        if !matches!(wrap.attribute("wrapText"), None | Some("bothSides")) {
            continue;
        }
        let distance = |side| points(wrap, side).or_else(|| points(anchor, side)).unwrap_or(0.0);
        let top = y - distance("distT");
        let bottom = y + h + distance("distB");
        let (insets, amount) = if x < column / 2.0 {
            (&mut lefts, x + w + distance("distR"))
        } else {
            (&mut rights, column - x + distance("distL"))
        };
        if (0.0..column * 0.35).contains(&amount) && amount > 0.0 && bottom > 0.0 {
            insets.push(format!("if ({top:.3}pt <= y and y < {bottom:.3}pt) {{ {amount:.3}pt }} else {{ 0pt }}"));
        }
    }
    if lefts.len() == 1 || rights.len() == 1 {
        return None;
    }
    Some(format!(
        "#context {{ let y = here().position().y - dc-header-origin; \
         pad(left: calc.max({}), right: calc.max({}))[{code}] }}",
        lefts.join(", "), rights.join(", "),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PageVertRef {
    /// Absolute offset from physical page top (`0pt`).
    PageOffset(f64),
    /// Offset from `page.margin.top.length`.
    MarginOffset(f64),
    /// Vertically centered inside page (`from_margin == false`) or margin box (`from_margin == true`).
    Center { from_margin: bool },
    /// Bottom-aligned inside page (`from_margin == false`) or margin box (`from_margin == true`).
    Bottom { from_margin: bool },
}

impl PageVertRef {
    fn ay_expr(self, vis_h: f64) -> String {
        match self {
            Self::PageOffset(y) => format!("{y:.3}pt"),
            Self::MarginOffset(y) => format!("(if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length + {y:.3}pt"),
            Self::Center { from_margin: false } => format!("(page.height - {vis_h:.3}pt) * 0.5"),
            Self::Center { from_margin: true } => format!(
                "(if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length + (page.height - (if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length - (if type(page.margin) == dictionary {{ page.margin.bottom }} else {{ page.margin }}).length - {vis_h:.3}pt) * 0.5"
            ),
            Self::Bottom { from_margin: false } => format!("page.height - {vis_h:.3}pt"),
            Self::Bottom { from_margin: true } => {
                format!("page.height - (if type(page.margin) == dictionary {{ page.margin.bottom }} else {{ page.margin }}).length - {vis_h:.3}pt")
            }
        }
    }
}

fn format_page_axis_exclusion_placement(
    pv: PageVertRef,
    side: &str,
    inset: f64,
    x: f64,
    vis_h: f64,
    start_off: f64,
    end_off: f64,
    art: &str,
) -> String {
    let ay = pv.ay_expr(vis_h);
    // Keep the zero-height artwork with the carrier when its first line moves
    // to the next page. The exclusion metadata remains in the outer flow.
    format!(
        "/*PARA_FLOAT*/#context {{ let _p = here().position(); if _p.y > 0.5pt {{ let _ay = {ay}; let _ys = (_ay + {start_off:.3}pt - _p.y) / 1pt; let _ye = (_ay + {end_off:.3}pt - _p.y) / 1pt; if _ye > _ys + 1.0 {{ let _f = v => str(calc.round(v, digits: 3)).replace(\"\\u{{2212}}\", \"-\"); metadata(\"dc-float-excl:{side}:\" + _f(_ys) + \":\" + _f(_ye) + \":{inset:.3}:0.000:\" + _f((_ay + {start_off:.3}pt) / 1pt)) }} }} }}\n\
         #block(width: 100%, height: 0pt, above: 0pt, below: 0pt, sticky: true, breakable: false)[#place(left, dx: {x:.3}pt)[#context {{ let _p = here().position(); let _ay = {ay}; place(top + left, dy: _ay - _p.y)[{art}] }}]]"
    )
}

#[derive(Clone, Copy)]
pub(super) struct ColumnSideWrap {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) text_start: f64,
    pub(super) text_end: f64,
    pub(super) col_width: f64,
    pub(super) max_need: f64,
    full_width: bool,
    spacer_barrier: bool,
    interior_left: Option<f64>,
    vis_w: f64,
    vis_h: f64,
    page_vert: Option<PageVertRef>,
}

fn paragraph_anchor_offsets(anchor: Node, allow_margin: bool) -> Option<(f64, f64)> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        return None;
    }
    let offset = |axis, origin| {
        let position = child_ns(anchor, WP_NS, axis)?;
        let relative = position.attribute("relativeFrom")?;
        if relative != origin && !(allow_margin && axis == "positionH" && relative == "margin") {
            return None;
        }
        let emu = child_ns(position, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?;
        Some(emu as f64 / 12700.0)
    };
    Some((offset("positionH", "column")?, offset("positionV", "paragraph")?))
}

/// Word normalizes a picture's contour to a 21600 by 21600 coordinate space.
pub(super) fn rectangular_picture_contour(wrap: Node) -> Option<[f64; 4]> {
    let polygon = child_ns(wrap, WP_NS, "wrapPolygon")?;
    let point = |node: Node| {
        Some((node.attribute("x")?.parse::<i32>().ok()?, node.attribute("y")?.parse::<i32>().ok()?))
    };
    let start = point(child_ns(polygon, WP_NS, "start")?)?;
    let mut edges = polygon.children().filter(|node| is_ns(*node, WP_NS, "lineTo"));
    let corners = [start, point(edges.next()?)?, point(edges.next()?)?, point(edges.next()?)?];
    if let Some(end) = edges.next()
        && (point(end)? != start || edges.next().is_some())
    {
        return None;
    }
    let [a, b, c, d] = corners;
    let horizontal_first = a.1 == b.1 && b.0 == c.0 && c.1 == d.1 && d.0 == a.0;
    let vertical_first = a.0 == b.0 && b.1 == c.1 && c.0 == d.0 && d.1 == a.1;
    if !(horizontal_first || vertical_first) || a.0 == c.0 || a.1 == c.1 {
        return None;
    }
    Some([a.0.min(c.0), a.1.min(c.1), a.0.max(c.0), a.1.max(c.1)]
        .map(|coordinate| f64::from(coordinate) / 21_600.0))
}

/// Bounding box of a general `wrapPolygon` normalized to `[0..1]` space.
fn polygon_contour_bbox(wrap: Node) -> Option<[f64; 4]> {
    let polygon = child_ns(wrap, WP_NS, "wrapPolygon")?;
    let point = |node: Node| {
        Some((node.attribute("x")?.parse::<i32>().ok()?, node.attribute("y")?.parse::<i32>().ok()?))
    };
    let start = point(child_ns(polygon, WP_NS, "start")?)?;
    let mut min_x = start.0;
    let mut min_y = start.1;
    let mut max_x = start.0;
    let mut max_y = start.1;
    let mut count = 1usize;
    for node in polygon.children().filter(|node| is_ns(*node, WP_NS, "lineTo")) {
        let (px, py) = point(node)?;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
        count += 1;
    }
    if count < 3 || max_x <= min_x || max_y <= min_y {
        return None;
    }
    let norm = |v: i32| (f64::from(v) / 21_600.0).clamp(-0.15, 1.15);
    Some([norm(min_x), norm(min_y), norm(max_x), norm(max_y)])
}

pub(super) fn page_relative_running_picture(anchor: Node) -> bool {
    !matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        && (child_ns(anchor, WP_NS, "wrapNone").is_some()
            || child_ns(anchor, WP_NS, "wrapTopAndBottom").is_some()
            || child_ns(anchor, WP_NS, "wrapSquare").is_some())
        && ["positionH", "positionV"].into_iter().all(|axis| {
            child_ns(anchor, WP_NS, axis).and_then(|position| position.attribute("relativeFrom")) == Some("page")
        })
}

/// ECMA-376 §20.4.2.3: a running header/footer picture with side wrapping
/// (`wrapSquare` / `wrapTight` / `wrapThrough`) anchored on the opposite edge
/// from the paragraph's text alignment (e.g. left logo in a right-aligned
/// header paragraph) floats at its declared anchor coordinates instead of
/// acting as an inline box that displaces text and inflates header height.
pub(super) fn hf_side_wrapped_picture(
    anchor: Node,
    paragraph: &PPr,
    vis_w: f64,
    content_width_pt: f64,
) -> bool {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || vis_w <= 0.0
        || vis_w >= content_width_pt * 0.55
    {
        return false;
    }
    if child_ns(anchor, WP_NS, "wrapSquare").is_none()
        && child_ns(anchor, WP_NS, "wrapTight").is_none()
        && child_ns(anchor, WP_NS, "wrapThrough").is_none()
    {
        return false;
    }
    let Some(pos_h) = child_ns(anchor, WP_NS, "positionH") else {
        return false;
    };
    let rel_h = pos_h.attribute("relativeFrom").unwrap_or("");
    if !matches!(rel_h, "column" | "margin") {
        return false;
    }
    let x_start = if let Some(off) = child_ns(pos_h, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<f64>().ok())
    {
        off / 12_700.0
    } else if let Some(al) = child_ns(pos_h, WP_NS, "align").and_then(|n| n.text()) {
        match al.trim() {
            "left" | "inside" => 0.0,
            "right" | "outside" => content_width_pt - vis_w,
            _ => return false,
        }
    } else {
        return false;
    };
    let Some(pos_v) = child_ns(anchor, WP_NS, "positionV") else {
        return false;
    };
    if !matches!(
        pos_v.attribute("relativeFrom").unwrap_or(""),
        "paragraph" | "line" | "margin" | "page" | "topMargin" | "bottomMargin"
    ) {
        return false;
    }
    let x_end = x_start + vis_w;
    (paragraph.align == "right" && x_end <= content_width_pt * 0.55)
        || (matches!(paragraph.align.as_str(), "left" | "both") && x_start >= content_width_pt * 0.45)
}

/// ECMA-376 §20.4.2.3 stacking key `(behind_rank, relativeHeight)` encoded as a
/// lightweight marker for sorting multiple floats anchored in one paragraph.
pub(super) fn anchor_z_prefix(anchor: Node) -> String {
    let behind_rank: u8 = if matches!(anchor.attribute("behindDoc"), Some("1" | "true")) {
        0
    } else {
        1
    };
    let rel_h: i64 = anchor
        .attribute("relativeHeight")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0);
    format!("/*Z:{behind_rank}:{rel_h}*/")
}

/// Extracts an optional `/*Z:<rank>:<relH>*/` stacking marker from a float snippet.
pub(super) fn split_z_prefix(snippet: &str) -> (Option<(u8, i64)>, &str) {
    if let Some(rest) = snippet.strip_prefix("/*Z:")
        && let Some(end) = rest.find("*/")
        && let Some((rank_s, rel_s)) = rest[..end].split_once(':')
        && let (Ok(rank), Ok(rel_h)) = (rank_s.parse::<u8>(), rel_s.parse::<i64>())
    {
        return (Some((rank, rel_h)), &rest[end + 2..]);
    }
    (None, snippet)
}

/// Returns `true` when `para` contains no non-whitespace inline flow content
/// outside embedded textboxes (so all `<wp:anchor>` elements in `para` share the
/// paragraph's initial top origin rather than following wrapped text lines).
pub(super) fn is_anchor_only_paragraph(para: Node) -> bool {
    !para.descendants().any(|node| paragraph_flow_content(para, node))
}

pub(super) fn anchor_precedes_paragraph_content(para: Node, anchor: Node) -> bool {
    !para.descendants().take_while(|node| *node != anchor).any(|node| {
        paragraph_flow_content(para, node)
            || (in_selected_alternate_content(node)
                && node.parent().is_some_and(|run| is_w(run, "r"))
                && (is_w(node, "tab") || is_w(node, "footnoteReference")
                    || is_w(node, "endnoteReference")))
    })
}

fn paragraph_flow_content(para: Node, node: Node) -> bool {
    if !in_selected_alternate_content(node)
        || node.ancestors()
            .take_while(|ancestor| *ancestor != para)
            .any(|ancestor| is_w(ancestor, "txbxContent"))
    {
        return false;
    }
    (is_w(node, "t") && node.text().is_some_and(|text| !text.trim().is_empty()))
        || is_w(node, "instrText")
        || is_w(node, "fldSimple")
        || is_w(node, "br")
        || is_w(node, "cr")
        || is_w(node, "sym")
        || is_ns(node, WP_NS, "inline")
        || is_ns(node, crate::xml_util::M_NS, "oMath")
}

/// Same as `is_anchor_only_paragraph`, except a trailing explicit page break
/// (`<w:br w:type="page"/>`) appearing after `anchor` inside the same paragraph
/// is allowed (the anchors still live on the sheet before the page break).
pub(super) fn is_anchor_paragraph_before_break(para: Node, anchor: Node) -> bool {
    let mut passed_anchor = false;
    for n in para.descendants() {
        if n == anchor {
            passed_anchor = true;
            continue;
        }
        if !in_selected_alternate_content(n)
            || n.ancestors()
                .take_while(|a| *a != para)
                .any(|a| is_w(a, "txbxContent"))
        {
            continue;
        }
        if is_w(n, "br") && passed_anchor && attr_w(n, "type") == Some("page") {
            continue;
        }
        if (is_w(n, "t") && n.text().is_some_and(|t| !t.trim().is_empty()))
            || is_w(n, "instrText")
            || is_w(n, "fldSimple")
            || is_w(n, "br")
            || is_w(n, "cr")
            || is_w(n, "sym")
            || is_ns(n, WP_NS, "inline")
            || is_ns(n, crate::xml_util::M_NS, "oMath")
        {
            return false;
        }
    }
    passed_anchor
}

/// Column/paragraph offset in points for a floating `<wp:anchor>` inside an
/// anchor-only paragraph of a header/footer table cell (`layoutInCell`).
pub(super) fn hf_table_cell_anchor_offset(anchor: Node) -> Option<(f64, f64)> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        return None;
    }
    let para = anchor.ancestors().find(|n| is_w(*n, "p"))?;
    if !is_anchor_only_paragraph(para) {
        return None;
    }
    let pos_h = child_ns(anchor, WP_NS, "positionH")?;
    let pos_v = child_ns(anchor, WP_NS, "positionV")?;
    if !matches!(pos_h.attribute("relativeFrom"), Some("column" | "margin"))
        || !matches!(pos_v.attribute("relativeFrom"), Some("paragraph" | "line"))
    {
        return None;
    }
    let dx = child_ns(pos_h, WP_NS, "posOffset")?
        .text()?
        .trim()
        .parse::<i64>()
        .ok()? as f64
        / 12700.0;
    let dy = child_ns(pos_v, WP_NS, "posOffset")?
        .text()?
        .trim()
        .parse::<i64>()
        .ok()? as f64
        / 12700.0;
    Some((dx, dy))
}

/// For a `<w:hdr>` paragraph containing a page-top `<wp:wrapTopAndBottom>`
/// banner anchor (e.g. full-bleed cover header art), returns the page-relative
/// Y bottom edge (`y + cy + distB`) that pushes the carrier paragraph below it.
pub(super) fn hf_top_banner_bottom_y(
    para: Node,
    page_height: f64,
    paragraph_top: Option<f64>,
) -> Option<f64> {
    if !is_w(para.document().root_element(), "hdr") || !is_anchor_only_paragraph(para) {
        return None;
    }
    let mut max_end: Option<f64> = None;
    for anc in para.descendants().filter(|n| {
        is_ns(*n, WP_NS, "anchor")
            && in_selected_alternate_content(*n)
            && !matches!(n.attribute("simplePos"), Some("1" | "true"))
            && child_ns(*n, WP_NS, "wrapTopAndBottom").is_some()
    }) {
        let Some(pos_v) = child_ns(anc, WP_NS, "positionV") else { continue };
        let origin = match (pos_v.attribute("relativeFrom"), paragraph_top) {
            (Some("page"), None) => 0.0,
            (Some("paragraph"), Some(top)) => top,
            _ => continue,
        };
        let Some(cy) = child_ns(anc, WP_NS, "extent")
            .and_then(|e| e.attribute("cy"))
            .and_then(|s| s.parse::<i64>().ok())
            .map(|v| v as f64 / 12700.0)
            .filter(|&h| h > 4.0)
        else {
            continue;
        };
        let y = if let Some(off) = child_ns(pos_v, WP_NS, "posOffset")
            .and_then(|n| n.text())
            .and_then(|s| s.trim().parse::<i64>().ok())
        {
            off as f64 / 12700.0
        } else if matches!(
            child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim),
            Some("top")
        ) {
            0.0
        } else {
            continue;
        };
        let y = origin + y;
        // The paint order does not cancel explicit top-and-bottom wrapping.
        // A header can begin off the sheet and still cover the text area.
        if y + cy <= 0.0 || y + cy > page_height * 0.55 {
            continue;
        }
        let wrap = child_ns(anc, WP_NS, "wrapTopAndBottom");
        let dist_b = wrap
            .and_then(|w| w.attribute("distB"))
            .or_else(|| anc.attribute("distB"))
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0) as f64
            / 12700.0;
        let effect_b = paragraph_top.map_or(0.0, |_| {
            wrap.and_then(|w| child_ns(w, WP_NS, "effectExtent"))
                .or_else(|| child_ns(anc, WP_NS, "effectExtent"))
                .and_then(|extent| extent.attribute("b"))
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0) as f64 / 12700.0
        });
        let end = y + cy + effect_b + dist_b;
        if end > 0.0 {
            max_end = Some(max_end.map_or(end, |prev| prev.max(end)));
        }
    }
    max_end
}

/// Estimates the natural height of an auto-fit (`<a:spAutoFit/>`) text box
/// whose cached `<wp:extent cy="..."/>` is a minimal stub (`< 12pt`).
fn estimate_autofit_txbx_height(anchor: Node, box_w: f64) -> Option<f64> {
    let txbx = desc_ns(anchor, crate::xml_util::W_NS, "txbxContent")?;
    let has_autofit = desc_ns(anchor, A_NS, "spAutoFit").is_some();
    let emu_attr = |node: Option<Node>, name: &str, default_pt: f64| -> f64 {
        node.and_then(|n| n.attribute(name))
            .and_then(|s| s.parse::<i64>().ok())
            .map(|v| (v as f64 / 12700.0).max(0.0))
            .unwrap_or(default_pt)
    };
    let body_pr = desc_ns(anchor, WPS_NS, "bodyPr");
    let l_ins = emu_attr(body_pr, "lIns", 7.2);
    let r_ins = emu_attr(body_pr, "rIns", 7.2);
    let t_ins = emu_attr(body_pr, "tIns", 3.6);
    let b_ins = emu_attr(body_pr, "bIns", 3.6);
    let inner_w = (box_w - l_ins - r_ins).max(24.0);

    let mut total_h = 0.0;
    let mut non_empty = false;
    let mut para_count = 0usize;
    for para in txbx.children().filter(|n| is_w(*n, "p")) {
        para_count += 1;
        let mut chars = 0usize;
        let mut max_sz_pt = 0.0_f64;
        for node in para.descendants() {
            if is_w(node, "t")
                && !node.ancestors().take_while(|a| *a != para).any(|a| is_w(a, "instrText"))
                && let Some(text) = node.text()
            {
                let n = text.chars().count();
                chars += n;
                if !text.trim().is_empty() {
                    non_empty = true;
                }
            } else if is_w(node, "sz")
                && let Some(val) = attr_w(node, "val").and_then(|s| s.parse::<f64>().ok())
            {
                max_sz_pt = max_sz_pt.max(val / 2.0);
            }
        }
        let sz = if max_sz_pt > 0.0 { max_sz_pt } else { 9.5 };
        let lines = if chars == 0 {
            1.0
        } else {
            ((chars as f64 * sz * 0.52) / inner_w).ceil().max(1.0)
        };
        let sp = child_w(para, "pPr").and_then(|pr| child_w(pr, "spacing"));
        let before = sp
            .and_then(|s| attr_w(s, "before"))
            .and_then(|v| v.parse::<f64>().ok())
            .map(|v| (v / 20.0).max(0.0))
            .unwrap_or(0.0);
        let after = sp
            .and_then(|s| attr_w(s, "after"))
            .and_then(|v| v.parse::<f64>().ok())
            .map(|v| (v / 20.0).max(0.0))
            .unwrap_or(0.0);
        total_h += before + lines * (sz * 1.2) + after;
    }
    if para_count == 0 || (!has_autofit && !non_empty) {
        return None;
    }
    Some((t_ins + b_ins + total_h).max(12.0))
}

/// Physical extents, before applying text clearance. Clearance belongs
/// to the line exclusion, never to the distance between drawings.
#[derive(Clone, Copy, Debug)]
struct AnchoredRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    overlap: bool,
}

impl AnchoredRect {
    fn conflicts(self, other: Self) -> bool {
        !(self.overlap && other.overlap)
            && self.x < other.x + other.w && other.x < self.x + self.w
            && self.y < other.y + other.h && other.y < self.y + self.h
    }

    /// Find a free position in reading order. The only candidates needed
    /// are the requested origin and edges of earlier drawings. Stepping
    /// down to a bottom edge strictly advances, including for tied anchors.
    fn pack(self, placed: &[Self], width: f64) -> Self {
        let mut rect = self;
        if !placed.iter().any(|other| rect.conflicts(*other)) {
            return rect;
        }
        let mut occupied: Vec<_> = placed.iter()
            .filter(|r| !(self.overlap && r.overlap))
            .collect();
        occupied.sort_unstable_by(|a, b| a.x.total_cmp(&b.x));
        for _ in 0..=occupied.len() {
            let mut left = 0.0_f64;
            let mut nearest = None::<f64>;
            let mut next_y = f64::INFINITY;
            let mut consider_gap = |start: f64, end: f64| {
                if end - rect.w >= start {
                    let x = self.x.clamp(start, end - rect.w);
                    if nearest.is_none_or(|old| (x - self.x).abs() <= (old - self.x).abs()) {
                        nearest = Some(x);
                    }
                }
            };
            // Merge the horizontal intervals on this row. A gap can only
            // become wider at the bottom of one of the occupied intervals.
            for other in &occupied {
                if rect.y >= other.y + other.h || rect.y + rect.h <= other.y {
                    continue;
                }
                next_y = next_y.min(other.y + other.h);
                consider_gap(left, other.x.min(width));
                left = left.max(other.x + other.w);
            }
            consider_gap(left, width);
            if let Some(x) = nearest {
                return Self { x, ..rect };
            }
            if !next_y.is_finite() || next_y <= rect.y {
                break;
            }
            rect.y = next_y;
        }
        rect
    }
}

fn square_rect(anchor: Node, wrap: ColumnSideWrap) -> Option<AnchoredRect> {
    if wrap.full_width || wrap.page_vert.is_some() {
        return None;
    }
    child_ns(anchor, WP_NS, "wrapSquare")?;
    Some(AnchoredRect {
        x: wrap.x, y: wrap.y, w: wrap.vis_w, h: wrap.vis_h,
        overlap: !matches!(anchor.attribute("allowOverlap"), Some("0" | "false" | "off")),
    })
}

pub(super) fn column_side_wrap(
    anchor: Node,
    width: f64,
    height: f64,
    margin_left: f64,
    page_width: f64,
    modern_wrap: bool,
) -> Option<ColumnSideWrap> {
    let mut wrap = column_side_wrap_inner(anchor, width, height, margin_left, page_width, modern_wrap, true)?;
    let Some(rect) = square_rect(anchor, wrap) else { return Some(wrap) };
    let Some(para) = anchor.ancestors().find(|node| is_w(*node, "p")) else { return Some(wrap) };
    let prior_anchors = para.descendants().take_while(|n| *n != anchor)
        .filter(|n| is_ns(*n, WP_NS, "anchor") && in_selected_alternate_content(*n))
        .filter(|n| n.ancestors().find(|p| is_w(*p, "p")) == Some(para));
    if rect.overlap && !prior_anchors.clone().any(|n| {
        matches!(n.attribute("allowOverlap"), Some("0" | "false" | "off"))
    }) {
        return Some(wrap);
    }
    let mut placed = Vec::new();
    for prior in prior_anchors {
        let Some(previous) = column_side_wrap_inner(
            prior, width, height, margin_left, page_width, modern_wrap, false,
        ).and_then(|s| square_rect(prior, s)) else { continue };
        placed.push(previous.pack(&placed, width));
    }
    let resolved = rect.pack(&placed, width);
    if resolved.x != rect.x || resolved.y != rect.y {
        let square = child_ns(anchor, WP_NS, "wrapSquare")?;
        let left = resolved.x - rectangular_wrap_clearance(anchor, square, "distL", "l");
        let right = resolved.x + resolved.w + rectangular_wrap_clearance(anchor, square, "distR", "r");
        let dy = resolved.y - rect.y;
        wrap.x = resolved.x;
        wrap.y = resolved.y;
        wrap.start += dy;
        wrap.end += dy;
        wrap.max_need = (wrap.max_need + dy).min(height);
        let mode = square.attribute("wrapText").unwrap_or("bothSides");
        let can_left = left >= 24.0 && mode != "right";
        let can_right = width - right >= 24.0 && mode != "left";
        if can_left && can_right && mode == "bothSides" {
            wrap.interior_left = Some(left);
            wrap.text_start = right;
            wrap.text_end = width;
        } else if can_left && (!can_right || left >= width - right) {
            wrap.text_start = 0.0;
            wrap.text_end = left;
        } else if can_right {
            wrap.text_start = right;
            wrap.text_end = width;
        } else {
            wrap.full_width = true;
        }
    }
    Some(wrap)
}

/// A paragraph-relative picture can be measured before the running
/// header or footer has been placed on the page.
pub(super) fn running_picture_wrap(anchor: Node, props: &PPr, width: f64) -> Option<ColumnSideWrap> {
    if props.bidi || !matches!(props.align.as_str(), "start" | "left" | "both")
        || matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
        || desc_ns(anchor, A_NS, "blip").is_none()
    {
        return None;
    }
    paragraph_anchor_offsets(anchor, true)?;
    if child_ns(anchor, WP_NS, "wrapSquare").is_none() {
        let contour = child_ns(anchor, WP_NS, "wrapThrough")
            .or_else(|| child_ns(anchor, WP_NS, "wrapTight"))?;
        rectangular_picture_contour(contour)?;
    }
    let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    if !para.parent().is_some_and(|node| is_w(node, "hdr") || is_w(node, "ftr"))
        || !anchor_precedes_paragraph_content(para, anchor)
        || !para.descendants().any(|node| is_w(node, "t") && paragraph_flow_content(para, node))
        || para.descendants().filter(|n| is_w(*n, "drawing")).nth(1).is_some()
    {
        return None;
    }
    // Both axes are local, so no page offsets or page-height clipping apply.
    let wrap = column_side_wrap_inner(anchor, width, f64::INFINITY, 0.0, width, true, false)?;
    (!wrap.full_width && wrap.text_start > 0.0).then_some(wrap)
}

// These anchors use fixed page coordinates. A forward-only exclusion cannot
// wrap text before their carrier paragraph.
pub(super) fn compact_margin_square_wrap(
    anchor: Node, (width, height): (f64, f64), column_width: f64, margin_top: f64,
) -> bool {
    width <= column_width / 4.0
        && height <= margin_top
        && child_ns(anchor, WP_NS, "wrapSquare").is_some()
        && ["positionH", "positionV"].into_iter().all(|axis| {
            child_ns(anchor, WP_NS, axis).and_then(|pos| pos.attribute("relativeFrom"))
                == Some("margin")
        })
}

fn column_side_wrap_inner(
    anchor: Node,
    width: f64,
    height: f64,
    margin_left: f64,
    page_width: f64,
    modern_wrap: bool,
    check_pair: bool,
) -> Option<ColumnSideWrap> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        return None;
    }
    let square = child_ns(anchor, WP_NS, "wrapSquare");
    let wrap_tb = child_ns(anchor, WP_NS, "wrapTopAndBottom");
    let through = child_ns(anchor, WP_NS, "wrapThrough");
    let wrap = square
        .or_else(|| child_ns(anchor, WP_NS, "wrapTight"))
        .or(through)
        .or(wrap_tb)?;
    let group = crate::smartart::drawing::graphic(anchor).filter(|&node| {
        crate::smartart::drawing::is_group(node)
    });
    let is_pic = group.is_none()
        && desc_ns(anchor, PIC_NS, "pic").is_some();
    let is_poly_through = through.is_some_and(|w| polygon_contour_bbox(w).is_some());
    if wrap_tb.is_none()
        && !modern_wrap
        && !is_poly_through
        && matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
    {
        return None;
    }

    let ext = child_ns(anchor, WP_NS, "extent")?;
    let emu = |node: Node, name| node.attribute(name)?.parse::<i64>().ok().map(|n| n as f64 / 12700.0);
    let (w, h) = (emu(ext, "cx")?, emu(ext, "cy")?);

    // Rotation and crop on a child affect its paint within the group. The
    // anchor's wrapping polygon belongs to the outer graphic coordinate space.
    let transform = if let Some(group) = group {
        group.tag_name().namespace()
            .and_then(|ns| child_ns(group, ns, "grpSpPr"))
            .and_then(|props| child_ns(props, A_NS, "xfrm"))
    } else {
        desc_ns(anchor, A_NS, "xfrm")
    };
    let rot_60k = transform
        .and_then(|xfrm| xfrm.attribute("rot"))
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let rot_deg = (rot_60k as f64 / 60000.0).rem_euclid(360.0);
    let is_quarter_rot = if rot_deg <= 1.5 || rot_deg >= 358.5 || (rot_deg - 180.0).abs() < 1.5 {
        false
    } else if (rot_deg - 90.0).abs() < 1.5 || (rot_deg - 270.0).abs() < 1.5 {
        true
    } else {
        return None;
    };
    let (vis_w, mut vis_h) = if is_quarter_rot { (h, w) } else { (w, h) };
    let mut autofit_stub = false;
    if wrap_tb.is_none()
        && vis_h < 12.0
        && !is_quarter_rot
        && let Some(est_h) = estimate_autofit_txbx_height(anchor, vis_w)
    {
        vis_h = est_h;
        autofit_stub = true;
    }

    // Resolve horizontal position relative to the column left edge.
    let pos_h = child_ns(anchor, WP_NS, "positionH")?;
    let (origin_x, ref_w) = match pos_h.attribute("relativeFrom")? {
        "column" | "margin" => (0.0, width),
        "page" => (-margin_left, page_width),
        "leftMargin" => (-margin_left, margin_left),
        _ => return None,
    };
    let x = if let Some(off_pt) = child_ns(pos_h, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|n| n as f64 / 12700.0)
    {
        origin_x + off_pt + if is_quarter_rot { (w - h) / 2.0 } else { 0.0 }
    } else {
        match child_ns(pos_h, WP_NS, "align")?.text()?.trim() {
            "left" => origin_x,
            "center" => origin_x + (ref_w - vis_w) / 2.0,
            "right" => origin_x + ref_w - vis_w,
            _ => return None,
        }
    };

    let pos_v = child_ns(anchor, WP_NS, "positionV")?;
    let rel_v = pos_v.attribute("relativeFrom")?;
    let raw_v_off = child_ns(pos_v, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|n| n as f64 / 12700.0);
    let is_v_top = matches!(
        child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim),
        Some("top")
    );

    // Full-width wrapTopAndBottom mid-paragraph `positionV relativeFrom="line"`
    // pictures so they do not split a numbered/multi-line heading inline at the anchor run.
    if let Some(tb) = wrap_tb {
        let effects = child_ns(tb, WP_NS, "effectExtent")
            .or_else(|| child_ns(anchor, WP_NS, "effectExtent"));
        let gap_tb = |distance, effect| {
            emu(tb, distance).or_else(|| emu(anchor, distance)).unwrap_or(0.0).max(0.0)
                + effects.and_then(|n| emu(n, effect)).unwrap_or(0.0).max(0.0)
        };
        if is_pic && !is_quarter_rot && rel_v == "line"
            && (24.0..=width + 36.0).contains(&vis_w) && vis_h >= 12.0
        {
            let off_pt = raw_v_off.or_else(|| is_v_top.then_some(0.0))?;
            let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
            let mut prior_chars = 0usize;
            let mut seen_anchor = false;
            let mut after_non_empty = false;
            for node in para.descendants() {
                if node == anchor {
                    seen_anchor = true;
                    continue;
                }
                if node.ancestors().take_while(|a| *a != para).any(|a| {
                    is_w(a, "txbxContent") || is_ns(a, WP_NS, "anchor") || is_w(a, "instrText")
                }) {
                    continue;
                }
                if is_w(node, "t")
                    && let Some(t) = node.text()
                {
                    if !seen_anchor {
                        prior_chars += t.chars().count();
                    } else if !t.trim().is_empty() {
                        after_non_empty = true;
                    }
                }
            }
            if prior_chars == 0 {
                return None;
            }
            let is_heading = child_w(para, "pPr")
                .and_then(|pr| child_w(pr, "pStyle"))
                .and_then(|s| attr_w(s, "val"))
                .is_some_and(|v| v.to_ascii_lowercase().starts_with("heading"));
            let explicit_sz = para
                .descendants()
                .filter(|n| is_w(*n, "sz") && !n.ancestors().any(|a| is_w(a, "txbxContent")))
                .filter_map(|n| attr_w(n, "val").and_then(|v| v.parse::<f64>().ok()))
                .fold(0.0_f64, |acc, half| acc.max(half / 2.0));
            let font_pt = if explicit_sz > 0.0 {
                explicit_sz
            } else if is_heading {
                13.0
            } else {
                11.5
            };
            let sp = child_w(para, "pPr").and_then(|pr| child_w(pr, "spacing"));
            let line_h = sp
                .and_then(|s| {
                    let lv = attr_w(s, "line")?.parse::<f64>().ok()?;
                    if lv <= 0.0 {
                        return None;
                    }
                    match attr_w(s, "lineRule") {
                        Some("exact") | Some("atLeast") => Some(lv / 20.0),
                        _ => Some(font_pt * 1.15 * (lv / 240.0)),
                    }
                })
                .unwrap_or_else(|| if is_heading { font_pt * 1.80 } else { font_pt * 1.25 });
            let raw_lines = (prior_chars as f64 * font_pt * 0.45) / width.max(72.0);
            let line_idx = if after_non_empty {
                if raw_lines <= 1.15 {
                    1.0
                } else {
                    raw_lines.ceil().max(1.0)
                }
            } else {
                raw_lines.floor()
            };
            let y = line_idx * line_h + off_pt;
            if y < -24.0 || y + vis_h > height + 18.0 {
                return None;
            }
            let start = y - gap_tb("distT", "t");
            let end = y + vis_h + gap_tb("distB", "b") + 2.5;
            if end <= 2.0 || end <= start + 1.0 {
                return None;
            }
            let max_need = if vis_h > 24.0 && y <= height * 0.70 {
                (end - 8.0).clamp(0.0, (height - 2.0).max(0.0))
            } else {
                0.0
            };
            return Some(ColumnSideWrap {
                x,
                y,
                start,
                end,
                text_start: 0.0,
                text_end: width,
                col_width: width,
                max_need,
                full_width: true,
                spacer_barrier: false,
                interior_left: None,
                vis_w,
                vis_h,
                page_vert: None,
            });
        }
        return None;
    }

    let rectangular_bounds = square.is_some() || is_quarter_rot || autofit_stub;
    let rectangle = if rectangular_bounds { None } else { rectangular_picture_contour(wrap) };
    let has_crop = group.is_none() && desc_ns(anchor, A_NS, "srcRect").is_some_and(|source| {
        ["l", "t", "r", "b"].into_iter().any(|side| !matches!(source.attribute(side), None | Some("0")))
    });
    // The source rectangle clips the pixels. An authored rectangular wrap
    // polygon still defines the exclusion in the drawing's coordinate space.
    let cropped_tight_band = is_pic && has_crop && rectangle.is_some()
        && child_ns(anchor, WP_NS, "wrapTight").is_some()
        && anchor.ancestors().find(|node| is_w(*node, "p")).is_some_and(is_anchor_only_paragraph);
    let [left, top, right, bottom] = if rectangular_bounds {
        [0.0, 0.0, 1.0, 1.0]
    } else {
        if has_crop && !cropped_tight_band {
            return None;
        }
        if let Some(rect) = rectangle {
            rect
        } else if matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
            && child_ns(anchor, WP_NS, "wrapTight").is_some()
            && is_pic
            && anchor
                .ancestors()
                .find(|n| is_w(*n, "p"))
                .map_or(true, |p| !is_anchor_only_paragraph(p))
        {
            // Defer non-rectangular behindDoc wrapTight pictures inside text-bearing
            // paragraphs to the exact per-line polygon wrap contour (`left_polygon_line_insets`).
            return None;
        } else {
            polygon_contour_bbox(wrap).unwrap_or([0.0, 0.0, 1.0, 1.0])
        }
    };

    // Resolve vertical position relative to the anchor paragraph top, or on a
    // page/margin vertical axis resolved dynamically via `#context`.
    let mut page_vert: Option<PageVertRef> = None;
    let mut est_y_in_margin = 0.0;
    let y = match rel_v {
        "paragraph" => {
            if let Some(off_pt) = raw_v_off {
                off_pt + if is_quarter_rot { (h - w) / 2.0 } else { 0.0 }
            } else if is_v_top {
                0.0
            } else {
                return None;
            }
        }
        "line" => {
            // Safe when the anchor precedes paragraph text (first line == paragraph top).
            let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
            let has_prior_text = para
                .descendants()
                .take_while(|node| *node != anchor)
                .any(|node| is_w(node, "t") && node.text().is_some_and(|t| !t.trim().is_empty()));
            if has_prior_text {
                return None;
            }
            if let Some(off_pt) = raw_v_off {
                off_pt + if is_quarter_rot { (h - w) / 2.0 } else { 0.0 }
            } else if is_v_top {
                0.0
            } else {
                return None;
            }
        }
        "margin" | "page" => {
            if body_page_anchored_behind_box(anchor) && !is_pic {
                return None;
            }
            let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
            if is_anchor_only_paragraph(para) {
                let anchor_count = para
                    .descendants()
                    .filter(|n| is_ns(*n, WP_NS, "anchor") && in_selected_alternate_content(*n))
                    .count();
                if anchor_count > 6 {
                    return None;
                }
            }
            let from_margin = rel_v == "margin";
            let geom = frame_section_geometry(para, margin_left);
            // Compact margin furniture can accompany several consecutive
            // paragraphs on one page. A local exclusion can only reflow
            // forward from its anchor, which can push the next anchor to
            // another page. Preserve the existing placement for these
            // square wraps until the full page can be reflowed together.
            if compact_margin_square_wrap(anchor, (vis_w, vis_h), width, geom.margin_top) {
                return None;
            }
            let (pv, est_y) = if let Some(off_pt) = raw_v_off {
                let y_val = off_pt + if is_quarter_rot { (h - w) / 2.0 } else { 0.0 };
                if from_margin {
                    (PageVertRef::MarginOffset(y_val), y_val)
                } else {
                    (PageVertRef::PageOffset(y_val), y_val - geom.margin_top)
                }
            } else {
                match child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim) {
                    Some("top") => {
                        if from_margin {
                            (PageVertRef::MarginOffset(0.0), 0.0)
                        } else {
                            (PageVertRef::PageOffset(0.0), -geom.margin_top)
                        }
                    }
                    Some("center") => {
                        let est = if from_margin {
                            (height - vis_h) * 0.5
                        } else {
                            (geom.page_h - vis_h) * 0.5 - geom.margin_top
                        };
                        (PageVertRef::Center { from_margin }, est)
                    }
                    Some("bottom") => {
                        let est = if from_margin {
                            height - vis_h
                        } else {
                            geom.page_h - vis_h - geom.margin_top
                        };
                        (PageVertRef::Bottom { from_margin }, est)
                    }
                    _ => return None,
                }
            };
            page_vert = Some(pv);
            est_y_in_margin = est_y;
            0.0
        }
        _ => return None,
    };

    let effects = square.and_then(|wrap| {
        child_ns(wrap, WP_NS, "effectExtent")
            .or_else(|| child_ns(anchor, WP_NS, "effectExtent"))
    });
    let gap = |distance, effect| {
        emu(wrap, distance).or_else(|| emu(anchor, distance)).unwrap_or(0.0).max(0.0)
            + effects.and_then(|n| emu(n, effect)).unwrap_or(0.0).max(0.0)
    };
    if vis_h < 12.0 || vis_w < 24.0 {
        return None;
    }
    let mut start = y + top * vis_h - gap("distT", "t");
    let mut end = y + bottom * vis_h + gap("distB", "b");
    if page_vert.is_some() {
        if est_y_in_margin + end <= 2.0 || est_y_in_margin > height + 36.0 {
            return None;
        }
    } else if y < -36.0 || y + vis_h > height || end <= 2.0 || end > height + 18.0 {
        return None;
    }
    if end <= start + 1.0 {
        return None;
    }
    let left_width = x + left * vis_w - gap("distL", "l");
    let right_start = x + right * vis_w + gap("distR", "r");
    let right_width = width - right_start;
    let wrap_text = wrap.attribute("wrapText").unwrap_or("bothSides");
    // Wide textboxes in left-to-right body text often leave only a label-sized
    // strip beside the shape. Starting at the left edge preserves that strip
    // for the first text alongside the box.
    let wide_textbox = square.is_some()
        && wrap_text == "bothSides"
        && rel_v == "paragraph"
        && vis_w >= width * 0.70
        && crate::smartart::drawing::graphic(anchor).is_some_and(|shape| {
            is_ns(shape, WPS_NS, "wsp") && child_ns(shape, WPS_NS, "txbx").is_some()
        })
        && anchor.ancestors().find(|node| is_w(*node, "p")).is_some_and(|para| {
            body_story_paragraph(para) && anchor_precedes_paragraph_content(para, anchor)
        });
    let fixed_picture_fits = is_pic && page_vert.is_some()
        && est_y_in_margin + start >= 0.0 && est_y_in_margin + end <= height;
    // The side wrapper can represent a strip starting at 18pt. If neither
    // side of a rectangular picture offers one, reserve the full band.
    let min_strip = if (fixed_picture_fits && square.is_some()) || cropped_tight_band || wide_textbox {
        18.0
    } else {
        0.0
    };
    // The wrap boundary includes padding and effects (square) or the
    // prescribed contour (tight/through). Apply wrapText to that boundary.
    // If no allowed side has room, the exclusion spans the column.
    // Through wrapping can use interior gaps in a nonrectangular contour.
    let no_text_strip = (through.is_none() || rectangle.is_some())
        && left_width < width
        && right_start > 0.0
        && match wrap_text {
            "left" => left_width <= 0.0,
            "right" => right_width <= 0.0,
            "bothSides" | "largest" => left_width <= min_strip && right_width <= min_strip,
            _ => false,
        };
    // A square wrap attached to the start of a text paragraph already has
    // a carrier. If its band fits, reserve that band even for a tall image.
    // Turning it into an inline box would create a numbered line of its own.
    let caption_band = rel_v == "paragraph" && square.is_some() && end <= height
        && anchor.ancestors().find(|n| is_w(*n, "p")).is_some_and(|para| {
            !is_anchor_only_paragraph(para) && anchor_precedes_paragraph_content(para, anchor)
        });
    let can_infer_band = caption_band || !(is_pic || page_vert.is_some()) || end - start < height * 0.75
        || (fixed_picture_fits && square.is_some()) || cropped_tight_band;
    if no_text_strip && can_infer_band {
        let keep_page_carrier = fixed_picture_fits && vis_h >= height * 0.25
            && anchor.ancestors().find(|node| is_w(*node, "p")).is_some_and(|para| {
                !is_anchor_only_paragraph(para) && anchor_precedes_paragraph_content(para, anchor)
            });
        return Some(ColumnSideWrap {
            x,
            y,
            start,
            end,
            text_start: 0.0,
            text_end: width,
            col_width: width,
            max_need: if keep_page_carrier {
                height - (est_y_in_margin + start)
            } else if page_vert.is_none() && vis_h > 24.0 && y <= 120.0 {
                (end - 8.0).clamp(0.0, (height - 2.0).max(0.0))
            } else {
                0.0
            },
            full_width: true,
            spacer_barrier: false,
            interior_left: None,
            vis_w,
            vis_h,
            page_vert,
        });
    }
    if vis_w >= width || cropped_tight_band {
        return None;
    }
    let close_to_edge = (width * 0.12).min(54.0);
    // A rectangular wrap can be represented with one inset when one side
    // is excluded by its wrap mode or has no usable strip of text.
    let mut spacer_clear_first_line = false;
    let mut centered_spacer_both_sides = || -> bool {
        let Some(para) = anchor.ancestors().find(|n| is_w(*n, "p")) else {
            return false;
        };
        let anchor_only = is_anchor_only_paragraph(para);
        if !anchor_only && start < 4.0 {
            return false;
        }
        let mut empty_followers = 0usize;
        for sib in para.next_siblings().skip(1).filter(Node::is_element) {
            let has_wrapping_anchor = sib.descendants().any(|n| {
                is_ns(n, WP_NS, "anchor")
                    && in_selected_alternate_content(n)
                    && child_ns(n, WP_NS, "wrapNone").is_none()
            });
            if is_w(sib, "p") && is_anchor_only_paragraph(sib) && !has_wrapping_anchor {
                empty_followers += 1;
                if empty_followers >= 2 {
                    if !anchor_only {
                        spacer_clear_first_line = true;
                    }
                    return true;
                }
            } else {
                break;
            }
        }
        false
    };
    let (text_start, text_end) = match wrap_text {
        "right" if (72.0..width).contains(&right_width) => (right_start, width),
        "left" if (72.0..width).contains(&left_width) => (0.0, left_width),
        "largest" if (72.0..width).contains(&left_width) && left_width >= right_width => (0.0, left_width),
        "largest" if (72.0..width).contains(&right_width) && right_width > left_width => (right_start, width),
        "bothSides" if wide_textbox && (18.0..width).contains(&left_width) => (0.0, left_width),
        "bothSides" if wide_textbox && (18.0..width).contains(&right_width) => (right_start, width),
        "bothSides" if (72.0..width).contains(&left_width) && right_width <= close_to_edge => (0.0, left_width),
        "bothSides" if (72.0..width).contains(&right_width) && left_width <= close_to_edge => (right_start, width),
        "bothSides"
            if (18.0..width).contains(&left_width)
                && (18.0..width).contains(&right_width)
                && centered_spacer_both_sides() =>
        {
            (0.0, left_width)
        }
        _ => return None,
    };
    if spacer_clear_first_line
        && let Some(para) = anchor.ancestors().find(|n| is_w(*n, "p"))
    {
        // Keep the anchor paragraph's own caption line above the exclusion band
        // so it spans full width instead of wrapping beside the centered graphic.
        let max_sz = para
            .descendants()
            .filter(|n| is_w(*n, "sz") && !n.ancestors().any(|a| is_w(a, "txbxContent")))
            .filter_map(|n| attr_w(n, "val").and_then(|v| v.parse::<f64>().ok()))
            .fold(11.0_f64, |acc, half_pt| acc.max(half_pt / 2.0));
        start = start.max(max_sz * 1.30).min((end - 1.0).max(start));
    }

    // When two opposite-side wrapping anchors in the same paragraph overlap vertically
    // and together leave less than 36pt of horizontal text strip, Word pushes following
    // content (including tables) completely below both floats (`TopBottom`).
    let mut full_width = false;
    let mut spacer_barrier = false;
    if check_pair
        && page_vert.is_none()
        && let Some(para) = anchor.ancestors().find(|n| is_w(*n, "p"))
    {
        let my_is_left = text_start > 0.0;
        let my_inset = if my_is_left { text_start } else { width - text_end };
        for other in para.descendants().filter(|n| {
            is_ns(*n, WP_NS, "anchor")
                && *n != anchor
                && in_selected_alternate_content(*n)
                && child_ns(*n, WP_NS, "wrapNone").is_none()
                && !n.ancestors().take_while(|a| *a != para).any(|a| is_w(a, "txbxContent"))
        }) {
            if let Some(o) = column_side_wrap_inner(
                other, width, height, margin_left, page_width, modern_wrap, false,
            ) && !o.full_width && o.page_vert.is_none()
            {
                let other_is_left = o.text_start > 0.0;
                let other_inset = if other_is_left { o.text_start } else { width - o.text_end };
                if other_is_left != my_is_left
                    && o.start < end
                    && o.end > start
                    && my_inset + other_inset > width - 36.0
                {
                    full_width = true;
                    start = start.min(o.start);
                    end = end.max(o.end);
                    if y > 2.0 && !is_anchor_only_paragraph(para) {
                        spacer_barrier = true;
                    }
                    break;
                }
            }
        }
    }

    let max_need = if page_vert.is_none() && vis_h > 24.0 && y <= 120.0 {
        (y + vis_h - 8.0).max(0.0)
    } else {
        0.0
    };
    Some(ColumnSideWrap {
        x,
        y,
        start,
        end,
        text_start,
        text_end,
        col_width: width,
        max_need,
        full_width,
        spacer_barrier,
        interior_left: None,
        vis_w,
        vis_h,
        page_vert,
    })
}

impl ColumnSideWrap {
    /// The column inset and the paragraph indent share the same origin.
    pub(super) fn running_line_width(self, available: f64, right_indent: f64, y: f64, pitch: f64) -> f64 {
        if y < self.end && y + pitch > self.start {
            available.min(self.col_width - right_indent - self.text_start)
        } else {
            available
        }
    }

    pub(super) fn placement(self, art: &str) -> String {
        let interior;
        let (side, inset) = if let Some(left) = self.interior_left {
            interior = format!("I,{left:.3}");
            (interior.as_str(), self.text_start)
        } else if self.full_width {
            ("TB", 0.0)
        } else if self.text_start > 0.0 {
            ("L", self.text_start)
        } else {
            ("R", self.col_width - self.text_end)
        };
        if let Some(pv) = self.page_vert {
            let placement = format_page_axis_exclusion_placement(
                pv,
                side,
                inset,
                self.x,
                self.vis_h,
                self.start - self.y,
                self.end - self.y,
                art,
            );
            if self.max_need > 150.0 {
                return format!("/*NEED:{:.1}*/{placement}", self.max_need);
            }
            return placement;
        }
        if self.spacer_barrier {
            let bot_pad = (self.end - self.y - self.vis_h).max(0.0);
            format!(
                "/*PARA_FLOAT*/#metadata(\"dc-float-excl:{side}:{:.3}:{:.3}:{inset:.3}:{:.3}\")\n\
                 #place(left, dx: {:.3}pt, dy: {:.3}pt)[#metadata(\"dc-tbl-excl:S:{:.3}:0.000:{bot_pad:.3}:1\"){art}]",
                self.start, self.end, self.max_need, self.x, self.y, self.y,
            )
        } else {
            format!(
                "/*PARA_FLOAT*/#metadata(\"dc-float-excl:{side}:{:.3}:{:.3}:{inset:.3}:{:.3}\")\n\
                 #place(left, dx: {:.3}pt, dy: {:.3}pt)[{art}]",
                self.start, self.end, self.max_need, self.x, self.y,
            )
        }
    }
}

/// Native full-width top-and-bottom float exclusion (`wp:wrapTopAndBottom`)
/// anchored to a body paragraph. Supports mid-paragraph line splitting,
/// overhanging horizontal offsets, `behindDoc="1"`, paired side-by-side
/// anchors in the same paragraph, and page/margin vertical axes via `#context`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ColumnTopBottomWrap {
    pub x: f64,
    pub y: f64,
    pub start: f64,
    pub end: f64,
    pub need: f64,
    vis_h: f64,
    page_vert: Option<PageVertRef>,
}

/// A drawing-only exact line has one paragraph origin, including when its
/// inline picture is large enough to move the line to another page. The
/// floating picture must travel with that line without adding a second line.
pub(super) enum PictureBand {
    Standalone { x: f64, y: f64, end: f64 },
    WithInline { x: f64, y: f64 },
}

pub(super) fn exact_picture_band(
    anchor: Node,
    props: &PPr,
    (width, height): (f64, f64),
    (column, available): (f64, f64),
    margin: f64,
    page: f64,
) -> Option<PictureBand> {
    if props.line_rule.as_deref() != Some("exact") || props.num_id.is_some()
        || props.ind_first_pt != 0.0 || props.ind_hanging_pt != 0.0
        || child_ns(anchor, WP_NS, "wrapTopAndBottom").is_none()
        || matches!(anchor.attribute("behindDoc"), Some("1" | "true" | "on"))
    {
        return None;
    }
    let (x, y) = paragraph_anchor_offsets(anchor, true)?;
    let para = anchor.ancestors().find(|n| is_w(*n, "p"))?;
    if !body_story_paragraph(para) || x < -margin || x + width > page - margin
        || height > available || y + height > available
    {
        return None;
    }
    let mut inline = None;
    for run in para.children().filter(|n| n.is_element() && !is_w(*n, "pPr")) {
        if !is_w(run, "r") {
            return None;
        }
        for item in run.children().filter(Node::is_element) {
            if is_w(item, "rPr") || is_w(item, "lastRenderedPageBreak")
                || Some(item) == anchor.parent()
            {
                continue;
            }
            if !is_w(item, "drawing") || inline.is_some() {
                return None;
            }
            inline = Some(child_ns(item, WP_NS, "inline")?);
        }
    }
    if let Some(frame) = inline {
        let cy = child_ns(frame, WP_NS, "extent")?.attribute("cy")?.parse::<u64>().ok()?;
        let inline_height = cy as f64 / 12700.0;
        if inline_height > available || inline_height + height <= available
            || y.max(0.0) + height > inline_height || y + height <= 0.0
            || matches!(anchor.attribute("allowOverlap"), Some("0" | "false" | "off"))
        {
            return None;
        }
        return Some(PictureBand::WithInline { x, y });
    }
    // A bidi paragraph mirrors its indents, but not the physical column axis.
    let left = if props.bidi { props.ind_right_pt } else { props.ind_left_pt };
    let band = column_top_bottom_wrap(
        anchor, (width, height), (column, available), margin, page, 0.0, 0.0,
    )?;
    // If the wrap starts inside the first exact line, the paragraph mark
    // needs its own slot below the drawing. It cannot consume the next line.
    let line = props.line_val? / 20.0;
    let end = if band.start < line {
        (band.end + line).min(available)
    } else {
        band.end
    };
    (band.y >= 0.0 && band.end <= available).then_some(PictureBand::Standalone {
        x: band.x - left.max(0.0), y: band.y, end,
    })
}

pub(super) fn column_top_bottom_wrap(
    anchor: Node,
    (vis_w, vis_h): (f64, f64),
    (col_w, avail_h): (f64, f64),
    margin_left: f64,
    page_width: f64,
    space_before_pt: f64,
    first_line_h_pt: f64,
) -> Option<ColumnTopBottomWrap> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        return None;
    }
    let (wrap, is_side_wrap) = if let Some(tb) = child_ns(anchor, WP_NS, "wrapTopAndBottom") {
        (tb, false)
    } else if let Some(sw) = child_ns(anchor, WP_NS, "wrapSquare")
        .or_else(|| child_ns(anchor, WP_NS, "wrapTight"))
        .or_else(|| child_ns(anchor, WP_NS, "wrapThrough"))
    {
        (sw, true)
    } else {
        return None;
    };
    let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    if !body_story_paragraph(para) {
        return None;
    }
    let pos_h = child_ns(anchor, WP_NS, "positionH")?;
    let pos_v = child_ns(anchor, WP_NS, "positionV")?;
    let rel_v = pos_v.attribute("relativeFrom")?;
    if !matches!(rel_v, "paragraph" | "margin" | "page") {
        return None;
    }
    let rel_h = pos_h.attribute("relativeFrom")?;
    let emu_text = |node: Node, tag: &str| -> Option<f64> {
        child_ns(node, WP_NS, tag)?
            .text()?
            .trim()
            .parse::<i64>()
            .ok()
            .map(|v| v as f64 / 12700.0)
    };
    let x = match rel_h {
        "column" | "margin" => {
            if let Some(off) = emu_text(pos_h, "posOffset") {
                off
            } else {
                match child_ns(pos_h, WP_NS, "align")?.text()?.trim() {
                    "left" => 0.0,
                    "center" => (col_w - vis_w) * 0.5,
                    "right" => col_w - vis_w,
                    _ => return None,
                }
            }
        }
        "page" => {
            let page_x = if let Some(off) = emu_text(pos_h, "posOffset") {
                off
            } else {
                match child_ns(pos_h, WP_NS, "align")?.text()?.trim() {
                    "left" => 0.0,
                    "center" => (page_width - vis_w) * 0.5,
                    "right" => page_width - vis_w,
                    _ => return None,
                }
            };
            page_x - margin_left
        }
        _ => return None,
    };
    if is_side_wrap
        && !(vis_w > col_w + 1.0
            && x < 0.0
            && x + vis_w > col_w
            && !is_anchor_only_paragraph(para))
    {
        return None;
    }
    if x < -margin_left - 24.0 || x + vis_w > page_width - margin_left + 24.0 {
        return None;
    }
    let attr_emu = |node: Node, name: &str| -> Option<f64> {
        node.attribute(name)?.parse::<i64>().ok().map(|v| v as f64 / 12700.0)
    };
    let effects = child_ns(wrap, WP_NS, "effectExtent").or_else(|| child_ns(anchor, WP_NS, "effectExtent"));
    let clearance = |dist, side| {
        (attr_emu(wrap, dist).or_else(|| attr_emu(anchor, dist)).unwrap_or(0.0)
            + effects.and_then(|n| attr_emu(n, side)).unwrap_or(0.0))
            .max(0.0)
    };
    if matches!(rel_v, "margin" | "page") {
        if vis_h < 8.0 || vis_h > avail_h + 18.0 {
            return None;
        }
        let from_margin = rel_v == "margin";
        let geom = frame_section_geometry(para, margin_left);
        let (pv, est_y_in_margin) = if let Some(off) = emu_text(pos_v, "posOffset") {
            if from_margin {
                (PageVertRef::MarginOffset(off), off)
            } else {
                (PageVertRef::PageOffset(off), off - geom.margin_top)
            }
        } else {
            match child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim) {
                Some("top") => {
                    if from_margin {
                        (PageVertRef::MarginOffset(0.0), 0.0)
                    } else {
                        (PageVertRef::PageOffset(0.0), -geom.margin_top)
                    }
                }
                Some("center") => {
                    let est = if from_margin {
                        (avail_h - vis_h) * 0.5
                    } else {
                        (geom.page_h - vis_h) * 0.5 - geom.margin_top
                    };
                    (PageVertRef::Center { from_margin }, est)
                }
                Some("bottom") => {
                    let est = if from_margin {
                        avail_h - vis_h
                    } else {
                        geom.page_h - vis_h - geom.margin_top
                    };
                    (PageVertRef::Bottom { from_margin }, est)
                }
                _ => return None,
            }
        };
        // A page-top picture starting a paragraph after a recorded page break
        // needs to move with the paragraph. A forward-only exclusion at the
        // old cursor would paint over earlier text on the preceding page.
        if !is_side_wrap
            && matches!(pv, PageVertRef::MarginOffset(y) if y.abs() <= 0.01)
            && anchor.parent().is_some_and(|drawing| {
                drawing.prev_sibling_element().is_some_and(|node| {
                    is_w(node, "lastRenderedPageBreak")
                })
            })
        {
            return None;
        }
        let start = -clearance("distT", "t");
        let end = vis_h + clearance("distB", "b") + 2.5;
        if est_y_in_margin + end <= 2.0 || est_y_in_margin > avail_h + 18.0 {
            return None;
        }
        // A wide, fixed-page picture at the start of its carrier needs the
        // flow cursor at or above the exclusion. Otherwise the forward-only
        // exclusion cannot clear text laid out earlier on that page.
        let leading_picture = !is_side_wrap
            && vis_w >= col_w * 0.9
            && vis_h >= avail_h * 0.25
            && est_y_in_margin + start >= 0.0
            && est_y_in_margin + end <= avail_h
            && !matches!(anchor.attribute("behindDoc"), Some("1" | "true" | "on"))
            && desc_ns(anchor, PIC_NS, "pic").is_some()
            && !is_anchor_only_paragraph(para)
            && anchor_precedes_paragraph_content(para, anchor);
        let need = if leading_picture {
            avail_h - (est_y_in_margin + start)
        } else {
            0.0
        };
        return Some(ColumnTopBottomWrap {
            x,
            y: 0.0,
            start,
            end,
            need,
            vis_h,
            page_vert: Some(pv),
        });
    }
    let raw_y = if let Some(off) = emu_text(pos_v, "posOffset") {
        off
    } else if matches!(
        child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim),
        Some("top")
    ) {
        0.0
    } else {
        return None;
    };
    if vis_h < 8.0 || raw_y < -24.0 || raw_y + vis_h > avail_h + 18.0 {
        return None;
    }
    // ECMA-376 §20.4.2.11: `positionV relativeFrom="paragraph"` is measured from
    // the paragraph top BEFORE `w:spacing/@w:before`. Because Typst emits the
    // inter-paragraph `#v(space_before)` prior to the paragraph block, shift the
    // placed drawing upward by `space_before_pt` when `raw_y >= space_before_pt`
    // so its page Y matches Word without driving `y` negative above the anchor.
    let space_before_pt = if space_before_pt == 0.0
        && !is_side_wrap
        && para.descendants().any(|other| {
            other != anchor
                && is_ns(other, WP_NS, "anchor")
                && in_selected_alternate_content(other)
                && other.ancestors().find(|n| is_w(*n, "p")) == Some(para)
                && child_ns(other, WP_NS, "wrapTopAndBottom").is_some()
                && child_ns(other, WP_NS, "positionV")
                    .is_some_and(|v| v.attribute("relativeFrom") == Some("paragraph"))
        })
    {
        // The picture path omits resolved spacing. Resolve explicit spacing
        // here so paired drawings use a shared paragraph origin.
        child_w(para, "pPr")
            .and_then(|pr| child_w(pr, "spacing"))
            .filter(|sp| {
                attr_w(*sp, "beforeLines").is_none()
                    && !matches!(attr_w(*sp, "beforeAutospacing"), Some("1" | "true" | "on"))
            })
            .and_then(|sp| attr_w(sp, "before"))
            .and_then(|v| v.parse::<u32>().ok())
            .map_or(0.0, |twips| twips as f64 / 20.0)
    } else {
        space_before_pt
    };
    let before = if space_before_pt > 0.0 && raw_y >= space_before_pt - 0.5 {
        space_before_pt
    } else {
        0.0
    };
    let y = raw_y - before;
    let start = y - clearance("distT", "t");
    // When the anchor paragraph's own first line collides with the exclusion
    // band (`start < first_line_h_pt`), Word moves the entire paragraph —
    // including its `space_before` — below the TopBottom graphic. Otherwise
    // keep the small 2.5pt ascent overhang clearance for following lines.
    let pushes_anchor_line = before > 0.0 && first_line_h_pt > 0.0 && start < first_line_h_pt;
    let bot_extra = if pushes_anchor_line { before.max(2.5) } else { 2.5 };
    let end = y + vis_h + clearance("distB", "b") + bot_extra;
    if end <= 2.0 || end <= start + 1.0 {
        return None;
    }
    let need = if vis_h > 24.0 && raw_y <= avail_h * 0.70 {
        (end - 8.0).clamp(0.0, (avail_h - 2.0).max(0.0))
    } else {
        0.0
    };
    Some(ColumnTopBottomWrap {
        x,
        y,
        start,
        end,
        need,
        vis_h,
        page_vert: None,
    })
}

impl ColumnTopBottomWrap {
    pub(super) fn placement(self, art: &str) -> String {
        if let Some(pv) = self.page_vert {
            let placement = format_page_axis_exclusion_placement(
                pv,
                "TB",
                0.0,
                self.x,
                self.vis_h,
                self.start - self.y,
                self.end - self.y,
                art,
            );
            if self.need > 150.0 {
                return format!("/*NEED:{:.1}*/{placement}", self.need);
            }
            return placement;
        }
        format!(
            "/*PARA_FLOAT*/#metadata(\"dc-float-excl:TB:{:.3}:{:.3}:0.000:{:.3}\")\n\
             #place(left, dx: {:.3}pt, dy: {:.3}pt)[{art}]",
            self.start, self.end, self.need, self.x, self.y,
        )
    }
}

/// Returns `true` for a body-level anchor-only paragraph carrying a page-relative
/// `behindDoc="1"` overlay (e.g. two-column bottom-of-cover textboxes before a
/// section break that declare `wrapThrough`/`wrapSquare` with `positionH/V="page"`).
pub(super) fn body_page_anchored_behind_box(anchor: Node) -> bool {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || !matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
    {
        return false;
    }
    let Some(para) = anchor.ancestors().find(|n| is_w(*n, "p")) else {
        return false;
    };
    if !para.parent().is_some_and(|b| is_w(b, "body")) || !is_anchor_only_paragraph(para) {
        return false;
    }
    ["positionH", "positionV"].into_iter().all(|axis| {
        child_ns(anchor, WP_NS, axis)
            .and_then(|p| p.attribute("relativeFrom"))
            .is_some_and(|rel| matches!(rel, "page" | "margin"))
    })
}

/// Orders multiple `dc-float-excl:` entries attached to one paragraph so that all
/// exclusion metadata tags precede all `#place(...)` payloads, with the largest
/// `need` checked first so a page break migrates the entire paired float group.
pub(super) fn combine_exclusion_floats(entries: &[&str]) -> String {
    if entries.len() <= 1 {
        return entries.join("\n");
    }
    let mut metas: Vec<(f64, &str)> = Vec::new();
    let mut places: Vec<&str> = Vec::new();
    for entry in entries {
        for line in entry.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains("dc-float-excl:") {
                let need = trimmed
                    .split("dc-float-excl:")
                    .nth(1)
                    .and_then(|s| s.split('"').next())
                    .and_then(|s| s.rsplit(':').next())
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                metas.push((need, line));
            } else {
                places.push(line);
            }
        }
    }
    metas.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out = Vec::with_capacity(metas.len() + places.len());
    out.extend(metas.into_iter().map(|(_, s)| s));
    out.extend(places);
    out.join("\n")
}

pub(super) fn keep_side_float_on_page(id: usize, height: f64, content: &str) -> String {
    format!(
        "#metadata(none) <dc_sf_{id}>\n\
         #context {{\n\
           let anchor = query(<dc_sf_{id}>).first().location().position()\n\
           let margin = page.margin\n\
           let bottom = if type(margin) == dictionary {{\n\
             margin.at(\"bottom\", default: margin.at(\"y\", default: margin.at(\"rest\", default: auto)))\n\
           }} else {{ margin }}\n\
           if bottom != auto and anchor.y + {height:.1}pt > page.height - bottom + 8pt {{\n\
             pagebreak(weak: true)\n\
           }}\n\
         }}\n{content}"
    )
}

/// A narrow horizontal rule can begin above the baseline of the anchor line.
/// With no text strip on either side the line must follow the rule.
pub(super) fn leading_wrapped_rule(
    anchor: Node, art: &str, extent: (f64, f64), column: f64,
    top_delta: f64, text: &RPr,
) -> Option<String> {
    let (w, h) = extent;
    let (x, y) = paragraph_anchor_offsets(anchor, false)?;
    let wrap = child_ns(anchor, WP_NS, "wrapSquare")?;
    if wrap.attribute("wrapText") != Some("bothSides")
        || x > 0.0 || x + w < column || !(0.0 < h && h <= 2.0)
        || !(0.0..=text.size_pt).contains(&y)
    {
        return None;
    }
    let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    if !para.parent().is_some_and(|body| is_w(body, "body"))
        || para.descendants().take_while(|node| *node != anchor)
            .any(|node| is_w(node, "t") && node.text().is_some_and(|t| !t.trim().is_empty()))
    {
        return None;
    }

    let metrics = get_font_metrics(Some(&text.font), text.bold, text.italic);
    let baseline_gap = ((metrics.word_single_ratio - metrics.win_descent_ratio) - metrics.ascent_ratio)
        .max(0.0) * text.size_pt;
    let dist = wrap.attribute("distB").or_else(|| anchor.attribute("distB"))
        .and_then(|n| n.parse::<i64>().ok()).unwrap_or(0).max(0) as f64 / 12700.0;
    let dy = y - top_delta;
    let reserve = (dy + h + dist - baseline_gap).max(0.0);
    Some(format!(
        "/*PARA_FLOAT*/#place(left, dx: {x:.3}pt, dy: {dy:.3}pt)[{art}]\n#v({reserve:.3}pt, weak: false)"
    ))
}

pub(super) fn section_cover_textbox(
    anchor: Node,
    extent: (f64, f64),
    column: f64,
    page_height: f64,
) -> bool {
    let (width, height) = extent;
    if width < column || !(page_height * 0.75..=page_height).contains(&height)
        || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
        || child_ns(anchor, WP_NS, "wrapSquare").is_none()
        || !["positionH", "positionV"].iter().all(|axis| {
            child_ns(anchor, WP_NS, axis).is_some_and(|pos| {
                matches!(pos.attribute("relativeFrom"), Some("page" | "margin"))
                    && child_ns(pos, WP_NS, "align").is_some()
            })
        })
    {
        return false;
    }

    let Some(para) = anchor.ancestors().find(|node| is_w(*node, "p")) else {
        return false;
    };
    let section = child_w(para, "pPr").and_then(|props| child_w(props, "sectPr"));
    // A cover with no other body paragraphs has no text to wrap. Its
    // paragraph mark can carry the anchor at the declared page position.
    para.parent().is_some_and(|body| is_w(body, "body"))
        && section.is_some_and(|section| {
            child_w(section, "type").is_none_or(|kind| {
                matches!(crate::xml_util::attr_w(kind, "val"), None | Some("nextPage" | "continuous"))
            })
        })
        && para.prev_siblings().skip(1).filter(Node::is_element).all(|node| {
            is_w(node, "bookmarkStart") || is_w(node, "bookmarkEnd")
        })
        && !para.descendants().any(|node| {
            crate::xml_util::in_selected_alternate_content(node)
                && !node.ancestors().any(|parent| parent == anchor)
                && !anchor.ancestors().any(|parent| parent == node)
                && (["drawing", "pict", "object", "br", "instrText", "fldSimple"]
                    .into_iter().any(|name| is_w(node, name))
                    || is_w(node, "t") && node.text().is_some_and(|text| !text.trim().is_empty()))
        })
}

pub(super) fn cover_leaves_no_body_room(
    para: Node,
    width: f64,
    height: f64,
    page_height: f64,
) -> bool {
    let before = child_w(para, "pPr")
        .and_then(|props| child_w(props, "spacing"))
        .and_then(|spacing| crate::xml_util::attr_w(spacing, "before"))
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(0)
        .max(0) as f64 / 20.0;

    para.descendants().any(|anchor| {
        if !is_ns(anchor, WP_NS, "anchor")
            || !crate::xml_util::in_selected_alternate_content(anchor)
            || desc_ns(anchor, crate::xml_util::W_NS, "txbxContent").is_none()
        {
            return false;
        }
        let points = |attr| {
            child_ns(anchor, WP_NS, "extent")?.attribute(attr)?.parse::<i64>().ok()
                .map(|emu| emu as f64 / 12700.0)
        };
        let (Some(w), Some(h)) = (points("cx"), points("cy")) else {
            return false;
        };
        before + h >= height && section_cover_textbox(anchor, (w, h), width, page_height)
    })
}

pub(super) fn column_wrapped_chart(
    anchor: Node,
    image: &str,
    extent: (f64, f64),
    available: (f64, f64),
    text: &RPr,
) -> Option<String> {
    column_wrapped_art(anchor, image, extent, available, text, false)
}

pub(super) fn top_bottom_picture_with_text(
    anchor: Node,
    art: &str,
    (width, height): (f64, f64),
    (column, page_height): (f64, f64),
    ascent_delta: f64,
) -> Option<String> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
    {
        return None;
    }
    let wrap = child_ns(anchor, WP_NS, "wrapTopAndBottom")?;
    let horizontal = child_ns(anchor, WP_NS, "positionH")?;
    let vertical = child_ns(anchor, WP_NS, "positionV")?;
    if !matches!(horizontal.attribute("relativeFrom"), Some("column" | "margin"))
        || vertical.attribute("relativeFrom") != Some("paragraph")
    {
        return None;
    }
    let offset = |node| {
        let emu = child_ns(node, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?;
        Some(emu as f64 / 12700.0)
    };
    let remaining = column - width;
    let x = if let Some(x) = offset(horizontal) {
        x
    } else {
        match child_ns(horizontal, WP_NS, "align")?.text()?.trim() {
            "left" => 0.0,
            "center" => remaining / 2.0,
            "right" => remaining,
            _ => return None,
        }
    };
    let y = offset(vertical)?;
    let points = |node: Node, name: &str| {
        node.attribute(name)?.parse::<i64>().ok().map(|emu| emu as f64 / 12700.0)
    };
    let effect = child_ns(wrap, WP_NS, "effectExtent").or_else(|| child_ns(anchor, WP_NS, "effectExtent"));
    let clearance = |dist, side| {
        (points(wrap, dist).or_else(|| points(anchor, dist)).unwrap_or(0.0)
            + effect.and_then(|node| points(node, side)).unwrap_or(0.0)).max(0.0)
    };
    let top = clearance("distT", "t");
    let bottom = clearance("distB", "b");
    if !(0.0..=remaining + 0.01).contains(&x) || y <= top || y + height + bottom > page_height {
        return None;
    }
    let paragraph = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    if !body_story_paragraph(paragraph) {
        return None;
    }
    let drawing = anchor.parent()?;
    let mut has_text = false;
    for child in paragraph.children().filter(Node::is_element) {
        if is_w(child, "pPr") || is_w(child, "bookmarkStart") || is_w(child, "bookmarkEnd") {
            continue;
        }
        if !is_w(child, "r") {
            return None;
        }
        for item in child.children().filter(Node::is_element) {
            if is_w(item, "t") {
                has_text |= item.text().is_some_and(|text| !text.trim().is_empty());
            } else if item != drawing && !is_w(item, "rPr") && !is_w(item, "lastRenderedPageBreak") {
                return None;
            }
        }
    }
    if !has_text {
        return None;
    }
    // The top-and-bottom exclusion uses the full column. The text can start
    // above the picture only when its measured box clears the upper edge.
    // When y >= 14pt (text sits above the picture), compensate for body top
    // ascent, absorb the anchor's trailing leading/space-after into the
    // picture height, and emit bottom clearance as weak spacing. When y < 14pt
    // (the picture starts at the top and pushes the anchor text below it),
    // keep the anchor's own space-after in ParaMeta so it collapses normally
    // with the next paragraph's space-before.
    if y >= 14.0 {
        let dy = (y - ascent_delta).max(0.0);
        let vis_end = dy + height;
        let end = vis_end + bottom;
        let tail_v = if bottom > 0.01 {
            format!("; v({bottom:.4}pt, weak: true)")
        } else {
            String::new()
        };
        Some(format!(
            "/*AFTER_PARA*//*WRAPPED_ANCHOR*/#context {{ \
             let text-height = measure(width: {column:.3}pt, dc-anchor-par).height; \
             let before = text-height + {top:.4}pt <= {y:.4}pt; \
             let height = if before {{ calc.max({vis_end:.4}pt, text-height + dc-anchor-after) }} else {{ {end:.4}pt + text-height + dc-anchor-after }}; \
             block(width: 100%, height: height, above: 0pt, below: 0pt, breakable: false)[\
             #place(top + left, dx: {x:.4}pt, dy: {dy:.4}pt)[{art}]\
             #if not before {{ v({end:.4}pt, weak: false) }}#dc-anchor-par]{tail_v} }}"
        ))
    } else {
        let end = y + height + bottom;
        Some(format!(
            "/*AFTER_PARA*//*WRAPPED_ANCHOR*/#context {{ \
             let text-height = measure(width: {column:.3}pt, dc-anchor-par).height; \
             let before = text-height + {top:.4}pt <= {y:.4}pt; \
             let height = {end:.4}pt + if before {{ 0pt }} else {{ text-height }}; \
             block(width: 100%, height: height, above: 0pt, below: 0pt, breakable: false)[\
             #place(top + left, dx: {x:.4}pt, dy: {y:.4}pt)[{art}]\
             #if not before {{ v({end:.4}pt, weak: false) }}#dc-anchor-par] }}"
        ))
    }
}

pub(super) fn overhanging_column_wrapped_group(
    anchor: Node,
    art: &str,
    extent: (f64, f64),
    available: (f64, f64),
    text: &RPr,
) -> Option<String> {
    column_wrapped_art(anchor, art, extent, available, text, true)
}

fn column_wrapped_art(
    anchor: Node,
    art: &str,
    extent: (f64, f64),
    available: (f64, f64),
    text: &RPr,
    overhanging_group: bool,
) -> Option<String> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        return None;
    }

    let position = |axis, relative_from| {
        let node = child_ns(anchor, WP_NS, axis)?;
        (node.attribute("relativeFrom") == Some(relative_from)).then_some(node)
    };
    let offset = |node| {
        let offset = child_ns(node, WP_NS, "posOffset")?;
        Some(offset.text()?.trim().parse::<i64>().ok()? as f64 / 12700.0)
    };
    let (width, height) = extent;
    let (column_width, column_height) = available;
    let free_width = column_width - width;
    let wrap = ["wrapTopAndBottom", "wrapSquare", "wrapTight", "wrapThrough"]
        .into_iter()
        .find_map(|name| child_ns(anchor, WP_NS, name))?;
    let horizontal = child_ns(anchor, WP_NS, "positionH")?;
    let page_relative = match horizontal.attribute("relativeFrom")? {
        "column" => false,
        "page" if overhanging_group && is_ns(wrap, WP_NS, "wrapTopAndBottom") => true,
        _ => return None,
    };
    let x = if let Some(x) = offset(horizontal) {
        x
    } else {
        let reference_width = if page_relative {
            let paragraph = anchor.ancestors().find(|node| is_w(*node, "p"))?;
            frame_section_geometry(paragraph, 0.0).page_w
        } else {
            column_width
        };
        match child_ns(horizontal, WP_NS, "align")?.text()?.trim() {
            "left" => 0.0,
            "center" => (reference_width - width) / 2.0,
            "right" => reference_width - width,
            _ => return None,
        }
    };
    let y = offset(position("positionV", "paragraph")?)?;
    let overhangs = if page_relative { width > column_width } else { x < 0.0 || x > free_width };
    if overhangs != overhanging_group || y < 0.0 || y + height > column_height {
        return None;
    }

    let effects =
        child_ns(wrap, WP_NS, "effectExtent").or_else(|| child_ns(anchor, WP_NS, "effectExtent"));
    let points = |node: Node, name| {
        node.attribute(name)?
            .parse::<i64>()
            .ok()
            .map(|value| value as f64 / 12700.0)
    };
    let clearance = |dist, side| {
        points(wrap, dist)
            .or_else(|| points(anchor, dist))
            .unwrap_or(0.0)
            + effects.and_then(|node| points(node, side)).unwrap_or(0.0)
    };
    // The wrap consumes the column, so reserve a block below the anchor line.
    // Its horizontal origin is the column edge even in an indented list.
    if wrap.tag_name().name() != "wrapTopAndBottom"
        && (x > clearance("distL", "l") || free_width - x > clearance("distR", "r"))
    {
        return None;
    }

    let metrics = get_font_metrics(Some(&text.font), text.bold, text.italic);
    let word_ascent = (metrics.word_single_ratio - metrics.win_descent_ratio) * text.size_pt;
    let descent = metrics.descent_ratio * text.size_pt;
    let top = y - word_ascent - descent;
    if top < clearance("distT", "t").max(0.0) {
        return None;
    }
    // The next line takes a full baseline advance after the wrap boundary.
    let bottom = clearance("distB", "b").max(0.0) + descent;
    if overhanging_group {
        let reserved = top + height + bottom;
        let placed = if page_relative {
            format!(
                "#context {{ place(top + left, dx: {x:.3}pt - here().position().x, dy: {top:.3}pt)[{art}] }}"
            )
        } else {
            format!("#place(top + left, dx: {x:.3}pt, dy: {top:.3}pt)[{art}]")
        };
        return Some(format!(
            "/*AFTER_PARA*/#block(width: 100%, height: {reserved:.3}pt, above: 0pt, below: 0pt)[{placed}]"
        ));
    }
    Some(format!(
        "/*AFTER_PARA*/#block(width: 100%, breakable: false, above: 0pt, below: 0pt, \
         inset: (left: {x:.3}pt, top: {top:.3}pt, bottom: {bottom:.3}pt))[{art}]"
    ))
}

/// Geometry of a text-anchored wrapped `<w:framePr>` paragraph in the main body
/// (ECMA-376 §17.3.1.11, e.g. `TOCHeading` framed beside empty spacer lines).
#[derive(Clone, Copy, Debug)]
pub(super) struct TextAnchoredFrame {
    pub dx: f64,
    pub y: f64,
    pub width_pt: Option<f64>,
    pub wrap: Option<FrameWrap>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FrameWrap {
    side: char,
    inset: f64,
    below: f64,
    height: f64,
    exact: bool,
}

impl FrameWrap {
    pub fn render(self, dy: f64, width: f64, body: &str) -> String {
        // The layout engine uses the actual height of the placed content for
        // exclusions. A zero-width strut enforces an authored minimum height.
        let content = if self.exact {
            format!("#block(height: {:.3}pt, clip: true)[{body}]", self.height)
        } else if self.height > 0.0 {
            format!("#grid(columns: (0pt, 1fr), box(height: {:.3}pt), [{body}])", self.height)
        } else {
            body.to_owned()
        };
        format!(
            "#metadata(\"dc-tbl-excl:{}:{dy:.3}:{:.3}:{:.3}:0\")\n\
             #block(width: {width:.3}pt, above: 0pt, below: 0pt)[{content}]",
            self.side, self.inset, self.below
        )
    }
}

pub(super) fn text_anchored_wrapped_frame(
    para: Node,
    margin_left: f64,
    content_width: f64,
) -> Option<TextAnchoredFrame> {
    let ppr = child_w(para, "pPr")?;
    let fp = child_w(ppr, "framePr")?;
    if crate::xml_util::attr_w(fp, "dropCap").is_some() {
        return None;
    }
    if !crate::xml_util::attr_w(fp, "wrap").is_some_and(|w| w.eq_ignore_ascii_case("around"))
        || !crate::xml_util::attr_w(fp, "vAnchor").is_some_and(|v| v.eq_ignore_ascii_case("text"))
    {
        return None;
    }
    let h_anchor = crate::xml_util::attr_w(fp, "hAnchor")?;
    let y = crate::xml_util::int_attr(Some(fp), "y").unwrap_or(0) as f64 / 20.0;
    let width_pt = crate::xml_util::int_attr(Some(fp), "w")
        .filter(|&w| w > 0)
        .map(|w| w as f64 / 20.0);
    if width_pt.is_some_and(|w| w >= content_width - 36.0) {
        return None;
    }
    if para.descendants().any(|n| {
        is_w(n, "tbl")
            || (is_w(n, "br") && crate::xml_util::attr_w(n, "type") == Some("page"))
            || (is_w(n, "pageBreakBefore") && onoff(Some(n), false))
    }) {
        return None;
    }
    let margin_relative = matches!(h_anchor, "margin" | "text");
    let (dx, wrap) = match (crate::xml_util::attr_w(fp, "xAlign"), width_pt) {
        (Some(align @ ("left" | "right")), Some(width)) if margin_relative => {
            let right = align == "right";
            let measure = |name| crate::xml_util::int_attr(Some(fp), name)
                .unwrap_or(0).max(0) as f64 / 20.0;
            let rule = crate::xml_util::attr_w(fp, "hRule").unwrap_or("atLeast");
            let height = if rule == "auto" { 0.0 } else { measure("h") };
            let wrap = FrameWrap {
                side: if right { 'R' } else { 'L' },
                inset: width + measure("hSpace"),
                below: measure("vSpace"),
                height,
                exact: height > 0.0 && rule == "exact",
            };
            (if right { content_width - width } else { 0.0 }, Some(wrap))
        }
        _ => {
            let x = crate::xml_util::int_attr(Some(fp), "x")? as f64 / 20.0;
            let dx = if h_anchor.eq_ignore_ascii_case("page") {
                x - margin_left
            } else if margin_relative {
                x
            } else {
                return None;
            };
            (dx, None)
        }
    };
    Some(TextAnchoredFrame { dx, y, width_pt, wrap })
}

/// Page geometry read from the enclosing `<w:sectPr>` for `<w:framePr>` alignment.
#[derive(Clone, Copy, Debug)]
struct FrameSectionGeometry {
    page_w: f64,
    page_h: f64,
    margin_top: f64,
    has_authored_top_margin: bool,
    margin_bottom: f64,
    margin_left: f64,
    margin_right: f64,
    columns: usize,
}

fn body_story_paragraph(para: Node) -> bool {
    crate::xml_util::in_body_story(para)
}

fn frame_section_geometry(para: Node, margin_left: f64) -> FrameSectionGeometry {
    let mut geom = FrameSectionGeometry {
        page_w: 612.0,
        page_h: 792.0,
        margin_top: 72.0,
        has_authored_top_margin: false,
        margin_bottom: 72.0,
        margin_left,
        margin_right: 72.0,
        columns: 1,
    };
    // ECMA-376 §17.6.17: section properties follow the paragraphs belonging to that section.
    let section_at = |sib| {
        if is_w(sib, "sectPr") {
            Some(sib)
        } else if is_w(sib, "p") {
            child_w(sib, "pPr").and_then(|pr| child_w(pr, "sectPr"))
        } else {
            None
        }
    };
    let sect_pr = if body_story_paragraph(para)
        && let Some(body) = para.ancestors().find(|node| is_w(*node, "body"))
    {
        crate::xml_util::structural_children(body).skip_while(|node| *node != para).find_map(section_at)
    } else {
        para.next_siblings().filter(Node::is_element).find_map(section_at)
    };
    if let Some(sp) = sect_pr {
        if let Some(pg_sz) = child_w(sp, "pgSz") {
            if let Some(w) = crate::xml_util::int_attr(Some(pg_sz), "w").filter(|&v| v > 0) {
                geom.page_w = w as f64 / 20.0;
            }
            if let Some(h) = crate::xml_util::int_attr(Some(pg_sz), "h").filter(|&v| v > 0) {
                geom.page_h = h as f64 / 20.0;
            }
        }
        if let Some(cols) = child_w(sp, "cols") {
            geom.columns = crate::xml_util::int_attr(Some(cols), "num")
                .and_then(|value| usize::try_from(value).ok())
                .filter(|count| *count > 0)
                .unwrap_or_else(|| cols.children().filter(|node| is_w(*node, "col")).count().max(1));
        }
        if let Some(pg_mar) = child_w(sp, "pgMar") {
            if let Some(t) = crate::xml_util::int_attr(Some(pg_mar), "top") {
                geom.margin_top = (t.unsigned_abs() as f64) / 20.0;
                geom.has_authored_top_margin = true;
            }
            if let Some(b) = crate::xml_util::int_attr(Some(pg_mar), "bottom") {
                geom.margin_bottom = (b.unsigned_abs() as f64) / 20.0;
            }
            if let Some(r) = crate::xml_util::int_attr(Some(pg_mar), "right").filter(|&v| v >= 0) {
                geom.margin_right = r as f64 / 20.0;
            }
        }
    }
    geom
}

/// Geometry of a page- or margin-anchored `<w:framePr>` paragraph (or consecutive
/// matching paragraph group) in the main body (ECMA-376 §17.3.1.11).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PageAnchoredFrame {
    pub x_page_pt: f64,
    pub y_page_pt: f64,
    pub width_pt: f64,
    pub height_pt: f64,
    pub vertical_tbrl: bool,
}

fn parse_page_or_margin_frame(
    para: Node,
    margin_left: f64,
) -> Option<(PageAnchoredFrame, FrameSectionGeometry, bool, f64)> {
    let ppr = child_w(para, "pPr")?;
    if child_w(ppr, "sectPr").is_some() {
        return None;
    }
    let fp = child_w(ppr, "framePr")?;
    if crate::xml_util::attr_w(fp, "dropCap").is_some() {
        return None;
    }
    let v_anchor_raw = crate::xml_util::attr_w(fp, "vAnchor");
    let y_align_raw = crate::xml_util::attr_w(fp, "yAlign");
    let v_is_page = match v_anchor_raw {
        Some(v) if v.eq_ignore_ascii_case("page") => true,
        Some(v) if v.eq_ignore_ascii_case("margin") => false,
        // ECMA-376 §17.3.1.11: omitted `vAnchor` with an explicit vertical
        // alignment (`top` / `center` / `bottom`) anchors to the margin box.
        None if y_align_raw.is_some_and(|ya| {
            ya.eq_ignore_ascii_case("top")
                || ya.eq_ignore_ascii_case("center")
                || ya.eq_ignore_ascii_case("bottom")
        }) =>
        {
            false
        }
        _ => return None,
    };

    let geom = frame_section_geometry(para, margin_left);
    let height_pt = crate::xml_util::int_attr(Some(fp), "h")
        .filter(|&h| h > 0)
        .map_or(0.0, |h| h as f64 / 20.0);

    let (v_origin, v_span) = if v_is_page {
        (0.0, geom.page_h)
    } else {
        (
            geom.margin_top,
            (geom.page_h - geom.margin_top - geom.margin_bottom).max(0.0),
        )
    };
    let eff_h = if height_pt > 0.0 { height_pt } else { 14.4 };
    let y_page_pt = if let Some(ya) = y_align_raw {
        if ya.eq_ignore_ascii_case("top") {
            v_origin
        } else if ya.eq_ignore_ascii_case("center") {
            v_origin + ((v_span - eff_h) * 0.5).max(0.0)
        } else if ya.eq_ignore_ascii_case("bottom") {
            (v_origin + v_span - eff_h).max(v_origin)
        } else {
            return None;
        }
    } else {
        let y_twips = crate::xml_util::int_attr(Some(fp), "y")?;
        let y = v_origin + y_twips as f64 / 20.0;
        if y < 0.0 {
            return None;
        }
        y
    };

    // Explicit `w="0"` denotes a degenerate empty frame; omitted `w` allows auto-width.
    let w_raw = crate::xml_util::int_attr(Some(fp), "w");
    if w_raw.is_some_and(|w| w <= 0) {
        return None;
    }
    let explicit_w = w_raw.map(|w| w as f64 / 20.0);

    let h_anchor_raw = crate::xml_util::attr_w(fp, "hAnchor");
    let x_align_raw = crate::xml_util::attr_w(fp, "xAlign");
    let content_w = (geom.page_w - geom.margin_left - geom.margin_right).max(72.0);
    let (h_origin, h_span) = match h_anchor_raw {
        Some(h) if h.eq_ignore_ascii_case("page") => (0.0, geom.page_w),
        Some(h) if h.eq_ignore_ascii_case("margin") || h.eq_ignore_ascii_case("text") => {
            (geom.margin_left, content_w)
        }
        None if x_align_raw.is_some() => (geom.margin_left, content_w),
        _ => return None,
    };

    let (x_page_pt, width_pt) = if let Some(xa) = x_align_raw {
        if xa.eq_ignore_ascii_case("left") {
            (h_origin, explicit_w.unwrap_or(h_span))
        } else if xa.eq_ignore_ascii_case("center") {
            let w = explicit_w?;
            (h_origin + ((h_span - w) * 0.5).max(0.0), w)
        } else if xa.eq_ignore_ascii_case("right") {
            let w = explicit_w?;
            ((h_origin + h_span - w).max(h_origin), w)
        } else {
            return None;
        }
    } else {
        let x_pt = crate::xml_util::int_attr(Some(fp), "x")? as f64 / 20.0;
        let x_page = h_origin + x_pt;
        let w = explicit_w.unwrap_or_else(|| (geom.page_w - x_page - geom.margin_right).max(72.0));
        (x_page, w)
    };

    let vertical_tbrl = child_w(ppr, "textDirection")
        .and_then(|td| crate::xml_util::attr_w(td, "val"))
        .is_some_and(|v| v.eq_ignore_ascii_case("tbRl"));
    let wrap_none = crate::xml_util::attr_w(fp, "wrap")
        .is_some_and(|v| v.eq_ignore_ascii_case("none"));
    let v_space_pt = crate::xml_util::int_attr(Some(fp), "vSpace")
        .filter(|&v| v > 0)
        .map_or(0.0, |v| v as f64 / 20.0);

    if para.descendants().any(|n| {
        is_w(n, "tbl")
            || (is_w(n, "br")
                && crate::xml_util::attr_w(n, "type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("page")))
            || (is_w(n, "pageBreakBefore") && onoff(Some(n), false))
    }) {
        return None;
    }
    Some((
        PageAnchoredFrame {
            x_page_pt,
            y_page_pt,
            width_pt,
            height_pt,
            vertical_tbrl,
        },
        geom,
        wrap_none,
        v_space_pt,
    ))
}

pub(super) fn page_anchored_body_frame(
    para: Node,
    margin_left: f64,
) -> Option<PageAnchoredFrame> {
    let (frame, _geom, wrap_none, _v_space) = parse_page_or_margin_frame(para, margin_left)?;
    // Only float compact margin/cover/footer frames, vertical side stamps,
    // or explicit non-wrapping frames; tall mid-page wrapped frames (`wrap="around"`)
    // require full text wrap exclusion (see `full_width_page_float_frame`).
    if frame.height_pt > 160.0
        && !wrap_none
        && !(frame.vertical_tbrl && frame.width_pt <= 36.0)
    {
        return None;
    }
    Some(frame)
}

/// Vertical page band for a tall, full-width wrapped `<w:framePr vAnchor="page">`
/// that spans across all columns in a multi-column section (`#place(top|bottom, scope: "parent", float: true)`).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageFloatBand {
    Top,
    Bottom,
}

/// Layout descriptor for a tall full-width wrapped page-anchored body frame
/// (`height > 160pt`, `width >= 0.75 * content_width`), ready for parent-scoped
/// float emission in multi-column sections.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FullWidthPageFloatFrame {
    pub band: PageFloatBand,
    pub x_page_pt: f64,
    pub y_page_pt: f64,
    pub width_pt: f64,
    pub height_pt: f64,
    pub clearance_pt: f64,
    pub exact_height: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
impl FullWidthPageFloatFrame {
    pub(super) fn wrap_typst(self, body_code: &str) -> String {
        let pos = match self.band {
            PageFloatBand::Top => "top",
            PageFloatBand::Bottom => "bottom",
        };
        let height_arg = if self.exact_height && self.height_pt > 0.0 {
            format!(", height: {:.2}pt", self.height_pt)
        } else {
            String::new()
        };
        format!(
            "#place({pos}, scope: \"parent\", float: true, clearance: {:.2}pt)[\
             #block(width: {:.2}pt{height_arg}, above: 0pt, below: 0pt, breakable: false)[{body_code}]]",
            self.clearance_pt, self.width_pt
        )
    }
}

pub(super) fn full_width_page_float_frame(
    para: Node,
    margin_left: f64,
    content_width: f64,
) -> Option<FullWidthPageFloatFrame> {
    let (frame, geom, wrap_none, v_space_pt) = parse_page_or_margin_frame(para, margin_left)?;
    if wrap_none
        || frame.vertical_tbrl
        || frame.height_pt <= 160.0
        || frame.width_pt < content_width * 0.75
    {
        return None;
    }
    let band = if frame.y_page_pt <= geom.margin_top + 40.0 {
        PageFloatBand::Top
    } else if frame.y_page_pt >= geom.page_h * 0.4 {
        PageFloatBand::Bottom
    } else {
        return None;
    };
    let exact_height = child_w(para, "pPr")
        .and_then(|ppr| child_w(ppr, "framePr"))
        .and_then(|fp| crate::xml_util::attr_w(fp, "hRule"))
        .is_some_and(|r| r.eq_ignore_ascii_case("exact"));
    Some(FullWidthPageFloatFrame {
        band,
        x_page_pt: frame.x_page_pt,
        y_page_pt: frame.y_page_pt,
        width_pt: frame.width_pt,
        height_pt: frame.height_pt,
        clearance_pt: v_space_pt.max(6.0),
        exact_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_anchor_uses_each_declared_coordinate_space() {
        let xml = format!(r#"<wp:anchor xmlns:wp="{WP_NS}">
            <wp:positionH relativeFrom="page"><wp:posOffset>25400</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>38100</wp:posOffset></wp:positionV>
            </wp:anchor>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let art = place_group_on_page_axis(doc.root_element(), "Art", (2.0, 3.0)).unwrap();
        assert!(art.contains("dx: 2.00pt - p.x, dy: 3.00pt"));
    }

    #[test]
    fn picture_before_hard_break_uses_the_current_paragraph_position() {
        let xml = format!(r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
            <w:p><w:r><w:drawing><wp:anchor>
                <wp:positionH relativeFrom="page"><wp:posOffset>127000</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>508000</wp:posOffset></wp:positionV>
            </wp:anchor></w:drawing></w:r><w:r><w:br w:type="page"/></w:r></w:p>
        </w:body>"#, crate::xml_util::W_NS);
        for (source, expected) in [(xml.clone(), true),
            (xml.replace("</w:r></w:p>", "<w:t>Next page</w:t></w:r></w:p>"), false)]
        {
            let doc = roxmltree::Document::parse(&source).unwrap();
            let drawing = child_w(child_w(doc.root_element().first_element_child().unwrap(), "r").unwrap(),
                "drawing").unwrap();
            let anchor = child_ns(drawing, WP_NS, "anchor").unwrap();
            let art = picture_before_page_break(drawing, anchor, || "Art".into());
            assert_eq!(art.is_some(), expected);
            if let Some(art) = art {
                assert!(art.starts_with("#place(left, dy: 40.0000pt)"));
                assert!(art.contains("10.0000pt - here().position().x"));
            }
        }
    }

    #[test]
    fn tight_wrap_can_use_authored_blank_line_slots() {
        let xml = format!(r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
            <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="800" w:lineRule="exact"/><w:ind w:left="200"/></w:pPr>
            <w:r><w:drawing><wp:anchor>
                <wp:positionH relativeFrom="margin"><wp:posOffset>127000</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
                <wp:wrapTight wrapText="bothSides"><wp:wrapPolygon>
                    <wp:start x="0" y="0"/><wp:lineTo x="21600" y="0"/>
                    <wp:lineTo x="21600" y="21600"/><wp:lineTo x="0" y="21600"/>
                    <wp:lineTo x="0" y="0"/>
                </wp:wrapPolygon></wp:wrapTight></wp:anchor></w:drawing></w:r></w:p>
            <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="800" w:lineRule="exact"/></w:pPr></w:p>
            <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="800" w:lineRule="exact"/></w:pPr></w:p>
        </w:body>"#, crate::xml_util::W_NS);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let para = doc.root_element().first_element_child().unwrap();
        let anchor = desc_ns(para, WP_NS, "anchor").unwrap();
        let styles = StyleResolver::new(&std::collections::HashMap::new());
        let props = styles.resolve_paragraph(para, None, None);
        assert_eq!(picture_wrap_in_blank_paragraphs(anchor, para, &props, &styles,
            (300.0, 100.0), 450.0), Some((10.0, 10.0)));
        assert!(picture_wrap_in_blank_paragraphs(anchor, para, &props, &styles,
            (300.0, 120.0), 450.0).is_none());
    }

    #[test]
    fn square_group_inside_first_line_indent_uses_column_x() {
        let xml = format!(r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}">
          <w:p><w:pPr><w:ind w:left="500" w:firstLine="40"/></w:pPr>
            <w:r><w:drawing><wp:anchor>
              <wp:positionH relativeFrom="column"><wp:posOffset>215900</wp:posOffset></wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:posOffset>38100</wp:posOffset></wp:positionV>
              <wp:extent cx="38100" cy="1270000"/><wp:wrapSquare wrapText="bothSides"/>
            </wp:anchor></w:drawing><w:t>Indented text</w:t></w:r>
          </w:p></w:body>"#, w = crate::xml_util::W_NS);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let drawing = place_group_on_page_axis(anchor, "rule", (17.0, -5.5)).unwrap();
        assert!(drawing.contains("dx: -10.00pt, dy: -5.50pt"));
        assert!(place_group_on_page_axis(anchor, "rule", (25.0, -5.5)).is_none());
    }

    #[test]
    fn rectangular_wrap_prefers_explicit_zero_distance_and_local_effects() {
        let xml = format!(r#"<wp:anchor xmlns:wp="{WP_NS}" distR="127000" distB="25400">
            <wp:effectExtent r="50800" b="38100"/>
            <wp:wrapSquare wrapText="bothSides" distR="0"><wp:effectExtent r="12700" b="25400"/></wp:wrapSquare>
            <wp:wrapTopAndBottom/>
        </wp:anchor>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.root_element();
        let square = child_ns(anchor, WP_NS, "wrapSquare").unwrap();
        let band = child_ns(anchor, WP_NS, "wrapTopAndBottom").unwrap();
        assert_eq!(rectangular_wrap_clearance(anchor, square, "distR", "r"), 1.0);
        assert_eq!(rectangular_wrap_clearance(anchor, square, "distB", "b"), 4.0);
        assert_eq!(rectangular_wrap_clearance(anchor, band, "distB", "b"), 5.0);
    }

    #[test]
    fn wide_inline_rule_uses_shaped_label_for_default_tabs() {
        let prefix = [r#"#text(size: 12pt, "Label")"#.to_string(), "#h(10pt)".to_string()];
        let (start, gap) = measure_default_tabs_before_rule(&prefix, 1, 36.0, 0.0, 200.0, 150.0)
            .expect("a pure text label followed by a default tab");
        assert_eq!(start, 1);
        assert!(gap.contains("calc.floor(pos / step) + 1"));
        assert!(gap.contains("if next <= 50.000pt"));
        assert!(measure_default_tabs_before_rule(&prefix, 1, 36.0, 0.0, 200.0, 20.0).is_none());
    }

    #[test]
    fn centered_header_keeps_side_picture_at_its_declared_position() {
        let xml = format!(r#"<w:hdr xmlns:w="{}" xmlns:wp="{WP_NS}"><w:p><w:r><w:drawing>
          <wp:anchor><wp:positionH relativeFrom="column"><wp:posOffset>-12700</wp:posOffset></wp:positionH>
          <wp:positionV relativeFrom="paragraph"><wp:posOffset>-182880</wp:posOffset></wp:positionV>
          <wp:wrapTight/></wp:anchor></w:drawing></w:r></w:p></w:hdr>"#, crate::xml_util::W_NS);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        assert_eq!(header_side_picture(anchor, 31.0, 400.0), Some((-1.0, -14.4)));
        assert_eq!(header_side_picture(anchor, 120.0, 400.0), None);
    }

    #[test]
    fn centered_header_wraps_in_the_space_between_asymmetric_pictures() {
        let picture = |x: i64, w: i64| format!(r#"<w:r><w:drawing><wp:anchor>
            <wp:positionH relativeFrom="column"><wp:posOffset>{x}</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>-127000</wp:posOffset></wp:positionV>
            <wp:extent cx="{w}" cy="508000"/><wp:wrapTight wrapText="bothSides"/>
            <a:blip/></wp:anchor></w:drawing></w:r>"#);
        let left = picture(0, 381000);
        let right = picture(4191000, 889000);
        let xml = format!(r#"<w:hdr xmlns:w="{}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}">
            <w:p>{left}{right}<w:r><w:t>Header</w:t></w:r></w:p>
            <w:p><w:r><w:t>Second line</w:t></w:r></w:p>
        </w:hdr>"#, crate::xml_util::W_NS);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let para = doc.root_element().last_element_child().unwrap();
        let source = center_header_between_pictures(para, 400.0, "Header").unwrap();
        assert!(source.contains("-10.000pt <= y and y < 30.000pt"));
        assert!(source.contains("{ 30.000pt }"));
        assert!(source.contains("{ 70.000pt }"));
    }

    #[test]
    fn square_wrap_uses_the_column_offset_and_text_distance() {
        let xml = format!(r#"<wp:anchor xmlns:wp="{WP_NS}" distL="127000" distB="25400">
            <wp:positionH relativeFrom="column"><wp:posOffset>3810000</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
            <wp:extent cx="2540000" cy="2540000"/><wp:wrapSquare wrapText="bothSides"/>
        </wp:anchor>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.root_element();
        let wrap = column_side_wrap(anchor, 500.0, 630.0, 50.0, 600.0, true).unwrap();
        assert_eq!((wrap.text_start, wrap.text_end, wrap.start, wrap.end), (0.0, 290.0, 10.0, 212.0));
        let code = wrap.placement("art");
        assert!(code.starts_with(r#"/*PARA_FLOAT*/#metadata("dc-float-excl:R:10.000:212.000:210.000:202.000")"#), "{code}");
        assert!(code.contains("dx: 300.000pt, dy: 10.000pt"));
        assert!(column_side_wrap(anchor, 570.0, 630.0, 50.0, 670.0, true).is_none());

        let wide_picture = xml.replace("3810000</wp:posOffset>", "2032000</wp:posOffset>")
            .replace(r#"cx="2540000""#, r#"cx="4445000""#);
        let doc = roxmltree::Document::parse(&wide_picture).unwrap();
        let wrap = column_side_wrap(doc.root_element(), 500.0, 630.0, 50.0, 600.0, true).unwrap();
        assert_eq!(wrap.text_end, 150.0);

        let left_picture = xml.replace("3810000</wp:posOffset>", "0</wp:posOffset>")
            .replace(r#"relativeFrom="column""#, r#"relativeFrom="margin""#);
        let doc = roxmltree::Document::parse(&left_picture).unwrap();
        let wrap = column_side_wrap(doc.root_element(), 500.0, 630.0, 50.0, 600.0, true).unwrap();
        assert_eq!((wrap.text_start, wrap.text_end), (200.0, 500.0));
    }

    #[test]
    fn rotated_side_wrap_rotates_around_center_and_align_page_offsets_work() {
        let xml = format!(r#"<wp:anchor xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" distR="114300">
            <wp:positionH relativeFrom="column"><wp:posOffset>-249555</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>297815</wp:posOffset></wp:positionV>
            <wp:extent cx="2540000" cy="2077085"/>
            <wp:wrapSquare wrapText="bothSides"/>
            <a:xfrm rot="16200000"/>
        </wp:anchor>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let wrap = column_side_wrap(doc.root_element(), 540.0, 650.0, 36.0, 612.0, true).unwrap();
        assert!((wrap.x - (-1.425)).abs() < 0.05, "x={}", wrap.x);
        assert!((wrap.y - 5.225).abs() < 0.05, "y={}", wrap.y);
        assert!((wrap.text_start - 171.125).abs() < 0.05, "text_start={}", wrap.text_start);
        assert!((wrap.end - 205.225).abs() < 0.05, "end={}", wrap.end);

        let page_align = format!(r#"<wp:anchor xmlns:wp="{WP_NS}" distL="114300">
            <wp:positionH relativeFrom="page"><wp:align>right</wp:align></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1905000" cy="1270000"/>
            <wp:wrapSquare wrapText="bothSides"/>
        </wp:anchor>"#);
        let doc = roxmltree::Document::parse(&page_align).unwrap();
        // page_width=600, margin_left=50, col_width=500 -> right-aligned on page starts at x=450-50=400
        let wrap = column_side_wrap(doc.root_element(), 500.0, 650.0, 50.0, 600.0, true).unwrap();
        assert!((wrap.x - 400.0).abs() < 0.05, "x={}", wrap.x);
        assert!((wrap.text_end - 391.0).abs() < 0.05, "text_end={}", wrap.text_end);
    }

    #[test]
    fn native_float_exclusion_wraps_multiple_paragraphs_and_breaks_page_on_need() {
        let env = crate::world::SharedTypstEnv::init();
        let source = r#"
#set page(width: 400pt, height: 300pt, margin: 40pt)
#set text(size: 10pt)
#set par(leading: 4pt)
#metadata("dc-float-excl:L:0.0:35.0:120.0:30.0")
#place(left, dx: 0pt, dy: 0pt)[#rect(width: 110pt, height: 35pt)]
#block(width: 100%, above: 0pt, below: 0pt)[#par[First paragraph with enough words to span two lines beside the left float box.]]
#v(6pt, weak: true)
#block(width: 100%, above: 0pt, below: 0pt)[#par[Second paragraph starts still inside the float height and then flows back to the full column width once below the box so it can take more words per line.]]
"#;
        let doc = env
            .compile_to_document(source.to_string(), std::collections::HashMap::new(), &[], 15, 0.0)
            .unwrap();
        assert_eq!(doc.pages().len(), 1);
        // Verify page break when `need` exceeds remaining height on page 1.
        let spill_src = r#"
#set page(width: 400pt, height: 260pt, margin: 40pt)
#v(130pt, weak: false)
#metadata("dc-float-excl:L:0.0:80.0:100.0:80.0")
#block(width: 100%, above: 0pt, below: 0pt)[#par[Moves with float to page 2.]]
"#;
        let spill_doc = env
            .compile_to_document(spill_src.to_string(), std::collections::HashMap::new(), &[], 15, 0.0)
            .unwrap();
        assert_eq!(spill_doc.pages().len(), 2);
    }

    #[test]
    fn body_paragraph_wrap_none_places_column_and_page_anchors_outside_indent() {
        let xml = format!(
            r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
              <w:p><w:r><w:t>First name</w:t></w:r><w:r><w:drawing>
                <wp:anchor>
                  <wp:positionH relativeFrom="column"><wp:posOffset>647065</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>16087</wp:posOffset></wp:positionV>
                  <wp:wrapNone/>
                </wp:anchor>
              </w:drawing></w:r></w:p>
            </w:body>"#,
            crate::xml_util::W_NS
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let placed = body_paragraph_wrap_none(anchor, "BOX", 158.5, 510.2, 42.55, 595.3, false).unwrap();
        assert!(
            placed.starts_with("/*PARA_FLOAT*/#place(left, dx: 50.950pt)[#context {")
                && placed.contains("let _over = _p.y + 1.267pt + _h - (_ph - 1.0pt);")
                && placed.contains("if _over > 0pt and _over <= 36.0pt")
                && placed.contains("place(top + left, dy: _dy)[BOX]"),
            "positive dy column anchor must emit bounded page-height clamp:\n{placed}"
        );

        let page_xml = xml.replace(r#"relativeFrom="column""#, r#"relativeFrom="page""#)
            .replace("647065", "2196268");
        let doc = roxmltree::Document::parse(&page_xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        // 2196268 / 12700 = 172.9345; minus margin_left 42.55 = 130.3845
        let placed = body_paragraph_wrap_none(anchor, "LINE", 379.9, 510.2, 42.55, 595.3, false).unwrap();
        assert!(
            placed.starts_with("/*PARA_FLOAT*/#place(left, dx: 130.384pt)[#context {")
                && placed.contains("let _over = _p.y + 1.267pt + _h - (_ph - 1.0pt);")
                && placed.contains("place(top + left, dy: _dy)[LINE]"),
            "positive dy page anchor must emit bounded page-height clamp:\n{placed}"
        );

        let neg_xml = xml.replace("16087", "-12700");
        let doc = roxmltree::Document::parse(&neg_xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let placed = body_paragraph_wrap_none(anchor, "TOP", 158.5, 510.2, 42.55, 595.3, false).unwrap();
        assert_eq!(placed, "/*PARA_FLOAT*/#place(left, dx: 50.950pt, dy: -1.000pt)[TOP]");
    }

    #[test]
    fn opening_anchor_only_float_uses_the_physical_text_margin() {
        let xml = format!(
            r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
              <w:p><w:r><w:drawing><wp:anchor>
                <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
                <wp:wrapNone/>
              </wp:anchor></w:drawing></w:r></w:p>
              <w:sectPr><w:pgMar w:top="800"/></w:sectPr>
            </w:body>"#,
            crate::xml_util::W_NS
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let env = crate::world::SharedTypstEnv::init();
        for (page_style, body_lead, expected_y) in [
            ("margin: 43pt", "", 40),
            ("margin: (top: 43pt), header: none", "", 40),
            ("margin: 43pt, header: [Header]", "", 43),
            ("margin: 39pt", "", 39),
            ("margin: 43pt", "#v(12pt, weak: false)", 55),
        ] {
            let art = format!(
                "#context {{ let actual = here().position().y; \
                 assert(calc.abs(actual - {expected_y}pt) < 0.05pt, \
                 message: repr(actual)); }}"
            );
            let placed = body_paragraph_wrap_none(anchor, &art, 80.0, 320.0, 40.0, 400.0, false).unwrap();
            let src = format!(
                "#set page(width: 400pt, height: 300pt, {page_style})\n{body_lead}\n{placed}\nBody"
            );
            let compiled = env
                .compile_to_document(src, std::collections::HashMap::new(), &[], 15, 0.0)
                .unwrap_or_else(|err| panic!("{page_style} with {body_lead}: {err:?}"));
            assert_eq!(compiled.pages().len(), 1);
        }
    }

    #[test]
    fn body_paragraph_wrap_none_clamps_small_bottom_overflow_in_typst() {
        let env = crate::world::SharedTypstEnv::init();
        let xml = format!(
            r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
              <w:p><w:r><w:t>Anchor</w:t></w:r><w:r><w:drawing>
                <wp:anchor>
                  <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>444500</wp:posOffset></wp:positionV>
                  <wp:extent cx="1016000" cy="508000"/>
                  <wp:wrapNone/>
                </wp:anchor>
              </w:drawing></w:r></w:p>
            </w:body>"#,
            crate::xml_util::W_NS
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        // raw_dy = 35pt, box_h = 40pt, anchor at y ~= 240pt on 300pt page -> 16pt overflow <= 36pt -> clamped inside page.
        let small_art = r#"#box(width: 80pt, height: 40pt)[#context { assert(here().position().y + 40pt <= 300pt, message: "small float clipped bottom"); }]"#;
        let placed_small = body_paragraph_wrap_none(anchor, small_art, 80.0, 320.0, 40.0, 400.0, false).unwrap();
        let src_small = format!(
            "#set page(width: 400pt, height: 300pt, margin: 40pt)\n#v(200pt, weak: false)\n{placed_small}\nAnchor"
        );
        let compiled = env
            .compile_to_document(src_small, std::collections::HashMap::new(), &[], 15, 0.0)
            .expect("small overflow clamp must compile cleanly without clipping");
        assert_eq!(compiled.pages().len(), 1);

        // Tall float (h = 160pt >= 50% of 300pt page) must NOT be pulled upward.
        let tall_xml = xml.replace("444500", "127000").replace("508000", "2032000");
        let tall_doc = roxmltree::Document::parse(&tall_xml).unwrap();
        let tall_anchor = tall_doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let tall_art = r#"#box(width: 80pt, height: 160pt)[#context { assert(here().position().y >= 158pt, message: "tall float pulled upward"); }]"#;
        let placed_tall = body_paragraph_wrap_none(tall_anchor, tall_art, 80.0, 320.0, 40.0, 400.0, false).unwrap();
        let src_tall = format!(
            "#set page(width: 400pt, height: 300pt, margin: 40pt)\n#v(110pt, weak: false)\n{placed_tall}\nAnchor"
        );
        let compiled_tall = env
            .compile_to_document(src_tall, std::collections::HashMap::new(), &[], 15, 0.0)
            .expect("tall float must stay at authored dy");
        assert_eq!(compiled_tall.pages().len(), 1);
    }

    #[test]
    fn grouped_wrap_uses_the_group_frame_for_cropped_and_rotated_children() {
        let wpg = crate::xml_util::WPG_NS;
        let xml = format!(r#"<wp:anchor xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
            xmlns:wpg="{wpg}" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
            behindDoc="1">
            <wp:positionH relativeFrom="column"><wp:posOffset>3810000</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
            <wp:extent cx="2540000" cy="1270000"/>
            <wp:wrapThrough wrapText="bothSides" distL="127000">
              <wp:wrapPolygon><wp:start x="0" y="0"/>
                <wp:lineTo x="21600" y="0"/><wp:lineTo x="21600" y="21600"/>
                <wp:lineTo x="0" y="21600"/><wp:lineTo x="0" y="0"/>
              </wp:wrapPolygon>
            </wp:wrapThrough>
            <a:graphic><a:graphicData><wpg:wgp><pic:pic>
              <pic:spPr><a:xfrm rot="2700000"/></pic:spPr>
              <pic:blipFill><a:srcRect l="20000"/></pic:blipFill>
            </pic:pic></wpg:wgp></a:graphicData></a:graphic>
        </wp:anchor>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let wrap = column_side_wrap(doc.root_element(), 500.0, 630.0, 50.0, 600.0, false).unwrap();
        assert_eq!((wrap.x, wrap.y, wrap.text_end, wrap.end), (300.0, 10.0, 290.0, 110.0));
    }

    #[test]
    fn rectangular_tight_wrap_uses_the_authored_polygon() {
        let xml = format!(r#"<wp:anchor xmlns:wp="{WP_NS}"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" behindDoc="1">
            <wp:positionH relativeFrom="column"><wp:posOffset>3810000</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
            <wp:extent cx="2540000" cy="2540000"/>
            <wp:wrapTight wrapText="bothSides" distL="127000">
              <wp:wrapPolygon><wp:start x="-1080" y="1080"/>
                <wp:lineTo x="-1080" y="20520"/><wp:lineTo x="21600" y="20520"/>
                <wp:lineTo x="21600" y="1080"/><wp:lineTo x="-1080" y="1080"/>
              </wp:wrapPolygon>
            </wp:wrapTight>
            <pic:pic/>
        </wp:anchor>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.root_element();
        let wrap = column_side_wrap(anchor, 500.0, 630.0, 50.0, 600.0, true).unwrap();
        assert_eq!((wrap.text_start, wrap.text_end, wrap.start, wrap.end), (0.0, 280.0, 20.0, 200.0));
        assert!(column_side_wrap(anchor, 500.0, 630.0, 50.0, 600.0, false).is_none());
        let diagonal = xml.replace(r#"x="21600" y="20520""#, r#"x="20800" y="20520""#);
        let doc = roxmltree::Document::parse(&diagonal).unwrap();
        assert!(column_side_wrap(doc.root_element(), 500.0, 630.0, 50.0, 600.0, true).is_none());
        let through_xml = xml.replace("wrapTight", "wrapThrough");
        let through_doc = roxmltree::Document::parse(&through_xml).unwrap();
        let through_wrap =
            column_side_wrap(through_doc.root_element(), 500.0, 630.0, 50.0, 600.0, false)
                .expect("rectangular behindDoc wrapThrough must still wrap in legacy compatibility mode");
        assert_eq!(
            (through_wrap.text_start, through_wrap.text_end, through_wrap.start, through_wrap.end),
            (0.0, 280.0, 20.0, 200.0)
        );
    }

    #[test]
    fn side_float_uses_the_printable_height_with_uniform_and_asymmetric_margins() {
        let env = crate::world::SharedTypstEnv::init();
        for margin in ["72pt", "(top: 50pt, bottom: 72pt, x: 72pt)"] {
            let content = keep_side_float_on_page(1, 200.0, "Wrapped art");
            let source = format!(
                "#set page(width: 400pt, height: 600pt, margin: {margin})\n\
                 Opening text\n#v(350pt, weak: false)\n{content}"
            );
            let doc = env.compile_to_document(source, std::collections::HashMap::new(), &[], 15, 0.0)
                .unwrap();
            assert_eq!(doc.pages().len(), 2, "margin {margin}");
        }
    }

    #[test]
    fn a_full_width_rule_excludes_text_at_the_anchor_line() {
        let xml = format!(r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
          <w:p><w:r><w:drawing><wp:anchor>
            <wp:positionH relativeFrom="column"><wp:posOffset>-127000</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
            <wp:wrapSquare wrapText="bothSides"/>
          </wp:anchor></w:drawing><w:t>Title</w:t></w:r></w:p>
        </w:body>"#, crate::xml_util::W_NS);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let text = StyleResolver::new(&std::collections::HashMap::new()).base_rpr();
        let source = leading_wrapped_rule(anchor, "art", (520.0, 1.0), 500.0, 2.0, &text).unwrap();
        assert!(source.contains("dx: -10.000pt, dy: 8.000pt"));
        assert!(source.contains("\n#v("));
        assert!(leading_wrapped_rule(anchor, "art", (510.0, 3.0), 500.0, 2.0, &text).is_none());
    }

    #[test]
    fn page_sized_textbox_takes_the_cover_position_only_without_other_text() {
        let xml = format!(r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
          <w:bookmarkStart w:id="0"/><w:bookmarkEnd w:id="0"/>
          <w:p><w:pPr><w:sectPr><w:type w:val="continuous"/></w:sectPr></w:pPr><w:r><w:drawing><wp:anchor>
            <wp:positionH relativeFrom="margin"><wp:align>right</wp:align></wp:positionH>
            <wp:positionV relativeFrom="margin"><wp:align>center</wp:align></wp:positionV>
            <wp:wrapSquare wrapText="bothSides"/>
          </wp:anchor></w:drawing></w:r></w:p>
        </w:body>"#, crate::xml_util::W_NS);
        for has_text in [false, true] {
            let xml = if has_text {
                xml.replace("</w:drawing>", "</w:drawing><w:t>Body text</w:t>")
            } else {
                xml.clone()
            };
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
            assert_eq!(section_cover_textbox(anchor, (612.0, 700.0), 562.0, 792.0), !has_text);
            assert!(!section_cover_textbox(anchor, (200.0, 300.0), 562.0, 792.0));
        }
    }

    #[test]
    fn overhanging_group_wrap_reserves_text_flow_and_keeps_negative_offset() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}">
                <wp:positionH relativeFrom="column"><wp:posOffset>-914400</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>381000</wp:posOffset></wp:positionV>
                <wp:wrapSquare wrapText="bothSides"/>
            </wp:anchor>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.root_element();
        let text = StyleResolver::new(&std::collections::HashMap::new()).base_rpr();
        let code = overhanging_column_wrapped_group(
            anchor, "art", (612.0, 8.0), (468.0, 648.0), &text,
        )
        .unwrap();
        assert!(code.starts_with("/*AFTER_PARA*/#block(width: 100%, height: "));
        assert!(code.contains("dx: -72.000pt"));
        assert!(overhanging_column_wrapped_group(
            anchor, "art", (120.0, 8.0), (468.0, 648.0), &text,
        )
        .is_none());
    }

    #[test]
    fn page_relative_group_wrap_keeps_the_sheet_origin() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}">
                <wp:positionH relativeFrom="page"><wp:posOffset>381000</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>381000</wp:posOffset></wp:positionV>
                <wp:wrapTopAndBottom/>
            </wp:anchor>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let text = StyleResolver::new(&std::collections::HashMap::new()).base_rpr();
        let art = overhanging_column_wrapped_group(
            doc.root_element(), "art", (540.0, 66.0), (468.0, 648.0), &text,
        )
        .unwrap();
        assert!(art.starts_with("/*AFTER_PARA*/#block(width: 100%, height: "));
        assert!(art.contains("dx: 30.000pt - here().position().x"));
    }

    #[test]
    fn running_picture_contour_limits_only_intersecting_lines() {
        let xml = format!(r#"<w:ftr xmlns:w="{}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}">
            <w:p><w:pPr><w:jc w:val="left"/></w:pPr><w:r><w:drawing>
              <wp:anchor distR="63500">
                <wp:positionH relativeFrom="column"><wp:posOffset>50800</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>12700</wp:posOffset></wp:positionV>
                <wp:extent cx="609600" cy="304800"/>
                <wp:wrapThrough wrapText="bothSides"><wp:wrapPolygon>
                  <wp:start x="0" y="0"/><wp:lineTo x="0" y="21600"/>
                  <wp:lineTo x="16200" y="21600"/><wp:lineTo x="16200" y="0"/>
                  <wp:lineTo x="0" y="0"/>
                </wp:wrapPolygon></wp:wrapThrough>
                <a:graphic><a:graphicData><a:blip/></a:graphicData></a:graphic>
              </wp:anchor>
            </w:drawing></w:r><w:r><w:t>Notice</w:t></w:r></w:p>
        </w:ftr>"#, crate::xml_util::W_NS);
        let measure = |source: &str| {
            let doc = roxmltree::Document::parse(source).unwrap();
            let p = child_w(doc.root_element(), "p").unwrap();
            let props = StyleResolver::new(&std::collections::HashMap::new())
                .resolve_paragraph(p, None, None);
            running_picture_wrap(desc_ns(p, WP_NS, "anchor").unwrap(), &props, 300.0)
        };
        let wrap = measure(&xml).unwrap();
        assert_eq!((wrap.x, wrap.y, wrap.text_start), (4.0, 1.0, 45.0));
        assert_eq!(wrap.running_line_width(260.0, 10.0, 0.0, 12.0), 245.0);
        assert_eq!(wrap.running_line_width(230.0, 10.0, 12.0, 12.0), 230.0);
        assert_eq!(wrap.running_line_width(260.0, 10.0, 25.0, 12.0), 260.0);
        assert!(measure(&xml.replace("paragraph", "page")).is_none());
        assert!(measure(&xml.replace("<w:drawing>", "<w:t>Before</w:t><w:drawing>")).is_none());
        assert!(measure(&xml.replace("w:ftr", "w:body")).is_none());
    }

    #[test]
    fn header_inline_rule_can_use_a_line_before_the_explicit_break() {
        let source = format!(r#"<w:p xmlns:w="{}" xmlns:wp="{WP_NS}">
          <w:r><w:drawing><wp:inline><wp:extent cx="5080000" cy="1016000"/></wp:inline></w:drawing></w:r>
          <w:r><w:drawing><wp:inline><wp:extent cx="5715000" cy="0"/></wp:inline></w:drawing></w:r>
          <w:r><w:br/><w:t>Running header</w:t></w:r>
        </w:p>"#, crate::xml_util::W_NS);
        let doc = roxmltree::Document::parse(&source).unwrap();
        let props = StyleResolver::new(&std::collections::HashMap::new())
            .resolve_paragraph(doc.root_element(), None, None);
        assert_eq!(header_inline_wraps(doc.root_element(), &props, 480.0), Some(1));
        assert_eq!(header_inline_wraps(doc.root_element(), &props, 880.0), Some(0));
    }

    #[test]
    fn top_bottom_picture_keeps_the_caption_at_its_anchor() {
        let xml = format!(r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
          <w:p><w:r><w:drawing><wp:anchor>
            <wp:positionH relativeFrom="margin"><wp:align>right</wp:align></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>508000</wp:posOffset></wp:positionV>
            <wp:wrapTopAndBottom distT="12700" distB="25400"/>
          </wp:anchor></w:drawing><w:t>Figure caption</w:t></w:r></w:p>
        </w:body>"#, crate::xml_util::W_NS);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let code = top_bottom_picture_with_text(anchor, "picture", (330.0, 200.0), (440.0, 600.0), 0.0).unwrap();
        assert!(code.starts_with("/*AFTER_PARA*//*WRAPPED_ANCHOR*/"));
        assert!(code.contains("text-height + 1.0000pt <= 40.0000pt"));
        assert!(code.contains("dx: 110.0000pt, dy: 40.0000pt)[picture]"));
        assert!(code.contains("if not before { v(242.0000pt, weak: false) }"));
        assert!(top_bottom_picture_with_text(anchor, "picture", (330.0, 200.0), (440.0, 235.0), 0.0).is_none());
    }

    #[test]
    fn running_header_anchor_helpers_parse_z_order_cell_offsets_and_top_banner() {
        let xml = format!(
            r#"<w:hdr xmlns:w="{w}" xmlns:wp="{WP_NS}">
              <w:p>
                <w:r><w:t xml:space="preserve"> </w:t></w:r>
                <w:r><w:drawing><wp:anchor behindDoc="0" relativeHeight="251672576">
                  <wp:positionH relativeFrom="page"><wp:align>right</wp:align></wp:positionH>
                  <wp:positionV relativeFrom="page"><wp:align>top</wp:align></wp:positionV>
                  <wp:extent cx="8248650" cy="1397000"/>
                  <wp:wrapTopAndBottom distB="0"/>
                </wp:anchor></w:drawing></w:r>
                <w:r><w:drawing><wp:anchor behindDoc="1" relativeHeight="251670528">
                  <wp:positionH relativeFrom="column"><wp:posOffset>-12700</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>50800</wp:posOffset></wp:positionV>
                  <wp:extent cx="880745" cy="272415"/>
                  <wp:wrapSquare wrapText="bothSides"/>
                </wp:anchor></w:drawing></w:r>
              </w:p>
            </w:hdr>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let para = doc.descendants().find(|n| is_w(*n, "p")).unwrap();
        assert!(is_anchor_only_paragraph(para));
        let anchors: Vec<_> = para.descendants().filter(|n| is_ns(*n, WP_NS, "anchor")).collect();
        assert_eq!(anchors.len(), 2);
        assert!(page_relative_running_picture(anchors[0]));
        assert!(!page_relative_running_picture(anchors[1]));
        let z0 = anchor_z_prefix(anchors[0]);
        let z1 = anchor_z_prefix(anchors[1]);
        assert_eq!(split_z_prefix(&format!("{z0}A")), (Some((1, 251672576)), "A"));
        assert_eq!(split_z_prefix(&format!("{z1}B")), (Some((0, 251670528)), "B"));
        let (dx, dy) = hf_table_cell_anchor_offset(anchors[1]).unwrap();
        assert!((dx - (-1.0)).abs() < 1e-6 && (dy - 4.0).abs() < 1e-6);
        let end = hf_top_banner_bottom_y(para, 841.9, None).unwrap();
        assert!((end - 110.0).abs() < 1e-6);
        assert!(hf_top_banner_bottom_y(para, 841.9, Some(30.0)).is_none());

        for (offset, expected) in [(-254000, Some(90.0)), (-1524000, None)] {
            let bleed = xml.replace("behindDoc=\"0\"", "behindDoc=\"1\"").replace(
                "<wp:align>top</wp:align>",
                &format!("<wp:posOffset>{offset}</wp:posOffset>"),
            );
            let doc = roxmltree::Document::parse(&bleed).unwrap();
            let para = doc.descendants().find(|n| is_w(*n, "p")).unwrap();
            assert_eq!(hf_top_banner_bottom_y(para, 841.9, None), expected);
        }

        let paragraph_wrap = xml.replace(
            r#"behindDoc="1" relativeHeight="251670528""#,
            r#"behindDoc="0" relativeHeight="251670528""#,
        ).replace(
            r#"<wp:wrapSquare wrapText="bothSides"/>"#,
            r#"<wp:wrapTopAndBottom distB="25400"><wp:effectExtent b="12700"/></wp:wrapTopAndBottom>"#,
        );
        let doc = roxmltree::Document::parse(&paragraph_wrap).unwrap();
        let para = doc.descendants().find(|n| is_w(*n, "p")).unwrap();
        let end = hf_top_banner_bottom_y(para, 841.9, Some(30.0)).unwrap();
        assert!((end - 58.45).abs() < 1e-6);
    }

    #[test]
    fn paired_top_bottom_drawings_share_the_paragraph_origin() {
        let doc = roxmltree::Document::parse(
            r#"<w:body xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                 xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">
               <w:p><w:pPr><w:spacing w:before="200"/></w:pPr>
                <w:r><w:drawing><wp:anchor>
                 <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                 <wp:positionV relativeFrom="paragraph"><wp:posOffset>304800</wp:posOffset></wp:positionV>
                 <wp:wrapTopAndBottom/>
                </wp:anchor></w:drawing></w:r>
                <w:r><w:drawing><wp:anchor>
                 <wp:positionH relativeFrom="column"><wp:posOffset>2540000</wp:posOffset></wp:positionH>
                 <wp:positionV relativeFrom="paragraph"><wp:posOffset>304800</wp:posOffset></wp:positionV>
                 <wp:wrapTopAndBottom/>
                </wp:anchor></w:drawing></w:r>
               </w:p></w:body>"#,
        ).unwrap();
        let mut anchors = doc.descendants().filter(|n| is_ns(*n, WP_NS, "anchor"));
        let layout = |node, before| {
            column_top_bottom_wrap(
                node, (180.0, 60.0), (468.0, 648.0), 72.0, 612.0, before, 0.0,
            ).unwrap()
        };
        let picture = layout(anchors.next().unwrap(), 0.0);
        let shape = layout(anchors.next().unwrap(), 10.0);
        assert_eq!(picture.y, 14.0);
        assert_eq!(picture.y, shape.y);
        assert_eq!(picture.end, shape.end);
    }

    #[test]
    fn exact_picture_lines_keep_the_column_origin_and_share_the_inline_slot() {
        let layout = |extra: &str, y: i64, overlap: bool| {
            let source = format!(r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}">
              <w:p><w:pPr><w:bidi/><w:spacing w:lineRule="exact" w:line="320"/>
                <w:ind w:left="720"/></w:pPr>
                <w:r><w:drawing><wp:anchor allowOverlap="{overlap}">
                  <wp:positionH relativeFrom="column"><wp:posOffset>127000</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>{y}</wp:posOffset></wp:positionV>
                  <wp:wrapTopAndBottom distB="25400"/>
                </wp:anchor></w:drawing></w:r>{extra}
              </w:p></w:body>"#, crate::xml_util::W_NS);
            let doc = roxmltree::Document::parse(&source).unwrap();
            let para = child_w(doc.root_element(), "p").unwrap();
            let props = StyleResolver::new(&std::collections::HashMap::new())
                .resolve_paragraph(para, None, None);
            let anchor = desc_ns(para, WP_NS, "anchor").unwrap();
            exact_picture_band(anchor, &props, (430.0, 500.0), (450.0, 600.0), 72.0, 594.0)
        };
        let inline = r#"<w:r><w:drawing><wp:inline><wp:extent cx="5461000" cy="6350000"/>
            </wp:inline></w:drawing></w:r>"#;
        let Some(PictureBand::WithInline { x, y }) = layout(inline, -127000, true) else {
            panic!("expected a shared picture line");
        };
        assert_eq!((x, y), (10.0, -10.0));
        assert!(layout(inline, 0, false).is_none());
        assert!(layout("<w:r><w:t>Caption</w:t></w:r>", 0, true).is_none());
        let Some(PictureBand::Standalone { x, y, end }) = layout("", 254000, true) else {
            panic!("expected a positioned picture");
        };
        assert_eq!((x, y, end), (10.0, 20.0, 524.5));
        assert!(layout("", 1270000, true).is_none());
    }

    #[test]
    fn column_top_bottom_wrap_and_body_behind_box_work_for_overhanging_and_paired_anchors() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}">
              <w:p>
                <w:r><w:drawing><wp:anchor behindDoc="1">
                  <wp:positionH relativeFrom="column"><wp:posOffset>-352727</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>1263890</wp:posOffset></wp:positionV>
                  <wp:wrapTopAndBottom distT="0" distB="0"/>
                </wp:anchor></w:drawing></w:r>
                <w:r><w:t>Multi-line paragraph text around paired floats.</w:t></w:r>
              </w:p>
              <w:p>
                <w:r><w:drawing><wp:anchor behindDoc="1">
                  <wp:positionH relativeFrom="page"><wp:posOffset>3857625</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="page"><wp:posOffset>7458710</wp:posOffset></wp:positionV>
                  <wp:wrapThrough wrapText="bothSides"/>
                </wp:anchor></w:drawing></w:r>
              </w:p>
            </w:body>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchors: Vec<_> = doc.descendants().filter(|n| is_ns(*n, WP_NS, "anchor")).collect();
        let tb = column_top_bottom_wrap(anchors[0], (292.1, 200.7), (468.0, 648.0), 72.0, 612.0, 0.0, 12.0).unwrap();
        assert!((tb.x - (-27.7738)).abs() < 0.01);
        assert!((tb.y - 99.5189).abs() < 0.01);
        assert!(tb.placement("PIC").contains("dc-float-excl:TB:"));
        assert!(!body_page_anchored_behind_box(anchors[0]));
        assert!(body_page_anchored_behind_box(anchors[1]));

        let combined = combine_exclusion_floats(&[
            "#metadata(\"dc-float-excl:TB:108.4:286.1:0.0:278.1\")\n#place(left, dx: 232.5pt, dy: 108.4pt)[A]",
            "#metadata(\"dc-float-excl:TB:99.5:300.2:0.0:292.2\")\n#place(left, dx: -27.8pt, dy: 99.5pt)[B]",
        ]);
        let lines: Vec<_> = combined.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("292.2"), "largest need must be checked first: {combined}");
        assert!(lines[1].contains("278.1"));
        assert!(lines[2].starts_with("#place"));
        assert!(lines[3].starts_with("#place"));
    }

    #[test]
    fn margin_top_wrap_moves_with_paragraph_at_recorded_page_break() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}">
              <w:p>
                <w:r><w:lastRenderedPageBreak/><w:drawing><wp:anchor behindDoc="1">
                  <wp:positionH relativeFrom="margin"><wp:align>right</wp:align></wp:positionH>
                  <wp:positionV relativeFrom="margin"><wp:align>top</wp:align></wp:positionV>
                  <wp:wrapTopAndBottom/>
                </wp:anchor></w:drawing></w:r>
                <w:r><w:t>Picture caption</w:t></w:r>
              </w:p>
            </w:body>"#,
            w = crate::xml_util::W_NS,
        );
        let resolve = |xml: &str| {
            let doc = roxmltree::Document::parse(xml).unwrap();
            let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
            column_top_bottom_wrap(anchor, (300.0, 200.0), (468.0, 648.0), 72.0, 612.0, 0.0, 12.0)
        };

        assert!(resolve(&xml).is_none());
        let without_break = xml.replace("<w:lastRenderedPageBreak/>", "");
        assert!(resolve(&without_break).unwrap().placement("PIC").contains("dc-float-excl:TB:"));
    }

    #[test]
    fn text_frame_alignment_reserves_clearance_without_an_absolute_offset() {
        for (align, dx, side) in [("left", 0.0, "L"), ("right", 180.0, "R")] {
            let xml = format!(r#"<w:p xmlns:w="{}"><w:pPr>
                <w:framePr w:wrap="around" w:vAnchor="text" w:hAnchor="margin"
                  w:xAlign="{align}" w:w="2400" w:h="800" w:hSpace="100" w:vSpace="60"/>
                </w:pPr></w:p>"#, crate::xml_util::W_NS);
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let frame = text_anchored_wrapped_frame(doc.root_element(), 60.0, 300.0).unwrap();
            assert_eq!(frame.dx, dx);
            let body = frame.wrap.unwrap().render(frame.y, frame.width_pt.unwrap(), "text");
            assert!(body.contains(&format!("dc-tbl-excl:{side}:0.000:125.000:3.000:0")));
            assert!(body.contains("box(height: 40.000pt)"));
        }
    }

    #[test]
    fn text_anchored_wrapped_frame_parses_page_and_margin_coordinates() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}">
              <w:p>
                <w:pPr><w:framePr w:wrap="around" w:vAnchor="text" w:hAnchor="page" w:x="1441" w:y="1"/></w:pPr>
                <w:r><w:t>Table of Contents</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr><w:framePr w:dropCap="drop" w:lines="3" w:wrap="around" w:vAnchor="text" w:hAnchor="page" w:x="1440"/></w:pPr>
                <w:r><w:t>A</w:t></w:r>
              </w:p>
            </w:body>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let paras: Vec<_> = doc.descendants().filter(|n| is_w(*n, "p")).collect();
        let f = text_anchored_wrapped_frame(paras[0], 72.0, 468.0).unwrap();
        assert!((f.dx - 0.05).abs() < 1e-4);
        assert!((f.y - 0.05).abs() < 1e-4);
        assert!(f.width_pt.is_none());
        assert!(text_anchored_wrapped_frame(paras[1], 72.0, 468.0).is_none());
    }

    #[test]
    fn page_anchored_body_frame_parses_horizontal_vertical_and_filters_tall_wrapped() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}">
              <w:p>
                <w:pPr>
                  <w:framePr w:w="10224" w:h="1440" w:wrap="around" w:vAnchor="page" w:hAnchor="page" w:x="1210" w:y="11953"/>
                </w:pPr>
                <w:r><w:t>Footer banner</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="288" w:h="2880" w:wrap="notBeside" w:vAnchor="page" w:hAnchor="page" w:x="11665" w:y="1729"/>
                  <w:textDirection w:val="tbRl"/>
                </w:pPr>
                <w:r><w:t>DOC-ID</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="3888" w:h="920" w:wrap="around" w:vAnchor="page" w:hAnchor="margin" w:x="1" w:y="13896"/>
                </w:pPr>
                <w:r><w:t>Margin anchored</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="10022" w:h="5947" w:wrap="around" w:vAnchor="page" w:hAnchor="page" w:x="1111" w:y="1412"/>
                </w:pPr>
                <w:r><w:t>Tall mid-page figure frame</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="8000" w:h="5000" w:wrap="none" w:vAnchor="page" w:hAnchor="page" w:x="1440" w:y="1440"/>
                </w:pPr>
                <w:r><w:t>Tall non-wrapping overlay frame</w:t></w:r>
              </w:p>
            </w:body>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let paras: Vec<_> = doc.descendants().filter(|n| is_w(*n, "p")).collect();
        let f0 = page_anchored_body_frame(paras[0], 60.0).unwrap();
        assert!((f0.x_page_pt - 60.5).abs() < 1e-4);
        assert!((f0.y_page_pt - 597.65).abs() < 1e-4);
        assert!((f0.width_pt - 511.2).abs() < 1e-4);
        assert!(!f0.vertical_tbrl);

        let f1 = page_anchored_body_frame(paras[1], 60.0).unwrap();
        assert!(f1.vertical_tbrl);
        assert!((f1.width_pt - 14.4).abs() < 1e-4);
        assert!((f1.height_pt - 144.0).abs() < 1e-4);

        let f2 = page_anchored_body_frame(paras[2], 60.0).unwrap();
        assert!((f2.x_page_pt - 60.05).abs() < 1e-4);

        assert!(page_anchored_body_frame(paras[3], 60.0).is_none());
        let f4 = page_anchored_body_frame(paras[4], 60.0).unwrap();
        assert!((f4.x_page_pt - 72.0).abs() < 1e-4);
        assert!((f4.y_page_pt - 72.0).abs() < 1e-4);
        assert!((f4.height_pt - 250.0).abs() < 1e-4);
    }

    #[test]
    fn page_anchored_body_frame_handles_margin_yalign_xalign_and_auto_width() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}">
              <w:p>
                <w:pPr>
                  <w:framePr w:w="9792" w:h="432" w:wrap="notBeside" w:hAnchor="page" w:x="1196" w:yAlign="bottom"/>
                </w:pPr>
                <w:r><w:t>Bottom footnote frame</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="4000" w:h="400" w:vAnchor="margin" w:hAnchor="margin" w:xAlign="center" w:yAlign="top"/>
                </w:pPr>
                <w:r><w:t>Top centered frame</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="3000" w:h="400" w:vAnchor="page" w:hAnchor="page" w:xAlign="right" w:yAlign="center"/>
                </w:pPr>
                <w:r><w:t>Right mid-page frame</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:wrap="around" w:vAnchor="page" w:hAnchor="page" w:x="1210" w:y="1455"/>
                </w:pPr>
                <w:r><w:t>Auto width frame</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="0" w:h="0" w:vAnchor="margin" w:hAnchor="margin" w:xAlign="right" w:yAlign="top"/>
                </w:pPr>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:wrap="auto" w:vAnchor="margin" w:hAnchor="text" w:yAlign="inline"/>
                </w:pPr>
                <w:r><w:t>Inline frame</w:t></w:r>
              </w:p>
              <w:sectPr>
                <w:pgSz w:w="12240" w:h="15840"/>
                <w:pgMar w:top="1440" w:right="1200" w:bottom="1152" w:left="1200"/>
              </w:sectPr>
            </w:body>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let paras: Vec<_> = doc.descendants().filter(|n| is_w(*n, "p")).collect();

        // Omitted vAnchor with yAlign="bottom" anchors to margin: 792 - 57.6 - 21.6 = 712.8pt.
        let f0 = page_anchored_body_frame(paras[0], 60.0).unwrap();
        assert!((f0.x_page_pt - 59.8).abs() < 1e-4);
        assert!((f0.y_page_pt - 712.8).abs() < 1e-4);
        assert!((f0.width_pt - 489.6).abs() < 1e-4);
        assert!((f0.height_pt - 21.6).abs() < 1e-4);

        // Margin top + xAlign center: content_w = 612 - 60 - 60 = 492, w = 200 -> x = 60 + 146 = 206.
        let f1 = page_anchored_body_frame(paras[1], 60.0).unwrap();
        assert!((f1.x_page_pt - 206.0).abs() < 1e-4);
        assert!((f1.y_page_pt - 72.0).abs() < 1e-4);

        // Page right + yAlign center: x = 612 - 150 = 462, y = (792 - 20) / 2 = 386.
        let f2 = page_anchored_body_frame(paras[2], 60.0).unwrap();
        assert!((f2.x_page_pt - 462.0).abs() < 1e-4);
        assert!((f2.y_page_pt - 386.0).abs() < 1e-4);

        // Omitted w with x and y computes auto-width: 612 - 60.5 - 60 = 491.5pt.
        let f3 = page_anchored_body_frame(paras[3], 60.0).unwrap();
        assert!((f3.x_page_pt - 60.5).abs() < 1e-4);
        assert!((f3.y_page_pt - 72.75).abs() < 1e-4);
        assert!((f3.width_pt - 491.5).abs() < 1e-4);

        // Explicit w="0" and yAlign="inline" remain rejected.
        assert!(page_anchored_body_frame(paras[4], 60.0).is_none());
        assert!(page_anchored_body_frame(paras[5], 60.0).is_none());
    }

    #[test]
    fn full_width_page_float_frame_classifies_top_and_bottom_tall_wrapped_frames() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}">
              <w:p>
                <w:pPr>
                  <w:framePr w:w="10022" w:h="5947" w:vSpace="160" w:wrap="around" w:vAnchor="page" w:hAnchor="page" w:x="1111" w:y="1412"/>
                </w:pPr>
                <w:r><w:t>Top full-width figure</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="10022" w:h="5947" w:hRule="exact" w:wrap="around" w:vAnchor="page" w:hAnchor="page" w:x="1111" w:y="6873"/>
                </w:pPr>
                <w:r><w:t>Bottom full-width figure</w:t></w:r>
              </w:p>
              <w:p>
                <w:pPr>
                  <w:framePr w:w="4000" w:h="5947" w:wrap="around" w:vAnchor="page" w:hAnchor="page" w:x="1111" w:y="1412"/>
                </w:pPr>
                <w:r><w:t>Narrow figure</w:t></w:r>
              </w:p>
              <w:sectPr>
                <w:pgSz w:w="12240" w:h="15840"/>
                <w:pgMar w:top="1411" w:right="1080" w:bottom="1411" w:left="1080"/>
              </w:sectPr>
            </w:body>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let paras: Vec<_> = doc.descendants().filter(|n| is_w(*n, "p")).collect();

        let top = full_width_page_float_frame(paras[0], 54.0, 504.0).unwrap();
        assert_eq!(top.band, PageFloatBand::Top);
        assert!((top.clearance_pt - 8.0).abs() < 1e-4);
        assert!(top.wrap_typst("FigA").contains("place(top, scope: \"parent\", float: true"));

        let bot = full_width_page_float_frame(paras[1], 54.0, 504.0).unwrap();
        assert_eq!(bot.band, PageFloatBand::Bottom);
        assert!(bot.exact_height);
        assert!(bot.wrap_typst("FigB").contains("place(bottom, scope: \"parent\", float: true"));
        assert!(bot.wrap_typst("FigB").contains("height: 297.35pt"));

        // Narrow tall wrapped frames (< 75% content width) are not promoted to full-width floats.
        assert!(full_width_page_float_frame(paras[2], 54.0, 504.0).is_none());
    }

    #[test]
    fn behind_doc_rectangular_wrap_through_wraps_even_when_modern_wrap_is_false() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{wp}">
              <w:p><w:r><w:drawing>
                <wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" behindDoc="1">
                  <wp:positionH relativeFrom="column"><wp:posOffset>5472430</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>30480</wp:posOffset></wp:positionV>
                  <wp:extent cx="1337310" cy="533400"/>
                  <wp:wrapThrough wrapText="bothSides">
                    <wp:wrapPolygon edited="0">
                      <wp:start x="0" y="0"/>
                      <wp:lineTo x="0" y="20829"/>
                      <wp:lineTo x="21231" y="20829"/>
                      <wp:lineTo x="21231" y="0"/>
                      <wp:lineTo x="0" y="0"/>
                    </wp:wrapPolygon>
                  </wp:wrapThrough>
                </wp:anchor>
              </w:drawing></w:r></w:p>
            </w:body>"#,
            w = crate::xml_util::W_NS,
            wp = WP_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anc = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let wrapped = column_side_wrap(anc, 540.0, 700.0, 36.0, 612.0, false).unwrap();
        assert!((wrapped.x - 430.9).abs() < 0.05);
        assert!(wrapped.text_start == 0.0 && wrapped.text_end < 430.0);
    }

    #[test]
    fn wide_square_textbox_uses_first_available_text_strip() {
        let wrap_at = |x: i64, width: i64| {
            let xml = format!(
                r#"<w:body xmlns:w="{w}" xmlns:wp="{wp}" xmlns:a="{a}" xmlns:wps="{wps}">
                    <w:p><w:r><w:drawing>
                        <wp:anchor distL="127000" distR="127000">
                            <wp:positionH relativeFrom="column"><wp:posOffset>{x}</wp:posOffset></wp:positionH>
                            <wp:positionV relativeFrom="paragraph"><wp:posOffset>254000</wp:posOffset></wp:positionV>
                            <wp:extent cx="{width}" cy="381000"/>
                            <wp:wrapSquare wrapText="bothSides"/>
                            <a:graphic><a:graphicData><wps:wsp><wps:txbx/></wps:wsp></a:graphicData></a:graphic>
                        </wp:anchor>
                    </w:drawing></w:r><w:r><w:t>Label</w:t></w:r></w:p>
                </w:body>"#,
                w = crate::xml_util::W_NS,
                wp = WP_NS,
                a = A_NS,
                wps = WPS_NS,
                x = x * 12_700,
                width = width * 12_700,
            );
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let anchor = doc.descendants().find(|node| is_ns(*node, WP_NS, "anchor")).unwrap();
            column_side_wrap(anchor, 400.0, 620.0, 50.0, 500.0, true).unwrap()
        };
        let left = wrap_at(50, 280);
        assert_eq!((left.x, left.y, left.text_start, left.text_end), (50.0, 20.0, 0.0, 40.0));
        assert!(!left.full_width);

        let right = wrap_at(0, 360);
        assert_eq!((right.text_start, right.text_end), (370.0, 400.0));
        assert!(!right.full_width);

        let full = wrap_at(0, 385);
        assert!(full.full_width);
        assert_eq!((full.start, full.end), (20.0, 50.0));
    }

    #[test]
    fn centered_both_sides_wrap_square_with_empty_spacers_uses_side_wrap() {
        let make = |tail_xml: &str| {
            let xml = format!(
                r#"<w:body xmlns:w="{w}" xmlns:wp="{wp}">
                  <w:p><w:r><w:drawing>
                    <wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" behindDoc="0">
                      <wp:positionH relativeFrom="margin"><wp:align>center</wp:align></wp:positionH>
                      <wp:positionV relativeFrom="paragraph"><wp:posOffset>-48260</wp:posOffset></wp:positionV>
                      <wp:extent cx="2901189" cy="2222500"/>
                      <wp:wrapSquare wrapText="bothSides"/>
                    </wp:anchor>
                  </w:drawing></w:r></w:p>
                  {tail_xml}
                </w:body>"#,
                w = crate::xml_util::W_NS,
                wp = WP_NS,
            );
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let anc = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
            column_side_wrap(anc, 450.0, 700.0, 72.0, 595.0, true)
        };
        let wrapped = make("<w:p/><w:p/><w:p><w:r><w:t>After</w:t></w:r></w:p>");
        assert!(wrapped.is_some(), "centered wrapSquare followed by spacer paragraphs must side-wrap");
        let text_adjacent = make("<w:p><w:r><w:t>Inline text beside image</w:t></w:r></w:p>");
        assert!(text_adjacent.is_none(), "centered wrapSquare followed directly by text must not single-side wrap");
    }

    #[test]
    fn anchor_paragraph_before_break_allows_trailing_page_break() {
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{wp}">
              <w:p>
                <w:r><w:drawing><wp:anchor simplePos="0"/></w:drawing></w:r>
                <w:r><w:br w:type="page"/></w:r>
              </w:p>
              <w:p>
                <w:r><w:t>Prefix</w:t></w:r>
                <w:r><w:drawing><wp:anchor simplePos="0"/></w:drawing></w:r>
              </w:p>
            </w:body>"#,
            w = crate::xml_util::W_NS,
            wp = WP_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let paras: Vec<_> = doc.descendants().filter(|n| is_w(*n, "p")).collect();
        let a0 = paras[0].descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let a1 = paras[1].descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        assert!(is_anchor_paragraph_before_break(paras[0], a0));
        assert!(!is_anchor_paragraph_before_break(paras[1], a1));
    }

    #[test]
    fn autofit_textbox_with_stub_extent_resolves_side_wrap_height() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{wp}" xmlns:a="{a}" xmlns:wps="{wps}"><w:body>
  <w:p>
    <w:r><w:drawing>
      <wp:anchor behindDoc="0" simplePos="0">
        <wp:positionH relativeFrom="column"><wp:align>right</wp:align></wp:positionH>
        <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
        <wp:extent cx="2286000" cy="635"/>
        <wp:wrapSquare wrapText="bothSides"/>
        <a:graphic><a:graphicData>
          <wps:wsp>
            <wps:txbx><w:txbxContent>
              <w:p><w:r><w:rPr><w:sz w:val="20"/></w:rPr><w:t>Auto-fit callout text that wraps over multiple lines inside the side box.</w:t></w:r></w:p>
            </w:txbxContent></wps:txbx>
            <wps:bodyPr lIns="91440" rIns="91440" tIns="45720" bIns="45720"><a:spAutoFit/></wps:bodyPr>
          </wps:wsp>
        </a:graphicData></a:graphic>
      </wp:anchor>
    </w:drawing></w:r>
    <w:r><w:t>Main body text flowing to the left of the callout.</w:t></w:r>
  </w:p>
</w:body></w:document>"#,
            w = crate::xml_util::W_NS,
            wp = WP_NS,
            a = A_NS,
            wps = WPS_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let wrap = column_side_wrap(anchor, 468.0, 648.0, 72.0, 612.0, true)
            .expect("autofit textbox with stub cy must resolve side wrap");
        assert!(wrap.end > 24.0, "expected natural height > 24pt, got {}", wrap.end);
        let right_inset = wrap.col_width - wrap.text_end;
        assert!(right_inset > 170.0, "expected right inset near 180pt, got {right_inset}");
    }

    #[test]
    fn centered_both_sides_spacer_counts_wrap_none_only_paragraphs() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{wp}"><w:body>
  <w:p>
    <w:r><w:drawing>
      <wp:anchor behindDoc="0" simplePos="0">
        <wp:positionH relativeFrom="column"><wp:posOffset>1270000</wp:posOffset></wp:positionH>
        <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
        <wp:extent cx="2540000" cy="1270000"/>
        <wp:wrapSquare wrapText="bothSides"/>
      </wp:anchor>
    </w:drawing></w:r>
  </w:p>
  <w:p>
    <w:r><w:drawing>
      <wp:anchor behindDoc="0" simplePos="0">
        <wp:positionH relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionH>
        <wp:positionV relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionV>
        <wp:extent cx="508000" cy="508000"/>
        <wp:wrapNone/>
      </wp:anchor>
    </w:drawing></w:r>
  </w:p>
  <w:p/>
</w:body></w:document>"#,
            w = crate::xml_util::W_NS,
            wp = WP_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let wrap = column_side_wrap(anchor, 468.0, 648.0, 72.0, 612.0, true)
            .expect("wide centered wrapSquare followed by wrapNone-only + blank spacers must resolve");
        assert!(wrap.end >= 99.0);
    }

    #[test]
    fn compressed_line_spacing_keeps_a_horizontal_rule_in_its_paragraph_slot() {
        let w = crate::xml_util::W_NS;
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
                <w:p><w:r><w:drawing><wp:inline>
                    <wp:extent cx="2540000" cy="0"/>
                    <a:graphic><a:graphicData><wps:wsp><wps:spPr>
                        <a:prstGeom prst="line"/>
                    </wps:spPr></wps:wsp></a:graphicData></a:graphic>
                </wp:inline></w:drawing></w:r></w:p>
            </w:body>"#,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let paragraph = child_w(doc.root_element(), "p").unwrap();
        let styles = StyleResolver::new(&std::collections::HashMap::new());
        let mut props = styles.base_ppr();
        props.line_rule = Some("auto".into());
        props.line_val = Some(168.0);
        assert!(oversized_inline_picture_in_exact_line(paragraph, &props));
        props.line_val = Some(240.0);
        assert!(!oversized_inline_picture_in_exact_line(paragraph, &props));
    }

    #[test]
    fn exact_line_keeps_a_tabbed_inline_rule_in_its_paragraph_slot() {
        let w = crate::xml_util::W_NS;
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
                <w:p><w:r><w:tab/></w:r><w:r><w:drawing><wp:inline>
                    <wp:extent cx="2540000" cy="635"/>
                    <a:graphic><a:graphicData><wps:wsp><wps:spPr>
                        <a:prstGeom prst="line"/>
                    </wps:spPr></wps:wsp></a:graphicData></a:graphic>
                </wp:inline></w:drawing></w:r></w:p>
            </w:body>"#,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let paragraph = child_w(doc.root_element(), "p").unwrap();
        let styles = StyleResolver::new(&std::collections::HashMap::new());
        let ordinary = styles.base_ppr();
        let mut exact = ordinary.clone();
        exact.line_val = Some(880.0);
        exact.line_rule = Some("exact".into());
        assert!(oversized_inline_picture_in_exact_line(paragraph, &exact));
        assert!(!oversized_inline_picture_in_exact_line(paragraph, &ordinary));
    }

    #[test]
    fn wide_segmented_inline_rules_use_shaped_tabs() {
        let xml = format!(
            r#"<w:drawing xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:wpg="{WPG_NS}">
                <wp:inline><wp:extent cx="7620000" cy="177800"/><wpg:wgp/></wp:inline>
            </w:drawing>"#,
            W_NS = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(inline_group_rule_width(doc.root_element()), Some(600.0));

        let tall = xml.replace("177800", "381000");
        let doc = roxmltree::Document::parse(&tall).unwrap();
        assert_eq!(inline_group_rule_width(doc.root_element()), None);
    }

    #[test]
    fn tall_side_wrap_leaves_page_sized_exclusion_to_picture_layout() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
                xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
                <wp:positionH relativeFrom="column"><wp:align>left</wp:align></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:align>top</wp:align></wp:positionV>
                <wp:extent cx="3810000" cy="6350000"/>
                <wp:wrapSquare wrapText="bothSides"/>
                <a:graphic><a:graphicData><pic:pic/></a:graphicData></a:graphic>
            </wp:anchor>"#,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(column_side_wrap(doc.root_element(), 300.0, 600.0, 72.0, 444.0, true).is_none());

        let short = xml.replace("6350000", "1270000");
        let doc = roxmltree::Document::parse(&short).unwrap();
        assert!(column_side_wrap(doc.root_element(), 300.0, 600.0, 72.0, 444.0, true)
            .unwrap().full_width);
    }

    #[test]
    fn tall_page_square_reserves_the_band_and_keeps_a_leading_caption() {
        let w = crate::xml_util::W_NS;
        let xml = format!(
            r#"<w:p xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
                xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
                <w:r><w:drawing><wp:anchor distR="127000">
                    <wp:positionH relativeFrom="column"><wp:posOffset>152400</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="page"><wp:posOffset>1143000</wp:posOffset></wp:positionV>
                    <wp:extent cx="3556000" cy="6350000"/>
                    <wp:wrapSquare wrapText="bothSides"/>
                    <a:graphic><a:graphicData><pic:pic/></a:graphicData></a:graphic>
                </wp:anchor></w:drawing><w:t>Figure caption.</w:t></w:r>
            </w:p>"#
        );
        let parse_wrap = |xml: &str| {
            let doc = roxmltree::Document::parse(xml).unwrap();
            let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
            column_side_wrap(anchor, 300.0, 600.0, 72.0, 444.0, true)
        };
        let wrap = parse_wrap(&xml).unwrap();
        assert!(wrap.full_width);
        assert!(wrap.placement("Picture").starts_with("/*NEED:582.0*//*PARA_FLOAT*/"));
        let after_text = xml.replace("<w:r><w:drawing>", "<w:r><w:t>Intro.</w:t><w:drawing>");
        assert_eq!(parse_wrap(&after_text).unwrap().max_need, 0.0);
    }

    #[test]
    fn cropped_tight_picture_keeps_its_authored_rectangular_exclusion() {
        let w = crate::xml_util::W_NS;
        let xml = format!(
            r#"<w:p xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
                xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
                <w:r><w:drawing><wp:anchor behindDoc="1" distR="127000">
                    <wp:positionH relativeFrom="margin"><wp:align>left</wp:align></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>508000</wp:posOffset></wp:positionV>
                    <wp:extent cx="3683000" cy="6350000"/>
                    <wp:wrapTight wrapText="bothSides"><wp:wrapPolygon>
                        <wp:start x="0" y="0"/><wp:lineTo x="21600" y="0"/>
                        <wp:lineTo x="21600" y="21600"/><wp:lineTo x="0" y="21600"/>
                    </wp:wrapPolygon></wp:wrapTight>
                    <a:graphic><a:graphicData><pic:pic><pic:blipFill><a:srcRect t="20000"/>
                    </pic:blipFill></pic:pic></a:graphicData></a:graphic>
                </wp:anchor></w:drawing></w:r>
            </w:p>"#
        );
        let parse_wrap = |xml: &str| {
            let doc = roxmltree::Document::parse(xml).unwrap();
            let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
            column_side_wrap(anchor, 300.0, 600.0, 72.0, 444.0, true)
        };
        let wrap = parse_wrap(&xml).unwrap();
        assert!(wrap.full_width);
        assert_eq!((wrap.x, wrap.start, wrap.end), (0.0, 40.0, 540.0));
        let polygon = xml.replace("x=\"21600\" y=\"21600\"", "x=\"20000\" y=\"21600\"");
        assert!(parse_wrap(&polygon).is_none());
    }

    #[test]
    fn tall_square_picture_reserves_a_band_above_its_caption() {
        let w = crate::xml_util::W_NS;
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:pic="{PIC_NS}">
              <w:p><w:r><w:drawing><wp:anchor distL="76200" distR="76200">
              <wp:positionH relativeFrom="column"><wp:posOffset>63500</wp:posOffset></wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:posOffset>254000</wp:posOffset></wp:positionV>
              <wp:extent cx="3683000" cy="6858000"/>
              <wp:wrapSquare wrapText="bothSides"/><pic:pic/>
              </wp:anchor></w:drawing></w:r><w:r><w:t>Caption</w:t></w:r></w:p></w:body>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let resolve = |height| column_side_wrap(anchor, 300.0, height, 72.0, 444.0, true);
        let band = resolve(600.0).unwrap();
        assert!(band.full_width);
        assert_eq!((band.x, band.start, band.end), (5.0, 20.0, 560.0));
        assert!(band.placement("picture").contains("dc-float-excl:TB:"));
        assert!(resolve(550.0).is_none());
    }

    #[test]
    fn square_wrap_covers_column_after_applying_distances_and_effects() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}" distL="0" distR="0">
              <wp:positionH relativeFrom="column"><wp:posOffset>127000</wp:posOffset></wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:posOffset>254000</wp:posOffset></wp:positionV>
              <wp:extent cx="3556000" cy="1270000"/>
              <wp:wrapSquare wrapText="bothSides" distL="127000">
                <wp:effectExtent l="0" t="12700" r="127000" b="25400"/>
              </wp:wrapSquare>
            </wp:anchor>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let wrap = column_side_wrap(doc.root_element(), 300.0, 600.0, 72.0, 444.0, true)
            .unwrap();
        assert!(wrap.full_width);
        assert_eq!((wrap.x, wrap.y, wrap.start, wrap.end), (10.0, 20.0, 19.0, 122.0));
    }

    #[test]
    fn square_wrap_respects_the_requested_side_when_it_has_no_text_strip() {
        let w = crate::xml_util::W_NS;
        let xml = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}"><w:p><w:r><w:drawing><wp:anchor>
              <wp:positionH relativeFrom="column"><wp:align>left</wp:align></wp:positionH>
              <wp:positionV relativeFrom="margin"><wp:posOffset>254000</wp:posOffset></wp:positionV>
              <wp:extent cx="1270000" cy="1270000"/>
              <wp:wrapSquare wrapText="left"/>
            </wp:anchor></w:drawing></w:r></w:p></w:body>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let wrap = column_side_wrap(anchor, 300.0, 600.0, 72.0, 444.0, true).unwrap();
        assert!(wrap.full_width);
        assert!(matches!(wrap.page_vert, Some(PageVertRef::MarginOffset(20.0))));

        let other_side = xml.replace("wrapText=\"left\"", "wrapText=\"right\"");
        let doc = roxmltree::Document::parse(&other_side).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let wrap = column_side_wrap(anchor, 300.0, 600.0, 72.0, 444.0, true).unwrap();
        assert!(!wrap.full_width);
        assert_eq!((wrap.text_start, wrap.text_end), (100.0, 300.0));
    }

    #[test]
    fn tight_wrap_requires_the_contour_to_block_both_sides() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}">
              <wp:positionH relativeFrom="column"><wp:align>left</wp:align></wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:align>top</wp:align></wp:positionV>
              <wp:extent cx="3810000" cy="1270000"/>
              <wp:wrapTight wrapText="bothSides"><wp:wrapPolygon>
                <wp:start x="0" y="0"/><wp:lineTo x="21600" y="0"/>
                <wp:lineTo x="21600" y="21600"/><wp:lineTo x="0" y="21600"/>
              </wp:wrapPolygon></wp:wrapTight>
            </wp:anchor>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(column_side_wrap(doc.root_element(), 300.0, 600.0, 72.0, 444.0, true)
            .unwrap().full_width);
        let narrower = xml.replace("x=\"21600\"", "x=\"14400\"");
        let doc = roxmltree::Document::parse(&narrower).unwrap();
        assert!(column_side_wrap(doc.root_element(), 300.0, 600.0, 72.0, 444.0, true).is_none());
    }

    #[test]
    fn through_wrap_preserves_gaps_inside_the_contour_bounds() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}">
              <wp:positionH relativeFrom="column"><wp:align>left</wp:align></wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:align>top</wp:align></wp:positionV>
              <wp:extent cx="3810000" cy="1270000"/>
              <wp:wrapThrough wrapText="bothSides"><wp:wrapPolygon>
                <wp:start x="0" y="0"/><wp:lineTo x="21600" y="10800"/>
                <wp:lineTo x="0" y="21600"/>
              </wp:wrapPolygon></wp:wrapThrough>
            </wp:anchor>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(column_side_wrap(doc.root_element(), 300.0, 600.0, 72.0, 444.0, true).is_none());
    }

    #[test]
    fn centered_both_sides_wrap_square_preserves_caption_line_above_image() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{wp}"><w:body>
  <w:p>
    <w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>Caption line above centered graphic</w:t></w:r>
    <w:r><w:drawing>
      <wp:anchor distT="0" distB="0" distL="114300" distR="114300" behindDoc="0" simplePos="0">
        <wp:positionH relativeFrom="column"><wp:posOffset>1987550</wp:posOffset></wp:positionH>
        <wp:positionV relativeFrom="paragraph"><wp:posOffset>110490</wp:posOffset></wp:positionV>
        <wp:extent cx="1884045" cy="2339975"/>
        <wp:wrapSquare wrapText="bothSides"/>
      </wp:anchor>
    </w:drawing></w:r>
  </w:p>
  <w:p/>
  <w:p/>
  <w:p><w:r><w:t>Footer note</w:t></w:r></w:p>
</w:body></w:document>"#,
            w = crate::xml_util::W_NS,
            wp = WP_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let wrap = column_side_wrap(anchor, 720.0, 540.0, 36.0, 792.0, true)
            .expect("centered wrapSquare with caption line and blank spacers must side-wrap");
        assert!((wrap.x - 156.5).abs() < 0.05, "x={}", wrap.x);
        assert!(
            wrap.start >= 14.0,
            "exclusion start must clear the caption line above the image, got {}",
            wrap.start
        );
    }

    #[test]
    fn body_paragraph_wrap_none_separates_margin_from_column() {
        let make_doc = |rel_h: &str, offset_emu: i64| -> String {
            format!(
                r#"<w:document xmlns:w="{w}" xmlns:wp="{WP_NS}"><w:body><w:p><w:r><w:drawing>
                  <wp:anchor behindDoc="0" simplePos="0">
                    <wp:positionH relativeFrom="{rel_h}"><wp:posOffset>{offset_emu}</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
                    <wp:extent cx="1270000" cy="635000"/>
                    <wp:wrapNone/>
                  </wp:anchor>
                </w:drawing></w:r></w:p></w:body></w:document>"#,
                w = crate::xml_util::W_NS,
            )
        };
        let col_xml = make_doc("column", 127_000);
        let col_doc = roxmltree::Document::parse(&col_xml).unwrap();
        let col_anc = col_doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let col_code = body_paragraph_wrap_none(
            col_anc,
            "[Art]",
            100.0,
            240.0,
            54.0,
            595.0,
            false,
        )
        .expect("column anchor must resolve");
        assert!(
            col_code.contains("#place(left, dx: 10.000pt, dy: 0.000pt)"),
            "column-relative anchor must keep local column offset:\n{col_code}"
        );

        let mar_xml = make_doc("margin", 3_606_800);
        let mar_doc = roxmltree::Document::parse(&mar_xml).unwrap();
        let mar_anc = mar_doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let mar_code = body_paragraph_wrap_none(
            mar_anc,
            "[Art]",
            100.0,
            240.0,
            54.0,
            595.0,
            false,
        )
        .expect("margin anchor must resolve");
        assert!(
            mar_code.contains("dx: 338.000pt - _p.x"),
            "margin-relative anchor must subtract here().position().x instead of stacking on column x:\n{mar_code}"
        );

        let mirror_code = body_paragraph_wrap_none(
            mar_anc,
            "[Art]",
            100.0,
            450.0,
            72.0,
            595.0,
            true,
        )
        .expect("mirrored margin anchor must resolve");
        assert!(
            mirror_code.contains("if calc.even(_p.page)") && mirror_code.contains("- _p.x"),
            "mirrored margin anchor must resolve odd/even page margins relative to _p.x:\n{mirror_code}"
        );
    }

    #[test]
    fn wrap_none_uses_relative_size_and_inside_margin() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{WP_NS}"
              xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing">
              <w:body>
                <w:p><w:r><w:drawing><wp:anchor>
                  <wp:positionH relativeFrom="insideMargin"><wp:align>center</wp:align></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
                  <wp:extent cx="1270000" cy="635000"/>
                  <wp:wrapNone/>
                  <wp14:sizeRelH relativeFrom="margin"><wp14:pctWidth>25000</wp14:pctWidth></wp14:sizeRelH>
                  <wp14:sizeRelV relativeFrom="page"><wp14:pctHeight>10%</wp14:pctHeight></wp14:sizeRelV>
                </wp:anchor></w:drawing></w:r></w:p>
                <w:sectPr><w:pgSz w:w="12000" w:h="16000"/>
                  <w:pgMar w:left="1000" w:right="1400" w:top="1200" w:bottom="1200"/>
                </w:sectPr>
              </w:body>
            </w:document>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|node| is_ns(*node, WP_NS, "anchor")).unwrap();
        let output = body_paragraph_wrap_none(anchor, "#rect(width: 100pt, height: 50pt)", 100.0,
            480.0, 50.0, 600.0, true).unwrap();
        assert!(output.contains("if calc.even(_p.page) { 515.000pt } else { -35.000pt }"));
        assert!(output.contains("x: 120.000000%, y: 160.000000%"));
    }

    #[test]
    fn paragraph_picture_place_handles_margin_page_and_indented_column() {
        let make_anchor = |rel_h: &str, body_h: &str| -> String {
            format!(
                r#"<wp:anchor xmlns:wp="{WP_NS}" behindDoc="0" simplePos="0">
                  <wp:positionH relativeFrom="{rel_h}">{body_h}</wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
                  <wp:extent cx="1270000" cy="635000"/>
                  <wp:wrapNone/>
                </wp:anchor>"#
            )
        };

        // 1. Margin anchor inside a multi-column section resolves against page margin via p.x.
        let mar_xml = make_anchor("margin", "<wp:posOffset>3606800</wp:posOffset>");
        let mar_doc = roxmltree::Document::parse(&mar_xml).unwrap();
        let mar_code = paragraph_picture_place(
            mar_doc.root_element(),
            "#image(\"a.png\")",
            100.0,
            54.0,
            54.0,
            595.3,
            234.0,
            false,
            false,
            18.0,
            12.5,
        )
        .expect("margin anchor must resolve");
        assert!(
            mar_code.contains("dx: 338.000pt - p.x, dy: 12.50pt"),
            "margin anchor must place relative to page margin:\n{mar_code}"
        );

        // 2. Page anchor resolves against physical page origin 0pt.
        let page_xml = make_anchor("page", "<wp:align>right</wp:align>");
        let page_doc = roxmltree::Document::parse(&page_xml).unwrap();
        let page_code = paragraph_picture_place(
            page_doc.root_element(),
            "#image(\"a.png\")",
            100.0,
            54.0,
            54.0,
            595.3,
            234.0,
            false,
            false,
            0.0,
            0.0,
        )
        .expect("page anchor must resolve");
        assert!(
            page_code.contains("dx: 495.300pt - p.x"),
            "right-aligned page anchor must subtract image width from page width:\n{page_code}"
        );

        // 3. Column anchor strips paragraph left indent so offset starts from column edge.
        let col_xml = make_anchor("column", "<wp:posOffset>254000</wp:posOffset>");
        let col_doc = roxmltree::Document::parse(&col_xml).unwrap();
        let col_code = paragraph_picture_place(
            col_doc.root_element(),
            "#image(\"a.png\")",
            100.0,
            54.0,
            54.0,
            595.3,
            234.0,
            false,
            false,
            18.0,
            4.0,
        )
        .expect("column anchor must resolve");
        assert!(
            col_code.contains("dx: 2.00pt, dy: 4.00pt"),
            "column anchor must subtract paragraph left indent (20pt - 18pt = 2pt):\n{col_code}"
        );

        let first_column_code = paragraph_picture_place(
            col_doc.root_element(),
            "#image(\"a.png\")",
            100.0,
            54.0,
            72.0,
            600.0,
            474.0,
            true,
            true,
            0.0,
            -8.0,
        )
        .expect("single-column anchor must resolve");
        assert!(first_column_code.contains("if calc.even(p.page) { 92.000pt } else { 74.000pt }"));
        assert!(first_column_code.contains(" - p.x, dy: -8.00pt"));
    }

    #[test]
    fn body_paragraph_wrap_none_after_page_break_keeps_anchor_on_post_break_page() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:wps="{WPS_NS}">
              <w:body>
                <w:p>
                  <w:r><w:br w:type="page"/></w:r>
                  <w:r><w:drawing><wp:anchor behindDoc="0" simplePos="0">
                    <wp:positionH relativeFrom="column"><wp:posOffset>38100</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>1809750</wp:posOffset></wp:positionV>
                    <wp:extent cx="5943600" cy="3429000"/>
                    <wp:wrapNone/>
                  </wp:anchor></w:drawing></w:r>
                  <w:r><w:br w:type="page"/></w:r>
                </w:p>
              </w:body>
            </w:document>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anc = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let code = body_paragraph_wrap_none(anc, "[TOC]", 468.0, 432.0, 90.0, 612.0, false)
            .expect("post-break anchor must resolve");
        assert!(
            code.starts_with("#[#box(width: 0pt, height: 0pt)[#place(top + left"),
            "post-break anchor must wrap in content block so trailing pagebreak cannot hoist it to page 1:\n{code}"
        );
        assert!(
            !code.contains("/*PARA_FLOAT*/"),
            "post-break anchor must not use PARA_FLOAT:\n{code}"
        );
    }

    #[test]
    fn non_overlapping_anchors_share_rows_before_moving_down() {
        let a = AnchoredRect { x: 0.0, y: 0.0, w: 80.0, h: 60.0, overlap: false };
        let b = AnchoredRect { y: 20.0, ..a }.pack(&[a], 210.0);
        assert_eq!((b.x, b.y), (80.0, 20.0));
        let c = a.pack(&[a, b], 210.0);
        assert_eq!((c.x, c.y), (0.0, 60.0));
        let d = AnchoredRect { overlap: true, ..a };
        assert_eq!(d.pack(&[d], 210.0).x, 0.0);
        assert_eq!(d.pack(&[a], 210.0).x, 80.0);
        let right = AnchoredRect { x: 130.0, ..a };
        assert_eq!(right.pack(&[right], 210.0).x, 50.0);
    }

    #[test]
    fn paired_opposite_side_wraps_emit_table_spacer_barrier() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{WP_NS}">
              <w:body>
                <w:p>
                  <w:r><w:t>DOI: 10.1234/example</w:t></w:r>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="114300" distR="114300" behindDoc="0" simplePos="0">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>222885</wp:posOffset></wp:positionV>
                    <wp:extent cx="3429000" cy="2200000"/>
                    <wp:wrapSquare wrapText="bothSides"/>
                  </wp:anchor></w:drawing></w:r>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="114300" distR="114300" behindDoc="0" simplePos="0">
                    <wp:positionH relativeFrom="column"><wp:posOffset>3556000</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>222885</wp:posOffset></wp:positionV>
                    <wp:extent cx="2540000" cy="2200000"/>
                    <wp:wrapSquare wrapText="bothSides"/>
                  </wp:anchor></w:drawing></w:r>
                </w:p>
              </w:body>
            </w:document>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anc = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let wrap = column_side_wrap(anc, 480.0, 700.0, 54.0, 595.0, true)
            .expect("paired opposite side wraps must produce full-width wrap");
        assert!(wrap.full_width, "paired wraps must promote to full_width");
        assert!(wrap.spacer_barrier, "paired wraps below anchor text must emit spacer barrier");
        let placed = wrap.placement("[Box]");
        assert!(
            placed.contains("dc-float-excl:TB:") && placed.contains("dc-tbl-excl:S:"),
            "paired opposite wraps must emit both TB exclusion and table spacer barrier:\n{placed}"
        );
    }

    #[test]
    fn paragraph_wrapped_none_shapes_include_their_stacking_order() {
        let xml = format!(
            r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}"><w:p><w:r><w:drawing>
                <wp:anchor relativeHeight="37" behindDoc="0">
                  <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
                  <wp:wrapNone/>
                </wp:anchor>
            </w:drawing></w:r></w:p></w:body>"#,
            crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|node| is_ns(*node, WP_NS, "anchor")).unwrap();
        let code = body_paragraph_wrap_none(anchor, "[Shape]", 20.0, 450.0, 72.0, 612.0, false)
            .unwrap();
        let float = code.strip_prefix("/*PARA_FLOAT*/").unwrap();
        let (key, body) = split_z_prefix(float);
        assert_eq!(key, Some((1, 37)));
        assert!(body.ends_with("[[Shape]]"));
    }

    #[test]
    fn anchor_only_textbox_wrap_none_subtracts_effective_space_before() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:wps="{WPS_NS}">
              <w:body>
                <w:p><w:pPr><w:spacing w:after="120"/></w:pPr><w:r><w:t>Prev</w:t></w:r></w:p>
                <w:p>
                  <w:pPr><w:spacing w:before="480"/></w:pPr>
                  <w:r><w:drawing><wp:anchor behindDoc="0" simplePos="0">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>381000</wp:posOffset></wp:positionV>
                    <wp:extent cx="2540000" cy="1270000"/>
                    <wp:wrapNone/>
                    <wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:t>Note</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp>
                  </wp:anchor></w:drawing></w:r>
                </w:p>
              </w:body>
            </w:document>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anc = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let code = body_paragraph_wrap_none(anc, "[Note]", 200.0, 450.0, 72.0, 612.0, false)
            .expect("textbox anchor must resolve");
        // posOffset=30pt minus eff_before (24pt - 6pt = 18pt) => dy = 12.000pt.
        assert!(
            code.contains("12.000pt"),
            "anchor-only textbox wrapNone must subtract effective space_before (30 - 18 = 12pt):\n{code}"
        );
    }

    #[test]
    fn place_group_on_page_axis_supports_margin_relative_axes() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}" behindDoc="0" simplePos="0">
              <wp:positionH relativeFrom="margin"><wp:posOffset>1270000</wp:posOffset></wp:positionH>
              <wp:positionV relativeFrom="margin"><wp:posOffset>2540000</wp:posOffset></wp:positionV>
              <wp:extent cx="2540000" cy="1270000"/>
              <wp:wrapSquare wrapText="bothSides"/>
            </wp:anchor>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let code = place_group_on_page_axis(doc.root_element(), "[Group]", (100.0, 200.0))
            .expect("margin-relative group must resolve");
        assert!(
            code.contains("dx: (if type(page.margin) == dictionary { page.margin.left } else { page.margin }).length + 100.00pt - p.x")
                && code.contains("dy: (if type(page.margin) == dictionary { page.margin.top } else { page.margin }).length + 200.00pt - p.y"),
            "margin-relative group axes must offset from page.margin lengths:\n{code}"
        );
    }

    #[test]
    fn wide_page_relative_top_bottom_picture_keeps_its_caption_with_the_band() {
        let xml = format!(
            r#"<w:body xmlns:w="{}" xmlns:wp="{WP_NS}"
                   xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
                <w:p><w:r><w:drawing><wp:anchor behindDoc="0" distT="25400">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="margin"><wp:posOffset>254000</wp:posOffset></wp:positionV>
                    <wp:extent cx="5715000" cy="5080000"/>
                    <wp:wrapTopAndBottom/><pic:pic/>
                </wp:anchor></w:drawing></w:r>
                <w:r><w:t>Figure caption</w:t></w:r></w:p>
            </w:body>"#,
            crate::xml_util::W_NS,
        );
        let placement = |xml: &str| {
            let doc = roxmltree::Document::parse(xml).unwrap();
            let anchor = doc.descendants().find(|node| is_ns(*node, WP_NS, "anchor")).unwrap();
            assert!(column_side_wrap(anchor, 450.0, 650.0, 72.0, 594.0, true).is_none());
            column_top_bottom_wrap(anchor, (450.0, 400.0), (450.0, 650.0), 72.0, 594.0, 0.0, 0.0)
                .unwrap().placement("[Picture]")
        };
        assert!(placement(&xml).starts_with("/*NEED:632.0*/"));
        assert!(!placement(&xml.replace("behindDoc=\"0\"", "behindDoc=\"1\""))
            .starts_with("/*NEED:"));
    }

    #[test]
    fn wrap_top_bottom_line_relative_with_prior_text_clears_only_first_line() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <w:body>
                <w:p>
                  <w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>1.2 Overview of the methodology and data processing workflow used in this report</w:t></w:r>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" behindDoc="0" simplePos="0">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="line"><wp:posOffset>254000</wp:posOffset></wp:positionV>
                    <wp:extent cx="5080000" cy="2540000"/>
                    <wp:wrapTopAndBottom/>
                    <pic:pic/>
                  </wp:anchor></w:drawing></w:r>
                  <w:r><w:t> continuation text after image</w:t></w:r>
                </w:p>
              </w:body>
            </w:document>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anc = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let wrap = column_side_wrap(anc, 468.0, 700.0, 72.0, 612.0, true)
            .expect("line-relative wrapTopAndBottom with prior text must resolve");
        assert!(wrap.full_width);
        // 1 prior line (~13.2pt) + 20pt posOffset => ~33pt (not ~46pt from overestimating 2 lines).
        assert!(
            wrap.y > 25.0 && wrap.y < 40.0,
            "expected ~1-line offset (~33pt), got y={}",
            wrap.y
        );
    }

    #[test]
    fn behind_doc_wrap_through_and_anchor_only_wrap_tight_emit_side_wraps() {
        let xml = format!(
            r#"<w:document xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <w:body>
                <w:p>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="114300" distR="114300" behindDoc="1" simplePos="0">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
                    <wp:extent cx="1905000" cy="2540000"/>
                    <wp:wrapTight wrapText="bothSides"><wp:wrapPolygon edited="0">
                      <wp:start x="0" y="0"/><wp:lineTo x="0" y="21600"/><wp:lineTo x="18000" y="21600"/><wp:lineTo x="21600" y="0"/><wp:lineTo x="0" y="0"/>
                    </wp:wrapPolygon></wp:wrapTight>
                    <pic:pic/>
                  </wp:anchor></w:drawing></w:r>
                </w:p>
                <w:p>
                  <w:r><w:t>Legacy wrapThrough behindDoc text</w:t></w:r>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="114300" distR="114300" behindDoc="1" simplePos="0">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
                    <wp:extent cx="1905000" cy="2540000"/>
                    <wp:wrapThrough wrapText="bothSides"><wp:wrapPolygon edited="0">
                      <wp:start x="0" y="0"/><wp:lineTo x="0" y="21600"/><wp:lineTo x="18000" y="21600"/><wp:lineTo x="18000" y="0"/><wp:lineTo x="0" y="0"/>
                    </wp:wrapPolygon></wp:wrapThrough>
                  </wp:anchor></w:drawing></w:r>
                </w:p>
              </w:body>
            </w:document>"#,
            w = crate::xml_util::W_NS,
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let ancs: Vec<_> = doc.descendants().filter(|n| is_ns(*n, WP_NS, "anchor")).collect();
        assert!(
            column_side_wrap(ancs[0], 450.0, 700.0, 72.0, 612.0, true).is_some(),
            "anchor-only behindDoc wrapTight pic must not defer away from side-wrap"
        );
        assert!(
            column_side_wrap(ancs[1], 450.0, 700.0, 72.0, 612.0, false).is_some(),
            "legacy behindDoc wrapThrough with non-trivial polygon must side-wrap"
        );
    }
}

pub(super) fn round_drawing_y(body: &str) -> String {
    // Match the hundredth-point positions used in Word's PDF drawing output.
    // Typst's move keeps the original space occupied by the drawing.
    format!(
        "#context {{ let y = here().position().y; \
         move(dy: calc.round(y / 0.01pt) * 0.01pt - y)[{body}] }}"
    )
}

const TWIP_PT: f64 = 1.0 / 20.0;

pub(super) fn textbox_top_gap(paragraph: Node, styles: &StyleResolver, auto_fit_line: bool) -> f64 {
    let props = styles.resolve_paragraph(paragraph, None, None);
    if props.line_rule.as_deref().unwrap_or("auto") != "auto" {
        return 0.0;
    }
    // Auto-fit uses the font's single-line ascent for the baseline. The
    // paragraph's line-spacing multiplier applies to the frame's height.
    let multiplier = if auto_fit_line {
        1.0
    } else {
        props.line_val.unwrap_or(240.0) / 240.0
    };
    let ascents = |format: &RPr| {
        let font = get_font_metrics(Some(&format.font), format.bold, format.italic);
        // Use the Windows ascent and external leading for the compatible first line.
        let line_gap =
            (font.word_single_ratio - font.win_ascent_ratio - font.win_descent_ratio).max(0.0);
        let word = (font.win_ascent_ratio + line_gap * multiplier) * format.size_pt;
        (font.ascent_ratio * format.size_pt, word)
    };
    let (mut native, mut word) = ascents(props.p_mark_rpr.as_ref().unwrap_or(&props.rpr));
    for run in paragraph
        .children()
        .filter(|node| is_w(*node, "r") && child_w(*node, "t").is_some())
    {
        let format = styles.resolve_run(run, &props.rpr);
        if !format.vanish {
            let (native_run, word_run) = ascents(&format);
            native = native.max(native_run);
            word = word.max(word_run);
        }
    }
    if auto_fit_line {
        word = (word / TWIP_PT).round() * TWIP_PT;
    }
    (word - native).max(0.0)
}

#[derive(Clone, Copy)]
pub(super) struct CenteredFrame {
    pub width: f64,
    pub x: f64,
    pub y: f64,
    pub clearance: f64,
}

/// A centered square-wrapped shape on an otherwise empty paragraph can carry
/// a cached extent from a different page orientation. The relative width
/// includes the effect extents, while spAutoFit leaves height to the text.
pub(super) fn centered_autofit_frame(
    anchor: Node, column: f64, page: f64, styles: &StyleResolver,
) -> Option<CenteredFrame> {
    let para = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    let horizontal = child_ns(anchor, WP_NS, "positionH")?;
    let vertical = child_ns(anchor, WP_NS, "positionV")?;
    if matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || !matches!(horizontal.attribute("relativeFrom"), Some("column" | "margin"))
        || child_ns(horizontal, WP_NS, "align")?.text()?.trim() != "center"
        || vertical.attribute("relativeFrom")? != "paragraph"
        || !is_anchor_only_paragraph(para)
        || para.descendants().filter(|n| is_ns(*n, WP_NS, "anchor")).nth(1).is_some()
    {
        return None;
    }
    let wrap = child_ns(anchor, WP_NS, "wrapSquare")?;
    let size = child_ns(anchor, WP14_NS, "sizeRelH")?;
    let base = match size.attribute("relativeFrom")? {
        "margin" => column,
        "page" => page,
        _ => return None,
    };
    let outer = base * drawing_percentage(child_ns(size, WP14_NS, "pctWidth")?.text()?)?;
    let effect = child_ns(wrap, WP_NS, "effectExtent")
        .or_else(|| child_ns(anchor, WP_NS, "effectExtent"));
    let edge = |key| effect.and_then(|n| n.attribute(key))
        .and_then(|s| s.parse::<i64>().ok()).unwrap_or(0) as f64 / 12700.0;
    let width = outer - edge("l") - edge("r");
    let offset = child_ns(vertical, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?;
    if !(width > 0.0 && outer > 0.0 && outer <= column) || offset < 0 {
        return None;
    }
    let x = (column - outer) / 2.0 + edge("l");
    let y = offset as f64 / 12700.0 - textbox_top_gap(para, styles, false);
    let clearance = rectangular_wrap_clearance(anchor, wrap, "distB", "b");
    Some(CenteredFrame { width, x, y: y.max(0.0), clearance })
}

pub(super) fn is_single_line_caption(paragraph: Node, styles: &StyleResolver) -> bool {
    let props = styles.resolve_paragraph(paragraph, None, None);
    matches!(props.align.as_str(), "left" | "start")
        && props.num_id.unwrap_or(0) <= 0
        && props.borders.is_empty()
        && !props.page_break_before
        && props.line_rule.as_deref().unwrap_or("auto") == "auto"
        && props.line_val.unwrap_or(240.0) >= 240.0
        && paragraph.children().filter(Node::is_element).all(|child| {
            is_w(child, "pPr")
                || (is_w(child, "r")
                    && child
                        .children()
                        .filter(Node::is_element)
                        .all(|item| is_w(item, "rPr") || is_w(item, "t")))
        })
        && paragraph
            .children()
            .filter_map(|run| child_w(run, "t"))
            .any(|text| text.text().is_some_and(|value| !value.trim().is_empty()))
}

pub(super) fn autofit_caption(
    text: &str,
    paint: &[String],
    insets: [f64; 4],
    stroke_pt: f64,
    compatible_gap: Option<f64>,
) -> String {
    let [left, right, top, bottom] = insets;
    let pad_x = left + right + stroke_pt;
    let pad_y = top + bottom + stroke_pt;
    // The outlined textbox's text inset includes at least half a
    // 96-DPI pixel. Its frame dimensions still use the actual stroke width.
    let outline_inset = if stroke_pt > 0.0 {
        stroke_pt.max(72.0 / 96.0) / 2.0
    } else {
        0.0
    };
    let left_edge = left + outline_inset;
    let text_box = "box(width: size.width, height: size.height, words)";
    let text_box = if let Some(gap) = compatible_gap {
        // Snap the text region's origin on the page before applying the ascent.
        format!(
            "[#context {{ let y = here().position().y; \
             place(top + left, dy: twip(y) - y + {gap:.4}pt, {text_box}) }}]"
        )
    } else {
        text_box.to_string()
    };
    let top_edge = top + compatible_gap.map_or(stroke_pt / 2.0, |_| outline_inset);
    let mut args = vec![
        format!("width: twip(size.width + {pad_x:.4}pt)"),
        format!("height: twip(size.height + {pad_y:.4}pt)"),
    ];
    args.extend_from_slice(paint);
    // Lay out the text at its measured width inside the snapped frame. This
    // keeps the last word on the same line when the frame rounds down.
    format!(
        "#context {{ let words = [{text}]; let size = measure(words); \
         let twip(x) = calc.round(x / {TWIP_PT}pt) * {TWIP_PT}pt; \
         box({}, place(top + left, dx: {left_edge:.4}pt, dy: {top_edge:.4}pt, \
         {text_box})) }}",
        args.join(", ")
    )
}
