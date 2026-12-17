//! Balance compact, continuous Word sections before returning to the page flow.
use super::{DocxToTypstCompiler, FieldState, SectCfg, attr_w, child_w, is_w, iter_text};
use crate::styles::StyleResolver;
use crate::xml_util::{WP_NS, child_ns};
use roxmltree::Node;
use std::collections::HashMap;

/// A page-positioned picture clears the source column when its wrap bounds
/// are outside that column (ECMA-376 Part 1, positionH and wrapTopAndBottom).
pub(super) fn outside_column_picture(
    anchor: Node,
    (left, right): (f64, f64),
    (width, height): (f64, f64),
    page_width: f64,
    available_height: f64,
) -> Option<(f64, f64)> {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        return None;
    }
    let wrap = child_ns(anchor, WP_NS, "wrapTopAndBottom")?;
    let offset = |tag, origin| {
        let position = child_ns(anchor, WP_NS, tag)?;
        if position.attribute("relativeFrom") != Some(origin) {
            return None;
        }
        let emu: i64 = child_ns(position, WP_NS, "posOffset")?.text()?.trim().parse().ok()?;
        Some(emu as f64 / 12_700.0)
    };
    let x = offset("positionH", "page")?;
    let y = offset("positionV", "paragraph")?;
    let effects = child_ns(wrap, WP_NS, "effectExtent")
        .or_else(|| child_ns(anchor, WP_NS, "effectExtent"));
    let clearance = |distance, effect| {
        let distance = wrap.attribute(distance).or_else(|| anchor.attribute(distance))
            .and_then(|value| value.parse::<f64>().ok()).unwrap_or(0.0);
        let effect = effects.and_then(|extent| extent.attribute(effect))
            .and_then(|value| value.parse::<f64>().ok()).unwrap_or(0.0);
        (distance + effect).max(0.0) / 12_700.0
    };
    (x >= 0.0 && x + width <= page_width && y >= 0.0 && y + height <= available_height
        && (x - clearance("distL", "l") >= right || x + width + clearance("distR", "r") <= left))
        .then_some((x, y))
}

fn plain_paragraph(p: Node) -> bool {
    is_w(p, "p")
        && p.children().filter(Node::is_element).all(|child| {
            is_w(child, "pPr")
                || (is_w(child, "r")
                    && child.children().filter(Node::is_element).all(|n| {
                        is_w(n, "rPr")
                            || is_w(n, "t")
                            || (is_w(n, "br")
                                && matches!(attr_w(n, "type"), None | Some("textWrapping")))
                    }))
        })
        && child_w(p, "pPr").is_none_or(|pr| {
            ["pageBreakBefore", "pBdr", "framePr"]
                .into_iter()
                .all(|key| child_w(pr, key).is_none())
        })
}

fn soft_break_groups(p: Node) -> usize {
    let mut groups = 1;
    let mut breaks = 0;
    for n in p
        .children()
        .filter(|n| is_w(*n, "r"))
        .flat_map(|run| run.children())
    {
        if is_w(n, "br") {
            breaks += 1;
        } else if is_w(n, "t") && n.text().is_some_and(|text| !text.trim().is_empty()) {
            groups += usize::from(breaks >= 2);
            breaks = 0;
        }
    }
    groups
}

fn estimated_paragraph_min_height(paragraph: Node) -> f64 {
    let mut size_pt = None;
    for node in paragraph.descendants() {
        if is_w(node, "sz")
            && let Some(val) = attr_w(node, "val").and_then(|s| s.parse::<f64>().ok())
        {
            size_pt = Some(val / 2.0);
            break;
        }
    }
    let font_pt = size_pt.unwrap_or(11.0);
    let spacing = child_w(paragraph, "pPr").and_then(|pr| child_w(pr, "spacing"));
    let before = spacing
        .and_then(|sp| attr_w(sp, "before"))
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0)
        / 20.0;
    let after = spacing
        .and_then(|sp| attr_w(sp, "after"))
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0)
        / 20.0;
    before + after + font_pt * 1.15
}

fn estimated_table_min_height(table: Node) -> f64 {
    let mut total = 0.0;
    for row in table.children().filter(|n| is_w(*n, "tr")) {
        let fixed = child_w(row, "trPr")
            .and_then(|pr| child_w(pr, "trHeight"))
            .and_then(|h| attr_w(h, "val"))
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| *v > 0.0)
            .map(|v| v / 20.0);
        if let Some(h) = fixed {
            total += h;
        } else {
            let max_cell = row
                .children()
                .filter(|n| is_w(*n, "tc"))
                .map(|cell| {
                    cell.children()
                        .filter(|n| is_w(*n, "p"))
                        .map(estimated_paragraph_min_height)
                        .sum::<f64>()
                })
                .fold(0.0_f64, f64::max);
            total += max_cell.max(11.0);
        }
    }
    total
}

fn previous_section_fits_bottom_anchored_cover(first: Node, previous: &SectCfg) -> bool {
    let mut prev_elements: Vec<Node> = Vec::new();
    let mut saw_previous_end = false;
    for prev in first.prev_siblings().skip(1).filter(Node::is_element) {
        let is_sect_carrier = is_w(prev, "p")
            && child_w(prev, "pPr")
                .and_then(|pr| child_w(pr, "sectPr"))
                .is_some();
        if is_sect_carrier {
            if saw_previous_end {
                break;
            }
            saw_previous_end = true;
        }
        prev_elements.push(prev);
    }
    prev_elements.reverse();

    let mut has_bottom_tbl = false;
    let mut after_column_break = false;
    let mut trailing_height = 0.0;
    for el in prev_elements {
        if !after_column_break {
            if is_w(el, "tbl")
                && child_w(el, "tblPr")
                    .and_then(|pr| child_w(pr, "tblpPr"))
                    .is_some_and(|anc| attr_w(anc, "tblpYSpec") == Some("bottom"))
            {
                has_bottom_tbl = true;
            }
            if el
                .descendants()
                .any(|n| is_w(n, "br") && attr_w(n, "type") == Some("column"))
            {
                after_column_break = true;
            }
            continue;
        }
        if is_w(el, "tbl") {
            trailing_height += estimated_table_min_height(el);
        } else if is_w(el, "p") {
            trailing_height += estimated_paragraph_min_height(el);
        }
    }
    let avail_h = (previous.height_pt - previous.margin_top - previous.margin_bottom).max(0.0);
    has_bottom_tbl && after_column_break && trailing_height > 0.0 && trailing_height <= avail_h
}

pub(super) fn section_opening_page_break(
    elements: &[Node],
    previous: &SectCfg,
    following: &SectCfg,
    styles: &crate::styles::StyleResolver,
) -> Option<roxmltree::NodeId> {
    if following.break_type != "continuous"
        || following.title_pg
        || following.page_start.is_some()
    {
        return None;
    }
    let changes_running_story = ["default", "even"].into_iter().any(|kind| {
        (kind == "default" || styles.settings.even_and_odd_headers)
            && (previous.headers.get(kind) != following.headers.get(kind)
                || previous.footers.get(kind) != following.footers.get(kind))
    });
    if !changes_running_story {
        return None;
    }
    let first = elements.first().filter(|p| is_w(**p, "p"))?;
    if previous.cols_num == 1 && following.cols_num == 1 {
        return (!iter_text(*first).trim().is_empty()
            && styles.resolve_paragraph(*first, None, None).page_break_before)
            .then_some(first.id());
    }
    // ECMA-376 §17.6.10: an unequal-column cover strip anchored to the page
    // bottom (via a `tblpYSpec="bottom"` floating table) occupies the full sheet
    // height, so a following continuous equal-column section that changes
    // running headers/footers starts on a fresh page and owns its running
    // headers, footers, and header-expanded top margin.
    let previous_unequal = previous.cols_num > 1 && previous.col_defs.len() > 1 && {
        let min_w = previous
            .col_defs
            .iter()
            .map(|(w, _)| *w)
            .fold(f64::INFINITY, f64::min);
        let max_w = previous
            .col_defs
            .iter()
            .map(|(w, _)| *w)
            .fold(0.0_f64, f64::max);
        max_w - min_w > 12.0
    };
    if previous_unequal
        && following.cols_num > 1
        && following.col_defs.is_empty()
        && (previous.width_pt - following.width_pt).abs() < 0.5
        && (previous.height_pt - following.height_pt).abs() < 0.5
        && previous_section_fits_bottom_anchored_cover(*first, previous)
    {
        return Some(first.id());
    }
    None
}

/// A continuous section that opens with a bare explicit page break paragraph
/// (`<w:p><w:r><w:br w:type="page"/></w:r></w:p>`) starts a fresh page
/// with the new section's running stories and numbering (ECMA-376 §17.6.10).
pub(super) fn section_opening_bare_page_break(
    elements: &[Node],
    previous: &SectCfg,
    following: &SectCfg,
    styles: &crate::styles::StyleResolver,
) -> bool {
    if following.break_type != "continuous"
        || following.title_pg
        || following.cols_num != 1
        || elements.len() < 2
    {
        return false;
    }
    let changes_running_story = ["default", "even"].into_iter().any(|kind| {
        (kind == "default" || styles.settings.even_and_odd_headers)
            && (previous.headers.get(kind) != following.headers.get(kind)
                || previous.footers.get(kind) != following.footers.get(kind))
    });
    if !changes_running_story
        && following.page_start.is_none()
        && following.page_number_format == previous.page_number_format
    {
        return false;
    }
    let Some(&first) = elements.first().filter(|p| is_w(**p, "p")) else {
        return false;
    };
    let mut saw_page_break = false;
    for child in first.children().filter(Node::is_element) {
        if is_w(child, "pPr")
            || is_w(child, "bookmarkStart")
            || is_w(child, "bookmarkEnd")
        {
            continue;
        }
        if !is_w(child, "r") {
            return false;
        }
        for item in child.children().filter(Node::is_element) {
            if is_w(item, "rPr") {
                continue;
            }
            if is_w(item, "br") && attr_w(item, "type") == Some("page") && !saw_page_break {
                saw_page_break = true;
                continue;
            }
            return false;
        }
    }
    saw_page_break
}

/// Only a break in the body story can change the active page settings.
pub(super) fn has_story_page_break(elements: &[Node], styles: &crate::styles::StyleResolver) -> bool {
    for &element in elements {
        if is_w(element, "p") && styles.resolve_paragraph(element, None, None).page_break_before {
            return true;
        }
        if let Some(mark) = element.descendants().find(|&n| {
            is_w(n, "br") && attr_w(n, "type") == Some("page")
        }) {
            return is_w(element, "p") && mark.ancestors().find(|&n| is_w(n, "p")) == Some(element);
        }
        if element.descendants().any(|n| n != element && is_w(n, "p")
            && styles.resolve_paragraph(n, None, None).page_break_before) {
            return false;
        }
    }
    false
}

pub(super) fn split_running_page(source: &str) -> Option<(&str, &str)> {
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        if super::explicit_page_break(line.trim()) {
            let shared = source[..offset].trim_end();
            let running = source[offset + line.len()..].trim_start();
            return (!shared.is_empty() && !running.is_empty()).then_some((shared, running));
        }
        offset += line.len();
    }
    None
}

/// The opening table occupies the full text strip before the first columns.
pub(super) fn opening_page_table_offset(
    elements: &[Node],
    cfg: &SectCfg,
    page_top: f64,
) -> Option<f64> {
    let [table] = elements else { return None; };
    if cfg.cols_num != 1 || !is_w(*table, "tbl") || !crate::tables::body_story_table(*table) {
        return None;
    }
    let properties = child_w(*table, "tblPr")?;
    let anchor = child_w(properties, "tblpPr")?;
    if attr_w(anchor, "vertAnchor") != Some("page")
        || attr_w(anchor, "horzAnchor") != Some("margin")
        || attr_w(anchor, "tblpXSpec").is_some()
        || attr_w(anchor, "tblpYSpec").is_some()
        || super::int_attr(Some(anchor), "tblpX").unwrap_or(0) != 0
        || attr_w(child_w(properties, "tblLayout")?, "type") != Some("fixed")
        || attr_w(child_w(properties, "tblW")?, "type") != Some("dxa")
        || ["tblInd", "jc"].into_iter().any(|name| child_w(properties, name).is_some())
    {
        return None;
    }
    let body_width = cfg.width_pt - cfg.margin_left - cfg.margin_right;
    let width = crate::tables::page_float_preferred_width(*table, body_width)?;
    let right_distance = super::int_attr(Some(anchor), "rightFromText").unwrap_or(0).max(0) as f64 / 20.0;
    let y = (super::int_attr(Some(anchor), "tblpY")? as f64 - 1.0) / 20.0;
    // Preserve a breakable table when it needs more than the first sheet.
    // The prefix advances only the first fragment to its page coordinate.
    (width > 0.0 && width + right_distance >= body_width
        && y > page_top && y < cfg.height_pt - cfg.margin_bottom)
        .then_some(y - page_top)
}

fn column_backdrop(node: Node) -> bool {
    super::is_ns(node, super::WP_NS, "anchor")
        && matches!(node.attribute("behindDoc"), Some("1" | "true" | "on"))
        && super::child_ns(node, super::WP_NS, "wrapNone").is_some()
        && super::child_ns(node, super::WP_NS, "positionV")
            .is_some_and(|axis| axis.attribute("relativeFrom") == Some("page"))
}

fn blank_column_tail(paragraph: Node) -> bool {
    is_w(paragraph, "p")
        && child_w(paragraph, "pPr").is_none_or(|pr| {
            ["pageBreakBefore", "numPr", "pBdr", "shd", "framePr"].into_iter()
                .all(|key| child_w(pr, key).is_none())
        })
        && paragraph.children().filter(Node::is_element).all(|child| {
            is_w(child, "pPr")
                || (is_w(child, "r") && child.children().filter(Node::is_element).all(|node| {
                    is_w(node, "rPr")
                        || (is_w(node, "t") && node.text().is_none_or(|value| value.trim().is_empty()))
                        || (is_w(node, "br") && attr_w(node, "type") == Some("column"))
                        || (is_w(node, "drawing") && node.children().any(column_backdrop))
                }))
        })
}

fn page_float_has_inline_content(table: Node, allow_nested_table: bool) -> bool {
    !table.descendants().skip(1).any(|node| {
        (!allow_nested_table && is_w(node, "tbl"))
            || ["footnoteReference", "endnoteReference", "fldChar", "fldSimple", "txbxContent"]
                .into_iter()
                .any(|name| is_w(node, name))
            || super::is_ns(node, super::WP_NS, "anchor")
    })
}

#[derive(Clone, Copy)]
pub(super) struct BottomColumnTable {
    table: roxmltree::NodeId,
    x: f64,
    top_clearance: f64,
    column_right: f64,
    bottom: f64,
}

impl BottomColumnTable {
    pub(super) fn matches(self, table: Node) -> bool {
        self.table == table.id()
    }

    pub(super) fn wrap(self, table: &str, width: f64) -> String {
        let Self { x, top_clearance, column_right, bottom, .. } = self;
        format!(
            "#context {{ let grid = [{table}]; let origin = here().position(); \
             let size = measure(width: {width:.3}pt, grid); \
             let y = {bottom:.3}pt - size.height; \
             if origin.page == 1 and y >= origin.y + {top_clearance:.3}pt \
             and {x:.3}pt + size.width <= {column_right:.3}pt + 1.0pt {{ \
                 place(left, dx: {x:.3}pt - origin.x, dy: y - origin.y, grid) \
             }} else {{ grid }} }}"
        )
    }
}

/// A table at the end of the first authored column can sit at the physical
/// margin when its width fits the column and its height clears prior text.
pub(super) fn bottom_column_table(groups: &[Vec<Node>], cfg: &SectCfg) -> Option<BottomColumnTable> {
    if groups.len() < 2 {
        return None;
    }
    let first = groups.first()?;
    let last_table = first.iter().rposition(|&node| is_w(node, "tbl"))?;
    let table = first[last_table];
    if !first[last_table + 1..].iter().copied().all(blank_column_tail)
        || !page_float_has_inline_content(table, true)
    {
        return None;
    }

    let properties = child_w(table, "tblPr")?;
    let anchor = child_w(properties, "tblpPr")?;
    if !matches!(attr_w(anchor, "vertAnchor"), None | Some("margin"))
        || attr_w(anchor, "horzAnchor") != Some("margin")
        || attr_w(anchor, "tblpYSpec") != Some("bottom")
        || attr_w(anchor, "tblpXSpec").is_some()
        || ["jc", "tblInd"].into_iter().any(|name| child_w(properties, name).is_some())
    {
        return None;
    }
    let x = cfg.margin_left + super::int_attr(Some(anchor), "tblpX").unwrap_or(0) as f64 / 20.0;
    let (column_width, _) = *cfg.col_defs.first()?;
    let column_right = cfg.margin_left + column_width;
    if !(0.0..column_right).contains(&x) {
        return None;
    }
    let clearance = |name| super::int_attr(Some(anchor), name).unwrap_or(0).max(0) as f64 / 20.0;
    Some(BottomColumnTable {
        table: table.id(),
        x,
        top_clearance: clearance("topFromText"),
        column_right,
        bottom: cfg.height_pt - cfg.margin_bottom,
    })
}

#[derive(Clone, Copy)]
pub(super) struct CrossColumnTable {
    table: roxmltree::NodeId,
    x: f64,
    y: f64,
    left_column_width: f64,
    left_column_right: f64,
    top_clearance: f64,
    right_clearance: f64,
    bottom_clearance: f64,
    limit_y: f64,
}

impl CrossColumnTable {
    pub(super) const END_OF_LEFT_COLUMN: &str =
        "#metadata(\"end-of-left-column\") <dc-end-of-left-column>\n";

    pub(super) fn matches(self, table: Node) -> bool {
        self.table == table.id()
    }

    pub(super) fn wrap(self, table: &str, already_floating: bool) -> String {
        let Self { x, y, left_column_width, left_column_right,
            top_clearance, right_clearance, bottom_clearance, limit_y, .. } = self;
        let fallback = if already_floating {
            "place(bottom, float: true, clearance: 26pt, grid)"
        } else {
            "grid"
        };
        format!(
            "#context {{ let grid = [{table}]; let markers = query(<dc-end-of-left-column>); \
             let origin = here().position(); let y = {y:.3}pt; \
             let size = measure(width: {left_column_width:.3}pt, grid); \
             if markers.len() == 1 {{ \
                 let target = locate(<dc-end-of-left-column>).position(); \
                 if origin.page == target.page and y >= target.y + {top_clearance:.3}pt \
                 and y + size.height <= {limit_y:.3}pt \
                 and {x:.3}pt + size.width + {right_clearance:.3}pt <= {left_column_right:.3}pt {{ \
                     place(left, dx: {x:.3}pt - origin.x, dy: y - origin.y, grid); \
                     let clear = y + size.height + {bottom_clearance:.3}pt - origin.y; \
                     if clear > 0pt {{ v(clear, weak: false) }} \
                 }} else {{ {fallback} }} \
             }} else {{ {fallback} }} }}"
        )
    }
}

/// A page-anchored table authored at the end of the right column may occupy
/// space in the left column. Keep its source order and check both rectangles
/// at layout time, when the physical end of the left column is known.
pub(super) fn cross_column_table(groups: &[Vec<Node>], cfg: &SectCfg) -> Option<CrossColumnTable> {
    let [left, right] = groups else { return None; };
    if left.iter().any(|node| node.descendants().any(|descendant| {
        is_w(descendant, "tblpPr")
            || (super::is_ns(descendant, super::WP_NS, "anchor") && !column_backdrop(descendant))
    })) {
        return None;
    }
    let end = right.iter().rposition(|&node| is_w(node, "tbl"))?;
    let table = right[end];
    if !right[end + 1..].iter().copied().all(blank_column_tail)
        || !page_float_has_inline_content(table, false)
    {
        return None;
    }

    let properties = child_w(table, "tblPr")?;
    let anchor = child_w(properties, "tblpPr")?;
    if attr_w(anchor, "vertAnchor") != Some("page")
        || attr_w(anchor, "horzAnchor") != Some("margin")
        || attr_w(anchor, "tblpYSpec").is_some()
        || attr_w(anchor, "tblpXSpec").is_some()
        || ["jc", "tblInd"].into_iter().any(|name| child_w(properties, name).is_some())
    {
        return None;
    }
    let x = cfg.margin_left + super::int_attr(Some(anchor), "tblpX").unwrap_or(0) as f64 / 20.0;
    let y = (super::int_attr(Some(anchor), "tblpY")? as f64 - 1.0) / 20.0;
    let (left_column_width, _) = *cfg.col_defs.first()?;
    let left_column_right = cfg.margin_left + left_column_width;
    if !(0.0..left_column_right).contains(&x)
        || !(cfg.margin_top..cfg.height_pt - cfg.margin_bottom).contains(&y)
    {
        return None;
    }
    let clearance = |name| super::int_attr(Some(anchor), name).unwrap_or(0).max(0) as f64 / 20.0;
    Some(CrossColumnTable {
        table: table.id(),
        x,
        y,
        left_column_width,
        left_column_right,
        top_clearance: clearance("topFromText"),
        right_clearance: clearance("rightFromText"),
        bottom_clearance: clearance("bottomFromText"),
        limit_y: cfg.height_pt - cfg.margin_bottom,
    })
}

pub(super) fn terminal_mark(elements: &[Node]) -> bool {
    matches!(elements, [p] if is_w(*p, "p") && p.children().filter(Node::is_element).all(|n| {
        is_w(n, "pPr") && n.children().filter(Node::is_element).all(|c| {
            [
                "rPr",
                "spacing",
                "ind",
                "jc",
                "pStyle",
                "tabs",
                "widowControl",
                "keepNext",
                "keepLines",
            ]
            .iter()
            .any(|name| is_w(c, name))
        })
    }))
}

pub(super) fn only_column_boundary(elements: &[Node]) -> bool {
    matches!(elements, [p] if is_w(*p, "p") && child_w(*p, "pPr").is_some_and(|pr| {
        child_w(pr, "sectPr").is_some()
            && pr.children().filter(Node::is_element)
                .all(|child| ["sectPr", "rPr", "spacing"].iter().any(|name| is_w(child, name)))
    }) && p.children().filter(Node::is_element).all(|child| is_w(child, "pPr")))
}

fn section_mark_only(elements: &[Node]) -> bool {
    matches!(elements, [p] if is_w(*p, "p")
        && child_w(*p, "pPr").and_then(|pr| child_w(pr, "sectPr")).is_some()
        && p.children().filter(Node::is_element).all(|node| {
            ["pPr", "bookmarkStart", "bookmarkEnd", "commentRangeStart", "commentRangeEnd"]
                .into_iter().any(|tag| is_w(node, tag))
                || (is_w(node, "r") && node.children().filter(Node::is_element)
                    .all(|child| is_w(child, "rPr") || is_w(child, "commentReference")))
        }))
}

/// Continuous sections with the same first-page stories share the title sheet.
pub(super) fn shares_title_sheet(title: &SectCfg, following: &SectCfg) -> bool {
    following.break_type == "continuous"
        && following.title_pg
        && following.page_start.is_none()
        && title.headers == following.headers
        && title.footers == following.footers
        && title.header_dist == following.header_dist
        && title.footer_dist == following.footer_dist
        && title.width_pt == following.width_pt
        && title.height_pt == following.height_pt
        && title.margin_top == following.margin_top
        && title.margin_bottom == following.margin_bottom
        && title.margin_left == following.margin_left
        && title.margin_right == following.margin_right
        && title.fixed_top_margin == following.fixed_top_margin
        && title.fixed_bottom_margin == following.fixed_bottom_margin
}

pub(super) fn running_margins_after_title_mark(
    compiler: &DocxToTypstCompiler,
    title_body: &[Node],
    title: &SectCfg,
    following_body: &[Node],
    following: &SectCfg,
) -> Option<(f64, f64)> {
    // Release the space occupied by a first-page header when the continuous
    // column section uses the same text rectangle. A footer alone does not
    // change the running top margin.
    let first_sheet_columns = title.title_pg
        && following.cols_num > 1
        && title.cols_num == 1
        && title.margin_top == following.margin_top
        && title.margin_bottom == following.margin_bottom
        && title.margin_left == following.margin_left
        && title.margin_right == following.margin_right
        && !title.fixed_top_margin
        && title.headers.get("first").is_some_and(|header| {
            let width = (title.width_pt - title.margin_left - title.margin_right).max(72.0);
            let first_height = compiler.estimate_hf_height_at_width(Some(header.as_str()), false, Some(width));
            let running_height = ["default", "even"]
                .iter()
                .filter_map(|&k| following.headers.get(k))
                .map(|h| compiler.estimate_hf_height_for_flow(Some(h.as_str()), true))
                .fold(0.0_f64, f64::max);
            first_height > running_height + 1.0 && title.header_dist + first_height > title.margin_top
        });
    if !title.title_pg
        || following.break_type != "continuous"
        || following.title_pg
        || following_body.is_empty()
        || title.headers != following.headers
        || title.footers != following.footers
        || (!first_sheet_columns && (!section_mark_only(title_body)
            || title.header_dist != following.header_dist
            || title.footer_dist != following.footer_dist))
    {
        return None;
    }

    let mut header_height: f64 = 0.0;
    let mut footer_height: f64 = 0.0;
    let kinds = if compiler.styles.settings.even_and_odd_headers {
        &["default", "even"][..]
    } else {
        &["default"][..]
    };
    for &kind in kinds {
        let header = following.headers.get(kind).map(String::as_str);
        header_height = header_height.max(compiler.estimate_hf_height_for_flow(header, true));
        let footer = following.footers.get(kind).map(String::as_str);
        footer_height = footer_height.max(compiler.estimate_hf_height(footer));
    }

    let mut top = following.margin_top;
    if !following.fixed_top_margin && header_height > 0.0 {
        top = top.max(following.header_dist + header_height);
    }
    let mut bottom = following.margin_bottom;
    if footer_height > 0.0 {
        bottom = bottom.max(following.footer_dist + footer_height);
    }
    let (top_delta, bottom_delta, _) = compiler.estimate_section_body_metrics(following_body);
    Some((top + top_delta, bottom + bottom_delta))
}

/// Group explicit breaks that fall on a paragraph boundary. A break inside a
/// paragraph with content on both sides must go through normal column flow.
pub(super) fn unequal_column_groups<'a, 'input>(
    blocks: &[Node<'a, 'input>],
    count: usize,
    styles: &StyleResolver,
) -> Option<Vec<Vec<Node<'a, 'input>>>> {
    let mut groups = vec![Vec::new()];
    for &block in blocks {
        if !is_w(block, "p") {
            groups.last_mut()?.push(block);
            continue;
        }
        // A style-inherited page break also needs the normal page flow.
        if styles.resolve_paragraph(block, None, None).page_break_before {
            return None;
        }
        let mut content_before = false;
        let mut content_after = false;
        let mut has_break = false;
        for child in block.descendants().filter(Node::is_element).skip(1) {
            if child.ancestors().skip(1).take_while(|parent| *parent != block).any(|parent| {
                ["txbxContent", "pPr", "rPr", "del", "moveFrom"]
                    .into_iter().any(|name| is_w(parent, name))
            }) {
                continue;
            }
            if is_w(child, "br") {
                match attr_w(child, "type") {
                    Some("page") => return None,
                    Some("column") if has_break => return None,
                    Some("column") => {
                        has_break = true;
                        continue;
                    }
                    _ => {}
                }
            }
            let visible = match child.tag_name().name() {
                "t" => child.text().is_some_and(|text| !text.is_empty()),
                "drawing" | "pict" | "object" | "oMath" | "oMathPara" | "tab"
                | "sym" | "fldChar" | "br" | "footnoteReference" | "endnoteReference" => true,
                _ => false,
            };
            if visible {
                if has_break {
                    content_after = true;
                } else {
                    content_before = true;
                }
            }
        }
        if has_break && content_before && content_after {
            return None;
        }
        if has_break && !content_before {
            groups.push(Vec::new());
        }
        groups.last_mut()?.push(block);
        if has_break && content_before {
            groups.push(Vec::new());
        }
        if groups.len() > count {
            return None;
        }
    }
    (groups.len() > 1).then_some(groups)
}

pub(super) fn compact_section(
    compiler: &mut DocxToTypstCompiler,
    paragraphs: &[Node],
    cfg: &SectCfg,
    column_width: f64,
    available_height: f64,
    relationships: &HashMap<String, String>,
    fields: &mut FieldState,
) -> Option<String> {
    let n = cfg.cols_num;
    if !(2..=8).contains(&n)
        || !cfg.col_defs.is_empty()
        || paragraphs.is_empty()
        || paragraphs.len() > n * 4
        || !paragraphs.iter().copied().all(plain_paragraph)
        || paragraphs.iter().any(|&p| {
            compiler.styles.resolve_paragraph(p, None, None).page_break_before
        })
    {
        return None;
    }
    let gap = cfg.cols_space;
    let render = |compiler: &mut DocxToTypstCompiler, group: &[Node], fields: &mut FieldState| {
        compiler.render_block_list(
            group,
            column_width,
            available_height,
            "word/document.xml",
            relationships,
            None,
            None,
            false,
            false,
            false,
            false,
            false,
            fields,
            Some(column_width),
        )
    };
    if let [p] = paragraphs {
        if iter_text(*p).trim().is_empty() {
            // The empty paragraph still has a line, but starts no column flow.
            return Some(render(compiler, paragraphs, fields));
        }
        if soft_break_groups(*p) == n {
            let body = render(compiler, paragraphs, fields);
            return Some(format!(
                "#context {{ let body = [{body}]; \
                 let used = measure(width: {column_width:.3}pt, body).height; \
                 let h = used / {n} + 1.5pt; \
                 if h < {limit:.3}pt {{ \
                   block(height: h, above: 0pt, below: 0pt, breakable: false, \
                         columns({n}, gutter: {gap:.3}pt, body)) \
                 }} else {{ columns({n}, gutter: {gap:.3}pt, body) }} }}",
                limit = available_height * 0.5
            ));
        }
        return None;
    }

    // A sequence of plain text blocks separated from empty column slots can
    // balance by paragraph. Empty slots retain their horizontal position.
    let mut columns = Vec::new();
    let mut previous_blank = false;
    for p in paragraphs {
        let blank = iter_text(*p).trim().is_empty();
        if !blank || !previous_blank {
            columns.push((p, blank));
        }
        previous_blank = blank;
    }
    if columns.len() != n
        || !columns.iter().any(|(_, blank)| *blank)
        || !columns.iter().any(|(_, blank)| !*blank)
        || columns
            .iter()
            .filter(|(_, blank)| !*blank)
            .any(|(p, _)| iter_text(**p).chars().count() > 500)
    {
        return None;
    }
    let cells = columns
        .iter()
        .map(|(p, blank)| {
            if *blank {
                return "[]".to_string();
            }
            let props = compiler.styles.resolve_paragraph(**p, None, None);
            if props.before_auto {
                compiler.prev_cont_after_pt = props.space_before_pt;
            }
            format!("[{}]", render(compiler, std::slice::from_ref(*p), fields))
        })
        .collect::<Vec<_>>();
    Some(format!(
        "#grid(columns: (1fr,) * {n}, column-gutter: {gap:.3}pt, align: top, {})",
        cells.join(", ")
    ))
}

fn invisible_column_marker(node: Node) -> bool {
    ["bookmarkStart", "bookmarkEnd", "proofErr", "commentRangeStart", "commentRangeEnd"]
        .into_iter()
        .any(|tag| is_w(node, tag))
}

pub(super) fn plain_column_group_paragraph(p: Node, allow_column_break: bool) -> bool {
    is_w(p, "p")
        && p.children().filter(Node::is_element).all(|child| {
            is_w(child, "pPr")
                || is_w(child, "proofErr")
                || is_w(child, "bookmarkStart")
                || is_w(child, "bookmarkEnd")
                || (is_w(child, "r")
                    && child.children().filter(Node::is_element).all(|n| {
                        is_w(n, "rPr")
                            || is_w(n, "t")
                            || is_w(n, "lastRenderedPageBreak")
                            || (is_w(n, "br") && match attr_w(n, "type") {
                                None | Some("textWrapping") => true,
                                Some("column") => allow_column_break,
                                _ => false,
                            })
                    }))
        })
        && child_w(p, "pPr").is_none_or(|pr| {
            ["pageBreakBefore", "pBdr", "framePr"]
                .into_iter()
                .all(|key| child_w(pr, key).is_none())
        })
}

/// Balance a compact continuous multi-column section (e.g. an N-column author block
/// or a compact bullet list) whose N non-empty groups of plain paragraphs are
/// separated by single blank paragraphs. Word keeps each separating blank at the
/// foot of its preceding column rather than carrying it onto the top of the next column.
pub(super) fn balanced_column_groups(
    compiler: &mut DocxToTypstCompiler,
    paragraphs: &[Node],
    cfg: &SectCfg,
    column_width: f64,
    available_height: f64,
    relationships: &HashMap<String, String>,
    fields: &mut FieldState,
) -> Option<String> {
    let n = cfg.cols_num;
    if !(2..=8).contains(&n) || !cfg.col_defs.is_empty() {
        return None;
    }
    let mut active_paras: Vec<Node> = Vec::with_capacity(paragraphs.len());
    for &node in paragraphs {
        if invisible_column_marker(node) {
            continue;
        }
        if !plain_column_group_paragraph(node, false) {
            return None;
        }
        active_paras.push(node);
    }
    // Strip a trailing blank section-break carrier paragraph (e.g. closing a
    // balanced continuous multi-column strip).
    while active_paras.last().is_some_and(|p| {
        iter_text(*p).trim().is_empty()
            && child_w(*p, "pPr").and_then(|pr| child_w(pr, "sectPr")).is_some()
    }) {
        active_paras.pop();
    }
    if active_paras.len() < n * 2 - 1 || active_paras.len() > n * 9 {
        return None;
    }
    let mut groups: Vec<Vec<Node>> = vec![Vec::new()];
    let mut separators: Vec<Node> = Vec::new();
    let mut prev_blank = true;
    for &p in &active_paras {
        if iter_text(p).trim().is_empty() {
            if prev_blank {
                // Reject leading or consecutive blank paragraphs.
                return None;
            }
            separators.push(p);
            groups.push(Vec::new());
            prev_blank = true;
        } else {
            groups.last_mut()?.push(p);
            prev_blank = false;
        }
    }
    if prev_blank || groups.len() != n || active_paras.iter().any(|&p| {
        compiler.styles.resolve_paragraph(p, None, None).page_break_before
    }) {
        return None;
    }
    let min_len = groups.iter().map(Vec::len).min().unwrap_or(0);
    let max_len = groups.iter().map(Vec::len).max().unwrap_or(0);
    if min_len < 2 || max_len > 8 || max_len - min_len > 2 {
        return None;
    }
    let has_list_items = active_paras.iter().any(|&p| {
        child_w(p, "pPr").and_then(|pr| child_w(pr, "numPr")).is_some()
            || compiler
                .styles
                .resolve_paragraph(p, None, None)
                .num_id
                .is_some_and(|id| id > 0)
    });
    if has_list_items {
        // Only balance compact 2-column single-level bullet lists whose groups
        // have identical item counts and short entries. Unequal group lengths
        // (e.g. 4 vs 3 items separated by a blank paragraph) cause Word to flow
        // the blank separator onto the top of the second column to equalize
        // column heights, which dropping the separator in a grid would break.
        if n != 2 || min_len != max_len {
            return None;
        }
        let separator_has_list = separators.iter().any(|&p| {
            child_w(p, "pPr").and_then(|pr| child_w(pr, "numPr")).is_some()
                || compiler
                    .styles
                    .resolve_paragraph(p, None, None)
                    .num_id
                    .is_some_and(|id| id > 0)
        });
        if separator_has_list {
            return None;
        }
        let all_single_level_bullets = groups.iter().flatten().all(|&p| {
            let props = compiler.styles.resolve_paragraph(p, None, None);
            let Some(num_id) = props.num_id.filter(|&id| id > 0) else {
                return false;
            };
            props.num_ilvl == 0
                && compiler.numbering.is_bullet_list(num_id, 0)
                && iter_text(p).trim().chars().count() <= 80
        });
        if !all_single_level_bullets {
            return None;
        }
    }
    if groups
        .iter()
        .any(|g| g.iter().map(|p| iter_text(*p).chars().count()).sum::<usize>() > 500)
    {
        return None;
    }
    let gap = cfg.cols_space;
    let cells = groups
        .iter()
        .map(|group| {
            let code = compiler.render_block_list(
                group,
                column_width,
                available_height,
                "word/document.xml",
                relationships,
                None,
                None,
                false,
                false,
                false,
                false,
                false,
                fields,
                Some(column_width),
            );
            format!("[{code}]")
        })
        .collect::<Vec<_>>();
    Some(format!(
        "#grid(columns: (1fr,) * {n}, column-gutter: {gap:.3}pt, align: top, {})",
        cells.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml_util::W_NS;
    use roxmltree::Document;

    #[test]
    fn deferred_page_settings_only_follow_a_body_break() {
        let xml = format!(r#"<w:body xmlns:w="{W_NS}"><w:p><w:r><w:t>Text</w:t></w:r></w:p>
          <w:tbl><w:tr><w:tc><w:p><w:r><w:br w:type="page"/></w:r></w:p></w:tc></w:tr></w:tbl>
          <w:p><w:r><w:br w:type="page"/></w:r></w:p></w:body>"#);
        let doc = Document::parse(&xml).unwrap();
        let nodes: Vec<_> = doc.root_element().children().filter(Node::is_element).collect();
        let styles = crate::styles::StyleResolver::new(&HashMap::new());
        assert!(!has_story_page_break(&nodes, &styles));
        assert!(has_story_page_break(&[nodes[0], nodes[2]], &styles));
        assert_eq!(split_running_page("Shared\n#pagebreak(weak: false)\nNew page"),
            Some(("Shared", "New page")));
        assert!(split_running_page("Shared\n#pagebreak(weak: false)").is_none());
    }

    #[test]
    fn unequal_column_groups_preserve_table_cells_and_empty_columns() {
        let xml = format!(
            r#"<w:body xmlns:w="{W_NS}">
              <w:p><w:r><w:br w:type="column"/></w:r></w:p>
              <w:tbl><w:tr><w:tc><w:p><w:r><w:br w:type="column"/><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
              <w:p><w:r><w:t>Before</w:t><w:br w:type="column"/></w:r></w:p>
              <w:p><w:r><w:t>After</w:t></w:r></w:p>
            </w:body>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let nodes = doc.root_element().children().filter(Node::is_element).collect::<Vec<_>>();
        let styles = StyleResolver::new(&HashMap::new());
        let groups = unequal_column_groups(&nodes, 3, &styles).unwrap();
        assert!(groups[0].is_empty());
        assert_eq!(groups[1], nodes[..3]);
        assert_eq!(groups[2], nodes[3..]);
        assert!(unequal_column_groups(&nodes, 2, &styles).is_none());
    }

    #[test]
    fn inline_and_page_breaks_use_normal_unequal_column_flow() {
        let xml = format!(
            r#"<w:body xmlns:w="{W_NS}">
              <w:p><w:r><w:t>Before</w:t><w:br w:type="column"/><w:t>After</w:t></w:r></w:p>
              <w:p><w:r><w:br w:type="page"/></w:r></w:p>
              <w:p><w:r><w:br w:type="column"/></w:r></w:p>
            </w:body>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let nodes = doc.root_element().children().filter(Node::is_element).collect::<Vec<_>>();
        let styles = StyleResolver::new(&HashMap::new());
        assert!(unequal_column_groups(&[nodes[0], nodes[2]], 2, &styles).is_none());
        assert!(unequal_column_groups(&nodes[1..], 2, &styles).is_none());
    }

    #[test]
    fn separates_soft_break_groups_and_ignores_run_properties() {
        let xml = format!(
            r#"<w:p xmlns:w="{W_NS}"><w:r><w:t>First</w:t><w:br/></w:r>
            <w:r><w:rPr/><w:br/><w:t>Second</w:t><w:br/></w:r>
            <w:r><w:t>second line</w:t><w:br/><w:br/></w:r></w:p>"#
        );
        let document = Document::parse(&xml).unwrap();
        let p = document.root_element();
        assert!(plain_paragraph(p));
        assert_eq!(soft_break_groups(p), 2);
        assert!(!terminal_mark(&[p]));
    }

    #[test]
    fn balanced_column_groups_splits_author_blocks_with_proof_and_bookmark_markers() {
        let doc_xml = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body>
              <w:p><w:r><w:t>Paper Title</w:t></w:r><w:pPr><w:sectPr><w:cols w:space="720"/></w:sectPr></w:pPr></w:p>
              <w:p><w:proofErr w:type="spellStart"/><w:r><w:lastRenderedPageBreak/><w:t>Author One</w:t></w:r><w:proofErr w:type="spellEnd"/></w:p>
              <w:p><w:r><w:t>Dept One</w:t></w:r></w:p>
              <w:p><w:bookmarkStart w:id="1" w:name="_GoBack"/></w:p>
              <w:p><w:r><w:t>Author Two</w:t></w:r></w:p>
              <w:p><w:r><w:t>Dept Two</w:t></w:r></w:p>
              <w:p><w:pPr><w:sectPr><w:type w:val="continuous"/><w:cols w:num="2" w:space="720"/></w:sectPr></w:pPr><w:r><w:t>City Two</w:t></w:r></w:p>
              <w:p><w:r><w:t>Body text</w:t></w:r></w:p>
              <w:sectPr><w:type w:val="continuous"/><w:cols w:space="720"/></w:sectPr>
            </w:body></w:document>"#
        );
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let src = DocxToTypstCompiler::from_docx_bytes(&buf)
            .unwrap()
            .build_typst()
            .unwrap();
        assert!(
            src.contains("#grid(columns: (1fr,) * 2, column-gutter: 36.000pt, align: top,")
                && src.contains("Author One")
                && src.contains("Author Two")
                && !src.contains("dc-balance-columns"),
            "continuous 2-col author groups separated by a blank paragraph must balance into grid:\n{src}"
        );
    }

    #[test]
    fn terminal_mark_accepts_styled_empty_paragraph_and_rejects_text_or_border() {
        let xml = format!(
            r#"<w:body xmlns:w="{W_NS}">
              <w:p><w:pPr><w:pStyle w:val="Normal"/><w:spacing w:after="160"/><w:ind w:left="360"/><w:jc w:val="left"/><w:widowControl/><w:keepNext/><w:keepLines/><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs><w:rPr><w:sz w:val="22"/></w:rPr></w:pPr></w:p>
              <w:p><w:pPr><w:pBdr><w:bottom w:val="single" w:sz="4"/></w:pBdr></w:pPr></w:p>
              <w:p><w:r><w:t>Visible</w:t></w:r></w:p>
            </w:body>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let nodes: Vec<_> = doc.root_element().children().filter(Node::is_element).collect();
        assert!(terminal_mark(&[nodes[0]]));
        assert!(!terminal_mark(&[nodes[1]]));
        assert!(!terminal_mark(&[nodes[2]]));
    }

    #[test]
    fn balanced_column_groups_handles_top_level_bookmarks_and_trailing_carrier() {
        let doc_xml = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body>
              <w:p><w:r><w:t>Heading</w:t></w:r><w:pPr><w:sectPr><w:cols w:space="720"/></w:sectPr></w:pPr></w:p>
              <w:p><w:r><w:t>Author A</w:t></w:r></w:p>
              <w:p><w:r><w:t>Dept A</w:t></w:r></w:p>
              <w:p/>
              <w:bookmarkEnd w:id="9"/>
              <w:p><w:r><w:t>Author B</w:t></w:r></w:p>
              <w:p><w:r><w:t>Dept B</w:t></w:r></w:p>
              <w:p><w:pPr><w:sectPr><w:type w:val="continuous"/><w:cols w:num="2" w:space="708"/></w:sectPr></w:pPr></w:p>
              <w:p><w:r><w:t>Closing paragraph</w:t></w:r></w:p>
              <w:sectPr><w:type w:val="continuous"/><w:cols w:space="720"/></w:sectPr>
            </w:body></w:document>"#
        );
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let src = DocxToTypstCompiler::from_docx_bytes(&buf)
            .unwrap()
            .build_typst()
            .unwrap();
        assert!(
            src.contains("#grid(columns: (1fr,) * 2, column-gutter: 35.400pt, align: top,")
                && src.contains("Author A")
                && src.contains("Dept B")
                && !src.contains("dc-balance-columns"),
            "continuous 2-col author groups with top-level bookmark and trailing blank sectPr carrier must balance into grid:\n{src}"
        );
    }

    #[test]
    fn balanced_column_groups_only_balances_equal_single_level_bullet_lists() {
        let numbering_xml = format!(
            r#"<w:numbering xmlns:w="{W_NS}">
              <w:abstractNum w:abstractNumId="1">
                <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="&#x2022;"/></w:lvl>
                <w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/><w:lvlText w:val="o"/></w:lvl>
              </w:abstractNum>
              <w:abstractNum w:abstractNumId="2">
                <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl>
              </w:abstractNum>
              <w:num w:numId="10"><w:abstractNumId w:val="1"/></w:num>
              <w:num w:numId="20"><w:abstractNumId w:val="2"/></w:num>
            </w:numbering>"#
        );
        let build = |items_left: &[(u32, u32, &str)], items_right: &[(u32, u32, &str)]| -> String {
            let mut body = String::from(
                r#"<w:p><w:r><w:t>Heading</w:t></w:r><w:pPr><w:sectPr><w:cols w:space="720"/></w:sectPr></w:pPr></w:p>"#,
            );
            for (nid, ilvl, txt) in items_left {
                body.push_str(&format!(
                    r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{ilvl}"/><w:numId w:val="{nid}"/></w:numPr></w:pPr><w:r><w:t>{txt}</w:t></w:r></w:p>"#
                ));
            }
            body.push_str("<w:p/>");
            for (nid, ilvl, txt) in items_right {
                body.push_str(&format!(
                    r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{ilvl}"/><w:numId w:val="{nid}"/></w:numPr></w:pPr><w:r><w:t>{txt}</w:t></w:r></w:p>"#
                ));
            }
            body.push_str(
                r#"<w:p><w:pPr><w:sectPr><w:type w:val="continuous"/><w:cols w:num="2" w:space="708"/></w:sectPr></w:pPr></w:p>
                   <w:p><w:r><w:t>Closing</w:t></w:r></w:p>
                   <w:sectPr><w:type w:val="continuous"/><w:cols w:space="720"/></w:sectPr>"#,
            );
            let doc_xml = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
            let mut buf = Vec::new();
            {
                let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
                zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
                zip.start_file("word/numbering.xml", zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut zip, numbering_xml.as_bytes()).unwrap();
                zip.finish().unwrap();
            }
            DocxToTypstCompiler::from_docx_bytes(&buf)
                .unwrap()
                .build_typst()
                .unwrap()
        };

        // Equal-count single-level bullet groups balance into a 2-col grid.
        let equal_bullets = build(
            &[(10, 0, "Alpha"), (10, 0, "Beta"), (10, 0, "Gamma")],
            &[(10, 0, "Delta"), (10, 0, "Epsilon"), (10, 0, "Zeta")],
        );
        assert!(
            equal_bullets.contains("#grid(columns: (1fr,) * 2, column-gutter: 35.400pt, align: top,"),
            "equal single-level bullet columns must balance into grid:\n{equal_bullets}"
        );

        // Unequal-count bullet groups (4 vs 3) must NOT drop the blank separator into a grid.
        let unequal_bullets = build(
            &[(10, 0, "One"), (10, 0, "Two"), (10, 0, "Three"), (10, 0, "Four")],
            &[(10, 0, "Five"), (10, 0, "Six"), (10, 0, "Seven")],
        );
        assert!(
            !unequal_bullets.contains("#grid(columns: (1fr,) * 2,"),
            "unequal bullet columns must stay in normal column flow:\n{unequal_bullets}"
        );

        // Numbered (decimal) lists and nested bullet levels must NOT balance into grid.
        let numbered = build(
            &[(20, 0, "First"), (20, 0, "Second")],
            &[(20, 0, "Third"), (20, 0, "Fourth")],
        );
        assert!(
            !numbered.contains("#grid(columns: (1fr,) * 2,"),
            "decimal numbered lists must stay in normal column flow:\n{numbered}"
        );
        let nested = build(
            &[(10, 0, "Parent"), (10, 1, "Child")],
            &[(10, 0, "Other"), (10, 1, "Sub")],
        );
        assert!(
            !nested.contains("#grid(columns: (1fr,) * 2,"),
            "multi-level bullet lists must stay in normal column flow:\n{nested}"
        );
    }

    #[test]
    fn bottom_column_table_allows_nested_table_and_full_column_width() {
        let doc_xml = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body>
              <w:p><w:r><w:t>Lead</w:t></w:r></w:p>
              <w:tbl>
                <w:tblPr>
                  <w:tblpPr w:horzAnchor="margin" w:vertAnchor="margin" w:tblpX="0" w:tblpYSpec="bottom" w:rightFromText="142"/>
                  <w:tblW w:w="2833" w:type="dxa"/>
                </w:tblPr>
                <w:tr><w:tc>
                  <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Badge</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
                  <w:p><w:r><w:t>Footer</w:t></w:r></w:p>
                </w:tc></w:tr>
              </w:tbl>
              <w:p><w:r><w:br w:type="column"/></w:r></w:p>
              <w:p><w:r><w:t>Right</w:t></w:r></w:p>
              <w:sectPr>
                <w:pgSz w:w="12189" w:h="15880"/>
                <w:pgMar w:top="567" w:right="567" w:bottom="567" w:left="567" w:header="283" w:footer="486" w:gutter="0"/>
                <w:cols w:num="2" w:equalWidth="0"><w:col w:w="2833" w:space="0"/><w:col w:w="8222"/></w:cols>
              </w:sectPr>
            </w:body></w:document>"#
        );
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let typst = DocxToTypstCompiler::from_docx_bytes(&buf)
            .unwrap()
            .build_typst()
            .unwrap();
        assert!(
            typst.contains("28.350pt + size.width <= 170.000pt + 1.0pt"),
            "nested-table bottom column float must qualify and omit rightFromText clearance:\n{typst}"
        );
        assert!(
            !typst.contains("+ 7.100pt"),
            "rightFromText clearance must not reject full-width column tables:\n{typst}"
        );
    }

    #[test]
    fn section_opening_page_break_promotes_fitting_unequal_cover_and_keeps_overflowing_continuous() {
        let build = |row_twips: u32| -> String {
            let doc_xml = format!(
                r#"<w:document xmlns:w="{W_NS}" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>
                  <w:tbl>
                    <w:tblPr>
                      <w:tblpPr w:horzAnchor="margin" w:vertAnchor="margin" w:tblpX="0" w:tblpYSpec="bottom"/>
                    </w:tblPr>
                    <w:tr><w:tc><w:p><w:r><w:t>Meta</w:t></w:r></w:p></w:tc></w:tr>
                  </w:tbl>
                  <w:p><w:r><w:br w:type="column"/></w:r></w:p>
                  <w:tbl>
                    <w:tr><w:trPr><w:trHeight w:val="{row_twips}" w:hRule="exact"/></w:trPr><w:tc><w:p><w:r><w:t>Abstract</w:t></w:r></w:p></w:tc></w:tr>
                  </w:tbl>
                  <w:p><w:pPr><w:sectPr>
                    <w:headerReference w:type="default" r:id="rId1"/>
                    <w:pgSz w:w="12189" w:h="15880"/>
                    <w:pgMar w:top="567" w:right="567" w:bottom="567" w:left="567" w:header="283" w:footer="486" w:gutter="0"/>
                    <w:cols w:num="2" w:equalWidth="0"><w:col w:w="2833" w:space="0"/><w:col w:w="8222"/></w:cols>
                  </w:sectPr></w:pPr></w:p>
                  <w:p><w:r><w:t>Introduction</w:t></w:r></w:p>
                  <w:sectPr>
                    <w:headerReference w:type="default" r:id="rId2"/>
                    <w:type w:val="continuous"/>
                    <w:pgSz w:w="12189" w:h="15880"/>
                    <w:pgMar w:top="567" w:right="567" w:bottom="567" w:left="567" w:header="283" w:footer="486" w:gutter="0"/>
                    <w:cols w:num="2" w:space="567"/>
                  </w:sectPr>
                </w:body></w:document>"#
            );
            let rels_xml = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
              <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
              <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header2.xml"/>
            </Relationships>"#;
            let hdr1 = format!(r#"<w:hdr xmlns:w="{W_NS}"><w:p><w:r><w:t>CoverHeader</w:t></w:r></w:p></w:hdr>"#);
            let hdr2 = format!(r#"<w:hdr xmlns:w="{W_NS}"><w:p><w:r><w:t>BodyHeader</w:t></w:r></w:p></w:hdr>"#);
            let mut buf = Vec::new();
            {
                let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
                let opts = zip::write::SimpleFileOptions::default();
                zip.start_file("word/document.xml", opts).unwrap();
                std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
                zip.start_file("word/_rels/document.xml.rels", opts).unwrap();
                std::io::Write::write_all(&mut zip, rels_xml.as_bytes()).unwrap();
                zip.start_file("word/header1.xml", opts).unwrap();
                std::io::Write::write_all(&mut zip, hdr1.as_bytes()).unwrap();
                zip.start_file("word/header2.xml", opts).unwrap();
                std::io::Write::write_all(&mut zip, hdr2.as_bytes()).unwrap();
                zip.finish().unwrap();
            }
            DocxToTypstCompiler::from_docx_bytes(&buf)
                .unwrap()
                .build_typst()
                .unwrap()
        };

        let fitting = build(12_800);
        // Promoted continuous section emits its own #set page with BodyHeader instead of sharing sec-end-0.
        assert!(
            !fitting.contains("<sec-end-0>"),
            "fitting unequal cover sheet must promote continuous equal-column follower:\n{fitting}"
        );
        let overflowing = build(14_600);
        assert!(
            overflowing.contains("<sec-end-0>"),
            "overflowing unequal cover sheet must remain continuous so page 2 keeps cover header:\n{overflowing}"
        );
    }
}
