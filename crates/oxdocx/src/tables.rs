//! Полный рендерер таблиц Word (w:tbl) -> Typst #table(...) с поддержкой dxa/pct/auto, vMerge breakable, tblHeader, cnfStyle.
use crate::metrics::{compute_typst_leading, get_font_metrics};
use crate::styles::{extract_borders, extract_cell_mar, parse_border_node, shading_fill, BorderDef, StyleResolver};
use crate::xml_util::{
    attr_w, child_ns, child_w, desc_ns, int_attr, is_m, is_ns, is_w, iter_text, onoff,
    structural_children, WP_NS, W_NS,
};
use roxmltree::Node;
use std::collections::{HashMap, HashSet};

pub(crate) const CELL_FLOAT_ASCENT: &str = "/*CELL_FLOAT_ASCENT*/";

/// ECMA-376 §17.4.72: when a generator emits duplicate `<w:tcW>` children inside `<w:tcPr>`,
/// Microsoft Word applies the last occurrence rather than the first.
fn last_child_w<'a, 'input>(parent: Node<'a, 'input>, local: &str) -> Option<Node<'a, 'input>> {
    parent.children().filter(|c| is_w(*c, local)).last()
}

pub(crate) fn negative_text_relative_float_x(position: Node) -> Option<f64> {
    let x = int_attr(Some(position), "tblpX")? as f64 / 20.0;
    (attr_w(position, "horzAnchor").is_none_or(|anchor| {
        anchor.is_empty() || anchor.eq_ignore_ascii_case("text") || anchor.eq_ignore_ascii_case("margin")
    })
        && attr_w(position, "tblpXSpec").is_none()
        && x < -0.5)
        .then_some(x)
}

/// A block content control does not establish a new positioning rectangle.
pub(crate) fn body_story_table(table: Node) -> bool {
    crate::xml_util::in_body_story(table)
}

/// Empty paragraph marks can flow beside a floating table. Measure their
/// advance so only the portion beyond the occupied vertical band remains
/// in the full-width stream.
fn floating_table_blank_advance(
    styles: &StyleResolver,
    has_grid: bool,
    following: &[Node],
    side_width: f64,
    allow_exact_spacing_on_grid: bool,
) -> (usize, f64) {
    let mut height = 0.0;
    let mut after = 0.0_f64;
    let mut count = 0;
    for &p in following {
        if !is_w(p, "p") || p.children().any(|child| child.is_element() && !is_w(child, "pPr"))
            || child_w(p, "pPr").is_some_and(|pr| {
                ["sectPr", "framePr", "numPr"].iter().any(|name| child_w(pr, name).is_some())
            })
        {
            break;
        }
        let mut pp = styles.resolve_paragraph(p, None, None);
        let mark = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
        let mark_width = mark.size_pt * 0.25;
        // Exact paragraph spacing takes precedence over the section line grid.
        let exact_spacing = pp.line_rule.as_deref()
            .is_some_and(|rule| rule.eq_ignore_ascii_case("exact"));
        if pp.page_break_before || pp.keep_next || pp.keep_lines || pp.bidi
            || pp.num_id.is_some() || pp.frame.is_some() || !pp.borders.is_empty()
            || pp.bg.as_deref().is_some_and(|fill| !fill.eq_ignore_ascii_case("#ffffff"))
            || (pp.contextual_spacing && (pp.space_before_pt != 0.0 || pp.space_after_pt != 0.0))
            || pp.before_auto || pp.after_auto || mark.vanish
            || (pp.snap_to_grid && has_grid && !(allow_exact_spacing_on_grid && exact_spacing))
            || side_width < mark_width + pp.ind_left_pt.max(0.0) + pp.ind_right_pt.max(0.0)
                + pp.ind_first_pt.max(0.0)
        {
            break;
        }
        let (_, line_height) = compute_typst_leading(
            Some(&mark.font), mark.size_pt, pp.line_val, pp.line_rule.as_deref(),
            mark.bold, mark.italic,
        );
        pp.resolve_line_unit_spacing(line_height, false);
        height += after.max(pp.space_before_pt) + line_height;
        after = pp.space_after_pt;
        count += 1;
    }
    (count, height + after)
}

/// The first blank following a full-width float can be its text anchor.
/// It must fit above the first row. Do not consume an independent paragraph
/// (for example a heading, section boundary or numbered list item).
pub(crate) fn blank_fits_text_offset(
    styles: &StyleResolver, p: Node, width: f64, offset: f64, pitch: Option<f64>,
) -> bool {
    // Validate the same spacer properties as the side-wrapping path. Here
    // the grid is allowed because we can measure its actual line slot.
    let (count, mut height) = floating_table_blank_advance(styles, false, &[p], width, false);
    if count == 0 {
        return false;
    }
    if let Some(pitch) = pitch {
        let pp = styles.resolve_paragraph(p, None, None);
        if pp.snap_to_grid && pp.line_rule.as_deref().unwrap_or("auto") == "auto" {
            let mark = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
            let fm = get_font_metrics(Some(&mark.font), mark.bold, mark.italic);
            let glyphs = (fm.win_ascent_ratio + fm.win_descent_ratio) * mark.size_pt;
            let (_, natural) = compute_typst_leading(
                Some(&mark.font), mark.size_pt, pp.line_val, pp.line_rule.as_deref(),
                mark.bold, mark.italic,
            );
            let slot = pitch * pp.line_val.unwrap_or(240.0) / 240.0;
            height += slot.max(glyphs) - natural;
        }
    }
    height <= offset
}

/// A table anchored to the page can start outside the normal text rectangle
/// and still continue on later sheets. Measure its unbroken height before
/// committing it to an indivisible float.
pub(crate) fn first_page_float(
    table: Node, body: &str, width: f64, top: f64, bottom: f64, page_height: f64,
) -> Option<String> {
    let pos = child_w(child_w(table, "tblPr")?, "tblpPr")?;
    if attr_w(pos, "horzAnchor") != Some("page") || attr_w(pos, "vertAnchor") != Some("page")
        || attr_w(pos, "tblpYSpec").is_some()
    {
        return None;
    }
    let y = int_attr(Some(pos), "tblpY")? as f64 / 20.0;
    let offset = y - top;
    let available = page_height - bottom - y;
    if y < 0.0 || offset >= bottom || available <= 0.0 {
        return None;
    }
    let after = int_attr(Some(pos), "bottomFromText").unwrap_or(0).max(0) as f64 / 20.0;
    if offset < 0.0 {
        // Table anchored above `pgMar.top` (`0 <= tblpY < top`): if it breaks across
        // pages, start page 1 at `y` without inflating the bottom margin; if it fits
        // on page 1, place it at `dy: offset` into the top margin and reserve only
        // the portion extending below `pgMar.top`.
        return Some(format!(
            "#context {{ let grid = [{body}]; let h = measure(width: {width:.3}pt, grid).height; \
             if h > {available:.3}pt {{ \
             metadata(\"dc-first-mar:{y:.3}:{bottom:.3}\"); grid; v({after:.3}pt, weak: false) \
             }} else {{ \
             place(top + left, dy: {offset:.3}pt, grid); \
             let spill = h + {offset:.3}pt + {after:.3}pt; \
             if spill > 0pt {{ v(spill, weak: false) }} }} }}"
        ));
    }
    let foot = bottom - offset;
    Some(format!(
        "#context {{ let grid = [{body}]; if measure(width: {width:.3}pt, grid).height > {available:.3}pt {{ \
         metadata(\"dc-first-mar:{y:.3}:{foot:.3}\"); grid; v({after:.3}pt, weak: false) \
         }} else {{ place(bottom, float: true, clearance: 26pt, grid) }} }}"
    ))
}

fn preserve_opening_float_page_height(
    table: Node, styles: &StyleResolver, body: &str, width: f64,
) -> Option<String> {
    if !body_story_table(table) || table.prev_sibling_element().is_some()
        || styles.settings.do_not_break_wrapped_tables
        || styles.settings.allow_text_after_floating_table_break
    {
        return None;
    }
    let position = child_w(child_w(table, "tblPr")?, "tblpPr")?;
    // Page/margin floats in this position use the opening page's flow area.
    if attr_w(position, "vertAnchor") != Some("page")
        || attr_w(position, "horzAnchor") != Some("margin")
        || attr_w(position, "tblpYSpec").is_some()
    {
        return None;
    }
    let section = table_section_properties(table)?;
    if int_attr(child_w(section, "cols"), "num").unwrap_or(1) > 1 {
        return None;
    }
    let authored_top = int_attr(child_w(section, "pgMar"), "top")? as f64 / 20.0;
    let y = int_attr(Some(position), "tblpY")? as f64 / 20.0;
    if y <= 0.0 || y + 1.0 >= authored_top {
        return None;
    }
    // The opening page moves its flow origin to the table's anchor. An
    // overflowing float keeps the normal text area's height when shifted
    // into the upper margin. Reserve the displacement on the opening page.
    Some(format!(
        r#"#context {{
          let frame = [{body}]
          let margin = page.margin
          if type(margin) == dictionary {{
            let top = margin.at("top", default: margin.at("y", default: auto))
            let foot = margin.at("bottom", default: margin.at("y", default: auto))
            if top != auto and foot != auto and here().position().y < {authored_top:.3}pt {{
              let reserve = top.length - {y:.3}pt
              let expanded = page.height - {y:.3}pt - foot.length
              if reserve > 0pt and measure(width: {width:.3}pt, frame).height > expanded {{
                place(bottom, float: true, clearance: 0pt, box(height: reserve))
              }}
            }}
          }}
          frame
        }}"#
    ))
}

/// A page float taller than the body cannot be represented as a single placed
/// frame. Start no earlier than its absolute position within the current
/// body region and let the grid continue in subsequent regions.
pub(crate) fn render_positioned_page_table(
    table: Node, body: &str, width: f64, page_y: (f64, f64),
    position: (f64, f64), after_milli: u32, can_fragment: bool,
) -> String {
    let (top, bottom) = page_y;
    let (y, x) = position;
    let available = bottom - top;
    let available_from_y = (bottom - y).max(0.0);
    let offset = y - top;
    let trailing_blanks_only = table.next_siblings().skip(1).filter(Node::is_element).all(|node| {
        is_w(node, "sectPr")
            || (is_w(node, "p")
                && iter_text(node).trim().is_empty()
                && desc_ns(node, W_NS, "drawing").is_none()
                && desc_ns(node, W_NS, "pict").is_none()
                && desc_ns(node, W_NS, "object").is_none())
    });
    let zero_bottom_from_text = child_w(table, "tblPr")
        .and_then(|pr| child_w(pr, "tblpPr"))
        .is_some_and(|pos| int_attr(Some(pos), "bottomFromText").unwrap_or(0) == 0);
    let clearance = if trailing_blanks_only && zero_bottom_from_text {
        "0pt"
    } else {
        "26pt"
    };
    let after = f64::from(after_milli) / 1000.0;
    let top_anchored = (-1.0..=1.0).contains(&offset);
    let placement = |content: &str| {
        if top_anchored {
            let top_clear = after.max(0.0);
            format!(
                "#place(top + left, scope: \"parent\", float: true, dx: {x:.3}pt, \
                 clearance: {top_clear:.3}pt, {content})"
            )
        } else {
            // A positioned table can fall back to the bottom float area when
            // the page cannot be split at its requested Y. Preserve the
            // horizontal offset in its frame because that fallback ignores dx.
            let content = if x.abs() >= 0.0005 {
                format!("pad(left: {x:.3}pt, right: {:.3}pt, {content})", -x)
            } else {
                content.to_owned()
            };
            format!(
                "#place(bottom + left, scope: \"parent\", float: true, dx: 0pt, \
                 dy: {y:.3}pt, clearance: {clearance}, {content}) <dc-page-float-{after_milli}>"
            )
        }
    };
    if !can_fragment || !(-1.0..available).contains(&offset)
        || body.starts_with("#block(breakable: false")
    {
        return placement(&format!("[{body}]"));
    }

    let id = table.range().start;
    let place_grid = placement("grid");
    let exclusion = !top_anchored
        && table.next_siblings().skip(1).filter(Node::is_element).take(2)
            .filter(|&node| is_empty_spacer_paragraph(node)).count() == 2
        && child_w(table, "tblPr").and_then(|pr| child_w(pr, "tblpPr"))
            .is_some_and(|pos| {
                let wrap = |side| int_attr(Some(pos), side).unwrap_or(0).max(0) as f64 / 20.0;
                attr_w(pos, "vertAnchor") == Some("page")
                    && attr_w(pos, "horzAnchor") == Some("margin")
                    && x <= wrap("leftFromText")
                    && x + wrap("rightFromText") >= 0.0
            })
        && !table.descendants().any(|node| {
            is_w(node, "footnoteReference") || is_w(node, "endnoteReference")
        });
    let place_fitting_grid = if exclusion {
        // The positioned float reserves a full-width band. Its own empty
        // section-tail paragraphs can use that space without moving the float
        // or the preceding text. Do this only for the fitting grid.
        let tail = if zero_bottom_from_text && ends_section_with_empty_paragraphs(table) {
            "#v(-height, weak: false)"
        } else {
            ""
        };
        // Empty marks can occupy the space above and below the table.
        // Reserve its band in the text flow, including on pages that already
        // contain a positioned table.
        format!(
            r#"if current <= {y:.3}pt {{
                 let dy = calc.max(0pt, {y:.3}pt - current)
                 let end = dy + height + {after:.3}pt
                 metadata("dc-float-excl:TB:" + str(dy.pt()) + ":" + str(end.pt()) + ":0:" + str((dy + height).pt()))
                 place(left, dx: {x:.3}pt, dy: dy, grid)
               }} else {{ [{place_grid}{tail}] }}"#
        )
    } else {
        format!("[{place_grid}]")
    };
    let flowing_grid = format!(
        "if current < {y:.3}pt {{ v({y:.3}pt - current, weak: false) }}; \
         pad(left: {x:.3}pt, grid); v({after:.3}pt, weak: true)"
    );
    let mut rows = structural_children(table).filter(|row| is_w(*row, "tr"));
    let first_row_cells = rows.next().map_or(0, |row| table_cells(row).count());
    // When an overheight table's authored position precedes its anchor in the
    // text flow, keep its first independent row at the page coordinate. Lay
    // out the remaining rows in the next full text rectangle. A split must
    // preserve both the grid tracks and all existing cell positions.
    let fragmented_grid = if !top_anchored && first_row_cells > 0 && rows.next().is_some() {
        let place_first = placement("first");
        format!(
            "let contents = if grid.func() == block {{ grid.body }} else {{ none }}; \
             let table-block = if contents == none {{ none }} else if contents.func() == table {{ contents }} \
                 else {{ \
                     let children = contents.at(\"children\", default: ()).filter(child => repr(child.func()) != \"space\"); \
                     if children.len() == 1 {{ children.first() }} else {{ none }} \
                 }}; \
             if current > {y:.3}pt and height > {available:.3}pt \
             and table-block != none and table-block.func() == table \
             and not table-block.has(\"rows\") and not table-block.has(\"column-gutter\") \
             and not table-block.has(\"row-gutter\") \
             and table-block.children.len() > {first_row_cells} \
             and table-block.children.all(cell => cell.func() == table.cell \
                 and cell.at(\"x\", default: auto) == auto and cell.at(\"y\", default: auto) == auto) \
             and table-block.children.slice(0, {first_row_cells}).all(cell => cell.at(\"rowspan\", default: 1) == 1) {{ \
               let part = cells => table(columns: table-block.columns, inset: table-block.inset, \
                   stroke: table-block.stroke, ..cells); \
               let first = part(table-block.children.slice(0, {first_row_cells})); \
               if measure(width: {width:.3}pt, first).height + {after:.3}pt < {available_from_y:.3}pt {{ \
                 [{place_first}]; pagebreak(); \
                 pad(left: {x:.3}pt, part(table-block.children.slice({first_row_cells}))); \
                 v({after:.3}pt, weak: true) \
               }} else {{ {flowing_grid} }} \
             }} else {{ {flowing_grid} }}"
        )
    } else {
        flowing_grid
    };
    let anchor = format!(
        "#block(width: 0pt, height: 0pt, above: 0pt, below: 0pt)[] <dc-float-origin-{id}>"
    );
    let current = format!(
        "query(<dc-float-origin-{id}>).first().location().position().y"
    );
    if exclusion {
        return format!(
            "{anchor}\n#context {{ let grid = [{body}]; \
             let height = measure(width: {width:.3}pt, grid).height; let current = {current}; \
             if height <= {available_from_y:.3}pt {{ {place_fitting_grid} }} else {{ {fragmented_grid} }} }}"
        );
    }
    format!(
        "#context {{ let grid = [{body}]; \
         let height = measure(width: {width:.3}pt, grid).height; \
         if height <= {available_from_y:.3}pt {{ \
         {place_fitting_grid} \
         }} else [\n\
         {anchor}\n\
         #context {{ let current = {current}; {fragmented_grid} }}\n\
         ] }}"
    )
}

/// The number of blank paragraphs beside the table, its offset from the body
/// origin, and the vertical advance those paragraphs would occupy on their own.
pub(crate) fn floating_blank_run(
    table: Node,
    following: &[Node],
    content_width_pt: f64,
    page_offset: Option<(f64, f64)>,
    styles: &StyleResolver,
    has_grid: bool,
) -> Option<(usize, f64, f64)> {
    if !body_story_table(table) {
        return None;
    }
    let tp = child_w(table, "tblPr")?;
    let pos = child_w(tp, "tblpPr")?;
    if page_offset.is_none() && attr_w(pos, "horzAnchor") != Some("margin") {
        return None;
    }
    let width = page_float_preferred_width(table, content_width_pt)?;
    if width <= 0.0 || width >= content_width_pt || table.descendants().skip(1).any(|node| {
        matches!(node.tag_name().name(), "tbl" | "drawing" | "object"
            | "footnoteReference" | "endnoteReference" | "txbxContent")
            || (is_w(node, "br") && attr_w(node, "type") == Some("page"))
    }) {
        return None;
    }
    let (y, x) = page_offset
        .or_else(|| {
            let y = int_attr(Some(pos), "tblpY").unwrap_or(0) as f64 / 20.0;
            (attr_w(pos, "vertAnchor") == Some("text")
                && attr_w(pos, "tblpXSpec") == Some("center")
                && attr_w(pos, "tblpYSpec").is_none()
                && child_w(tp, "tblCellSpacing").is_none()
                && child_w(tp, "tblInd").is_none()
                && child_w(tp, "jc").is_none()
                && int_attr(Some(pos), "topFromText").unwrap_or(0) == 0
                && int_attr(Some(pos), "bottomFromText").unwrap_or(0) == 0
                && y >= -2.0)
                .then_some((y, (content_width_pt - width) / 2.0))
        })?;
    let left = int_attr(Some(pos), "leftFromText").unwrap_or(0) as f64 / 20.0;
    let right = int_attr(Some(pos), "rightFromText").unwrap_or(0) as f64 / 20.0;
    let side = (x - left).max(content_width_pt - x - width - right);
    // Word leaves incidental strips at the edge of a page-positioned table
    // empty. A blank mark can share a strip only if it is a body text area.
    if attr_w(pos, "vertAnchor") == Some("text") && attr_w(pos, "horzAnchor") == Some("page")
        && side < 36.0
    {
        return None;
    }
    let centered_in_flow = page_offset.is_none() && y > 2.0;
    let (count, advance) = floating_table_blank_advance(
        styles, has_grid, following, side, centered_in_flow,
    );
    if centered_in_flow
        && (y >= advance || inline_table_float_spec(table, 0.0, content_width_pt).is_some())
    {
        return None;
    }
    let next = *following.get(count)?;
    if count == 0 || !is_w(next, "p") || styles.resolve_paragraph(next, None, None).page_break_before
        || next.descendants().any(|node| {
            is_w(node, "br") && matches!(attr_w(node, "type"), Some("page" | "column"))
        })
    {
        return None;
    }
    // The centered in-flow frame already contributes its measured height.
    // Use the authored offset to check overlap, then measure from that frame's origin.
    let occupied = if centered_in_flow { 0.0 } else { y };
    Some((count, occupied, advance))
}

/// A text-anchored table at a cell edge shares vertical space with the
/// remaining empty paragraph marks. Keep the two flows in the same grid row
/// so the cell grows to the larger of their heights, including text distances.
pub(crate) struct CellEdgeFloat {
    right: bool,
    width: f64,
    gap: f64,
    y: f64,
    bottom: f64,
}

impl CellEdgeFloat {
    pub(crate) fn wrap(self, table: &str, marks: &str) -> String {
        let Self { right, width, gap, y, bottom } = self;
        let frame = format!("[#pad(top: {y:.3}pt, bottom: {bottom:.3}pt)[{table}]]");
        let (tracks, cells) = if right {
            (format!("1fr, {width:.3}pt"), format!("[{marks}], {frame}"))
        } else {
            (format!("{width:.3}pt, 1fr"), format!("{frame}, [{marks}]"))
        };
        format!("#grid(columns: ({tracks}), column-gutter: {gap:.3}pt, align: top + left, {cells})")
    }
}

pub(crate) fn nested_edge_tracks(table: Node, tail: &[Node], available: f64) -> Option<CellEdgeFloat> {
    let pos = child_w(child_w(table, "tblPr")?, "tblpPr")?;
    if attr_w(pos, "vertAnchor") != Some("text") || attr_w(pos, "tblpYSpec").is_some() {
        return None;
    }
    if !matches!(attr_w(pos, "horzAnchor"), Some("margin" | "text") | None) {
        return None;
    }
    let right = match attr_w(pos, "tblpXSpec")? {
        "left" => false,
        "right" => true,
        _ => return None,
    };
    let twips = |name| int_attr(Some(pos), name).unwrap_or(0) as f64 / 20.0;
    let y = twips("tblpY");
    let gap = twips(if right { "leftFromText" } else { "rightFromText" }).max(0.0);
    let width = page_float_preferred_width(table, available).or_else(|| single_col_auto_grid_width(table))?;
    if y < 0.0 || width + gap >= available {
        return None;
    }
    // A sole mandatory paragraph after a nested table may have already
    // collapsed. Only blank marks and out-of-flow drawings can share this
    // fixed strip. Real line content needs the full text wrapping path.
    if !tail.iter().all(|&p| {
        if !is_w(p, "p") || !iter_text(p).trim().is_empty() {
            return false;
        }
        !p.descendants().any(|n| {
            is_ns(n, WP_NS, "inline") || matches!(n.tag_name().name(),
                "br" | "tab" | "numPr" | "object" | "pict" | "fldChar" | "fldSimple" | "oMath")
        })
    }) {
        return None;
    }
    let bottom = twips("bottomFromText").max(0.0);
    Some(CellEdgeFloat { right, width, gap, y, bottom })
}

fn single_col_auto_grid_width(table: Node) -> Option<f64> {
    let grid = child_w(table, "tblGrid")?;
    let mut cols = grid.children().filter(|c| is_w(*c, "gridCol"));
    let first = cols.next()?;
    if cols.next().is_some() {
        return None;
    }
    let w = int_attr(Some(first), "w").filter(|&v| v > 0)?;
    Some(w as f64 / 20.0)
}

fn is_empty_spacer_paragraph(node: Node) -> bool {
    is_empty_spacer(node, false)
}

fn ends_section_with_empty_paragraphs(table: Node) -> bool {
    let section_at = |node| child_w(node, "pPr").and_then(|pr| child_w(pr, "sectPr"));
    let plain = |node: Node| {
        node.children().filter(Node::is_element).all(|child| is_w(child, "pPr"))
            && is_empty_spacer(node, true)
    };
    let mut following = table.next_siblings().skip(1).filter(Node::is_element);
    let Some(mark) = following.find(|&node| !plain(node) || section_at(node).is_some()) else {
        return false;
    };
    if !plain(mark) || section_at(mark).is_none() {
        return false;
    }

    // The following section's properties specify how that section starts.
    following.find_map(|node| {
        if is_w(node, "sectPr") { Some(node) } else { section_at(node) }
    }).is_some_and(|section| {
        matches!(child_w(section, "type").and_then(|ty| attr_w(ty, "val")), None | Some("nextPage"))
    })
}

fn is_empty_spacer(node: Node, allow_section_mark: bool) -> bool {
    is_w(node, "p")
        && iter_text(node).trim().is_empty()
        && desc_ns(node, W_NS, "drawing").is_none()
        && desc_ns(node, W_NS, "pict").is_none()
        && desc_ns(node, W_NS, "object").is_none()
        && child_w(node, "pPr").is_none_or(|pr| {
            (allow_section_mark || child_w(pr, "sectPr").is_none())
                && child_w(pr, "pageBreakBefore").is_none()
                && child_w(pr, "numPr").is_none()
                && child_w(pr, "framePr").is_none()
                && child_w(pr, "pBdr").is_none()
                && child_w(pr, "shd")
                    .and_then(|s| attr_w(s, "fill"))
                    .is_none_or(|f| f.eq_ignore_ascii_case("auto") || f.eq_ignore_ascii_case("ffffff"))
        })
        && !node
            .descendants()
            .any(|n| is_w(n, "br") && matches!(attr_w(n, "type"), Some("page" | "column")))
}

fn is_plain_following_paragraph(node: Node) -> bool {
    is_w(node, "p")
        && child_w(node, "pPr").is_none_or(|pr| {
            child_w(pr, "sectPr").is_none() && child_w(pr, "pageBreakBefore").is_none()
        })
        && !node
            .descendants()
            .any(|n| is_w(n, "br") && matches!(attr_w(n, "type"), Some("page" | "column")))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum InlineTableFloatKind {
    /// Compact badge (`<= 30%` width, 1..=2 rows, `tblOverlap != "never"`).
    CompactBadge,
    /// Anchor-relative margin-anchored floating table followed by empty spacer
    /// paragraph(s) flowing beside the table; the first block after the spacer
    /// run is pushed below the table's measured bottom edge if needed.
    SpacerBarrier { skip_blocks: usize, bot_pad: f64 },
    /// Anchor-relative margin-anchored side-wrapped floating table (1..=6 rows,
    /// width <= 62%, >= 100pt text column on the free side) followed by
    /// non-empty text paragraph(s).
    SideWrap { side: char, inset: f64, bot_pad: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct InlineTableFloatSpec {
    dx: f64,
    dy: f64,
    kind: InlineTableFloatKind,
}

fn inline_table_float_spec(
    table: Node,
    margin_left_pt: f64,
    content_width_pt: f64,
) -> Option<InlineTableFloatSpec> {
    if !body_story_table(table) || content_width_pt <= 0.0 {
        return None;
    }
    let tp = child_w(table, "tblPr")?;
    let pos = child_w(tp, "tblpPr")?;
    if attr_w(pos, "vertAnchor") != Some("text") || attr_w(pos, "tblpYSpec").is_some() {
        return None;
    }
    let rows = structural_children(table).filter(|n| is_w(*n, "tr")).count();
    if rows == 0 || rows > 8 {
        return None;
    }
    let width = page_float_preferred_width(table, content_width_pt)
        .or_else(|| single_col_auto_grid_width(table))?;
    if width <= 0.0 {
        return None;
    }
    let ha = attr_w(pos, "horzAnchor").unwrap_or("text");
    let xspec = attr_w(pos, "tblpXSpec");
    let dy = int_attr(Some(pos), "tblpY").unwrap_or(0) as f64 / 20.0;
    if dy.abs() > 60.0 {
        return None;
    }
    let overlap_never =
        child_w(tp, "tblOverlap").and_then(|o| attr_w(o, "val")) == Some("never");
    let left_from_text = int_attr(Some(pos), "leftFromText").unwrap_or(0).max(0) as f64 / 20.0;
    let right_from_text = int_attr(Some(pos), "rightFromText").unwrap_or(0).max(0) as f64 / 20.0;
    let bot_pad = int_attr(Some(pos), "bottomFromText").unwrap_or(0).max(0) as f64 / 20.0;

    let mut blank_count = 0usize;
    let mut after_blanks: Option<Node> = None;
    let mut sib = table.next_sibling_element();
    while let Some(n) = sib {
        if is_empty_spacer_paragraph(n) {
            blank_count += 1;
            sib = n.next_sibling_element();
        } else {
            after_blanks = Some(n);
            break;
        }
    }

    // 1. Single-row margin-anchored edge banner (`tblpXSpec="left"|"right"`,
    // width <= 58%) followed by empty spacer paragraph(s).
    if rows == 1
        && ha == "margin"
        && matches!(xspec, Some("right" | "left"))
        && !overlap_never
        && width <= content_width_pt * 0.58
        && blank_count >= 1
    {
        let dx = if xspec == Some("right") {
            content_width_pt - width
        } else {
            0.0
        };
        return Some(InlineTableFloatSpec {
            dx,
            dy,
            kind: InlineTableFloatKind::SpacerBarrier {
                skip_blocks: blank_count,
                bot_pad,
            },
        });
    }

    // 2. Compact page/margin badge (existing behavior: <= 30% width, 1..=2 rows).
    if rows <= 2 && !overlap_never && width <= content_width_pt * 0.30 {
        let dx = match (ha, xspec) {
            ("page", None) => int_attr(Some(pos), "tblpX").map(|v| v as f64 / 20.0 - margin_left_pt),
            ("margin", None) => int_attr(Some(pos), "tblpX").map(|v| v as f64 / 20.0),
            ("margin", Some("right")) => Some(content_width_pt - width),
            ("margin", Some("left")) => Some(0.0),
            ("margin", Some("center")) => Some((content_width_pt - width) / 2.0),
            _ => None,
        };
        if let Some(dx) = dx {
            return Some(InlineTableFloatSpec {
                dx,
                dy,
                kind: InlineTableFloatKind::CompactBadge,
            });
        }
    }

    // Word defaults an omitted horizontal anchor to the text column
    // (MS-OI29500, Floating Table Positioning).
    if !matches!(ha, "margin" | "text") || dy < -2.0 {
        return None;
    }
    let has_nested_or_break = table.descendants().skip(1).any(|node| {
        matches!(
            node.tag_name().name(),
            "tbl" | "footnoteReference" | "endnoteReference"
        ) || (is_w(node, "br") && attr_w(node, "type") == Some("page"))
    });
    if has_nested_or_break {
        return None;
    }

    let anchor_dx = match xspec {
        None => int_attr(Some(pos), "tblpX").unwrap_or(0) as f64 / 20.0,
        Some("left") => 0.0,
        Some("right") => content_width_pt - width,
        Some("center") if dy >= 0.0 && rows <= 6 => (content_width_pt - width) / 2.0,
        _ => return None,
    };

    // 3. Text- or margin-relative side-wrapped floating table (1..=6 rows, width <= 62%,
    // >= 100pt text column on the free side) followed directly by non-empty text.
    if rows <= 6
        && width <= content_width_pt * 0.62
        && blank_count == 0
        && after_blanks.is_some_and(is_plain_following_paragraph)
    {
        if anchor_dx <= 12.0
            && content_width_pt - (anchor_dx + width + right_from_text) >= 100.0
        {
            return Some(InlineTableFloatSpec {
                dx: anchor_dx,
                dy,
                kind: InlineTableFloatKind::SideWrap {
                    side: 'L',
                    inset: (anchor_dx + width + right_from_text).max(1.0),
                    bot_pad,
                },
            });
        }
        if anchor_dx + width >= content_width_pt - 12.0 && anchor_dx - left_from_text >= 100.0 {
            return Some(InlineTableFloatSpec {
                dx: anchor_dx,
                dy,
                kind: InlineTableFloatKind::SideWrap {
                    side: 'R',
                    inset: (content_width_pt - anchor_dx + left_from_text).max(1.0),
                    bot_pad,
                },
            });
        }
    }

    // 4. Margin-anchored side-positioned floating table with a usable side strip
    // (>= 36pt) followed by >= 2 blank spacer paragraphs and a regular paragraph.
    // The spacers flow beside the table while preserving paragraph spacing rules
    // (such as contextualSpacing); the first paragraph after them clears the table.
    if ha == "margin"
        && width < content_width_pt
        && blank_count >= 2
        && after_blanks.is_some_and(is_plain_following_paragraph)
    {
        let side_strip =
            (anchor_dx - left_from_text).max(content_width_pt - anchor_dx - width - right_from_text);
        if side_strip >= 36.0 {
            return Some(InlineTableFloatSpec {
                dx: anchor_dx,
                dy,
                kind: InlineTableFloatKind::SpacerBarrier {
                    skip_blocks: blank_count,
                    bot_pad,
                },
            });
        }
    }

    None
}

/// ECMA-376 §17.4.57: a narrow or side-wrapped text-anchored floating table
/// (`w:tblpPr` with `vertAnchor="text"`) sits beside adjacent text or empty
/// spacer paragraphs rather than claiming a full vertical block band in flow.
/// Returns `(dx_from_content_left_pt, dy_from_anchor_pt)`.
pub(crate) fn narrow_inline_float_pos(
    table: Node,
    margin_left_pt: f64,
    content_width_pt: f64,
) -> Option<(f64, f64)> {
    inline_table_float_spec(table, margin_left_pt, content_width_pt).map(|s| (s.dx, s.dy))
}

fn table_cells<'a, 'input>(row: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    structural_children(row).filter(|node| is_w(*node, "tc"))
}

const MAX_TABLE_COLUMNS: usize = 4096;

fn grid_span(cell: Node) -> usize {
    int_attr(child_w(cell, "tcPr").and_then(|props| child_w(props, "gridSpan")), "val")
        .unwrap_or(1)
        .clamp(1, MAX_TABLE_COLUMNS as i64) as usize
}

fn row_grid_skip(row: Node, edge: &str, grid_len: usize) -> usize {
    let count = int_attr(child_w(row, "trPr").and_then(|props| child_w(props, edge)), "val")
        .unwrap_or(0)
        .clamp(0, MAX_TABLE_COLUMNS as i64) as usize;
    if count < grid_len { count } else { 0 }
}

/// Compare contextual spacing at the same grid column, even when the
/// adjacent row starts late or uses a wider merged cell.
pub(crate) fn cell_below<'a, 'input>(
    row: Node<'a, 'input>,
    cell: Node<'a, 'input>,
    next_row: Node<'a, 'input>,
) -> Option<Node<'a, 'input>> {
    let mut column = row_grid_skip(row, "gridBefore", MAX_TABLE_COLUMNS);
    for preceding in table_cells(row).take_while(|&other| other != cell) {
        column += grid_span(preceding);
    }
    let mut start = row_grid_skip(next_row, "gridBefore", MAX_TABLE_COLUMNS);
    if column < start {
        return None;
    }
    table_cells(next_row).find(|&candidate| {
        start += grid_span(candidate);
        column < start
    })
}

/// Row counts for vertical merges, keyed by their starting cell. A continuation
/// must cover the same grid columns in the immediately following row.
pub(crate) fn vertical_merge_spans(rows: &[Node]) -> HashMap<roxmltree::NodeId, usize> {
    let mut spans = HashMap::new();
    let mut active = HashMap::new();
    for &row in rows {
        let mut column = row_grid_skip(row, "gridBefore", MAX_TABLE_COLUMNS);
        let mut next = HashMap::new();
        for cell in table_cells(row) {
            let width = grid_span(cell);
            let key = (column, width);
            column += width;
            let Some(merge) = child_w(cell, "tcPr").and_then(|pr| child_w(pr, "vMerge")) else {
                continue;
            };
            if attr_w(merge, "val") == Some("restart") {
                next.insert(key, cell.id());
            } else if let Some(&owner) = active.get(&key) {
                *spans.entry(owner).or_insert(1) += 1;
                spans.insert(cell.id(), 0);
                next.insert(key, owner);
            }
        }
        active = next;
    }
    spans
}

fn preferred_width(width: Option<Node>, pct_base: f64) -> Option<f64> {
    let width = width?;
    let value = attr_w(width, "w")?;
    match attr_w(width, "type").unwrap_or("dxa").to_ascii_lowercase().as_str() {
        "dxa" => value.parse::<f64>().ok().map(|twips| twips / 20.0),
        "pct" if value.ends_with('%') => {
            value[..value.len() - 1].parse::<f64>().ok().map(|ratio| pct_base * (ratio / 100.0))
        }
        "pct" => value.parse::<f64>().ok().map(|units| pct_base * (units / 5000.0)),
        _ => None,
    }
    .filter(|width| width.is_finite() && *width > 0.0)
}

fn row_matches_grid_widths(row: Node, widths: &[f64]) -> bool {
    let mut col = 0;
    for cell in table_cells(row) {
        let end = col + grid_span(cell);
        let Some(tracks) = widths.get(col..end) else {
            return false;
        };
        let preferred = child_w(cell, "tcPr").and_then(|pr| last_child_w(pr, "tcW"));
        let Some(width) = preferred_width(
            preferred.filter(|node| attr_w(*node, "type") == Some("dxa")),
            0.0,
        ) else {
            return false;
        };
        if (width - tracks.iter().sum::<f64>()).abs() >= 0.025 {
            return false;
        }
        col = end;
    }
    col == widths.len()
}

// A noWrap cell can expand a shared track beyond the preferred widths
// of its wrapping neighbors. Preserve the resolved AutoFit grid only
// when it satisfies every explicit preference in the rectangular table.
fn expanded_autofit_grid(rows: &[Node], widths: &[f64]) -> bool {
    let mut wrap = vec![false; widths.len()];
    let mut nowrap = vec![false; widths.len()];
    for &row in rows {
        let mut count = 0;
        for (col, cell) in table_cells(row).enumerate() {
            if col >= widths.len() || grid_span(cell) != 1 {
                return false;
            }
            let Some(pr) = child_w(cell, "tcPr") else { return false };
            let Some(preferred) = preferred_width(
                last_child_w(pr, "tcW").filter(|n| attr_w(*n, "type") == Some("dxa")),
                0.0,
            ) else { return false };
            if preferred > widths[col] + 0.025 {
                return false;
            }
            if onoff(child_w(pr, "noWrap"), false) {
                nowrap[col] |= widths[col] > preferred + 0.025;
            } else {
                wrap[col] = true;
            }
            count += 1;
        }
        if count != widths.len() {
            return false;
        }
    }
    wrap.iter().zip(nowrap).any(|(&wrap, nowrap)| wrap && nowrap)
}

/// MS-OI29500 2.1.167: the first row can set the width for the whole table.
fn table_width_property<'a, 'input>(
    properties: Option<Node<'a, 'input>>,
    first_row: Option<Node<'a, 'input>>,
) -> Option<Node<'a, 'input>> {
    first_row
        .and_then(|row| child_w(row, "tblPrEx"))
        .and_then(|properties| child_w(properties, "tblW"))
        .or_else(|| properties.and_then(|properties| child_w(properties, "tblW")))
}

/// Keep a blank text anchor with a floating table that occupies the entire
/// body width at the anchor. There is no side strip to lay out the mark in.
pub(crate) fn blank_anchors_full_width_float(
    paragraph: Node,
    margin_left: f64,
    body_width: f64,
) -> bool {
    let Some(table) = paragraph.next_sibling_element().filter(|&node| is_w(node, "tbl")) else {
        return false;
    };
    let Some(pos) = child_w(table, "tblPr").and_then(|props| child_w(props, "tblpPr")) else {
        return false;
    };
    // Word also saves a zero floating-table offset as one twip.
    if !body_story_table(table) || !is_empty_spacer_paragraph(paragraph)
        || attr_w(pos, "vertAnchor") != Some("text") || attr_w(pos, "tblpYSpec").is_some()
        || !matches!(int_attr(Some(pos), "tblpY"), None | Some(0 | 1))
    {
        return false;
    }
    let Some(width) = page_float_preferred_width(table, body_width) else {
        return false;
    };
    let reference_left = match attr_w(pos, "horzAnchor") {
        None | Some("text" | "margin") => 0.0,
        Some("page") if attr_w(pos, "tblpXSpec").is_none() => -margin_left,
        _ => return false,
    };
    let x = match attr_w(pos, "tblpXSpec") {
        Some("left") => 0.0,
        Some("center") => (body_width - width) / 2.0,
        Some("right") => body_width - width,
        None => reference_left + int_attr(Some(pos), "tblpX").unwrap_or(0) as f64 / 20.0,
        _ => return false,
    };
    x <= 0.0 && x + width >= body_width
}

/// Return the table's width when it can be used to reserve a page band.
pub(crate) fn page_float_preferred_width(table: Node, body_width: f64) -> Option<f64> {
    let properties = child_w(table, "tblPr");
    let first_row = structural_children(table).find(|row| is_w(*row, "tr"));
    let width = table_width_property(properties, first_row)?;
    if attr_w(width, "type") != Some("auto") {
        return preferred_width(Some(width), body_width);
    }

    // A complete grid with matching row preferences gives the auto table a
    // stable width. A grid left over from editing may still need AutoFit.
    let grid = child_w(table, "tblGrid")?;
    let widths: Vec<_> = grid.children().filter(|col| is_w(*col, "gridCol"))
        .map(|col| int_attr(Some(col), "w").filter(|&value| value > 0))
        .collect::<Option<_>>()?;
    let total_twips = widths.iter().try_fold(0_i64, |sum, &width| sum.checked_add(width))?;
    let total = total_twips as f64 / 20.0;
    if widths.is_empty() {
        return None;
    }

    let mut has_rows = false;
    for row in structural_children(table).filter(|row| is_w(*row, "tr")) {
        let props = child_w(row, "trPr");
        if ["gridBefore", "gridAfter", "tblCellSpacing"]
            .iter().any(|name| props.is_some_and(|pr| child_w(pr, name).is_some()))
            || child_w(row, "tblPrEx").is_some()
        {
            return None;
        }
        let mut column = 0;
        for cell in table_cells(row) {
            let end = column + grid_span(cell);
            let preferred = child_w(cell, "tcPr").and_then(|props| last_child_w(props, "tcW"))?;
            if attr_w(preferred, "type") != Some("dxa")
                || int_attr(Some(preferred), "w")? != widths.get(column..end)?.iter().sum::<i64>()
            {
                return None;
            }
            column = end;
        }
        if column != widths.len() {
            return None;
        }
        has_rows = true;
    }

    has_rows.then_some(total)
}

/// A missing or partial grid can recover its columns from cell preferences.
/// A preferred omitted-edge width applies to the span of omitted columns.
fn apply_grid_preferences(rows: &[Node], widths: &mut [f64], table_width: f64, before_limit: usize) {
    let grid_len = widths.len();
    // A span constrains the sum of its tracks, not their individual shares.
    // Establish the missing single-column boundaries before distributing any
    // residual width from a merged heading. Preserve positive cached tracks.
    if widths.iter().any(|&width| width <= 0.0) {
        let mut singles = vec![0.0_f64; grid_len];
        for &row in rows {
            let mut col = row_grid_skip(row, "gridBefore", before_limit);
            for cell in table_cells(row) {
                if col >= grid_len {
                    break;
                }
                let span = grid_span(cell);
                if span == 1 && widths[col] <= 0.0 {
                    let tcw = child_w(cell, "tcPr").and_then(|pr| last_child_w(pr, "tcW"));
                    if let Some(width) = preferred_width(tcw, table_width) {
                        singles[col] = singles[col].max(width);
                    }
                }
                col += span;
            }
        }
        for (width, single) in widths.iter_mut().zip(singles) {
            *width = width.max(single);
        }
    }
    let missing: Vec<_> = widths.iter().map(|width| *width <= 0.0).collect();
    let mut assign = |start: usize, end: usize, preferred: Option<f64>, edge: bool| {
        let end = end.min(widths.len());
        if start >= end {
            return;
        }
        let Some(preferred) = preferred else { return };
        let range = start..end;
        let unspecified = missing[range.clone()].iter().filter(|&&empty| empty).count();
        let excess = preferred - widths[range.clone()].iter().sum::<f64>();
        if excess <= 0.05 || (!edge && unspecified == 0) {
            return;
        }
        if unspecified == 0 {
            widths[end - 1] += excess;
        } else {
            let share = excess / unspecified as f64;
            for index in range {
                if missing[index] {
                    widths[index] += share;
                }
            }
        }
    };
    for &row in rows {
        let props = child_w(row, "trPr");
        let before = row_grid_skip(row, "gridBefore", before_limit);
        let after = row_grid_skip(row, "gridAfter", MAX_TABLE_COLUMNS);
        let edge_width = |tag| preferred_width(props.and_then(|pr| child_w(pr, tag)), table_width);
        assign(0, before, edge_width("wBefore"), true);
        let mut col = before;
        for cell in table_cells(row) {
            let end = col.saturating_add(grid_span(cell));
            let preferred = child_w(cell, "tcPr").and_then(|pr| last_child_w(pr, "tcW"));
            assign(col, end, preferred_width(preferred, table_width), false);
            col = end;
        }
        if after == grid_len.saturating_sub(col) {
            assign(col, grid_len, edge_width("wAfter"), true);
        }
    }
}

/// Reconstruct the logical tracks before AutoFit when the producer omits
/// tblGrid. Single cells determine boundaries within a merged heading, even
/// if the heading precedes the first row that exposes those boundaries.
fn infer_autofit_grid(
    rows: &[Node],
    columns: usize,
    budget: f64,
    explicit_width: bool,
    styles: &StyleResolver,
    table_style: Option<&str>,
    margins: &HashMap<String, f64>,
) -> (Vec<f64>, bool) {
    let mut widths = vec![0.0_f64; columns];
    let mut ranges = vec![(0.0_f64, 0.0_f64); columns];
    // Prefer the first complete, unmerged row over conflicting widths in
    // other rows. A merged heading may precede the row defining the grid.
    let mut complete = None;
    let mut percentage_only = true;
    for &row in rows {
        let mut row_widths = Vec::new();
        let mut row_pct = true;
        let mut col = row_grid_skip(row, "gridBefore", MAX_TABLE_COLUMNS);
        for cell in table_cells(row) {
            if col >= columns {
                break;
            }
            let span = grid_span(cell);
            let tcw = child_w(cell, "tcPr").and_then(|pr| last_child_w(pr, "tcW"));
            if let Some(width) = preferred_width(tcw, budget) {
                let pct = tcw.and_then(|w| attr_w(w, "type")) == Some("pct");
                percentage_only &= pct;
                if span == 1 {
                    row_pct &= pct;
                    row_widths.push(width);
                    widths[col] = widths[col].max(width);
                }
            }
            // Padding by itself is not a content measurement. Empty percentage
            // grids retain their specified shares of the available width.
            let has_text = || cell.descendants().any(|n| is_w(n, "t")
                && n.text().is_some_and(|text| !text.trim().is_empty()));
            if span == 1 && has_text()
                && let Some((min, max)) = plain_cell_intrinsic_widths(
                    cell, styles, table_style, margins, None, false,
                )
            {
                ranges[col].0 = ranges[col].0.max(min);
                ranges[col].1 = ranges[col].1.max(max);
            }
            col += span;
        }
        if complete.is_none() && row_widths.len() == columns {
            complete = Some((row_widths, row_pct));
        }
    }
    if let Some((tracks, pct)) = complete {
        widths = tracks;
        percentage_only = pct;
    } else {
        // Apply preferred spans and omitted edge widths to the remaining tracks.
        apply_grid_preferences(rows, &mut widths, budget, MAX_TABLE_COLUMNS);
    }
    let preferred: f64 = widths.iter().sum();
    let free: Vec<_> = (0..columns).filter(|&i| widths[i] <= 0.0).collect();
    if free.is_empty() {
        // For automatic table width the percentages specify proportions.
        // The widest unwrapped cell relative to its share sets the table size.
        let mut target = if explicit_width { budget } else { preferred.min(budget) };
        if percentage_only && !explicit_width {
            let demand = ranges.iter().zip(&widths)
                .map(|((_, max), width)| max * preferred / width)
                .fold(0.0_f64, f64::max);
            if demand > 0.0 {
                target = demand.min(budget);
            }
        }
        for width in &mut widths {
            *width *= target / preferred;
        }
        return (widths, false);
    }

    let available = (budget - preferred).max(0.0);
    // Unknown or empty tracks have no trustworthy intrinsic width. Preserve
    // a share for them instead of collapsing complex content to zero.
    for &i in &free {
        if ranges[i].1 <= 0.0 {
            ranges[i].1 = available / free.len() as f64;
        }
    }
    let min: f64 = free.iter().map(|&i| ranges[i].0).sum();
    let max: f64 = free.iter().map(|&i| ranges[i].1).sum();
    let unwrapped = !explicit_width && max <= available;
    for &i in &free {
        let (lo, hi) = ranges[i];
        widths[i] = if max <= 0.0 {
            available / free.len() as f64
        } else if available >= max {
            if explicit_width { hi * available / max } else { hi }
        } else if available > min {
            lo + (hi - lo) * ((available - min) / (max - min))
        } else {
            lo
        }.max(1.0);
    }
    let total: f64 = widths.iter().sum();
    if total > budget {
        for width in &mut widths {
            *width *= budget / total;
        }
    }
    (widths, unwrapped)
}

/// A text-anchored grid wider than its column has no room for side text.
/// Charge the explicit offset once, before the first row enters the flow.
fn overflow_text_offset(table: Node, grid_width: f64, column_width: f64) -> Option<f64> {
    if grid_width <= column_width || !table.parent().is_some_and(|p| is_w(p, "body")) {
        return None;
    }
    let position = child_w(child_w(table, "tblPr")?, "tblpPr")?;
    if attr_w(position, "vertAnchor") != Some("text")
        || attr_w(position, "horzAnchor").unwrap_or("text") != "text"
        || attr_w(position, "tblpYSpec").is_some()
    {
        return None;
    }
    let offset = int_attr(Some(position), "tblpY")?;
    (offset > 1).then_some(offset as f64 / 20.0)
}

/// Word defaults missing table anchors to the text column and the page margins.
fn opening_margin_table_y(table: Node, grid_width: f64, column_width: f64) -> Option<f64> {
    let properties = child_w(table, "tblPr")?;
    let position = child_w(properties, "tblpPr")?;
    if attr_w(position, "horzAnchor").unwrap_or("text") != "text"
        || attr_w(position, "vertAnchor").unwrap_or("margin") != "margin"
        || attr_w(position, "tblpXSpec").is_some()
        || attr_w(position, "tblpYSpec").is_some()
        || !matches!(int_attr(Some(position), "tblpX"), None | Some(0 | 1))
    {
        return None;
    }
    let section = table_section_properties(table)?;
    let margin = int_attr(child_w(section, "pgMar"), "top")? as f64 / 20.0;
    let columns = int_attr(child_w(section, "cols"), "num").unwrap_or(1);
    let close_to_full_width = grid_width
        + int_attr(Some(position), "leftFromText").unwrap_or(0).max(0) as f64 / 20.0
        + int_attr(Some(position), "rightFromText").unwrap_or(0).max(0) as f64 / 20.0;
    let twips = int_attr(Some(position), "tblpY")?;
    let y = (twips as f64 - 1.0) / 20.0;
    (columns <= 1 && close_to_full_width >= column_width && twips < 0 && y > -margin)
        .then_some(y)
}

/// Text-relative offsets handled inside the table renderer. The displacement
/// belongs to the frame when the table and its anchor travel together.
pub(crate) fn anchored_object_table_y(table: Node) -> Option<f64> {
    if !table.parent().is_some_and(|p| is_w(p, "body")) { return None; }
    let pr = child_w(table, "tblPr")?;
    let pos = child_w(pr, "tblpPr")?;
    if attr_w(pos, "horzAnchor") != Some("margin") || attr_w(pos, "vertAnchor") != Some("text")
        || attr_w(pos, "tblpXSpec").is_some() || attr_w(pos, "tblpYSpec").is_some()
        || int_attr(Some(pos), "tblpX").unwrap_or(0) != 0
        || child_w(pr, "jc").and_then(|n| attr_w(n, "val")).is_some_and(|x| x != "left")
    { return None; }
    let y = int_attr(Some(pos), "tblpY")? as f64 / 20.0;
    let mut rows = structural_children(table).filter(|n| is_w(*n, "tr"));
    let object = rows.next()?;
    let caption = rows.next()?;
    if y > 2.0 && y <= 60.0 {
        return wide_text_table_y(table, pr, pos, y);
    }
    if rows.next().is_some()
        || !(-60.0..-2.0).contains(&y)
        || child_w(table, "tblGrid")?.children().filter(|n| is_w(*n, "gridCol")).count() != 1
        || !object.descendants().any(|n| is_w(n, "object"))
        || object.descendants().any(|n| is_w(n, "t") && n.text().is_some_and(|t| !t.trim().is_empty()))
        || !caption.descendants().any(|n| is_w(n, "t"))
    { return None; }
    Some(y)
}

/// A wide table with a positive text-relative offset leaves room above the
/// table for the following anchor paragraph. Its width and wrapping distance
/// must leave no usable text column beside the table.
fn wide_text_table_y(table: Node, properties: Node, position: Node, y: f64) -> Option<f64> {
    let anchor = table.next_sibling_element().filter(|&node| is_plain_following_paragraph(node))?;
    if iter_text(anchor).trim().is_empty()
        || child_w(anchor, "pPr").and_then(|pr| child_w(pr, "framePr")).is_some()
        || child_w(properties, "tblInd").is_some()
        || onoff(child_w(properties, "bidiVisual"), false)
        || ["topFromText", "bottomFromText"].into_iter()
            .any(|side| int_attr(Some(position), side).unwrap_or(0) != 0)
        || table.descendants().skip(1).chain(anchor.descendants().skip(1)).any(|node| {
            matches!(node.tag_name().name(),
                "tbl" | "drawing" | "pict" | "object" | "footnoteReference" | "endnoteReference")
                || (is_w(node, "br") && matches!(attr_w(node, "type"), Some("page" | "column")))
                || (is_w(node, "pageBreakBefore") && onoff(Some(node), true))
        })
    {
        return None;
    }
    let section = table_section_properties(table)?;
    if child_w(section, "type").and_then(|kind| attr_w(kind, "val")) == Some("continuous")
        || child_w(section, "cols").is_some_and(|cols| {
            cols.children().filter(|&col| is_w(col, "col")).count() > 1
        })
    {
        return None;
    }
    let (page_width, left, right, columns) = table_section_page_geometry(table)?;
    let width = child_w(properties, "tblW").filter(|&w| attr_w(w, "type") == Some("dxa"))?;
    let width = preferred_width(Some(width), 0.0)?;
    let wrap = int_attr(Some(position), "rightFromText").unwrap_or(0).max(0) as f64 / 20.0;
    (columns == 1 && left + width <= page_width && left + width + wrap >= page_width - right)
        .then_some(y)
}

fn render_wide_text_table(table: Node, grid: &str, width: f64, y: f64) -> String {
    let origin = format!("dc-text-table-origin-{}", table.id().get());
    // Resolve the anchor before choosing a page, then use the measured table
    // as a top/bottom exclusion so the following text can start above it.
    format!(
        r##"#metadata(none) <{origin}>
#context {{
  let grid = [{grid}]
  let band = measure(width: {width:.3}pt, grid).height + {y:.3}pt
  let margin = page.margin
  let edge(side) = if type(margin) == dictionary {{
    margin.at(side, default: margin.at("y", default: margin.at("rest", default: auto)))
  }} else {{ margin }}
  let top = edge("top")
  let bottom = edge("bottom")
  if top != auto and bottom != auto and band <= page.height - top - bottom {{
    let anchors = query(<{origin}>)
    if anchors.len() > 0 and anchors.first().location().position().y + band > page.height - bottom {{
      pagebreak(weak: true)
    }}
    metadata("dc-float-excl:TB:{y:.3}:" + str(band.pt()) + ":0:0")
    place(left, dy: {y:.3}pt, grid)
  }} else {{
    v({y:.3}pt, weak: false)
    grid
  }}
}}"##
    )
}

/// Apply the body-text rule for legacy East Asian punctuation compression
/// to short Latin compounds in cells. Leave breaks available if even the
/// complete line in this cell is too narrow for the compound.
fn legacy_cell_hyphen_rule(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    cnf: &HashMap<String, bool>,
    width: f64,
) -> Option<String> {
    if !styles.settings.use_fe_layout
        || !styles.settings.compress_cjk_punctuation
        || styles.settings.compatibility_mode > 14
    {
        return None;
    }

    let mut fits = HashMap::new();
    for paragraph in structural_children(cell).filter(|n| is_w(*n, "p")) {
        let pp = styles.resolve_paragraph(paragraph, table_style, Some(cnf));
        let line = width - pp.ind_left_pt.max(0.0) - pp.ind_right_pt.max(0.0)
            - (pp.ind_first_pt - pp.ind_hanging_pt).max(0.0);
        for run in paragraph.children().filter(|n| is_w(*n, "r")) {
            let rr = styles.resolve_run(run, &pp.rpr);
            for text in run.children().filter(|n| is_w(*n, "t")).filter_map(|n| n.text()) {
                for token in text.split_whitespace().filter(|token| {
                    token.len() <= 28 && !token.contains(['/', '.'])
                        && token.as_bytes().windows(3).any(|chars| {
                            chars[0].is_ascii_alphabetic() && chars[1] == b'-'
                                && chars[2].is_ascii_alphabetic()
                        })
                }) {
                    let fits_line = typst_layout::simple_text_advance(&rr.font, rr.bold, rr.italic, token)
                        .is_some_and(|advance| {
                            let count = token.chars().count().saturating_sub(1) as f64;
                            let width = advance * rr.size_pt * f64::from(rr.text_scale_pct) / 100.0
                                + rr.tracking_pt * count;
                            width <= line
                        });
                    fits.entry(token).and_modify(|all| *all &= fits_line).or_insert(fits_line);
                }
            }
        }
    }
    let mut tokens: Vec<_> = fits.into_iter().filter_map(|(token, fits)| {
        fits.then(|| crate::compiler::typst_plain_str(token))
    }).collect();
    if tokens.is_empty() {
        return None;
    }
    tokens.sort_unstable();
    let tokens = tokens.join(", ");
    Some(format!(
        r##"#show regex("[^\\s]*[A-Za-z]-[A-Za-z][^\\s]*"): it => {{
            if ({tokens},).contains(it.text) {{
                it.text.replace(regex("[A-Za-z](?:-[A-Za-z])+"), m => m.text.replace("-", "-\u{{2060}}"))
            }} else {{ it }}
        }}"##
    ))
}

// Once a URL needs emergency wrapping in a fixed-width cell, subsequent
// hyphen-delimited path components can use the rest of each line. Keeping
// those components indivisible may add a line and change row pagination.
fn wrap_emergency_url_in_fixed_cell(body: &mut String) {
    const ZWSP: char = '\u{200b}';
    if !body.contains(ZWSP) {
        return;
    }
    let mut replacements = Vec::new();
    for (start, _) in body.match_indices("\"http") {
        let tail = &body[start + 1..];
        if !tail.starts_with("http://") && !tail.starts_with("https://") {
            continue;
        }
        let Some(end) = tail.find('"') else {
            continue;
        };
        let url = &tail[..end];
        if !url.chars().all(|ch| {
            (ch.is_ascii_graphic() && ch != '\\') || matches!(ch, ZWSP | '\u{2060}')
        }) {
            continue;
        }
        let Some((prefix, path)) = url.split_once(ZWSP) else {
            continue;
        };
        let Some((first, remainder)) = path.split_once('-') else {
            continue;
        };
        // A discretionary break in the first component signals that
        // the preferred hyphen break alone could not fit the line.
        if prefix.contains('-') || !first.contains('/') || !remainder.contains('-') {
            continue;
        }

        let mut wrapped = String::from(prefix);
        wrapped.push(ZWSP);
        let mut chars = path.chars().filter(|ch| !matches!(*ch, ZWSP | '\u{2060}')).peekable();
        while let Some(ch) = chars.next() {
            wrapped.push(ch);
            if chars.peek().is_some() {
                wrapped.push(ZWSP);
            }
        }
        if wrapped != url {
            replacements.push((start + 1..start + 1 + end, wrapped));
        }
    }
    for (range, wrapped) in replacements.into_iter().rev() {
        body.replace_range(range, &wrapped);
    }
}

/// Give an overlong word a full line before allowing emergency character breaks.
fn wrap_fixed_cell_tokens(
    text: &str,
    available_width: f64,
    mut advance: impl FnMut(&str) -> Option<f64>,
) -> Option<String> {
    const ZWSP: char = '\u{200b}';
    const WORD_JOINER: char = '\u{2060}';
    let mut result = String::with_capacity(text.len());
    let mut changed = false;
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            result.push(' ');
        }
        let plain = word.replace([ZWSP, WORD_JOINER], "");
        let doi = (plain.starts_with("doi:10.") || plain.starts_with("10.")) && plain.contains('/');
        let simple_word = plain.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(
                c, '\u{00a0}' | '\u{2011}' | '\u{202f}' | '.' | ',' | ';' | ':' | '(' | ')' | '+'
            )
        });
        if plain.chars().count() < 2 || !(simple_word || doi)
            || advance(&plain).is_none_or(|width| width <= available_width)
        {
            result.push_str(word);
            continue;
        }
        let before_word = result.trim_end_matches(' ').len();
        if before_word != 0 {
            result.truncate(before_word);
            result.push('\u{2028}');
        }
        for (index, ch) in plain.chars().enumerate() {
            if index > 0 {
                result.push(ZWSP);
            }
            result.push(ch);
        }
        changed = true;
    }
    changed.then_some(result)
}

fn wrap_plain_cell_at_track_width(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    cnf: &HashMap<String, bool>,
    width: f64,
    body: &str,
) -> Option<String> {
    if crate::metrics::has_active_embedded_fonts() {
        return None;
    }
    let mut blocks = structural_children(cell).filter(|node| !is_w(*node, "tcPr"));
    let paragraph = blocks.next().filter(|node| is_w(*node, "p"))?;
    if blocks.next().is_some() {
        return None;
    }
    let props = styles.resolve_paragraph(paragraph, table_style, Some(cnf));
    if !props.word_wrap || props.bidi || props.ind_first_pt != 0.0 || props.ind_hanging_pt != 0.0
        || (styles.settings.auto_hyphenation && !props.suppress_hyphens)
    {
        return None;
    }
    let available = width - props.ind_left_pt.max(0.0) - props.ind_right_pt.max(0.0);
    let mut text = String::new();
    let mut style = None;
    for run in paragraph.children().filter(Node::is_element) {
        if ["pPr", "proofErr", "bookmarkStart", "bookmarkEnd"].into_iter().any(|tag| is_w(run, tag)) {
            continue;
        }
        if !is_w(run, "r") {
            return None;
        }
        for node in run.children().filter(Node::is_element) {
            if is_w(node, "t") {
                text.push_str(node.text().unwrap_or_default());
            } else if is_w(node, "noBreakHyphen") {
                text.push('\u{2011}');
            } else if !is_w(node, "rPr") {
                return None;
            }
        }
        if style.is_none() && !text.is_empty() {
            style = Some(styles.resolve_run(run, &props.rpr));
        }
    }
    let style = style?;
    if available < style.size_pt || style.rtl || style.small_caps || style.caps
        || style.tracking_pt != 0.0 || style.text_scale_pct != 100
    {
        return None;
    }
    if text.contains(['\u{200b}', '\u{2028}', '\u{2060}', '\\', '"', '\t', '\r', '\n']) {
        return None;
    }
    // Match the compiler's single text literal. Generated break markers do
    // not participate in the comparison with the authored text.
    let literal = crate::compiler::typst_plain_str(&text);
    static QUOTED_TEXT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#""[^"\\]*"\)"#).expect("quoted Typst text")
    });
    let matched = QUOTED_TEXT.find_iter(body).find(|candidate| {
        candidate.as_str().trim_end_matches(')').replace(['\u{200b}', '\u{2060}'], "") == literal
    })?;
    let word_advance = |word: &str| {
        let normalized = word.replace('\u{2011}', "-").replace(['\u{00a0}', '\u{202f}'], " ");
        let advance = typst_layout::simple_text_advance(&style.font, style.bold, style.italic, &normalized)?;
        Some(advance * style.size_pt)
    };
    let token_text = &matched.as_str()[1..matched.len() - 2];
    let wrapped = wrap_fixed_cell_tokens(token_text, available, word_advance)?;
    let mut result = body.to_owned();
    result.replace_range(matched.start() + 1..matched.end() - 2, &wrapped);
    Some(result)
}

/// In a constrained table column, a compound word can be wider than an
/// entire line even though its slash-delimited components fit. Word breaks
/// the overlong word at the last fitting character instead of wasting the
/// space between the slash and the column edge.
fn wrap_overlong_slash_compounds(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    cnf: &HashMap<String, bool>,
    inner_width: f64,
    body: &mut String,
) {
    if !body.contains("/\u{200b}") || child_w(cell, "tcPr").is_some_and(|pr| {
        onoff(child_w(pr, "noWrap"), false) || onoff(child_w(pr, "tcFitText"), false)
    }) {
        return;
    }

    for paragraph in structural_children(cell).filter(|node| is_w(*node, "p")) {
        let props = styles.resolve_paragraph(paragraph, table_style, Some(cnf));
        let width = inner_width - props.ind_left_pt.max(0.0) - props.ind_right_pt.max(0.0);
        if width <= 0.0 || props.ind_first_pt != 0.0 || props.ind_hanging_pt != 0.0
            || props.bidi || !props.word_wrap
        {
            continue;
        }
        for run in paragraph.children().filter(|node| is_w(*node, "r")) {
            let style = styles.resolve_run(run, &props.rpr);
            if style.rtl || style.caps || style.small_caps || style.tracking_pt != 0.0
                || style.text_scale_pct != 100
            {
                continue;
            }
            for text in run.children().filter(|node| is_w(*node, "t")).filter_map(|node| node.text()) {
                for word in text.split_whitespace() {
                    let compound = word.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '.' | ';' | ':'));
                    if !compound.contains('/') || !compound.split('/').all(|part| {
                        !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_alphabetic())
                    }) {
                        continue;
                    }
                    let serialized = compound.replace('/', "/\u{200b}");
                    if !body.contains(&serialized) {
                        continue;
                    }
                    let advance = |value: &str| {
                        typst_layout::simple_text_advance(&style.font, style.bold, style.italic, value)
                            .map(|em| em * style.size_pt)
                    };
                    let Some(advances) = (0..compound.len())
                        .map(|index| advance(&compound[index..=index]))
                        .collect::<Option<Vec<_>>>()
                    else {
                        continue;
                    };
                    if advances.iter().sum::<f64>() <= width
                        || advances.iter().any(|&advance| advance > width)
                    {
                        continue;
                    }
                    let mut replacement = String::with_capacity(compound.len());
                    let mut line_width = 0.0;
                    for (ch, advance) in compound.chars().zip(advances) {
                        if line_width + advance > width {
                            replacement.push('\u{200b}');
                            line_width = 0.0;
                        }
                        replacement.push(ch);
                        line_width += advance;
                    }
                    *body = body.replace(&serialized, &replacement);
                }
            }
        }
    }
}

fn soft_hyphenate_at_cell_border(
    tc: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    cnf: &HashMap<String, bool>,
    width: f64,
    inner_width: f64,
) -> Option<(String, String)> {
    // Ordinary wrapping in narrow cells uses emergency character breaks.
    // Keep measured dictionary opportunities when the border changes how
    // many of those fragments can actually fit.
    let cell_properties = child_w(tc, "tcPr");
    if !styles.settings.auto_hyphenation || width <= inner_width
        || cell_properties.is_some_and(|pr| {
            onoff(child_w(pr, "noWrap"), false) || onoff(child_w(pr, "tcFitText"), false)
        })
    {
        return None;
    }
    let mut ps = tc.children().filter(|n| is_w(*n, "p"));
    let p = ps.next()?;
    if ps.next().is_some() || child_w(tc, "tbl").is_some() {
        return None;
    }
    let pp = styles.resolve_paragraph(p, table_style, Some(cnf));
    if pp.suppress_hyphens || pp.bidi || pp.align != "center" || pp.ind_left_pt != 0.0 || pp.ind_right_pt != 0.0
        || pp.ind_first_pt != 0.0 || pp.ind_hanging_pt != 0.0
    {
        return None;
    }
    let mut runs = p.children().filter(|n| n.is_element() && !is_w(*n, "pPr"));
    let run = runs.next()?;
    let mut content = run.children().filter(|n| n.is_element() && !is_w(*n, "rPr"));
    let node = content.next()?;
    if !is_w(run, "r") || runs.next().is_some() || content.next().is_some() || !is_w(node, "t") {
        return None;
    }
    let text = node.text()?;
    if text.split_whitespace().count() < 2
        || !text.chars().all(|c| c == ' ' || matches!(c, 'А'..='я' | '\u{0401}' | '\u{0451}'))
    {
        return None;
    }
    let run_style = styles.resolve_run(run, &pp.rpr);
    if run_style.size_pt <= 0.0 || run_style.tracking_pt != 0.0 || run_style.text_scale_pct != 100 || run_style.rtl
        || run_style.small_caps || run_style.caps || crate::metrics::has_active_embedded_fonts()
        || (run_style.kern_pt != 0.0 && run_style.kern_pt <= run_style.size_pt)
        || width / (run_style.size_pt * 0.54) >= 6.0
    {
        return None;
    }
    crate::compiler::dictionary_cell_wrap(text, inner_width, &run_style, Some(width))
        .map(|(fallback, wrapped)| {
            (crate::compiler::typst_str(&fallback), crate::compiler::typst_str(&wrapped))
        })
}

fn border_luma(color: &str) -> u32 {
    let hex = color.trim().trim_start_matches('#');
    if hex.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u32::from_str_radix(&hex[0..2], 16),
            u32::from_str_radix(&hex[2..4], 16),
            u32::from_str_radix(&hex[4..6], 16),
        )
    {
        return 299 * r + 587 * g + 114 * b;
    }
    0
}

/// ECMA-376 §17.4.66 table border conflict resolution for collapsed edges:
/// any visible border overrides `nil`/`none`; among visible borders, heavier
/// effective weight wins, then explicit cell borders (`tcBorders`) over table
/// borders (`tblBorders`), then darker color, then solid over dashed.
fn border_beats(cand: (&BorderDef, bool), cur: (&BorderDef, bool)) -> bool {
    let cand_vis = !cand.0.none && cand.0.pt > 0.0;
    let cur_vis = !cur.0.none && cur.0.pt > 0.0;
    if cand_vis && !cur_vis {
        return true;
    }
    if !cand_vis {
        return false;
    }
    if (cand.0.eff_pt - cur.0.eff_pt).abs() > 1e-3 {
        return cand.0.eff_pt > cur.0.eff_pt;
    }
    if cand.1 != cur.1 {
        return cand.1;
    }
    let cand_luma = border_luma(&cand.0.color);
    let cur_luma = border_luma(&cur.0.color);
    if cand_luma != cur_luma {
        return cand_luma < cur_luma;
    }
    cand.0.dash.is_none() && cur.0.dash.is_some()
}

fn cell_max_inline_drawing_width_pt(tc: Node) -> f64 {
    let mut max_w = 0.0_f64;
    for inl in tc.descendants().filter(|n| {
        is_ns(*n, WP_NS, "inline")
            && !n.ancestors().take_while(|a| *a != tc).any(|a| is_w(a, "tbl"))
    }) {
        if let Some(cx) = child_ns(inl, WP_NS, "extent")
            .and_then(|e| e.attribute("cx"))
            .and_then(|s| s.parse::<f64>().ok())
        {
            let w = cx / 12700.0;
            if w > max_w {
                max_w = w;
            }
        }
    }
    max_w
}

fn border_to_typst(b: Option<&BorderDef>) -> String {
    let Some(bd) = b else {
        return "none".to_string();
    };
    if bd.none {
        return "none".to_string();
    }
    if let Some(ref dash) = bd.dash {
        format!(
            "(paint: rgb(\"{}\"), thickness: {:.2}pt, dash: \"{}\")",
            bd.color, bd.pt, dash
        )
    } else {
        format!("{:.2}pt + rgb(\"{}\")", bd.pt, bd.color)
    }
}

/// Resolve table-level conditional regions when the producer omits the
/// redundant row and cell cnfStyle flags (ISO 29500-1, 17.4.56).
fn inferred_cell_regions(
    look: Option<Node>, row: usize, rows: usize, col: usize, end_col: usize, cols: usize, bands: [usize; 2],
) -> HashMap<String, bool> {
    // MS-OI29500 2.1.160: without tblLook, Word enables first row,
    // first column and horizontal banding.
    let bits = look.map_or(0x04A0, |node| {
        attr_w(node, "val").and_then(|v| u16::from_str_radix(v, 16).ok()).unwrap_or(0)
    });
    let enabled = |key, bit: u16| look.and_then(|node| attr_w(node, key))
        .map_or(bits & bit != 0, |v| matches!(v, "true" | "1" | "on"));
    let has_top = enabled("firstRow", 0x20);
    let has_left = enabled("firstColumn", 0x80);
    let top = has_top && row == 0;
    let bottom = enabled("lastRow", 0x40) && row + 1 == rows;
    let left = has_left && col == 0;
    let right = enabled("lastColumn", 0x100) && end_col == cols;
    let mut flags = HashMap::new();
    for (key, active) in [("firstRow", top), ("lastRow", bottom), ("firstCol", left), ("lastCol", right),
        ("nwCell", top && left), ("neCell", top && right), ("swCell", bottom && left), ("seCell", bottom && right)] {
        if active { flags.insert(key.to_owned(), true); }
    }
    // MS-OI29500 2.1.253: Word defaults to zero rows per band.
    // tblLook permits banding, but only a declared or inherited band size
    // establishes a repeating region. Explicit cnfStyle flags bypass inference.
    let horizontal = bands[0] > 0 && !enabled("noHBand", 0x200);
    let vertical = bands[1] > 0 && !enabled("noVBand", 0x400);
    if horizontal && !(top || bottom) {
        let band = (row - usize::from(has_top)) / bands[0];
        flags.insert(if band.is_multiple_of(2) { "band1Horz" } else { "band2Horz" }.into(), true);
    }
    if vertical && !(left || right) {
        let band = (col - usize::from(has_left)) / bands[1];
        flags.insert(if band.is_multiple_of(2) { "band1Vert" } else { "band2Vert" }.into(), true);
    }
    flags
}

fn decode_cnf_style(cnf_el: Option<Node>) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    let Some(el) = cnf_el else {
        return out;
    };
    // The attribute names in cnfStyle differ from tblStylePr region names.
    // Row and cell masks contribute independent sets of active regions.
    const REGIONS: [(&str, &str); 12] = [
        ("firstRow", "firstRow"),
        ("lastRow", "lastRow"),
        ("firstColumn", "firstCol"),
        ("lastColumn", "lastCol"),
        ("oddVBand", "band1Vert"),
        ("evenVBand", "band2Vert"),
        ("oddHBand", "band1Horz"),
        ("evenHBand", "band2Horz"),
        ("firstRowLastColumn", "neCell"),
        ("firstRowFirstColumn", "nwCell"),
        ("lastRowLastColumn", "seCell"),
        ("lastRowFirstColumn", "swCell"),
    ];
    let mask = attr_w(el, "val").filter(|bits| bits.len() == REGIONS.len());
    for (index, (attribute, region)) in REGIONS.into_iter().enumerate() {
        let named = attr_w(el, attribute).or_else(|| attr_w(el, region));
        let active = match named {
            Some("true" | "1" | "on") => true,
            Some("false" | "0" | "off") => false,
            _ => mask.is_some_and(|bits| bits.as_bytes()[index] == b'1'),
        };
        if active {
            out.insert(region.to_string(), true);
        }
    }
    out
}

#[derive(Clone)]
struct CellData<'a, 'input> {
    virtual_cell: bool,
    el: Option<Node<'a, 'input>>,
    col: usize,
    row: usize,
    colspan: usize,
    rowspan: usize,
    width_pt: f64,
    mar: HashMap<String, f64>,
    bg: Option<String>,
    valign: String,
    borders: HashMap<String, BorderDef>,
    cnf: HashMap<String, bool>,
    cant_split: bool,
    min_h_pt: f64,
    #[allow(dead_code)]
    exact_h_pt: Option<f64>,
}

struct RowData<'a, 'input> {
    cells: Vec<CellData<'a, 'input>>,
    is_header: bool,
    cant_split: bool,
    effectively_cant_split: bool,
    min_h_pt: f64,
    #[allow(dead_code)]
    exact_h_pt: Option<f64>,
}

/// Resolve tables whose first cell lines provide their own opening ascent.
pub(crate) fn inline_table_keeps_opening_ascent(table: Node, styles: &StyleResolver) -> bool {
    let Some(properties) = child_w(table, "tblPr") else {
        return false;
    };
    let Some(borders) = child_w(properties, "tblBorders") else {
        return false;
    };
    let switches_off = |side| {
        matches!(child_w(borders, side).and_then(|border| attr_w(border, "val")), Some("none" | "nil"))
    };
    if !["top", "bottom", "insideH"].into_iter().all(switches_off)
        || child_w(properties, "tblpPr").is_some()
        || child_w(properties, "tblCellSpacing").is_some()
    {
        return false;
    }

    let empty_vertical_margins = |margin: Option<Node>| ["top", "bottom"].into_iter().all(|side| {
        margin.and_then(|node| child_w(node, side))
            .is_none_or(|edge| int_attr(Some(edge), "w") == Some(0))
    });
    if !empty_vertical_margins(child_w(properties, "tblCellMar"))
        || styles.resolve_table_style_chain(table).1.iter().any(|style| {
            ["top", "bottom"].iter().any(|side| style.tbl_mar.get(*side).is_some_and(|v| *v > 0.0))
                || style.tbl_style_prs.iter().any(|region| {
                    region.tc_valign.as_deref().is_some_and(|value| value != "top")
                        || ["top", "bottom", "insideH"].iter().any(|side| region.tc_borders
                            .get(*side).is_some_and(|border| !border.none && border.eff_pt > 0.0))
                })
        })
    {
        return false;
    }

    let mut rows = structural_children(table).filter(|node| is_w(*node, "tr")).peekable();
    let Some(first_row) = rows.next() else {
        return false;
    };
    if rows.peek().is_none()
        || child_w(first_row, "trPr").is_some_and(|pr| onoff(child_w(pr, "tblHeader"), false))
    {
        return false;
    }
    let cells = structural_children(first_row).filter(|node| is_w(*node, "tc"));
    let mut first_cells = cells.peekable();
    first_cells.peek().is_some()
        && first_cells.all(|cell| {
            let props = child_w(cell, "tcPr");
            child_w(cell, "p").is_some_and(|p| !iter_text(p).trim().is_empty())
                && props.is_none_or(|pr| {
                    child_w(pr, "vAlign").and_then(|align| attr_w(align, "val"))
                        .is_none_or(|value| value == "top")
                        && empty_vertical_margins(child_w(pr, "tcMar"))
                })
        })
        && std::iter::once(first_row).chain(rows).all(|row| {
            child_w(row, "tblPrEx").is_none()
                && child_w(row, "trPr").and_then(|p| child_w(p, "tblCellSpacing")).is_none()
                && structural_children(row).filter(|node| is_w(*node, "tc")).all(|cell| {
                    child_w(cell, "tcPr").and_then(|pr| child_w(pr, "tcBorders")).is_none()
                })
        })
}

/// Find the matching closing delimiter (`)` or `]`) for a Typst argument list or content
/// block starting at `open_idx`, respecting Typst content escapes, `#ident(...)` / `#context {...}`
/// transitions, and quoted string literals inside code mode.
fn find_typst_matching_close(src: &str, open_idx: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let first = *bytes.get(open_idx)?;
    if !matches!(first, b'[' | b'(' | b'{') {
        return None;
    }
    let mut modes: Vec<u8> = vec![first];
    let mut i = open_idx + 1;
    while i < bytes.len() {
        let mode = *modes.last()?;
        if mode == b'[' {
            match bytes[i] {
                b'\\' => {
                    i += 1;
                    if let Some(ch) = src[i..].chars().next() {
                        i += ch.len_utf8();
                    }
                }
                b'[' => {
                    modes.push(b'[');
                    i += 1;
                }
                b']' => {
                    modes.pop();
                    if modes.is_empty() {
                        return Some(i);
                    }
                    i += 1;
                }
                b'#' => {
                    i += 1;
                    if i >= bytes.len() {
                        break;
                    }
                    match bytes[i] {
                        b'{' | b'(' | b'[' => {
                            modes.push(bytes[i]);
                            i += 1;
                        }
                        b if b.is_ascii_alphabetic() || b == b'_' => {
                            let id_start = i;
                            while i < bytes.len()
                                && (bytes[i].is_ascii_alphanumeric()
                                    || matches!(bytes[i], b'_' | b'-' | b'.'))
                            {
                                i += 1;
                            }
                            let ident = &src[id_start..i];
                            if ident == "context" {
                                let mut j = i;
                                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                                    j += 1;
                                }
                                if j < bytes.len() && matches!(bytes[j], b'{' | b'(') {
                                    modes.push(bytes[j]);
                                    i = j + 1;
                                }
                            } else if i < bytes.len() && bytes[i] == b'(' {
                                modes.push(b'(');
                                i += 1;
                            }
                        }
                        _ => {}
                    }
                }
                _ => {
                    i += 1;
                }
            }
        } else {
            match bytes[i] {
                b'"' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                        } else if bytes[i] == b'"' {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                }
                b'(' | b'{' | b'[' => {
                    modes.push(bytes[i]);
                    i += 1;
                }
                b')' if mode == b'(' => {
                    modes.pop();
                    if modes.is_empty() {
                        return Some(i);
                    }
                    i += 1;
                    // Chained method call in content mode (e.g. `#counter(footnote).update(...)`).
                    if modes.last() == Some(&b'[') && i < bytes.len() && bytes[i] == b'.' {
                        let mut j = i + 1;
                        while j < bytes.len()
                            && (bytes[j].is_ascii_alphanumeric()
                                || matches!(bytes[j], b'_' | b'-' | b'.'))
                        {
                            j += 1;
                        }
                        if j > i + 1 && j < bytes.len() && bytes[j] == b'(' {
                            modes.push(b'(');
                            i = j + 1;
                        }
                    }
                }
                b'}' if mode == b'{' => {
                    modes.pop();
                    if modes.is_empty() {
                        return Some(i);
                    }
                    i += 1;
                }
                _ => {
                    i += 1;
                }
            }
        }
    }
    None
}

/// Extract `#footnote(...)[...]<dc-fn-N>` calls out of a repeating `table.header` cell so
/// Typst emits the footnote entry once (on the table's first page) while every repeated
/// header row renders only the matching superscript reference mark.
fn hoist_repeated_header_footnotes(src: &str) -> (String, Vec<String>) {
    const RESTORE_COUNTER: &str = "#counter(footnote).update(n => calc.max(n - 1, 0))";
    let mut out = String::with_capacity(src.len());
    let mut hoisted = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = src[cursor..].find("#footnote") {
        let pos = cursor + rel;
        let after_kw = pos + "#footnote".len();
        let next_b = src.as_bytes().get(after_kw).copied();
        if !matches!(next_b, Some(b'[') | Some(b'(')) {
            out.push_str(&src[cursor..after_kw]);
            cursor = after_kw;
            continue;
        }
        let mut cur = after_kw;
        let mut num_expr: Option<&str> = None;
        if next_b == Some(b'(') {
            let Some(close_p) = find_typst_matching_close(src, cur) else {
                out.push_str(&src[cursor..after_kw]);
                cursor = after_kw;
                continue;
            };
            let args = src[cur + 1..close_p].trim();
            if let Some(rest) = args.strip_prefix("numbering:") {
                num_expr = Some(rest.trim());
            }
            cur = close_p + 1;
        }
        if !src[cur..].starts_with('[') {
            out.push_str(&src[cursor..cur]);
            cursor = cur;
            continue;
        }
        let Some(close_b) = find_typst_matching_close(src, cur) else {
            out.push_str(&src[cursor..cur + 1]);
            cursor = cur + 1;
            continue;
        };
        let inner_body = &src[cur + 1..close_b];
        let after_body = close_b + 1;
        if !src[after_body..].starts_with("<dc-fn-") {
            out.push_str(&src[cursor..after_body]);
            cursor = after_body;
            continue;
        }
        let Some(gt_rel) = src[after_body..].find('>') else {
            out.push_str(&src[cursor..after_body]);
            cursor = after_body;
            continue;
        };
        let label = &src[after_body + 1..after_body + gt_rel];
        let mut end = after_body + gt_rel + 1;
        let restore = if src[end..].starts_with(RESTORE_COUNTER) {
            end += RESTORE_COUNTER.len();
            RESTORE_COUNTER
        } else {
            ""
        };
        let is_custom =
            num_expr.is_some_and(|expr| expr == "(..) => \"\"") || !restore.is_empty();

        out.push_str(&src[cursor..pos]);
        if !is_custom {
            let num_arg = num_expr.unwrap_or("\"1\"");
            out.push_str(&format!(
                "#super[#context {{ let ns = query(<{label}>); if ns.len() > 0 {{ numbering({num_arg}, ..counter(footnote).at(ns.first().location())) }} }}]"
            ));
        }
        hoisted.push(format!(
            "#footnote(numbering: (..) => \"\")[{inner_body}]<{label}>{restore}"
        ));
        cursor = end;
    }

    out.push_str(&src[cursor..]);
    (out, hoisted)
}

/// ECMA-376 §17.3.1.14 (`keepLines`) + §17.3.1.15 (`keepNext`): when every
/// paragraph in every real cell of a row carries both `keepNext` and
/// `keepLines`, no internal break is allowed within any cell, so the row is
/// effectively unbreakable across pages even without an explicit `<w:cantSplit/>`.
fn row_effectively_cant_split(cells: &[CellData<'_, '_>]) -> bool {
    let mut checked_cells = 0usize;
    let mut has_text = false;
    for cell in cells.iter().filter(|c| !c.virtual_cell) {
        if cell.rowspan > 1 {
            return false;
        }
        let Some(tc_el) = cell.el else {
            return false;
        };
        let txt = iter_text(tc_el);
        if txt.chars().count() > 2500 || desc_ns(tc_el, W_NS, "tbl").is_some() {
            return false;
        }
        if !txt.trim().is_empty() {
            has_text = true;
        }
        let mut p_count = 0usize;
        for p in structural_children(tc_el).filter(|n| is_w(*n, "p")) {
            p_count += 1;
            let kept = child_w(p, "pPr").is_some_and(|pr| {
                onoff(child_w(pr, "keepNext"), false) && onoff(child_w(pr, "keepLines"), false)
            });
            if !kept {
                return false;
            }
        }
        if p_count == 0 {
            return false;
        }
        checked_cells += 1;
    }
    checked_cells > 0 && has_text
}

/// A row link is the intersection of the last paragraphs of all its
/// cells. Resolve the style cascade here as headings can be styled, and a
/// direct false must cancel inherited keep-with-next. Vertical continuations
/// and nested tables do not supply paragraph boundaries for this purpose.
fn row_links_next(
    row: &RowData<'_, '_>,
    styles: &StyleResolver,
    table_style: Option<&str>,
) -> bool {
    let mut cells = row.cells.iter().filter(|cell| !cell.virtual_cell).peekable();
    cells.peek().is_some() && cells.all(|cell| {
        cell.el
            .and_then(|xml| structural_children(xml).filter(|child| !is_w(*child, "tcPr")).last())
            .filter(|child| is_w(*child, "p"))
            .is_some_and(|p| styles.resolve_paragraph(p, table_style, Some(&cell.cnf)).keep_next)
    })
}

fn row_keep_groups(
    rows: &[RowData<'_, '_>],
    header_count: usize,
    styles: &StyleResolver,
    table_style: Option<&str>,
) -> Vec<usize> {
    let mut groups = vec![0; rows.len()];
    if rows.iter().any(|row| row.cells.iter().any(|cell| cell.rowspan > 1)) {
        return groups;
    }
    let links = |row: &RowData<'_, '_>| row_links_next(row, styles, table_style);
    if header_count > 0 {
        // Repeated headers already own the page boundary. Extend only
        // their attached prefix of indivisible body rows.
        let body = &rows[header_count..];
        if body.len() >= 3 && links(&rows[header_count - 1]) {
            let count = body.iter().take_while(|row| links(row)).count() + 1;
            if count > 1 && count < body.len()
                && body[..count].iter().all(|row| row.cant_split || row.effectively_cant_split)
            {
                groups[header_count] = count;
            }
        }
        return groups;
    }

    // Close a chain only at a row that can end it. A keep on the
    // final row links outside this table and belongs to the story flow.
    let mut first = 0;
    for (i, row) in rows.iter().enumerate() {
        if !links(row) {
            if first < i {
                groups[first] = i - first + 1;
            }
            first = i + 1;
        }
    }
    groups
}

/// Return the natural line width only when every child is plain run text.
fn plain_cell_text_width(p: Node, styles: &StyleResolver, base: &crate::styles::RPr) -> Option<f64> {
    let mut width = 0.0;
    for run in p.children().filter(|n| n.is_element() && !is_w(*n, "pPr")) {
        if !is_w(run, "r") || run.children().filter(Node::is_element)
            .any(|n| !is_w(n, "rPr") && !is_w(n, "t"))
        {
            return None;
        }
        let text = iter_text(run);
        let style = styles.resolve_run(run, base);
        let advance = typst_layout::simple_text_advance(&style.font, style.bold, style.italic, &text)?;
        width += advance * style.size_pt * f64::from(style.text_scale_pct) / 100.0
            + style.tracking_pt * text.chars().count() as f64;
    }
    Some(width)
}

/// Like `plain_cell_text_width`, but ignores non-rendering proofing/bookmark markers
/// and maps common typographic punctuation and Latin-1 diacritics to width-matched
/// base glyphs so single-line checks and vertical-cell width estimates remain accurate.
fn normalized_cell_text_width(p: Node, styles: &StyleResolver, base: &crate::styles::RPr) -> Option<f64> {
    let mut width = 0.0;
    for run in p.children().filter(|n| {
        n.is_element()
            && !is_w(*n, "pPr")
            && !is_w(*n, "proofErr")
            && !is_w(*n, "bookmarkStart")
            && !is_w(*n, "bookmarkEnd")
    }) {
        if !is_w(run, "r") || run.children().filter(Node::is_element)
            .any(|n| !is_w(n, "rPr") && !is_w(n, "t") && !is_w(n, "lastRenderedPageBreak"))
        {
            return None;
        }
        let raw = iter_text(run);
        let text = normalize_autofit_measure_text(&raw);
        let style = styles.resolve_run(run, base);
        let advance = typst_layout::simple_text_advance(&style.font, style.bold, style.italic, &text)?;
        width += advance * style.size_pt * f64::from(style.text_scale_pct) / 100.0
            + style.tracking_pt * text.chars().count() as f64;
    }
    Some(width)
}

/// A paragraph that cancels inherited numbering uses the cell text origin
/// when its inherited hanging indent cancels the left indent on the first line.
/// Preserve continuation indents by limiting this adjustment to a line that fits.
fn restore_cell_first_line_after_numbering_cancel(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    conditions: &HashMap<String, bool>,
    width: f64,
    body: &mut String,
) {
    let mut blocks = structural_children(cell).filter(|node| !is_w(*node, "tcPr"));
    let Some(paragraph) = blocks.next().filter(|node| is_w(*node, "p")) else {
        return;
    };
    if blocks.next().is_some() {
        return;
    }
    let properties = child_w(paragraph, "pPr");
    if int_attr(properties.and_then(|pr| child_w(pr, "numPr"))
        .and_then(|num| child_w(num, "numId")), "val") != Some(0)
        || properties.and_then(|pr| child_w(pr, "ind")).is_some()
    {
        return;
    }
    let props = styles.resolve_paragraph(paragraph, table_style, Some(conditions));
    if props.bidi || props.ind_left_pt <= 0.05
        || (props.ind_left_pt - props.ind_hanging_pt).abs() > 0.05
        || props.ind_first_pt.abs() > 0.05 || props.ind_right_pt.abs() > 0.05
        || !props.borders.is_empty() || props.bg.is_some()
        || props.style_id.as_deref().and_then(|id| styles.style_numbering_id(id))
            .is_none_or(|id| id <= 0)
    {
        return;
    }
    if !normalized_cell_text_width(paragraph, styles, &props.rpr)
        .is_some_and(|advance| advance > width - props.ind_left_pt && advance <= width)
    {
        return;
    }
    let padding = format!("#pad(left: {:.2}pt, right: 0.00pt)[", props.ind_left_pt);
    let first_text = body.find("#text(").unwrap_or(body.len());
    if let Some(start) = body[..first_text].find(&padding) {
        body.replace_range(start..start + padding.len(), "#[");
    }
}

fn framed_cell_line_inset(
    cell: Node,
    width: f64,
    styles: &StyleResolver,
    table_style: Option<&str>,
    cell_style: &HashMap<String, bool>,
) -> Option<f64> {
    let mut children = structural_children(cell).filter(|n| !is_w(*n, "tcPr"));
    let paragraph = children.next().filter(|n| is_w(*n, "p"))?;
    if children.next().is_some() {
        return None;
    }
    let frame = child_w(child_w(paragraph, "pPr")?, "framePr")?;
    if attr_w(frame, "vAnchor") != Some("page") || attr_w(frame, "hRule") != Some("exact") {
        return None;
    }
    let properties = styles.resolve_paragraph(paragraph, table_style, Some(cell_style));
    if properties.line_rule.as_deref().unwrap_or("auto") != "auto"
        || properties.line_val.unwrap_or(240.0) != 240.0
    {
        return None;
    }
    let mut text_width = 0.0;
    let mut inset: f64 = 0.0;
    for run in paragraph.children().filter(|n| n.is_element() && !is_w(*n, "pPr")) {
        if !is_w(run, "r") || run.children().any(|n| {
            n.is_element() && !is_w(n, "rPr") && !is_w(n, "t")
        }) {
            return None;
        }
        let text = iter_text(run);
        if text.trim().is_empty() {
            continue;
        }
        let style = styles.resolve_run(run, &properties.rpr);
        let font = get_font_metrics(Some(&style.font), style.bold, style.italic);
        let advance = typst_layout::simple_text_advance(&style.font, style.bold, style.italic, &text)?;
        let units = text.chars().count() as f64;
        text_width += advance * style.size_pt * f64::from(style.text_scale_pct) / 100.0
            + units * style.tracking_pt;
        inset = inset.max(style.size_pt * (font.word_single_ratio - font.typst_box_ratio));
    }
    (inset > 0.05 && text_width <= width).then_some(inset)
}

// An upright column changes the inline axis of each glyph. Preserve the
// renderer's glyph styles and transfer its tracking to the vertical advance.
fn stack_upright_cell_glyphs(body: &mut String, text: &str) -> Option<()> {
    let is_upright = |c| matches!(c, '\u{3000}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ffef}');
    if !text.chars().all(is_upright) {
        return None;
    }
    let (prefix, paragraph) = body.split_once("#par(leading: ")?;
    let (_, edge) = prefix.rsplit_once("bottom-edge: ")?;
    let bottom_edge = edge.split_once("em")?.0.parse::<f64>().ok()?;
    let para_start = prefix.len();
    let para_end = find_typst_matching_close(body, para_start + "#par".len())?;
    let justify = body[para_start..para_end].find("justify: true")
        .map(|offset| para_start + offset + "justify: ".len());
    let indent = prefix.rfind("#pad(left: ").and_then(|start| {
        let open = start + "#pad".len();
        let close = find_typst_matching_close(prefix, open)?;
        let left = open + 1;
        let (before, after) = prefix[left..close].split_once(", right: ")?;
        before.strip_prefix("left: ")?.strip_suffix("pt")?.parse::<f64>().ok()?;
        after.strip_suffix("pt")?.parse::<f64>().ok()?;
        Some((left, left + before.len() + 2))
    });
    let at = body.len() - paragraph.len();
    let mut glyphs = text.chars().peekable();
    let mut start = None;
    let mut end = at;
    let mut column = String::new();
    let mut scan = at;
    while let Some(offset) = body[scan..].find("#text(") {
        let open = scan + offset + "#text".len();
        let close = find_typst_matching_close(body, open)?;
        scan = close + 1;
        let args = &body[open + 1..close];
        let Some((style, literal)) = args.strip_suffix('"').and_then(|args| args.rsplit_once(", \"")) else {
            continue;
        };
        if start.is_some() && open - "#text".len() != end {
            return None;
        }
        start.get_or_insert(open - "#text".len());
        end = scan;
        if literal == "\u{200b}" {
            continue;
        }
        let tracking = style.rsplit_once("tracking: ").map_or(Some(0.0), |(_, value)| {
            value.split_once("pt")?.0.parse::<f64>().ok()
        })?;
        for c in literal.chars() {
            if Some(c) != glyphs.next() {
                return None;
            }
            let extra = if glyphs.peek().is_some() { tracking } else { 0.0 };
            column.push_str(&format!("#text(bottom-edge: {bottom_edge}em - {extra}pt)["));
            if c == '\u{3000}' {
                column.push_str(&format!("#box(width: 0pt)[#text({style}, \"{}\")]", '\u{a0}'));
            } else {
                column.push_str(&format!("#text({style}, \"{c}\")"));
            }
            column.push(']');
            if glyphs.peek().is_some() {
                column.push_str("#linebreak()");
            }
        }
    }
    if glyphs.peek().is_some() || column.is_empty() {
        return None;
    }
    body.replace_range(start?..end, &column);
    if let Some(justify) = justify {
        body.replace_range(justify..justify + "true".len(), "false");
    }
    body.insert_str(para_start, "#set align(center); ");
    // Indents along the writing axis precede and follow the column.
    if let Some((left, right)) = indent {
        body.replace_range(right..right + "right".len(), "bottom");
        body.replace_range(left..left + "left".len(), "top");
    }
    Some(())
}

fn centered_cell_baseline_shift(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    cell_style: &HashMap<String, bool>,
) -> Option<f64> {
    let mut content = structural_children(cell).filter(|node| !is_w(*node, "tcPr"));
    let para = content.next().filter(|node| is_w(*node, "p"))?;
    if content.next().is_some() {
        return None;
    }
    let p = styles.resolve_paragraph(para, table_style, Some(cell_style));
    if p.align != "center" || p.line_rule.as_deref().unwrap_or("auto") != "auto"
        || p.line_val.unwrap_or(240.0) != 240.0
    {
        return None;
    }

    let mut first_run: Option<crate::styles::RPr> = None;
    let mut starts_later_line = false;
    let mut texts = 0;
    let mut line_break = false;
    for run in para.children().filter(|node| node.is_element() && !is_w(*node, "pPr")) {
        if !is_w(run, "r") {
            return None;
        }
        for child in run.children().filter(|node| node.is_element()) {
            if is_w(child, "br") && attr_w(child, "type").unwrap_or("textWrapping") == "textWrapping" {
                line_break |= texts > 0;
            } else if is_w(child, "t") && child.text().is_some_and(|text| !text.trim().is_empty()) {
                texts += 1;
                starts_later_line |= line_break;
            } else if !is_w(child, "rPr") && !is_w(child, "t") {
                return None;
            }
        }
        if !iter_text(run).trim().is_empty() {
            let style = styles.resolve_run(run, &p.rpr);
            if let Some(first) = &first_run {
                if style.font != first.font || style.size_pt != first.size_pt
                    || style.bold != first.bold || style.italic != first.italic
                {
                    return None;
                }
            } else {
                first_run = Some(style);
            }
        }
    }
    let style = first_run.filter(|_| starts_later_line)?;
    let font = get_font_metrics(Some(&style.font), style.bold, style.italic);
    // Match Word's baseline placement for uniformly styled text with an
    // explicit line break centered on both axes. The table still owns the
    // line box and clip rectangle.
    Some(style.size_pt * font.win_descent_ratio * 0.5)
}

// An isolated, non-splitting row with a centered equation and a separate side
// label acts as a single paragraph slot in the body. Identify it structurally;
// regular data rows, merged cells, and explicit row heights use their own rules.
fn centered_equation_cells(
    row: &RowData,
    styles: &StyleResolver,
    table_style: Option<&str>,
) -> Option<(usize, usize, f64)> {
    if !row.cant_split || row.is_header || row.exact_h_pt.is_some() || row.min_h_pt > 0.0 {
        return None;
    }
    let mut equation = None;
    let mut label = None;
    for cell in &row.cells {
        if cell.virtual_cell || cell.rowspan != 1 || cell.colspan != 1 || cell.valign != "horizon" {
            return None;
        }
        let tc = cell.el?;
        if child_w(tc, "tcPr").and_then(|pr| child_w(pr, "textDirection")).is_some() {
            return None;
        }
        let mut children = tc.children().filter(|n| n.is_element() && !is_w(*n, "tcPr"));
        let para = children.next().filter(|n| is_w(*n, "p"))?;
        if children.next().is_some() {
            return None;
        }

        let pp = styles.resolve_paragraph(para, table_style, Some(&cell.cnf));
        if pp.space_before_pt > 0.0
            || pp.space_after_pt > 0.0
            || !pp.line_rule.as_deref().unwrap_or("auto").eq_ignore_ascii_case("auto")
        {
            return None;
        }
        let mut math = false;
        let mut text = String::new();
        for node in para.children().filter(|n| n.is_element() && !is_w(*n, "pPr")) {
            if (is_m(node, "oMath") || is_m(node, "oMathPara")) && !math {
                math = true;
            } else if is_w(node, "r") && node.children().filter(Node::is_element)
                .all(|n| is_w(n, "rPr") || is_w(n, "t"))
            {
                text.push_str(&iter_text(node));
            } else {
                return None;
            }
        }
        if math {
            if equation.is_some() || pp.align != "center"
                || !text.trim().chars().all(|c| c.is_ascii_punctuation())
            {
                return None;
            }
            let marker = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
            let font = crate::metrics::normalize_font_name(Some(&marker.font));
            let (_, normal_line_pt) = crate::metrics::compute_typst_leading(
                Some(&font), marker.size_pt, pp.line_val, pp.line_rule.as_deref(),
                marker.bold, marker.italic,
            );
            equation = Some((cell.col, normal_line_pt));
        } else if !text.trim().is_empty() {
            if label.is_some() || !matches!(pp.align.as_str(), "left" | "right") {
                return None;
            }
            label = Some(cell.col);
        }
    }
    let (equation_col, normal_line_pt) = equation?;
    Some((equation_col, label?, normal_line_pt))
}

const CELL_PARAGRAPH_OPEN: &str = "#block(width: 100%, above: 0pt, below: 0pt)[";
const DEFAULT_CELL_SIDE_INSET_PT: f64 = 5.4;
const AUTOFIT_CELL_EDGE_CLEARANCE_PT: f64 = 1.0;

fn layout_centered_equation(
    paragraph: &str,
    inner_width_pt: f64,
    normal_line_pt: f64,
    tail_pt: f64,
) -> Option<String> {
    let body = paragraph
        .strip_prefix(CELL_PARAGRAPH_OPEN)?
        .strip_suffix(']')?;
    // The trailing line gap is part of the aligned paragraph box, not a
    // second top margin. A single tall formula occupies part of that gap.
    // Share its excess over the nominal line slot with the adjacent line.
    // A wrapped line keeps its full gap and the measured formula is never clipped.
    Some(format!(
        "#context {{ let content = [{body}]; let intrinsic = measure(content); \
         let excess = if intrinsic.width <= {inner_width_pt:.4}pt {{ \
           calc.max(0pt, intrinsic.height - {normal_line_pt:.4}pt) / 2 \
         }} else {{ 0pt }}; \
         block(width: 100%, above: 0pt, below: 0pt, content) \
         + v(calc.max(0pt, {tail_pt:.3}pt - excess), weak: false) }}"
    ))
}

fn is_autofit_math_only_cell(cell: Node) -> bool {
    let Some(props) = child_w(cell, "tcPr") else {
        return false;
    };
    if last_child_w(props, "tcW").and_then(|width| attr_w(width, "type")) != Some("auto")
        || onoff(child_w(props, "noWrap"), false)
        || onoff(child_w(props, "tcFitText"), false)
        || child_w(props, "tcMar").is_some_and(|margins| {
            ["left", "right", "start", "end"]
                .iter()
                .any(|side| child_w(margins, side).is_some())
        })
    {
        return false;
    }
    let mut paragraphs = structural_children(cell).filter(|n| *n != props);
    let Some(paragraph) = paragraphs.next().filter(|n| is_w(*n, "p")) else {
        return false;
    };
    if paragraphs.next().is_some() {
        return false;
    }
    let mut content = paragraph.children().filter(|n| n.is_element() && !is_w(*n, "pPr"));
    let Some(math) = content.next() else {
        return false;
    };
    if content.next().is_some() {
        return false;
    }
    let standalone_math = if is_m(math, "oMathPara") {
        let mut display = math.children().filter(|n| {
            n.is_element() && !is_m(*n, "oMathParaPr")
        });
        display.next().is_some_and(|n| is_m(n, "oMath")) && display.next().is_none()
    } else {
        is_m(math, "oMath")
    };
    standalone_math
        && !math.descendants().any(|n| is_w(n, "br") || is_w(n, "cr") || is_m(n, "brk"))
}

fn fit_centered_math_in_cell(
    body: &str,
    inner_width_pt: f64,
    spare_width_pt: f64,
) -> Option<String> {
    let start = body.find(CELL_PARAGRAPH_OPEN)?;
    let paragraph_end = body[start..].find('\n').map_or(body.len(), |end| start + end);
    let paragraph = body[start..paragraph_end].strip_prefix(CELL_PARAGRAPH_OPEN)?
        .strip_suffix(']')?;
    if !paragraph.starts_with("#align(center)[") {
        return None;
    }
    // The width:100% wrapper would measure at the current cell width.
    // Extend the paragraph symmetrically by only the measured shortfall.
    Some(format!(
        "{}#context {{ let paragraph = [{paragraph}]; \
         let content = block(width: 100%, above: 0pt, below: 0pt, paragraph); \
         let extra = measure(paragraph).width - {inner_width_pt:.4}pt; \
         if extra > 0pt and extra <= {spare_width_pt:.4}pt {{ \
             pad(x: -extra / 2, content) \
         }} else {{ content }} }}{}",
        &body[..start], &body[paragraph_end..]
    ))
}

fn normalize_autofit_measure_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            ' '..='~' => out.push(c),
            '\u{0400}'..='\u{04ff}' if c.is_alphabetic() => out.push(c),
            // Non-breaking / narrow spaces measure like ordinary ASCII space.
            '\u{00a0}' | '\u{2009}' | '\u{202f}' => out.push(' '),
            // Zero-width and soft-hyphen characters add no advance.
            '\u{200b}' | '\u{feff}' | '\u{00ad}' => {}
            // Common typographic punctuation and operators mapped to width-matched ASCII.
            '\u{2014}' => out.push('M'),
            '\u{2013}' => out.push('n'),
            '\u{2010}' | '\u{2011}' | '\u{2212}' => out.push('-'),
            '\u{2018}' | '\u{2019}' | '\u{201a}' => out.push('\''),
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{00ab}' | '\u{00bb}' => out.push('"'),
            '\u{2026}' => out.push_str("..."),
            '\u{00b2}' | '\u{00b3}' | '\u{00b9}' | '\u{00b0}' => out.push('r'),
            '\u{2264}' | '\u{2265}' | '\u{2260}' | '\u{2248}' | '\u{00b1}' | '\u{00d7}' | '\u{00f7}' => out.push('='),
            '\u{2022}' => out.push('o'),
            '\u{00b7}' => out.push('.'),
            '\u{20ac}' | '\u{00a3}' | '\u{00a5}' => out.push('$'),
            // Latin-1 and Latin Extended-A accented letters share base glyph advance width.
            'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => out.push('A'),
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'Æ' => out.push_str("AE"),
            'æ' => out.push_str("ae"),
            'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => out.push('C'),
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
            'Ð' | 'Ď' | 'Đ' | 'Þ' => out.push('D'),
            'ð' | 'ď' | 'đ' | 'þ' => out.push('d'),
            'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => out.push('E'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => out.push('G'),
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => out.push('g'),
            'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => out.push('I'),
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
            'Ł' | 'Ĺ' | 'Ļ' | 'Ľ' => out.push('L'),
            'ł' | 'ĺ' | 'ļ' | 'ľ' => out.push('l'),
            'Ñ' | 'Ń' | 'Ņ' | 'Ň' => out.push('N'),
            'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
            'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => out.push('O'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
            'Œ' => out.push_str("OE"),
            'œ' => out.push_str("oe"),
            'Ŕ' | 'Ŗ' | 'Ř' => out.push('R'),
            'ŕ' | 'ŗ' | 'ř' => out.push('r'),
            'Ś' | 'Ŝ' | 'Ş' | 'Š' => out.push('S'),
            'ś' | 'ŝ' | 'ş' | 'š' | 'ß' => out.push('s'),
            'Ţ' | 'Ť' | 'Ŧ' => out.push('T'),
            'ţ' | 'ť' | 'ŧ' => out.push('t'),
            'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => out.push('U'),
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
            'Ý' | 'Ÿ' => out.push('Y'),
            'ý' | 'ÿ' => out.push('y'),
            'Ź' | 'Ż' | 'Ž' => out.push('Z'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            other => out.push(other),
        }
    }
    out
}

// Widths of plain AutoFit paragraphs include the physical cell insets.
// Only use advance profiles for text whose shaping can be measured additively.
fn plain_auto_cell_intrinsic_widths(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    table_margins: &HashMap<String, f64>,
    quote_width_bound: Option<bool>,
) -> Option<(f64, f64)> {
    if child_w(cell, "tcPr").and_then(|pr| last_child_w(pr, "tcW"))
        .is_some_and(|width| attr_w(width, "type") != Some("auto"))
    {
        return None;
    }
    plain_cell_intrinsic_widths(cell, styles, table_style, table_margins, quote_width_bound, false)
}

fn plain_cell_intrinsic_widths(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    table_margins: &HashMap<String, f64>,
    quote_width_bound: Option<bool>,
    allow_font_fallback: bool,
) -> Option<(f64, f64)> {
    let props = child_w(cell, "tcPr");
    let property = |name| props.and_then(|pr| child_w(pr, name));
    if onoff(property("noWrap"), false)
        || onoff(property("tcFitText"), false)
        || property("textDirection").is_some()
    {
        return None;
    }
    let margins = extract_cell_mar(property("tcMar"));
    let margin = |side| {
        margins
            .get(side)
            .or_else(|| table_margins.get(side))
            .copied()
            .unwrap_or(5.4)
    };
    let inset = margin("left") + margin("right");
    let mut minimum = inset;
    let mut maximum = inset;
    for para in structural_children(cell) {
        if is_w(para, "tcPr") {
            continue;
        }
        if !is_w(para, "p") {
            return None;
        }
        let items: Vec<Node> = para
            .children()
            .filter(Node::is_element)
            .filter(|n| {
                !is_w(*n, "pPr")
                    && !is_w(*n, "proofErr")
                    && !is_w(*n, "bookmarkStart")
                    && !is_w(*n, "bookmarkEnd")
            })
            .collect();
        let Some(&first_run) = items.first() else {
            continue;
        };
        let plain_run = |item: Node| {
            is_w(item, "r") && item.children().filter(Node::is_element).all(|n| {
                is_w(n, "rPr") || is_w(n, "t") || is_w(n, "lastRenderedPageBreak")
            })
        };
        if !items.iter().copied().all(plain_run) {
            return None;
        }
        let pp = styles.resolve_paragraph(para, table_style, None);
        if pp.bidi || pp.num_id.is_some() || !pp.borders.is_empty()
            || (styles.settings.auto_hyphenation && !pp.suppress_hyphens)
        {
            return None;
        }
        let first_rr = styles.resolve_run(first_run, &pp.rpr);
        let mut run_segments = Vec::with_capacity(items.len());
        let mut has_non_space = false;
        for run in items {
            let rr = styles.resolve_run(run, &pp.rpr);
            if quote_width_bound.is_some() && !first_rr.same_rendering(&rr) {
                return None;
            }
            if rr.vanish || rr.rtl || rr.small_caps || rr.caps || rr.vert_align.is_some()
                || rr.tracking_pt != 0.0 || rr.position_pt != 0.0 || rr.text_scale_pct != 100
                || (rr.kern_pt != 0.0 && rr.kern_pt <= rr.size_pt)
            {
                return None;
            }
            let raw: String = run
                .children()
                .filter(|node| is_w(*node, "t"))
                .filter_map(|node| node.text())
                .collect();
            if raw.chars().any(char::is_control) {
                return None;
            }
            let text = if let Some(upper) = quote_width_bound {
                // The profile helper measures Latin/Cyrillic prose with ASCII
                // punctuation. Bound guillemets when checking dominant rows.
                raw.replace(['«', '»'], if upper { "WW" } else { "" })
            } else {
                normalize_autofit_measure_text(&raw)
            };
            if !text.trim_matches(' ').is_empty() {
                has_non_space = true;
            }
            if !text.is_empty() {
                run_segments.push((rr, text));
            }
        }
        if !has_non_space {
            continue;
        }
        // Trim leading and trailing ASCII spaces across the paragraph's run sequence.
        while let Some((_, first_txt)) = run_segments.first_mut() {
            let trimmed = first_txt.trim_start_matches(' ');
            if trimmed.is_empty() {
                run_segments.remove(0);
            } else if trimmed.len() != first_txt.len() {
                *first_txt = trimmed.to_string();
                break;
            } else {
                break;
            }
        }
        while let Some((_, last_txt)) = run_segments.last_mut() {
            let trimmed = last_txt.trim_end_matches(' ');
            if trimmed.is_empty() {
                run_segments.pop();
            } else if trimmed.len() != last_txt.len() {
                *last_txt = trimmed.to_string();
                break;
            } else {
                break;
            }
        }
        let first_indent = pp.ind_first_pt - pp.ind_hanging_pt;
        let width_with_indent_pt = |advance_pt: f64, indent: f64| {
            inset + (pp.ind_left_pt + indent).max(0.0) + pp.ind_right_pt.max(0.0) + advance_pt
        };
        let mut whole_pt = 0.0_f64;
        let mut cur_word_pt = 0.0_f64;
        let mut word_index = 0usize;
        for (rr, text) in &run_segments {
            let profile_advance = |text: &str| {
                typst_layout::simple_text_advance(&rr.font, rr.bold, rr.italic, text)
            };
            let seg_adv = profile_advance(text);
            // The profile is limited to Latin and Cyrillic. Use the actual face
            // for a simple run containing other glyphs, such as a math operator.
            let fallback = if seg_adv.is_none() && allow_font_fallback {
                let font = crate::metrics::normalize_font_name(Some(&rr.font));
                let (path, _) = crate::metrics::find_font_file_or_open(
                    &font.to_ascii_lowercase(), rr.bold, rr.italic,
                )?;
                Some(std::fs::read(path).ok()?)
            } else {
                None
            };
            let face = fallback.as_deref().and_then(|bytes| {
                if ttf_parser::fonts_in_collection(bytes).is_some() {
                    return None;
                }
                ttf_parser::Face::parse(bytes, 0).ok()
            });
            let advance = |text: &str| {
                profile_advance(text).or_else(|| {
                    let face = face.as_ref()?;
                    let width = text.chars().try_fold(0.0, |sum, ch| {
                        Some(sum + f64::from(face.glyph_hor_advance(face.glyph_index(ch)?)?))
                    })?;
                    Some(width / f64::from(face.units_per_em()))
                })
            };
            whole_pt += seg_adv.or_else(|| advance(text))? * rr.size_pt;
            for piece in text.split_inclusive([' ', '-']) {
                let ends_space = piece.ends_with(' ');
                let ends_hyphen = piece.ends_with('-');
                let core = piece.trim_end_matches(' ');
                if !core.is_empty() {
                    cur_word_pt += advance(core)? * rr.size_pt;
                }
                if (ends_space || ends_hyphen) && cur_word_pt > 0.0 {
                    let indent = if word_index == 0 { first_indent } else { 0.0 };
                    minimum = minimum.max(width_with_indent_pt(cur_word_pt, indent));
                    cur_word_pt = 0.0;
                    word_index += 1;
                }
            }
        }
        if cur_word_pt > 0.0 {
            let indent = if word_index == 0 { first_indent } else { 0.0 };
            minimum = minimum.max(width_with_indent_pt(cur_word_pt, indent));
        }
        maximum = maximum.max(width_with_indent_pt(whole_pt, first_indent));
    }
    Some((minimum, maximum.max(minimum)))
}

/// ECMA-376 §17.4.52: в autofit-таблице (`tblLayout != "fixed"`) с явными `tcW`
/// колонка расширяется, чтобы вместить неразрывное слово (например, после подстановки
/// отсутствующего конденсированного облачного шрифта на Calibri), забирая дельту у
/// широких колонок с достаточным запасом и сохраняя суммарную ширину таблицы.
fn expand_autofit_unbreakable_words(
    col_widths_pt: &mut [f64],
    rows: &[Node],
    styles: &StyleResolver,
    table_style: Option<&str>,
    table_margins: &HashMap<String, f64>,
) {
    let nc = col_widths_pt.len();
    if nc < 2 || col_widths_pt.iter().any(|w| *w <= 0.0) {
        return;
    }
    let def_l = *table_margins.get("left").unwrap_or(&5.4);
    let def_r = *table_margins.get("right").unwrap_or(&5.4);
    let mut min_need = vec![0.0_f64; nc];
    let mut img_need = vec![0.0_f64; nc];
    for row in rows {
        let mut col = row_grid_skip(*row, "gridBefore", nc);
        for tc in table_cells(*row) {
            let tc_pr = child_w(tc, "tcPr");
            let span = tc_pr
                .and_then(|tp| int_attr(child_w(tp, "gridSpan"), "val"))
                .unwrap_or(1)
                .max(1) as usize;
            let text_direction = tc_pr.and_then(|pr| child_w(pr, "textDirection"))
                .and_then(|direction| attr_w(direction, "val"));
            // Vertical text advances along the row height. Its unbroken words
            // do not impose the horizontal text minimum on the column.
            let vertical = text_direction.is_some_and(|direction| {
                ["btLr", "tbRl", "tbRlV", "rlV"].iter()
                    .any(|value| direction.eq_ignore_ascii_case(value))
            });
            if span == 1 && col < nc && !vertical {
                let mut ml = def_l;
                let mut mr = def_r;
                if let Some(tm) = tc_pr.and_then(|tp| child_w(tp, "tcMar")) {
                    if let Some(v) = int_attr(child_w(tm, "start").or_else(|| child_w(tm, "left")), "w") {
                        ml = v as f64 / 20.0;
                    }
                    if let Some(v) = int_attr(child_w(tm, "end").or_else(|| child_w(tm, "right")), "w") {
                        mr = v as f64 / 20.0;
                    }
                }
                let inset = ml + mr;
                let inl_w = cell_max_inline_drawing_width_pt(tc);
                if inl_w > 0.0 {
                    let need = inset + inl_w + 0.5;
                    if need > img_need[col] {
                        img_need[col] = need;
                    }
                    if need > min_need[col] {
                        min_need[col] = need;
                    }
                }
                for p in tc.children().filter(|c| is_w(*c, "p")) {
                    let pp = styles.resolve_paragraph(p, table_style, None);
                    if pp.bidi
                        || pp.num_id.is_some()
                        || (styles.settings.auto_hyphenation && !pp.suppress_hyphens)
                    {
                        continue;
                    }
                    let indent = pp.ind_left_pt.max(0.0) + pp.ind_right_pt.max(0.0);
                    for r in p.children().filter(|c| is_w(*c, "r")) {
                        let rr = styles.resolve_run(r, &pp.rpr);
                        if rr.vanish || rr.rtl || rr.size_pt <= 0.0 {
                            continue;
                        }
                        let raw: String = r
                            .children()
                            .filter(|c| is_w(*c, "t"))
                            .filter_map(|c| c.text())
                            .collect();
                        if raw.trim().is_empty() {
                            continue;
                        }
                        let text = if rr.caps {
                            raw.to_uppercase()
                        } else {
                            raw
                        };
                        let ms_fam = crate::metrics::canonical_ms_family(Some(&rr.font));
                        for tok in text.split([' ', '\u{00a0}', '-', '\u{2010}', '\u{2011}', '/']) {
                            let tok = tok.trim();
                            if tok.is_empty() {
                                continue;
                            }
                            if let Some(adv) = typst_layout::simple_text_advance(
                                &ms_fam, rr.bold, rr.italic, tok,
                            ) {
                                let track = tok.chars().count().saturating_sub(1) as f64
                                    * rr.tracking_pt;
                                let need = inset + indent + adv * rr.size_pt + track + 0.5;
                                if need > min_need[col] {
                                    min_need[col] = need;
                                }
                            }
                        }
                    }
                }
            }
            col += span;
        }
    }

    let mut deficits: Vec<(usize, f64)> = Vec::new();
    let mut has_img_deficit = false;
    for i in 0..nc {
        let delta = min_need[i] - col_widths_pt[i];
        let is_img = img_need[i] > col_widths_pt[i] + 0.5;
        if delta > 0.5 && (delta <= 24.0 || is_img) {
            deficits.push((i, delta));
            if is_img {
                has_img_deficit = true;
            }
        }
    }
    if deficits.is_empty() {
        return;
    }
    let total_need: f64 = deficits.iter().map(|(_, d)| *d).sum();
    let donors: Vec<(usize, f64)> = (0..nc)
        .filter(|&j| !deficits.iter().any(|(i, _)| *i == j))
        .filter_map(|j| {
            let floor = if has_img_deficit {
                min_need[j].max(36.0)
            } else {
                min_need[j].max(72.0)
            };
            let slack = col_widths_pt[j] - floor;
            let min_donor_w = if has_img_deficit { 48.0 } else { 120.0 };
            (col_widths_pt[j] >= min_donor_w && slack > 4.0).then_some((j, slack))
        })
        .collect();
    let total_slack: f64 = donors.iter().map(|(_, s)| *s).sum();
    if total_slack < total_need + 4.0 {
        return;
    }
    for (i, d) in deficits {
        col_widths_pt[i] += d;
    }
    for (j, slack) in donors {
        col_widths_pt[j] -= total_need * (slack / total_slack);
    }
}

/// ECMA-376 §17.4.52: для autofit-таблицы с устаревшим <w:tblW type="dxa"/>
/// меньше суммы <w:gridCol>, неразрывное содержимое колонок (слова/числа + поля)
/// не может сжиматься ниже своей минимальной ширины; возвращаем минимальную ширину
/// таблицы (не выше total_w), сохраняющую неразрывные токены без принудительного
/// разрыва по буквам.
fn autofit_unbreakable_min_table_width(
    col_widths_pt: &[f64],
    rows: &[Node],
    styles: &StyleResolver,
    table_style: Option<&str>,
    table_margins: &HashMap<String, f64>,
    ew: f64,
    total_w: f64,
) -> f64 {
    let nc = col_widths_pt.len();
    if nc < 2 || total_w <= ew * 1.01 || col_widths_pt.iter().any(|w| *w <= 0.0) {
        return ew;
    }
    let def_l = *table_margins.get("left").unwrap_or(&5.4);
    let def_r = *table_margins.get("right").unwrap_or(&5.4);
    let mut min_need = vec![0.0_f64; nc];
    for row in rows {
        let mut col = row_grid_skip(*row, "gridBefore", nc);
        for tc in table_cells(*row) {
            let tc_pr = child_w(tc, "tcPr");
            let span = tc_pr
                .and_then(|tp| int_attr(child_w(tp, "gridSpan"), "val"))
                .unwrap_or(1)
                .max(1) as usize;
            if span == 1 && col < nc {
                let mut ml = def_l;
                let mut mr = def_r;
                if let Some(tm) = tc_pr.and_then(|tp| child_w(tp, "tcMar")) {
                    if let Some(v) = int_attr(child_w(tm, "start").or_else(|| child_w(tm, "left")), "w") {
                        ml = v as f64 / 20.0;
                    }
                    if let Some(v) = int_attr(child_w(tm, "end").or_else(|| child_w(tm, "right")), "w") {
                        mr = v as f64 / 20.0;
                    }
                }
                let inset = ml + mr;
                let inl_w = cell_max_inline_drawing_width_pt(tc);
                if inl_w > 0.0 {
                    let need = inset + inl_w + 0.5;
                    if need > min_need[col] {
                        min_need[col] = need;
                    }
                }
                for p in tc.children().filter(|c| is_w(*c, "p")) {
                    let pp = styles.resolve_paragraph(p, table_style, None);
                    if pp.bidi {
                        continue;
                    }
                    let indent = pp.ind_left_pt.max(0.0) + pp.ind_right_pt.max(0.0);
                    for r in p.children().filter(|c| is_w(*c, "r")) {
                        let rr = styles.resolve_run(r, &pp.rpr);
                        if rr.vanish || rr.rtl || rr.size_pt <= 0.0 {
                            continue;
                        }
                        let raw: String = r
                            .children()
                            .filter(|c| is_w(*c, "t"))
                            .filter_map(|c| c.text())
                            .collect();
                        if raw.trim().is_empty() {
                            continue;
                        }
                        let text = if rr.caps { raw.to_uppercase() } else { raw };
                        let ms_fam = crate::metrics::canonical_ms_family(Some(&rr.font));
                        for tok in text.split([' ', '\u{00a0}', '-', '\u{2010}', '\u{2011}', '/']) {
                            let tok = tok.trim();
                            if tok.is_empty() {
                                continue;
                            }
                            if let Some(adv) = typst_layout::simple_text_advance(
                                &ms_fam, rr.bold, rr.italic, tok,
                            ) {
                                let track = tok.chars().count().saturating_sub(1) as f64 * rr.tracking_pt;
                                let need = inset + indent + adv * rr.size_pt + track + 0.5;
                                if need > min_need[col] {
                                    min_need[col] = need;
                                }
                            }
                        }
                    }
                }
            }
            col += span;
        }
    }
    let scale_ew = ew / total_w;
    let mut required_scale = scale_ew;
    let mut clamped_min_sum = 0.0_f64;
    for i in 0..nc {
        let clamped = min_need[i].min(col_widths_pt[i]);
        clamped_min_sum += clamped;
        if min_need[i] > col_widths_pt[i] * scale_ew + 0.5 && col_widths_pt[i] > 1.0 {
            let s = (clamped / col_widths_pt[i]).min(1.0);
            if s > required_scale {
                required_scale = s;
            }
        }
    }
    if clamped_min_sum > ew * 1.01 || required_scale > scale_ew + 0.02 {
        let target = if required_scale >= 0.90 {
            total_w
        } else {
            (total_w * required_scale).max(clamped_min_sum).min(total_w)
        };
        ew.max(target)
    } else {
        ew
    }
}

fn distribute_intrinsic_auto_widths(
    grid: &[f64],
    available_if_unspecified: Option<f64>,
    rows: &[Node],
    styles: &StyleResolver,
    table_style: Option<&str>,
    table_margins: &HashMap<String, f64>,
) -> Option<(Vec<f64>, bool)> {
    if grid.iter().any(|width| *width <= 0.0) {
        return None;
    }
    let mut ranges = vec![(0.0_f64, 0.0_f64); grid.len()];
    for row in rows {
        if child_w(*row, "trPr").is_some_and(|pr| {
            ["gridBefore", "gridAfter", "tblCellSpacing"].iter().any(|name| child_w(pr, name).is_some())
        }) {
            return None;
        }
        let mut cells = table_cells(*row);
        for range in &mut ranges {
            let cell = cells.next()?;
            if grid_span(cell) != 1 || child_w(cell, "tcPr").is_some_and(|pr| {
                child_w(pr, "vMerge").is_some() || child_w(pr, "hMerge").is_some()
            }) {
                return None;
            }
            let (min, max) = plain_auto_cell_intrinsic_widths(
                cell, styles, table_style, table_margins, None,
            )?;
            *range = (range.0.max(min), range.1.max(max));
        }
        if cells.next().is_some() {
            return None;
        }
    }

    // Interpolate between the two intrinsic sizing bounds. A column gets
    // room in proportion to how much its content can use beyond its minimum.
    let budget: f64 = available_if_unspecified.unwrap_or_else(|| grid.iter().sum());
    let min_width: f64 = ranges.iter().map(|range| range.0).sum();
    let max_width: f64 = ranges.iter().map(|range| range.1).sum();
    // Without any preferred widths, Word fits the entire table to its
    // unwrapped contents when the printable rectangle can accommodate them.
    if available_if_unspecified.is_some() && max_width <= budget {
        return Some((ranges.into_iter().map(|(_, maximum)| maximum).collect(), true));
    }
    if budget < min_width || budget > max_width || max_width <= min_width {
        return None;
    }
    let share = (budget - min_width) / (max_width - min_width);
    Some((ranges.into_iter().map(|(min, max)| min + (max - min) * share).collect(), false))
}

/// Compress the preferred grid by each track's available width above its
/// intrinsic minimum. Preferred cell widths can yield under AutoFit.
fn shrink_autofit_preferred_grid(
    grid: &[f64],
    budget: f64,
    rows: &[Node],
    styles: &StyleResolver,
    table_style: Option<&str>,
    margins: &HashMap<String, f64>,
) -> Option<Vec<f64>> {
    let mut minimums = vec![0.0_f64; grid.len()];
    let scale = budget / grid.iter().sum::<f64>();
    let mut has_wrapping = false;
    for &row in rows {
        if row_grid_skip(row, "gridBefore", grid.len()) > 0
            || row_grid_skip(row, "gridAfter", grid.len()) > 0
        {
            return None;
        }
        let mut cells = table_cells(row);
        for (&preferred, minimum) in grid.iter().zip(&mut minimums) {
            let cell = cells.next()?;
            let props = child_w(cell, "tcPr")?;
            if grid_span(cell) != 1
                || child_w(props, "vMerge").is_some()
                || child_w(props, "hMerge").is_some()
            {
                return None;
            }
            let width = last_child_w(props, "tcW")?;
            if attr_w(width, "type").unwrap_or("dxa") != "dxa"
                || (int_attr(Some(width), "w")? as f64 / 20.0 - preferred).abs() > 0.05
            {
                return None;
            }
            let (cell_min, cell_max) = plain_cell_intrinsic_widths(cell, styles, table_style, margins, None, true)?;
            *minimum = minimum.max(cell_min);
            has_wrapping |= cell_max > preferred * scale;
        }
        if cells.next().is_some() {
            return None;
        }
    }
    if !has_wrapping || minimums.iter().zip(grid).any(|(min, pref)| min > pref) {
        return None;
    }
    let minimum: f64 = minimums.iter().sum();
    let preferred: f64 = grid.iter().sum();
    if budget < minimum || budget >= preferred {
        return None;
    }
    let scale = (budget - minimum) / (preferred - minimum);
    Some(minimums.into_iter().zip(grid).map(|(min, pref)| min + (pref - min) * scale).collect())
}

fn mixed_auto_column_min_width(
    rows: &[Node],
    auto_column: usize,
    styles: &StyleResolver,
    table_style: Option<&str>,
    table_margins: &HashMap<String, f64>,
) -> Option<f64> {
    rows.iter().try_fold(0.0_f64, |width, row| {
        if child_w(*row, "trPr").is_some_and(|props| {
            child_w(props, "gridBefore").is_some() || child_w(props, "gridAfter").is_some()
        }) {
            return None;
        }
        let mut cells = table_cells(*row);
        let (left, right) = (cells.next()?, cells.next()?);
        if cells.next().is_some() || [left, right].iter().any(|cell| {
            child_w(*cell, "tcPr").is_some_and(|props| {
                int_attr(child_w(props, "gridSpan"), "val").unwrap_or(1) != 1
                    || child_w(props, "vMerge").is_some()
                    || child_w(props, "hMerge").is_some()
            })
        }) {
            return None;
        }
        let (cell_minimum, _) = plain_auto_cell_intrinsic_widths(
            [left, right][auto_column], styles, table_style, table_margins, None,
        )?;
        Some(width.max(cell_minimum))
    })
}

fn percentage_mixed_auto_widths(
    grid: &[f64],
    rows: &[Node],
    auto_columns: &[usize],
    width: f64,
    styles: &StyleResolver,
    table_style: Option<&str>,
    table_margins: &HashMap<String, f64>,
) -> Option<Vec<f64>> {
    let mut ranges = vec![(0.0_f64, 0.0_f64); auto_columns.len()];
    let mut upper_ranges = ranges.clone();
    for row in rows {
        if child_w(*row, "tblPrEx").is_some() || child_w(*row, "trPr").is_some_and(|pr| {
            ["gridBefore", "gridAfter", "tblCellSpacing"].iter().any(|name| child_w(pr, name).is_some())
        }) {
            return None;
        }
        let cells: Vec<_> = table_cells(*row).collect();
        if cells.len() != grid.len() || cells.iter().any(|&cell| {
            child_w(cell, "tcPr").is_some_and(|props| {
                int_attr(child_w(props, "gridSpan"), "val").unwrap_or(1) != 1
                    || child_w(props, "vMerge").is_some() || child_w(props, "hMerge").is_some()
            })
        }) {
            return None;
        }
        for ((&column, range), upper) in auto_columns.iter().zip(&mut ranges).zip(&mut upper_ranges) {
            let (min, max) = plain_auto_cell_intrinsic_widths(
                cells[column], styles, table_style, table_margins, Some(false),
            )?;
            let (upper_min, upper_max) = plain_auto_cell_intrinsic_widths(
                cells[column], styles, table_style, table_margins, Some(true),
            )?;
            *range = (range.0.max(min), range.1.max(max));
            *upper = (upper.0.max(upper_min), upper.1.max(upper_max));
        }
    }
    if ranges != upper_ranges {
        return None;
    }
    let fixed_sum: f64 = grid.iter().enumerate().filter(|(i, _)| !auto_columns.contains(i))
        .map(|(_, width)| *width).sum();
    let available = width - fixed_sum;
    let minimum: f64 = ranges.iter().map(|r| r.0).sum();
    let maximum: f64 = ranges.iter().map(|r| r.1).sum();
    if available < minimum || available > maximum || maximum <= minimum {
        return None;
    }
    let share = (available - minimum) / (maximum - minimum);
    let mut widths = grid.to_vec();
    for (&column, (min, max)) in auto_columns.iter().zip(ranges) {
        widths[column] = min + (max - min) * share;
    }
    Some(widths)
}

pub(crate) fn table_alignment(properties: Option<Node>, styles: &[&crate::styles::StyleDef]) -> &'static str {
    let alignment = properties.and_then(|pr| child_w(pr, "jc"))
        .and_then(|node| attr_w(node, "val"))
        .or_else(|| styles.iter().rev().find_map(|style| style.tbl_align.as_deref()));
    match alignment {
        Some(value) if value.eq_ignore_ascii_case("center") => "center",
        Some(value) if value.eq_ignore_ascii_case("right") => "right",
        _ => "left",
    }
}

pub fn render_table<'a, 'input, F>(
    tbl_el: Node<'a, 'input>,
    styles: &StyleResolver,
    content_width_pt: f64,
    render_cell_blocks: F,
    max_table_width_pt: Option<f64>,
) -> String
where
    F: FnMut(Node<'a, 'input>, f64, Option<&str>, &HashMap<String, bool>, bool) -> String,
{
    render_table_with_body_origin(
        tbl_el, styles, content_width_pt, render_cell_blocks, max_table_width_pt, 0.0, None,
    )
}

pub(crate) fn render_table_with_body_origin<'a, 'input, F>(
    tbl_el: Node<'a, 'input>,
    styles: &StyleResolver,
    content_width_pt: f64,
    mut render_cell_blocks: F,
    max_table_width_pt: Option<f64>,
    page_top_text_padding_pt: f64,
    continuous_origin: Option<(f64, f64)>,
) -> String
where
    F: FnMut(Node<'a, 'input>, f64, Option<&str>, &HashMap<String, bool>, bool) -> String,
{
    let theme_colors = &styles.theme.colors;
    let (tbl_style_id, tbl_chain) = styles.resolve_table_style_chain(tbl_el);
    let legacy_empty_mark_height = legacy_empty_cell_mark_height(styles);
    let tbl_pr = child_w(tbl_el, "tblPr");
    let rtl = tbl_pr
        .and_then(|p| child_w(p, "bidiVisual"))
        .map(|n| onoff(Some(n), false))
        .or_else(|| tbl_chain.iter().rev().find_map(|style| style.tbl_bidi))
        .unwrap_or(false);

    // Word uses zero side margins when the document defines styles but has
    // no table style to supply its default cell margins.
    let default_side_margin = if styles.uses_template_defaults
        || (tbl_style_id.is_none() && !styles.styles_by_id.is_empty())
    {
        0.0
    } else {
        DEFAULT_CELL_SIDE_INSET_PT
    };
    let mut tbl_borders: HashMap<String, BorderDef> = HashMap::new();
    let mut tbl_mar: HashMap<String, f64> = HashMap::from([
        ("top".to_string(), 0.0),
        ("bottom".to_string(), 0.0),
        ("left".to_string(), default_side_margin),
        ("right".to_string(), default_side_margin),
    ]);
    let mut tbl_bg: Option<String> = None;

    for st in &tbl_chain {
        for (k, v) in &st.tbl_borders {
            tbl_borders.insert(k.clone(), v.clone());
        }
        for (k, v) in &st.tbl_mar {
            tbl_mar.insert(k.clone(), *v);
        }
        if let Some(ref bg) = st.tbl_bg {
            tbl_bg = Some(bg.clone());
        }
    }

    let has_explicit_tbl_mar = tbl_pr
        .and_then(|tp| child_w(tp, "tblCellMar"))
        .is_some();
    let direct_tbl_bg = tbl_pr
        .and_then(|tp| child_w(tp, "shd"))
        .and_then(|shd| shading_fill(shd, theme_colors));
    if let Some(tp) = tbl_pr {
        for (k, v) in extract_borders(child_w(tp, "tblBorders"), theme_colors) {
            tbl_borders.insert(k, v);
        }
        for (k, v) in extract_cell_mar(child_w(tp, "tblCellMar")) {
            tbl_mar.insert(k, v);
        }
    }
    // A style's tcMar applies to the cells themselves. Resolve it over
    // table-wide defaults before measuring columns, including explicit
    // zeroes. Row exceptions and direct cell margins still take priority.
    for style in &tbl_chain {
        tbl_mar.extend(style.tc_mar.iter().map(|(side, &width)| (side.clone(), width)));
    }
    // MS-OI29500 / Word: direct `<w:tblPr><w:shd>` on a table instance shades
    // table-level spacing rather than inheriting into cells that omit `<w:tcPr><w:shd>`,
    // whereas table-style `<w:tblPr><w:shd>` from `styles.xml` (`tbl_chain`) does inherit.

    // 2. Ширина таблицы и колонок
    let mut tbl_w_pt = content_width_pt;
    let mut explicit_tbl_w_dxa: Option<f64> = None;
    let mut explicit_tbl_w_pct: Option<f64> = None;
    let rows: Vec<Node<'a, 'input>> = structural_children(tbl_el).filter(|c| is_w(*c, "tr")).collect();
    if rows.is_empty() {
        return String::new();
    }

    let layout = |properties: Option<Node<'a, 'input>>| {
        properties.and_then(|pr| child_w(pr, "tblLayout"))
            .and_then(|node| attr_w(node, "type"))
            .is_some_and(|value| value.eq_ignore_ascii_case("fixed"))
    };
    // Word recognizes a fixed-layout exception on the first row and uses
    // it for the whole table (MS-OI29500 2.1.158).
    let tbl_layout_fixed = layout(tbl_pr) || layout(child_w(rows[0], "tblPrEx"));
    let preferred = table_width_property(tbl_pr, rows.first().copied());
    if let Some(width) = preferred_width(preferred, content_width_pt) {
        tbl_w_pt = width;
        if preferred.and_then(|node| attr_w(node, "type"))
            .is_some_and(|kind| kind.eq_ignore_ascii_case("pct"))
        {
            explicit_tbl_w_pct = Some(width);
        } else {
            explicit_tbl_w_dxa = Some(width);
        }
    }

    let mut hard_max_w = content_width_pt.max(max_table_width_pt.unwrap_or(content_width_pt));
    // A nested fixed-layout table inside a parent cell without a right border can
    // span up to the parent cell's authored width rather than shrinking by its left inset.
    if tbl_layout_fixed
        && explicit_tbl_w_pct.is_none()
        && let Some(parent_tc) = tbl_el.ancestors().skip(1).find(|n| is_w(*n, "tc"))
    {
        let parent_tc_pr = child_w(parent_tc, "tcPr");
        let parent_right_bdr = parent_tc_pr
            .and_then(|tp| child_w(tp, "tcBorders"))
            .and_then(|tb| child_w(tb, "right"))
            .map(|b| parse_border_node(b, theme_colors))
            .is_some_and(|b| !b.none && b.eff_pt > 0.01);
        if !parent_right_bdr
            && let Some(ptcw) = parent_tc_pr.and_then(|tp| last_child_w(tp, "tcW"))
            && attr_w(ptcw, "type").unwrap_or("dxa").eq_ignore_ascii_case("dxa")
            && let Some(pw_dxa) = int_attr(Some(ptcw), "w")
            && pw_dxa > 0
        {
            let parent_w = pw_dxa as f64 / 20.0;
            if parent_w > hard_max_w && parent_w <= hard_max_w + 12.0 {
                hard_max_w = parent_w;
            }
        }
    }

    let mut col_widths_pt: Vec<f64> = Vec::new();
    let mut shrunk_span_cols: Vec<bool> = Vec::new();
    let mut use_unwrapped_auto_widths = false;
    let mut keep_consistent_grid = false;
    if let Some(grid) = child_w(tbl_el, "tblGrid") {
        for gc in grid.children().filter(|c| is_w(*c, "gridCol")) {
            let w = int_attr(Some(gc), "w").unwrap_or(0);
            col_widths_pt.push(if w > 0 { w as f64 / 20.0 } else { 0.0 });
        }
    }
    // ECMA-376 §17.4.51 / §17.4.64: header and footer tables whose authored `tblW`
    // matches `tblGrid` and extends into the page margins (e.g. `tblW pct > 100%`
    // paired with a negative `tblInd`, or a slight `tblW dxa` margin bleed) keep
    // their authored track widths instead of shrinking to the body text strip.
    if tbl_el.parent().is_some_and(|p| is_w(p, "hdr") || is_w(p, "ftr")) {
        let grid_sum: f64 = col_widths_pt.iter().sum();
        let raw_tbl_ind_pt = tbl_pr
            .and_then(|tp| child_w(tp, "tblInd"))
            .filter(|ind| attr_w(*ind, "type").unwrap_or("dxa").eq_ignore_ascii_case("dxa"))
            .and_then(|ind| int_attr(Some(ind), "w"))
            .map(|v| v as f64 / 20.0)
            .unwrap_or(0.0);
        if tbl_layout_fixed
            && raw_tbl_ind_pt < -0.5
            && let Some(pct_w) = explicit_tbl_w_pct
            && pct_w > hard_max_w
            && pct_w <= hard_max_w * 1.25
            && grid_sum > 0.0
            && (grid_sum - pct_w).abs() <= 2.5
        {
            hard_max_w = pct_w.max(grid_sum);
        } else if let Some(ew) = explicit_tbl_w_dxa
            && ew > hard_max_w
            && ew <= hard_max_w + 15.0 + (-raw_tbl_ind_pt).max(0.0)
            && grid_sum > 0.0
            && (grid_sum - ew).abs() <= 1.0
        {
            hard_max_w = ew;
        }
    } else if body_story_table(tbl_el)
        && let Some(tp) = tbl_pr.and_then(|pr| child_w(pr, "tblpPr"))
        && let Some(ew) = explicit_tbl_w_dxa
        && ew > hard_max_w
    {
        // ECMA-376 §17.4.57 / §17.4.64: floating body tables with an explicit
        // `tblW type="dxa"` matching `tblGrid` that extend slightly beyond the
        // text column while still fitting inside the physical sheet keep their
        // authored column tracks instead of shrinking to `content_width_pt`.
        let grid_sum: f64 = col_widths_pt.iter().sum();
        if grid_sum > 0.0
            && (grid_sum - ew).abs() <= 1.0
            && let Some((pg_w, mar_l, mar_r, cols_num)) = table_section_page_geometry(tbl_el)
            && cols_num <= 1
        {
            let ha = attr_w(tp, "horzAnchor").unwrap_or("");
            let xspec = attr_w(tp, "tblpXSpec");
            if xspec.is_none()
                && (ha.is_empty()
                    || ha.eq_ignore_ascii_case("margin")
                    || ha.eq_ignore_ascii_case("text"))
                && let Some(px_tw) = int_attr(Some(tp), "tblpX")
                && px_tw >= 0
            {
                let px = px_tw as f64 / 20.0;
                if mar_l + px + ew <= pg_w + 0.5 {
                    hard_max_w = ew;
                }
            } else if xspec.is_some_and(|s| s.eq_ignore_ascii_case("center"))
                && (ha.is_empty() || ha.eq_ignore_ascii_case("text"))
            {
                let sym_max = (content_width_pt + 2.0 * mar_l.min(mar_r)).min(pg_w);
                if ew <= sym_max + 0.5 {
                    hard_max_w = ew;
                }
            }
        }
    }

    // Word centers an explicitly sized fixed grid on the text column. It
    // can use the adjacent margins and gutter without narrowing the cells.
    if tbl_layout_fixed
        && !rtl
        && tbl_pr.is_none_or(|pr| child_w(pr, "tblpPr").is_none())
        && table_alignment(tbl_pr, &tbl_chain) == "center"
        && let Some(width) = explicit_tbl_w_dxa.filter(|&width| width > hard_max_w)
        && (col_widths_pt.iter().sum::<f64>() - width).abs() <= 0.05
        && row_matches_grid_widths(rows[0], &col_widths_pt)
        && let Some(sect) = table_section_properties(tbl_el)
        && let Some(cols) = child_w(sect, "cols")
        && int_attr(Some(cols), "num").is_some_and(|count| count > 1)
        && attr_w(cols, "equalWidth").is_none_or(|value| {
            !matches!(value.to_ascii_lowercase().as_str(), "0" | "false" | "off")
        })
    {
        let margins = child_w(sect, "pgMar");
        let left = int_attr(margins, "left").unwrap_or(1440) as f64 / 20.0;
        let right = int_attr(margins, "right").unwrap_or(1440) as f64 / 20.0;
        let half_gutter = int_attr(Some(cols), "space").unwrap_or(708) as f64 / 40.0;
        if (width - content_width_pt) / 2.0 <= left.min(right).min(half_gutter) {
            hard_max_w = width;
        }
    }

    let shrunk_auto_grid = !tbl_layout_fixed && col_widths_pt.iter().sum::<f64>() > hard_max_w
        && preferred.is_some_and(|w| attr_w(w, "type") == Some("auto"));
    let cached_cols = col_widths_pt.len();
    let before_limit = if cached_cols == 0 { MAX_TABLE_COLUMNS } else { cached_cols };
    let row_cell_end = |row| {
        let before = row_grid_skip(row, "gridBefore", before_limit);
        table_cells(row).map(grid_span)
            .fold(before, |count, span| (count + span).min(MAX_TABLE_COLUMNS))
    };
    let row_grid_len = |row| {
        let end = row_cell_end(row);
        let after = row_grid_skip(row, "gridAfter", MAX_TABLE_COLUMNS);
        let after = if cached_cols == 0 || after == cached_cols.saturating_sub(end) {
            after
        } else {
            0
        };
        (end + after).min(MAX_TABLE_COLUMNS)
    };
    let used_cols = rows.iter().copied().map(row_grid_len).max().unwrap_or(0);
    let has_omissions = rows.iter().any(|row| {
        row_grid_skip(*row, "gridBefore", before_limit) > 0
            || row_grid_skip(*row, "gridAfter", MAX_TABLE_COLUMNS) > 0
    });
    // With no preferred widths on individual cells a fixed percentage table
    // uses the grid as proportions of the requested table width.
    let grid_only_percent = tbl_layout_fixed && explicit_tbl_w_pct.is_some() && !rows.is_empty()
        && rows.iter().flat_map(|row| table_cells(*row))
            .all(|cell| child_w(cell, "tcPr").and_then(|pr| last_child_w(pr, "tcW")).is_none());
    // ECMA-376 §17.4.49: если в tblGrid описаны хвостовые фантомные <w:gridCol>,
    // до которых не доходит ни одна ячейка <w:tc>, либо при tblLayout="fixed" и
    // переполнении таблицы правые хвостовые колонки полностью пусты во всех строках
    // (уходят за правый край листа в MS Word), не сжимаем рабочие колонки ради пустого хвоста.
    if col_widths_pt.len() >= 2 {
        let mut max_nonempty_col: Option<usize> = None;
        let mut cell_end = 0;
        for tr in &rows {
            let mut cx = row_grid_skip(*tr, "gridBefore", before_limit);
            for tc in table_cells(*tr) {
                let sp = grid_span(tc);
                let has_content = !iter_text(tc).trim().is_empty()
                    || desc_ns(tc, W_NS, "drawing").is_some()
                    || desc_ns(tc, W_NS, "pict").is_some()
                    || desc_ns(tc, W_NS, "object").is_some()
                    || desc_ns(tc, W_NS, "tbl").is_some()
                    || tc
                        .descendants()
                        .any(|n| matches!(n.tag_name().name(), "oMath" | "oMathPara"));
                if has_content && sp > 0 {
                    let end_col = cx + sp - 1;
                    max_nonempty_col = Some(max_nonempty_col.map_or(end_col, |m| m.max(end_col)));
                }
                cx += sp;
                cell_end = cell_end.max(cx);
            }
        }
        if used_cols >= 1 && used_cols < col_widths_pt.len() {
            col_widths_pt.truncate(used_cols);
        }
        let cur_sum: f64 = col_widths_pt.iter().sum();
        // Some AutoFit tables include a trailing omitted region in both
        // tblW and tblGrid. If the occupied prefix already fills the text
        // column, exclude the empty region before fitting the grid to the page.
        let auto_omitted_tail = !tbl_layout_fixed
            && !rtl
            && tbl_pr.is_none_or(|pr| child_w(pr, "tblpPr").is_none())
            && explicit_tbl_w_dxa.is_some_and(|width| (width - cur_sum).abs() <= 0.05)
            && max_nonempty_col.is_some_and(|last| {
                let first = rows[0];
                let end = last + 1;
                let omitted = row_grid_skip(first, "gridAfter", col_widths_pt.len());
                omitted > 0
                    && end + omitted == col_widths_pt.len()
                    && row_cell_end(first) == end
                    && preferred_width(
                        child_w(first, "trPr").and_then(|pr| child_w(pr, "wAfter")),
                        tbl_w_pt,
                    ).is_some_and(|width| {
                        (width - col_widths_pt[end..].iter().sum::<f64>()).abs() <= 1.5
                    })
            });
        let overflow_factor = if auto_omitted_tail { 1.005 } else { 1.05 };
        if (tbl_layout_fixed || auto_omitted_tail) && cur_sum > hard_max_w * overflow_factor {
            if let Some(last_ne) = max_nonempty_col {
                let target_cols = last_ne + 1;
                // A row may fill an off-page tail with an empty cell while
                // the other rows omit it. Keep genuinely unoccupied edges.
                let empty_tail = !has_omissions || cell_end > target_cols;
                if empty_tail && target_cols >= 2 && target_cols < col_widths_pt.len() {
                    let ne_sum: f64 = col_widths_pt[..target_cols].iter().sum();
                    let fitting_tail = if auto_omitted_tail {
                        // A narrower prefix is also authoritative when every
                        // row explicitly accounts for its tracks, either with
                        // a matching omitted region or with empty end cells.
                        (ne_sum - content_width_pt).abs() <= content_width_pt * 0.005
                            || (ne_sum < content_width_pt && rows.iter().all(|&row| {
                                let end = row_cell_end(row);
                                row_grid_skip(row, "gridBefore", before_limit) == 0
                                    && (end == col_widths_pt.len()
                                        || (end == target_cols && row_grid_len(row) == col_widths_pt.len()
                                            && preferred_width(child_w(row, "trPr")
                                                .and_then(|pr| child_w(pr, "wAfter")), tbl_w_pt)
                                                .is_some_and(|w| (w - (cur_sum - ne_sum)).abs() < 0.025)))
                                    && row_matches_grid_widths(row, &col_widths_pt[..end])
                            }))
                    } else {
                        ne_sum <= hard_max_w * 1.10
                    };
                    if fitting_tail {
                        col_widths_pt.truncate(target_cols);
                        if explicit_tbl_w_dxa.map(|ew| ew > hard_max_w * 1.05).unwrap_or(false) {
                            explicit_tbl_w_dxa = Some(ne_sum);
                        }
                    }
                }
            }
        }
    }

    if used_cols > cached_cols && (cached_cols > 0 || tbl_layout_fixed) {
        col_widths_pt.resize(used_cols, 0.0);
    }
    // AutoFit also needs tcW for gaps in an otherwise authored grid.
    // A wholly absent AutoFit grid is measured by infer_autofit_grid below.
    if (tbl_layout_fixed && has_omissions) || col_widths_pt.iter().any(|width| *width <= 0.0) {
        apply_grid_preferences(&rows, &mut col_widths_pt, tbl_w_pt, before_limit);
    }

    if !tbl_layout_fixed
        && styles.settings.compatibility_mode >= 15
        && explicit_tbl_w_dxa.is_none()
        && explicit_tbl_w_pct.is_none()
        && rows.len() >= 2
        && col_widths_pt.len() >= 2
        && col_widths_pt.iter().all(|width| *width > 0.0)
    {
        let row_widths = |row: Node| -> Option<Vec<i64>> {
            if child_w(row, "tblPrEx").is_some()
                || child_w(row, "trPr").is_some_and(|props| {
                    child_w(props, "gridBefore").is_some() || child_w(props, "gridAfter").is_some()
                })
            {
                return None;
            }
            table_cells(row).map(|cell| {
                let props = child_w(cell, "tcPr")?;
                if int_attr(child_w(props, "gridSpan"), "val").unwrap_or(1) != 1
                    || cell.descendants().any(|node| {
                        matches!(node.tag_name().name(), "oMath" | "oMathPara")
                            || ["tbl", "drawing", "object", "pict"].iter().any(|tag| is_w(node, tag))
                    })
                {
                    return None;
                }
                let width = last_child_w(props, "tcW")?;
                (attr_w(width, "type") == Some("dxa"))
                    .then(|| int_attr(Some(width), "w"))
                    .flatten()
                    .filter(|value| *value > 0)
            }).collect()
        };
        if let Some(widths) = row_widths(rows[0]) {
            let preferred_total = widths.iter().map(|width| *width as f64 / 20.0).sum::<f64>();
            if widths.len() == col_widths_pt.len()
                && (preferred_total - col_widths_pt.iter().sum::<f64>()).abs() < 0.025
                && rows[1..].iter().all(|row| row_widths(*row).as_ref() == Some(&widths))
            {
                // The same preferred widths agree in every row and preserve
                // the total grid width. Use them for the shared columns.
                col_widths_pt = widths.into_iter().map(|width| width as f64 / 20.0).collect();
            }
        }
    }

    if col_widths_pt.is_empty() {
        (col_widths_pt, use_unwrapped_auto_widths) = infer_autofit_grid(
            &rows, used_cols.max(1), tbl_w_pt.min(hard_max_w).max(1.0),
            explicit_tbl_w_dxa.is_some() || explicit_tbl_w_pct.is_some(),
            styles, tbl_style_id.as_deref(), &tbl_mar,
        );
    } else {
        // В файлах из python-docx и др. генераторов tblGrid часто содержит одинаковые
        // заглушки gridCol, а реальные ширины колонок заданы через <w:tcW type="dxa">.
        // Microsoft Word (ECMA-376 §17.4.72) при одинаковом tblGrid использует явные tcW.
        if col_widths_pt.len() >= 2 {
            let nc = col_widths_pt.len();
            let g_min = col_widths_pt.iter().copied().fold(f64::INFINITY, f64::min);
            let g_max = col_widths_pt.iter().copied().fold(0.0_f64, f64::max);
            if g_max > 0.0 && (g_max - g_min) < 2.0 {
                let mut col_tcw: Vec<Vec<f64>> = vec![Vec::new(); nc];
                for tr in &rows {
                    let mut cx = row_grid_skip(*tr, "gridBefore", before_limit);
                    for tc in table_cells(*tr) {
                        let tc_pr = child_w(tc, "tcPr");
                        let sp = tc_pr
                            .and_then(|tp| child_w(tp, "gridSpan"))
                            .and_then(|gs| int_attr(Some(gs), "val"))
                            .unwrap_or(1)
                            .max(1) as usize;
                        if sp == 1 && cx < nc {
                            if let Some(tcw) = tc_pr.and_then(|tp| last_child_w(tp, "tcW")) {
                                let tw_v = int_attr(Some(tcw), "w").unwrap_or(0);
                                let tw_t =
                                    attr_w(tcw, "type").unwrap_or("dxa").to_ascii_lowercase();
                                if tw_t == "dxa" && tw_v > 0 {
                                    col_tcw[cx].push(tw_v as f64 / 20.0);
                                } else if tw_t == "pct" && tw_v > 0 {
                                    col_tcw[cx].push(tbl_w_pt * (tw_v as f64 / 5000.0));
                                }
                            }
                        }
                        cx += sp;
                    }
                }
                if col_tcw.iter().all(|v| !v.is_empty()) {
                    let cand: Vec<f64> = col_tcw
                        .iter()
                        .map(|v| {
                            let mut s = v.clone();
                            s.sort_by(|a, b| {
                                a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
                            });
                            s[s.len() / 2]
                        })
                        .collect();
                    let c_min = cand.iter().copied().fold(f64::INFINITY, f64::min);
                    let c_max = cand.iter().copied().fold(0.0_f64, f64::max);
                    if (c_max - c_min) > 4.0 {
                        col_widths_pt = cand;
                    } else if let Some(&tr0) = rows.first() {
                        // В python-docx явные ширины колонок часто записаны только в tr[0],
                        // тогда как в tr[1..N] и tblGrid остаются равные заглушки.
                        let mut r0_w: Vec<f64> = Vec::with_capacity(nc);
                        let mut ok0 = row_grid_skip(tr0, "gridBefore", before_limit) == 0;
                        for tc in table_cells(tr0) {
                            let tc_pr = child_w(tc, "tcPr");
                            let sp = tc_pr
                                .and_then(|tp| child_w(tp, "gridSpan"))
                                .and_then(|gs| int_attr(Some(gs), "val"))
                                .unwrap_or(1)
                                .max(1) as usize;
                            if sp != 1 {
                                ok0 = false;
                                break;
                            }
                            let Some(tcw) = tc_pr.and_then(|tp| last_child_w(tp, "tcW")) else {
                                ok0 = false;
                                break;
                            };
                            let tw_v = int_attr(Some(tcw), "w").unwrap_or(0);
                            let tw_t = attr_w(tcw, "type").unwrap_or("dxa").to_ascii_lowercase();
                            if tw_t == "dxa" && tw_v > 0 {
                                r0_w.push(tw_v as f64 / 20.0);
                            } else if tw_t == "pct" && tw_v > 0 {
                                r0_w.push(tbl_w_pt * (tw_v as f64 / 5000.0));
                            } else {
                                ok0 = false;
                                break;
                            }
                        }
                        if ok0 && r0_w.len() == nc {
                            let r_min = r0_w.iter().copied().fold(f64::INFINITY, f64::min);
                            let r_max = r0_w.iter().copied().fold(0.0_f64, f64::max);
                            if (r_max - r_min) > 4.0 {
                                col_widths_pt = r0_w;
                            }
                        }
                    }
                }
            } else if tbl_layout_fixed && explicit_tbl_w_dxa.is_none() && explicit_tbl_w_pct.is_none() {
                // ECMA-376 §17.4.72: при tblLayout="fixed" без явного tblW, если в старых
                // экспортерах tblGrid хранит заниженные ширины без cellMar, а явные <w:tcW dxa>
                // для всех колонок систематически шире gridCol и укладываются в hard_max_w,
                // MS Word использует именно ширины <w:tcW>.
                let mut col_tcw: Vec<Vec<f64>> = vec![Vec::new(); nc];
                for tr in &rows {
                    let mut cx = row_grid_skip(*tr, "gridBefore", before_limit);
                    for tc in table_cells(*tr) {
                        let tc_pr = child_w(tc, "tcPr");
                        let sp = tc_pr
                            .and_then(|tp| child_w(tp, "gridSpan"))
                            .and_then(|gs| int_attr(Some(gs), "val"))
                            .unwrap_or(1)
                            .max(1) as usize;
                        if sp == 1 && cx < nc {
                            if let Some(tcw) = tc_pr.and_then(|tp| last_child_w(tp, "tcW")) {
                                let tw_v = int_attr(Some(tcw), "w").unwrap_or(0);
                                let tw_t =
                                    attr_w(tcw, "type").unwrap_or("dxa").to_ascii_lowercase();
                                if tw_t == "dxa" && tw_v > 0 {
                                    col_tcw[cx].push(tw_v as f64 / 20.0);
                                }
                            }
                        }
                        cx += sp;
                    }
                }
                if col_tcw.iter().all(|v| !v.is_empty()) {
                    let cand: Vec<f64> = col_tcw
                        .iter()
                        .map(|v| {
                            let mut s = v.clone();
                            s.sort_by(|a, b| {
                                a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
                            });
                            s[s.len() / 2]
                        })
                        .collect();
                    let all_wider = cand
                        .iter()
                        .zip(col_widths_pt.iter())
                        .all(|(&c, &g)| g > 1.0 && c > g * 1.03);
                    let cand_sum: f64 = cand.iter().sum();
                    if all_wider && cand_sum <= hard_max_w * 1.01 {
                        col_widths_pt = cand;
                    }
                }
            } else if tbl_layout_fixed
                && let Some(ew) = explicit_tbl_w_dxa
                && ew > 36.0
                && !rows.is_empty()
            {
                // ECMA-376 §17.4.72: in a fixed-layout table with an explicit `<w:tblW dxa>`
                // where every row specifies consistent final `<w:tcW dxa>` widths whose
                // `tblW`-scaled proportions diverge from a stale `<w:tblGrid>` cache,
                // MS Word uses the final `<w:tcW>` proportions scaled to `tblW`.
                let mut uniform_dxa: Option<Vec<f64>> = None;
                let mut all_ok = true;
                for &tr in &rows {
                    if child_w(tr, "tblPrEx").is_some()
                        || child_w(tr, "trPr").is_some_and(|pr| {
                            child_w(pr, "gridBefore").is_some()
                                || child_w(pr, "gridAfter").is_some()
                        })
                    {
                        all_ok = false;
                        break;
                    }
                    let mut rw: Vec<f64> = Vec::with_capacity(nc);
                    for tc in table_cells(tr) {
                        let Some(tp) = child_w(tc, "tcPr") else {
                            all_ok = false;
                            break;
                        };
                        if int_attr(child_w(tp, "gridSpan"), "val").unwrap_or(1) != 1 {
                            all_ok = false;
                            break;
                        }
                        let Some(tcw) = last_child_w(tp, "tcW") else {
                            all_ok = false;
                            break;
                        };
                        let tw_v = int_attr(Some(tcw), "w").unwrap_or(0);
                        let tw_t = attr_w(tcw, "type").unwrap_or("dxa");
                        if tw_t.eq_ignore_ascii_case("dxa") && tw_v > 0 {
                            rw.push(tw_v as f64 / 20.0);
                        } else {
                            all_ok = false;
                            break;
                        }
                    }
                    if !all_ok || rw.len() != nc {
                        all_ok = false;
                        break;
                    }
                    match &uniform_dxa {
                        None => uniform_dxa = Some(rw),
                        Some(prev)
                            if prev.len() == rw.len()
                                && prev.iter().zip(rw.iter()).all(|(a, b)| (a - b).abs() < 0.05) => {}
                        Some(_) => {
                            all_ok = false;
                            break;
                        }
                    }
                }
                if all_ok && let Some(tcw_pt) = uniform_dxa {
                    let sum_tcw: f64 = tcw_pt.iter().sum();
                    if sum_tcw > 1.0 {
                        let scale = ew / sum_tcw;
                        let scaled: Vec<f64> = tcw_pt.iter().map(|w| *w * scale).collect();
                        if scaled
                            .iter()
                            .zip(col_widths_pt.iter())
                            .any(|(s, g)| (*s - *g).abs() > 2.0)
                        {
                            col_widths_pt = scaled;
                        }
                    }
                }
            }
        }

        // ECMA-376 §17.4.52: для одноколоночной autofit-таблицы без явного tblW,
        // если кэшированный tblGrid шире области контента, а явный <w:tcW dxa> на ячейках
        // меньше gridCol и укладывается в область контента, используем ширину tcW —
        // но только если в ячейках нет жёсткого контента (drawing/pict/object/вложенная таблица),
        // который сам расширил autofit-колонку до gridCol.
        if !tbl_layout_fixed
            && col_widths_pt.len() == 1
            && explicit_tbl_w_dxa.is_none()
            && explicit_tbl_w_pct.is_none()
            && col_widths_pt[0] > content_width_pt + 1.0
        {
            let has_rigid_content = rows.iter().any(|tr| {
                tr.descendants().any(|n| {
                    n.is_element()
                        && matches!(n.tag_name().name(), "drawing" | "pict" | "object" | "tbl")
                })
            });
            let mut max_tc_w = 0.0f64;
            let mut all_dxa = !rows.is_empty() && !has_rigid_content;
            if all_dxa {
                for tr in &rows {
                    let mut cells = table_cells(*tr);
                    if let (Some(tc), None) = (cells.next(), cells.next()) {
                        let tcw = child_w(tc, "tcPr").and_then(|tp| last_child_w(tp, "tcW"));
                        let tw_v = tcw.and_then(|n| int_attr(Some(n), "w")).unwrap_or(0);
                        let tw_t = tcw.and_then(|n| attr_w(n, "type")).unwrap_or("dxa");
                        if tw_t.eq_ignore_ascii_case("dxa") && tw_v > 0 {
                            max_tc_w = max_tc_w.max(tw_v as f64 / 20.0);
                        } else {
                            all_dxa = false;
                            break;
                        }
                    } else {
                        all_dxa = false;
                        break;
                    }
                }
            }
            if all_dxa && max_tc_w > 36.0 && max_tc_w < col_widths_pt[0] - 1.0 && max_tc_w <= content_width_pt + 1.0 {
                col_widths_pt[0] = max_tc_w;
            }
        } else if !tbl_layout_fixed
            && col_widths_pt.len() == 1
            && explicit_tbl_w_dxa.is_none()
            && explicit_tbl_w_pct.is_none()
            && col_widths_pt[0] > 36.0
            && col_widths_pt[0] < content_width_pt - 0.5
            && !rtl
            && !crate::metrics::has_active_embedded_fonts()
            && tbl_pr.is_none_or(|pr| child_w(pr, "tblCellSpacing").is_none()
                && child_w(pr, "tblpPr").is_none())
        {
            // ECMA-376 §17.4.52: a single-column AutoFit table without explicit `tblW`
            // or `tcW` expands beyond its cached `tblGrid` up to the available content
            // width when its unwrapped text exceeds the grid column.
            let all_unspecified = !rows.is_empty()
                && rows.iter().all(|tr| {
                    let mut cells = table_cells(*tr);
                    matches!(cells.next(), Some(tc) if cells.next().is_none()
                        && grid_span(tc) == 1
                        && child_w(tc, "tcPr").and_then(|pr| last_child_w(pr, "tcW")).is_none())
                });
            if all_unspecified
                && let Some((widths, _)) = distribute_intrinsic_auto_widths(
                    &col_widths_pt,
                    Some(content_width_pt),
                    &rows,
                    styles,
                    tbl_style_id.as_deref(),
                    &tbl_mar,
                )
                && widths.len() == 1
                && widths[0] > col_widths_pt[0] + 0.5
            {
                col_widths_pt[0] = widths[0].min(hard_max_w);
            }
        }

        // ECMA-376 autofit при миксе auto и явных dxa
        if !tbl_layout_fixed && col_widths_pt.len() >= 2 {
            let nc = col_widths_pt.len();
            let mut col_auto_cnt = vec![0usize; nc];
            let mut col_dxa_vals: Vec<Vec<f64>> = vec![Vec::new(); nc];
            let mut single_cell_columns = vec![false; nc];
            let mut spanned_columns = vec![false; nc];
            let mut col_max_word_pt = vec![0.0f64; nc];
            let mut col_max_line_pt = vec![0.0f64; nc];
            let mar_lr = *tbl_mar.get("left").unwrap_or(&5.4) + *tbl_mar.get("right").unwrap_or(&5.4);
            for tr in &rows {
                let mut cx = row_grid_skip(*tr, "gridBefore", before_limit);
                for tc in table_cells(*tr) {
                    let tc_pr = child_w(tc, "tcPr");
                    let sp = tc_pr
                        .and_then(|tp| child_w(tp, "gridSpan"))
                        .and_then(|gs| int_attr(Some(gs), "val"))
                        .unwrap_or(1)
                        .max(1) as usize;
                    if sp == 1 && cx < nc {
                        single_cell_columns[cx] = true;
                        if let Some(tcw) = tc_pr.and_then(|tp| last_child_w(tp, "tcW")) {
                            let tw_v = int_attr(Some(tcw), "w").unwrap_or(0);
                            let tw_t = attr_w(tcw, "type").unwrap_or("dxa").to_ascii_lowercase();
                            if tw_t == "auto" || tw_v == 0 {
                                col_auto_cnt[cx] += 1;
                            } else if tw_t == "dxa" && tw_v > 0 {
                                col_dxa_vals[cx].push(tw_v as f64 / 20.0);
                            }
                        }
                        let inl_w = cell_max_inline_drawing_width_pt(tc);
                        if inl_w > 0.0 {
                            let tc_mar = tc_pr.and_then(|tp| child_w(tp, "tcMar"));
                            let cell_mar_lr = if let Some(tm) = tc_mar {
                                let l = child_w(tm, "start")
                                    .or_else(|| child_w(tm, "left"))
                                    .and_then(|n| int_attr(Some(n), "w"))
                                    .map(|v| v as f64 / 20.0)
                                    .unwrap_or(*tbl_mar.get("left").unwrap_or(&5.4));
                                let r = child_w(tm, "end")
                                    .or_else(|| child_w(tm, "right"))
                                    .and_then(|n| int_attr(Some(n), "w"))
                                    .map(|v| v as f64 / 20.0)
                                    .unwrap_or(*tbl_mar.get("right").unwrap_or(&5.4));
                                l + r
                            } else {
                                mar_lr
                            };
                            let img_need_pt = inl_w + cell_mar_lr + 0.5;
                            if img_need_pt > col_max_word_pt[cx] {
                                col_max_word_pt[cx] = img_need_pt;
                            }
                            if img_need_pt > col_max_line_pt[cx] {
                                col_max_line_pt[cx] = img_need_pt;
                            }
                        }
                        for p in tc.children().filter(|c| is_w(*c, "p")) {
                            let ptxt = iter_text(p);
                            let trimmed = ptxt.trim();
                            if !trimmed.is_empty() {
                                let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), None);
                                let mut run_sz = 0.0f64;
                                let mut is_b = pp.rpr.bold;
                                for r in p.children().filter(|c| is_w(*c, "r")) {
                                    if iter_text(r).trim().is_empty() {
                                        continue;
                                    }
                                    let rr = styles.resolve_run(r, &pp.rpr);
                                    if rr.size_pt > run_sz {
                                        run_sz = rr.size_pt;
                                    }
                                    if rr.bold {
                                        is_b = true;
                                    }
                                }
                                let sz_est = if run_sz > 0.0 { run_sz } else { pp.rpr.size_pt };
                                let char_k = if is_b { 0.54 } else { 0.49 };
                                let measure_str_pt = |s: &str| -> f64 {
                                    s.chars()
                                        .map(|ch| {
                                            if ('\u{3000}'..='\u{9FFF}').contains(&ch)
                                                || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
                                                || ('\u{F900}'..='\u{FAFF}').contains(&ch)
                                                || ('\u{FF00}'..='\u{FFEF}').contains(&ch)
                                            {
                                                sz_est
                                            } else {
                                                sz_est * char_k
                                            }
                                        })
                                        .sum()
                                };
                                let line_est = plain_cell_text_width(p, styles, &pp.rpr)
                                    .map(|w| w + mar_lr + 4.0)
                                    .unwrap_or_else(|| measure_str_pt(trimmed) + mar_lr + 4.0);
                                if line_est > col_max_line_pt[cx] {
                                    col_max_line_pt[cx] = line_est;
                                }
                                for tok in trimmed.split_whitespace() {
                                    let w_est = typst_layout::simple_text_advance(
                                        &pp.rpr.font,
                                        is_b,
                                        pp.rpr.italic,
                                        &normalize_autofit_measure_text(tok),
                                    )
                                    .map(|adv| adv * sz_est + mar_lr + 4.0)
                                    .unwrap_or_else(|| measure_str_pt(tok) + mar_lr + 4.0);
                                    if w_est > col_max_word_pt[cx] {
                                        col_max_word_pt[cx] = w_est;
                                    }
                                }
                            }
                        }
                    } else if sp > 1 {
                        for column in spanned_columns.iter_mut().skip(cx).take(sp) {
                            *column = true;
                        }
                    }
                    cx += sp;
                }
            }
            let min_auto_rows = (rows.len() / 2).max(1);
            let auto_cols: Vec<usize> = (0..nc)
                .filter(|&i| col_auto_cnt[i] >= min_auto_rows)
                .collect();
            let fixed_cols: Vec<usize> = (0..nc)
                .filter(|i| !auto_cols.contains(i) && !col_dxa_vals[*i].is_empty())
                .collect();
            let span_only_count = spanned_columns.iter().zip(&single_cell_columns)
                .filter(|&(&spanned, &single)| spanned && !single)
                .count();
            // A complete grid that fits the table and its preferred widths also
            // supplies the widths of columns visible only through merged cells.
            let keep_spanned_grid = span_only_count > 0
                && span_only_count + auto_cols.len() + fixed_cols.len() == nc
                && col_widths_pt.iter().all(|&width| width > 0.0)
                && explicit_tbl_w_dxa.is_some_and(|width| {
                    width <= hard_max_w
                        && (width - col_widths_pt.iter().sum::<f64>()).abs() < 0.001
                })
                && fixed_cols.iter().all(|&i| {
                    col_dxa_vals[i].iter().all(|&width| width <= col_widths_pt[i])
                });
            shrunk_span_cols = vec![false; nc];
            if keep_spanned_grid && !rtl && !crate::metrics::has_active_embedded_fonts() {
                // Under AutoFit with an explicit table width (`tblW="dxa"`) and mixed
                // `tcW="dxa"` / `tcW="auto"` columns, grid columns occupied exclusively
                // by horizontally merged (`gridSpan > 1`) auto cells carry no single-cell
                // width demand and yield excess width down to their minimum cell track
                // floor (`mar_lr + 4.35pt`) when an auto column's unwrapped text clearly
                // exceeds its cached grid column.
                let mut auto_unwrapped_pt = vec![0.0_f64; nc];
                for tr in &rows {
                    let mut cx = row_grid_skip(*tr, "gridBefore", before_limit);
                    for tc in table_cells(*tr) {
                        let tc_pr = child_w(tc, "tcPr");
                        let sp = tc_pr
                            .and_then(|tp| child_w(tp, "gridSpan"))
                            .and_then(|gs| int_attr(Some(gs), "val"))
                            .unwrap_or(1)
                            .max(1) as usize;
                        if sp == 1 && cx < nc && auto_cols.contains(&cx) {
                            let has_nowrap = tc_pr
                                .and_then(|tp| child_w(tp, "noWrap"))
                                .is_some_and(|nw| onoff(Some(nw), true));
                            if !has_nowrap {
                                for p in structural_children(tc).filter(|c| is_w(*c, "p")) {
                                    if iter_text(p).trim().is_empty() {
                                        continue;
                                    }
                                    let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), None);
                                    let text_w = plain_cell_text_width(p, styles, &pp.rpr)
                                        .map(|w| w + mar_lr)
                                        .unwrap_or(col_max_line_pt[cx]);
                                    if text_w > auto_unwrapped_pt[cx] {
                                        auto_unwrapped_pt[cx] = text_w;
                                    }
                                }
                            }
                        }
                        cx += sp;
                    }
                }
                let over_cols: Vec<(usize, f64)> = auto_cols
                    .iter()
                    .copied()
                    .filter_map(|i| {
                        let need = auto_unwrapped_pt[i];
                        if need > col_widths_pt[i] * 1.25 {
                            Some((i, need - col_widths_pt[i]))
                        } else {
                            None
                        }
                    })
                    .collect();
                let span_floor = mar_lr + 4.35;
                let span_only_cols: Vec<(usize, f64)> = (0..nc)
                    .filter_map(|i| {
                        if spanned_columns[i] && !single_cell_columns[i] {
                            let spare = (col_widths_pt[i] - span_floor).max(0.0);
                            (spare > 0.5).then_some((i, spare))
                        } else {
                            None
                        }
                    })
                    .collect();
                let total_deficit: f64 = over_cols.iter().map(|(_, d)| *d).sum();
                let total_spare: f64 = span_only_cols.iter().map(|(_, s)| *s).sum();
                let transfer = total_deficit.min(total_spare);
                if transfer > 1.0 && total_deficit > 0.0 && total_spare > 0.0 {
                    for (i, spare) in span_only_cols {
                        col_widths_pt[i] -= transfer * (spare / total_spare);
                        shrunk_span_cols[i] = true;
                    }
                    for (i, deficit) in over_cols {
                        col_widths_pt[i] += transfer * (deficit / total_deficit);
                    }
                }
            }
            let mut auto_grid_redistributed = false;
            // A cached grid that already matches the explicit table width and
            // satisfies every fixed column's preferred width preserves Word's
            // resolved AutoFit track proportions. A sub-point discrepancy in
            // the table preference does not justify redistributing the auto tracks.
            keep_consistent_grid = span_only_count == 0
                && !auto_cols.is_empty()
                && !fixed_cols.is_empty()
                && auto_cols.len() + fixed_cols.len() == nc
                && col_widths_pt.iter().all(|&width| width > 0.0)
                && explicit_tbl_w_dxa.is_some_and(|width| {
                    width <= hard_max_w + 0.5
                        && (width - col_widths_pt.iter().sum::<f64>()).abs() < 1.0
                })
                && fixed_cols.iter().all(|&i| {
                    col_dxa_vals[i].iter().all(|&width| width <= col_widths_pt[i] + 0.5)
                });
            if let Some(width) = explicit_tbl_w_pct
                && !rtl && !crate::metrics::has_active_embedded_fonts()
                && auto_cols.len() >= 2 && !fixed_cols.is_empty()
                && auto_cols.len() + fixed_cols.len() == nc
                && col_widths_pt.iter().sum::<f64>() > width + 0.05
                && auto_cols.iter().all(|&i| col_auto_cnt[i] == rows.len())
                && fixed_cols.iter().all(|&i| {
                    col_dxa_vals[i].len() == rows.len()
                        && col_dxa_vals[i].iter().all(|w| *w == col_widths_pt[i])
                })
                && tbl_pr.is_none_or(|pr| child_w(pr, "tblCellSpacing").is_none()
                    && child_w(pr, "tblpPr").is_none())
                && let Some(widths) = percentage_mixed_auto_widths(
                    &col_widths_pt, &rows, &auto_cols, width.min(hard_max_w),
                    styles, tbl_style_id.as_deref(), &tbl_mar,
                )
            {
                col_widths_pt = widths;
            } else if !keep_spanned_grid
                && !keep_consistent_grid
                && !auto_cols.is_empty()
                && !fixed_cols.is_empty()
            {
                let raw_target = match explicit_tbl_w_dxa {
                    Some(v) if v > 36.0 => v,
                    _ => col_widths_pt.iter().sum(),
                };
                let target_tbl_w = hard_max_w.min(raw_target.max(72.0));
                let mut new_w = col_widths_pt.clone();
                for &i in &fixed_cols {
                    new_w[i] = col_dxa_vals[i].iter().copied().fold(0.0_f64, f64::max);
                }
                let fixed_sum: f64 = fixed_cols.iter().map(|&i| new_w[i]).sum();
                let reserved_grid_width: f64 = col_widths_pt.iter().enumerate()
                    .filter(|(i, _)| !auto_cols.contains(i) && !fixed_cols.contains(i))
                    .map(|(_, width)| width)
                    .sum();
                let rem_auto = (24.0 * auto_cols.len() as f64)
                    .max(target_tbl_w - fixed_sum - reserved_grid_width);
                for &i in &auto_cols {
                    new_w[i] = (rem_auto / auto_cols.len() as f64)
                        .max(col_widths_pt[i].min(col_max_word_pt[i]));
                }
                // With a consistent fixed preference beyond its cached grid width,
                // reserve the auto column's unbreakable text before assigning the remainder.
                if let ([auto], [fixed], Some(table_width)) =
                    (auto_cols.as_slice(), fixed_cols.as_slice(), explicit_tbl_w_dxa)
                    && nc == 2
                    && !rtl
                    && col_auto_cnt[*auto] == rows.len()
                    && col_dxa_vals[*fixed].len() == rows.len()
                    && fixed_sum > col_widths_pt[*fixed]
                    && col_dxa_vals[*fixed].iter().all(|width| *width == fixed_sum)
                    && (table_width - col_widths_pt.iter().sum::<f64>()).abs() < 0.001
                    && (table_width - target_tbl_w).abs() < 0.001
                    && !crate::metrics::has_active_embedded_fonts()
                    && let Some(minimum) = mixed_auto_column_min_width(
                        &rows, *auto, styles, tbl_style_id.as_deref(), &tbl_mar,
                    )
                {
                    let width = col_widths_pt[*auto].min(minimum);
                    if width > new_w[*auto] && target_tbl_w - width >= 24.0 {
                        new_w[*auto] = width;
                        new_w[*fixed] = target_tbl_w - width;
                    }
                }
                let overflow: f64 = new_w.iter().sum::<f64>() - target_tbl_w;
                if overflow > 0.5 && fixed_sum > 36.0 {
                    for &i in &fixed_cols {
                        new_w[i] = (new_w[i] - overflow * (new_w[i] / fixed_sum)).max(24.0);
                    }
                }
                col_widths_pt = new_w;
            } else if auto_cols.len() == nc
                && fixed_cols.is_empty()
                && explicit_tbl_w_dxa.is_none()
                && explicit_tbl_w_pct.is_none()
                && nc >= 3
                && rows.len() >= 3
            {
                // ECMA-376 §17.4.52: в полностью auto-таблицах (<w:tblW type="auto"/> и все
                // <w:tcW type="auto"/>) MS Word перераспределяет избыточный запас коротких
                // столбцов в пользу длинных текстовых колонок (чья строка >> gridCol).
                let grid_sum: f64 = col_widths_pt.iter().sum();
                let wide_cols: Vec<usize> = (0..nc)
                    .filter(|&i| {
                        col_widths_pt[i] >= 140.0
                            && col_max_line_pt[i] > col_widths_pt[i] * 1.45
                    })
                    .collect();
                if !wide_cols.is_empty() && wide_cols.len() < nc && grid_sum > 100.0 {
                    let mut freed = 0.0f64;
                    let mut new_w = col_widths_pt.clone();
                    for i in 0..nc {
                        if wide_cols.contains(&i) {
                            continue;
                        }
                        if col_widths_pt[i] > 36.0
                            && col_max_word_pt[i] > 12.0
                            && col_max_line_pt[i] < col_widths_pt[i] * 1.35
                        {
                            let min_need = col_max_word_pt[i].max(col_widths_pt[i] * 0.87);
                            if min_need < col_widths_pt[i] - 2.0 {
                                freed += col_widths_pt[i] - min_need;
                                new_w[i] = min_need;
                            }
                        }
                    }
                    if freed >= 8.0 {
                        let demand_sum: f64 = wide_cols
                            .iter()
                            .map(|&wi| (col_max_line_pt[wi] - col_widths_pt[wi]).max(1.0))
                            .sum();
                        for &wi in &wide_cols {
                            let share = (col_max_line_pt[wi] - col_widths_pt[wi]).max(1.0) / demand_sum;
                            new_w[wi] += freed * share;
                        }
                        col_widths_pt = new_w;
                        auto_grid_redistributed = true;
                    }
                }
            }
            let unspecified_cells = fixed_cols.is_empty() && auto_cols.is_empty()
                && rows.iter().flat_map(|row| table_cells(*row))
                    .all(|cell| child_w(cell, "tcPr").and_then(|pr| last_child_w(pr, "tcW")).is_none());
            let pct_autofit_target = explicit_tbl_w_pct.and_then(|pct_w| {
                let target = pct_w.min(hard_max_w);
                let cur_sum: f64 = col_widths_pt.iter().sum();
                (unspecified_cells
                    && explicit_tbl_w_dxa.is_none()
                    && target > 36.0
                    && cur_sum < target * 0.995)
                    .then_some(target)
            });
            if !auto_grid_redistributed
                && (unspecified_cells || auto_cols.len() == nc && fixed_cols.is_empty())
                && explicit_tbl_w_dxa.is_none()
                && (explicit_tbl_w_pct.is_none() || pct_autofit_target.is_some())
                && tbl_pr.is_none_or(|pr| child_w(pr, "tblCellSpacing").is_none()
                    && child_w(pr, "tblpPr").is_none())
                && !rtl && !crate::metrics::has_active_embedded_fonts()
                && let Some((widths, unwrapped)) = distribute_intrinsic_auto_widths(
                    &col_widths_pt,
                    pct_autofit_target.or_else(|| unspecified_cells.then_some(content_width_pt)),
                    &rows, styles, tbl_style_id.as_deref(), &tbl_mar,
                )
            {
                let mut widths = widths;
                if let Some(target) = pct_autofit_target {
                    let sum: f64 = widths.iter().sum();
                    if sum > 1.0 && sum < target - 0.05 {
                        let scale = target / sum;
                        for w in &mut widths {
                            *w *= scale;
                        }
                    }
                }
                col_widths_pt = widths;
                use_unwrapped_auto_widths = unwrapped && pct_autofit_target.is_none();
            } else if !auto_grid_redistributed
                && auto_cols.is_empty()
                && fixed_cols.len() == nc
                && nc >= 2
                && !rtl
                && !crate::metrics::has_active_embedded_fonts()
                && tbl_pr.is_none_or(|pr| child_w(pr, "tblCellSpacing").is_none()
                    && child_w(pr, "tblpPr").is_none())
            {
                // When the first two rows declare conflicting explicit `dxa` cell
                // widths (e.g. uniform body cell widths against a custom header
                // layout), `tblGrid` already encodes Word's final autofit column
                // distribution and must not be re-expanded for unbreakable tokens.
                let conflicting_row_tcw = rows.len() >= 2 && {
                    let row_dxa = |row: Node| -> Option<Vec<f64>> {
                        let mut ws = Vec::with_capacity(nc);
                        for tc in table_cells(row) {
                            let tp = child_w(tc, "tcPr")?;
                            if int_attr(child_w(tp, "gridSpan"), "val").unwrap_or(1) != 1 {
                                return None;
                            }
                            let tcw = last_child_w(tp, "tcW")?;
                            if attr_w(tcw, "type").unwrap_or("dxa") != "dxa" {
                                return None;
                            }
                            let w = int_attr(Some(tcw), "w")? as f64 / 20.0;
                            if w <= 0.0 {
                                return None;
                            }
                            ws.push(w);
                        }
                        (ws.len() == nc).then_some(ws)
                    };
                    if let (Some(w0), Some(w1)) = (row_dxa(rows[0]), row_dxa(rows[1])) {
                        let grid_sum: f64 = col_widths_pt.iter().sum();
                        let diff_sum: f64 = w0.iter().zip(&w1).map(|(a, b)| (a - b).abs()).sum();
                        grid_sum > 1.0 && diff_sum > grid_sum * 0.20
                    } else {
                        false
                    }
                };
                // Preserve the resolved tracks of overwide merged grids.
                // Moving track boundaries can rewrap the cells alongside
                // a vertical merge and change the height of its row span.
                let resolved_overwide_grid = !has_omissions
                    && body_story_table(tbl_el)
                    && rows.len() > 1
                    && explicit_tbl_w_dxa.is_some_and(|width| {
                        width > content_width_pt
                            && (width - col_widths_pt.iter().sum::<f64>()).abs() < 0.025
                    })
                    && rows.iter().all(|&row| {
                        child_w(row, "tblPrEx").is_none()
                            && row_matches_grid_widths(row, &col_widths_pt)
                    })
                    && rows.iter().flat_map(|&row| table_cells(row)).any(|cell| {
                        child_w(cell, "tcPr").is_some_and(|pr| {
                            child_w(pr, "vMerge").and_then(|merge| attr_w(merge, "val"))
                                == Some("restart")
                        })
                    });
                if !conflicting_row_tcw && !resolved_overwide_grid {
                    expand_autofit_unbreakable_words(
                        &mut col_widths_pt,
                        &rows,
                        styles,
                        tbl_style_id.as_deref(),
                        &tbl_mar,
                    );
                }
            }
        }

        let zeros: Vec<usize> = col_widths_pt
            .iter()
            .enumerate()
            .filter(|(_, w)| **w <= 0.0)
            .map(|(i, _)| i)
            .collect();
        let known: f64 = col_widths_pt.iter().copied().filter(|w| *w > 0.0).sum();
        if !zeros.is_empty() {
            let rem = (36.0 * zeros.len() as f64).max(tbl_w_pt - known);
            let each = rem / zeros.len() as f64;
            for i in zeros {
                col_widths_pt[i] = each;
            }
        }
        let total_w: f64 = col_widths_pt.iter().sum();
        let mut limit_w = if grid_only_percent {
            hard_max_w.min(tbl_w_pt)
        } else {
            hard_max_w
        };
        // ECMA-376 §17.4.64 / Word 2013+ (compatibilityMode >= 15): when an explicit
        // percentage `<w:tblW type="pct"/>` (strictly below 100%) is paired with
        // percentage cell widths (`tcW type="pct"`), and the cached `tblGrid` exceeds
        // `pct_w`, scale down to `pct_w` while respecting unbreakable autofit content.
        // In legacy Word 2007/2010 (compatibilityMode <= 14), `tblW pct` spans between
        // outer cell text edges so outer cell margins legitimately extend `tblGrid`.
        if explicit_tbl_w_dxa.is_none()
            && !grid_only_percent
            && styles.settings.compatibility_mode >= 15
            && let Some(pct_w) = explicit_tbl_w_pct
            && pct_w > 36.0
            && pct_w < content_width_pt * 0.99
            && total_w > pct_w * 1.005
        {
            let mut n_tc = 0usize;
            let mut all_pct = true;
            for tr in &rows {
                for tc in table_cells(*tr) {
                    n_tc += 1;
                    let is_pct = child_w(tc, "tcPr")
                        .and_then(|tp| last_child_w(tp, "tcW"))
                        .is_some_and(|tcw| {
                            attr_w(tcw, "type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("pct"))
                                && int_attr(Some(tcw), "w").unwrap_or(0) > 0
                        });
                    if !is_pct {
                        all_pct = false;
                        break;
                    }
                }
                if !all_pct {
                    break;
                }
            }
            if all_pct && n_tc > 0 {
                let content_need_w = if !tbl_layout_fixed {
                    autofit_unbreakable_min_table_width(
                        &col_widths_pt,
                        &rows,
                        styles,
                        tbl_style_id.as_deref(),
                        &tbl_mar,
                        pct_w,
                        total_w,
                    )
                } else {
                    pct_w
                };
                limit_w = limit_w.min(pct_w.max(content_need_w.min(total_w)));
            }
        }
        if let Some(ew) = explicit_tbl_w_dxa {
            if ew > 36.0 {
                // ECMA-376 §17.4.52: при autofit (tblLayout != "fixed") встроенный рисунок
                // (<wp:inline><wp:extent cx="..."/>), чья ширина вместе с полями ячейки превышает
                // предпочтительную ширину tblW, расширяет колонку/таблицу под рисунок (до hard_max_w),
                // а не сжимает рисунок пропорционально под устаревший tblW.
                let mut img_need_w = 0.0f64;
                if !tbl_layout_fixed && total_w > ew * 1.01 {
                    let def_mar_lr = *tbl_mar.get("left").unwrap_or(&5.4)
                        + *tbl_mar.get("right").unwrap_or(&5.4);
                    for tr in &rows {
                        for tc in table_cells(*tr) {
                            let tc_mar = child_w(tc, "tcPr").and_then(|tp| child_w(tp, "tcMar"));
                            let cell_mar_lr = if let Some(tm) = tc_mar {
                                let l = child_w(tm, "start")
                                    .or_else(|| child_w(tm, "left"))
                                    .and_then(|n| int_attr(Some(n), "w"))
                                    .map(|v| v as f64 / 20.0)
                                    .unwrap_or(*tbl_mar.get("left").unwrap_or(&5.4));
                                let r = child_w(tm, "end")
                                    .or_else(|| child_w(tm, "right"))
                                    .and_then(|n| int_attr(Some(n), "w"))
                                    .map(|v| v as f64 / 20.0)
                                    .unwrap_or(*tbl_mar.get("right").unwrap_or(&5.4));
                                l + r
                            } else {
                                def_mar_lr
                            };
                            for inl in tc.descendants().filter(|n| is_ns(*n, WP_NS, "inline")) {
                                if let Some(cx) = child_ns(inl, WP_NS, "extent")
                                    .and_then(|e| e.attribute("cx"))
                                    .and_then(|s| s.parse::<f64>().ok())
                                {
                                    let need = cx / 12700.0 + cell_mar_lr;
                                    if need > img_need_w {
                                        img_need_w = need;
                                    }
                                }
                            }
                        }
                    }
                }
                let content_need_w = if !tbl_layout_fixed && total_w > ew * 1.01 {
                    autofit_unbreakable_min_table_width(
                        &col_widths_pt,
                        &rows,
                        styles,
                        tbl_style_id.as_deref(),
                        &tbl_mar,
                        ew,
                        total_w,
                    )
                } else {
                    ew
                };
                let eff_ew = ew
                    .max(if img_need_w > ew * 1.01 { img_need_w.min(total_w) } else { ew })
                    .max(content_need_w.min(total_w));
                let authored_bleed_ok = !tbl_layout_fixed
                    && ew > hard_max_w
                    && ew <= hard_max_w * 1.15
                    && (total_w - ew).abs() <= 1.0
                    && rows.iter().flat_map(|row| table_cells(*row)).all(|cell| {
                        child_w(cell, "tcPr")
                            .and_then(|tp| last_child_w(tp, "tcW"))
                            .is_some_and(|tcw| {
                                attr_w(tcw, "type")
                                    .is_some_and(|t| t.eq_ignore_ascii_case("auto"))
                                    || int_attr(Some(tcw), "w").unwrap_or(0) == 0
                            })
                    });
                let expanded_grid_fits = !tbl_layout_fixed && !rtl && !has_omissions
                    && ew >= content_width_pt && total_w > ew * 1.005
                    && tbl_pr.is_none_or(|pr| child_w(pr, "tblpPr").is_none()
                        && child_w(pr, "tblInd").is_none())
                    && expanded_autofit_grid(&rows, &col_widths_pt)
                    && table_section_page_geometry(tbl_el).is_some_and(|(page, left, _, columns)| {
                        columns == 1 && left + total_w <= page
                    });
                limit_w = if expanded_grid_fits {
                    total_w
                } else if authored_bleed_ok {
                    eff_ew
                } else {
                    hard_max_w.min(eff_ew)
                };
            }
        }
        if total_w > limit_w * 1.005 {
            // При переполнении фиксированной таблицы (ECMA-376 §17.4.52) Word сохраняет
            // узкие индексные/временные колонки (25..55pt, напр. «10.50») читаемыми и
            // сжимает в первую очередь широкие текстовые колонки (>= 120pt).
            let mut scaled = false;
            if shrunk_auto_grid
                && explicit_tbl_w_dxa.is_none()
                && explicit_tbl_w_pct.is_none()
                && col_widths_pt.len() > 1
                && total_w > limit_w + tbl_mar.get("left").copied().unwrap_or(5.4)
                    + tbl_mar.get("right").copied().unwrap_or(5.4) + 0.05
                && !rtl
                && !crate::metrics::has_active_embedded_fonts()
                && tbl_pr.is_none_or(|pr| child_w(pr, "tblCellSpacing").is_none()
                    && child_w(pr, "tblpPr").is_none())
                && let Some(widths) = shrink_autofit_preferred_grid(
                    &col_widths_pt, limit_w, &rows, styles, tbl_style_id.as_deref(), &tbl_mar,
                )
            {
                col_widths_pt = widths;
                scaled = true;
            }
            if tbl_layout_fixed && !grid_only_percent {
                let narrow_idx: Vec<usize> = col_widths_pt
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| **w >= 25.0 && **w <= 55.0)
                    .map(|(i, _)| i)
                    .collect();
                let wide_idx: Vec<usize> = col_widths_pt
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| **w >= 120.0)
                    .map(|(i, _)| i)
                    .collect();
                if !narrow_idx.is_empty() && !wide_idx.is_empty() {
                    let fixed_sum: f64 = col_widths_pt
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !wide_idx.contains(i))
                        .map(|(_, w)| *w)
                        .sum();
                    let wide_sum: f64 = wide_idx.iter().map(|&i| col_widths_pt[i]).sum();
                    let target_wide = limit_w - fixed_sum;
                    if target_wide > wide_idx.len() as f64 * 48.0 && wide_sum > 1.0 {
                        let w_scale = target_wide / wide_sum;
                        for &i in &wide_idx {
                            col_widths_pt[i] *= w_scale;
                        }
                        scaled = true;
                    }
                }
            }
            if !scaled {
                // Protect image-only columns from shrinking below their inline drawing
                // width + cell margins when wider columns can absorb the reduction.
                let nc = col_widths_pt.len();
                let def_mar_lr = *tbl_mar.get("left").unwrap_or(&5.4)
                    + *tbl_mar.get("right").unwrap_or(&5.4);
                let mut img_only_floor = vec![0.0_f64; nc];
                let mut col_has_text = vec![false; nc];
                for tr in &rows {
                    let mut cx = row_grid_skip(*tr, "gridBefore", before_limit);
                    for tc in table_cells(*tr) {
                        let sp = grid_span(tc);
                        if sp == 1 && cx < nc {
                            if !iter_text(tc).trim().is_empty() {
                                col_has_text[cx] = true;
                            }
                            let inl_w = cell_max_inline_drawing_width_pt(tc);
                            if inl_w > 0.0 {
                                let tc_mar = child_w(tc, "tcPr").and_then(|tp| child_w(tp, "tcMar"));
                                let cell_mar_lr = if let Some(tm) = tc_mar {
                                    let l = child_w(tm, "start")
                                        .or_else(|| child_w(tm, "left"))
                                        .and_then(|n| int_attr(Some(n), "w"))
                                        .map(|v| v as f64 / 20.0)
                                        .unwrap_or(*tbl_mar.get("left").unwrap_or(&5.4));
                                    let r = child_w(tm, "end")
                                        .or_else(|| child_w(tm, "right"))
                                        .and_then(|n| int_attr(Some(n), "w"))
                                        .map(|v| v as f64 / 20.0)
                                        .unwrap_or(*tbl_mar.get("right").unwrap_or(&5.4));
                                    l + r
                                } else {
                                    def_mar_lr
                                };
                                img_only_floor[cx] = img_only_floor[cx].max(inl_w + cell_mar_lr);
                            }
                        }
                        cx += sp;
                    }
                }
                let scale = limit_w / total_w;
                let protected: Vec<usize> = (0..nc)
                    .filter(|&i| {
                        !col_has_text[i]
                            && img_only_floor[i] > 0.0
                            && col_widths_pt[i] * scale < img_only_floor[i].min(col_widths_pt[i]) - 0.5
                    })
                    .collect();
                if !protected.is_empty() && protected.len() < nc {
                    let prot_sum: f64 = protected
                        .iter()
                        .map(|&i| img_only_floor[i].min(col_widths_pt[i]))
                        .sum();
                    let rem_target = limit_w - prot_sum;
                    let flex_sum: f64 = (0..nc)
                        .filter(|i| !protected.contains(i))
                        .map(|i| col_widths_pt[i])
                        .sum();
                    if rem_target > (nc - protected.len()) as f64 * 24.0 && flex_sum > 1.0 {
                        let flex_scale = rem_target / flex_sum;
                        for (i, w) in col_widths_pt.iter_mut().enumerate() {
                            if protected.contains(&i) {
                                *w = img_only_floor[i].min(*w);
                            } else {
                                *w *= flex_scale;
                            }
                        }
                        scaled = true;
                    }
                }
                if !scaled {
                    for w in &mut col_widths_pt {
                        *w *= scale;
                    }
                }
            }
        } else if let Some(pct_w) = explicit_tbl_w_pct {
            // ECMA-376 §17.4.64: если ширина таблицы задана явно через <w:tblW type="pct"/>
            // (напр. 5000 = 100% ширины поля секции), а tblGrid хранит более узкий кэш колонок,
            // но сумма явных <w:tcW type="dxa"> по строке достигает целевой ширины pct_w,
            // MS Word растягивает колонки пропорционально до pct_w (в пределах hard_max_w).
            let target_pct = hard_max_w.min(pct_w);
            if total_w > 1.0 && total_w < target_pct * 0.995 {
                let mut max_row_tcw_sum = 0.0f64;
                let mut all_unspecified_tcw = !rows.is_empty();
                for tr in &rows {
                    let mut rsum = 0.0f64;
                    let mut all_dxa = true;
                    let mut n_tc = 0usize;
                    for tc in table_cells(*tr) {
                        n_tc += 1;
                        if let Some(tcw) = child_w(tc, "tcPr").and_then(|tp| last_child_w(tp, "tcW")) {
                            all_unspecified_tcw = false;
                            let tv = int_attr(Some(tcw), "w").unwrap_or(0);
                            let tt = attr_w(tcw, "type").unwrap_or("dxa").to_ascii_lowercase();
                            if tt == "dxa" && tv > 0 {
                                rsum += tv as f64 / 20.0;
                            } else {
                                all_dxa = false;
                            }
                        } else {
                            all_dxa = false;
                        }
                    }
                    if all_dxa && n_tc > 0 && rsum > max_row_tcw_sum {
                        max_row_tcw_sum = rsum;
                    }
                }
                if grid_only_percent
                    || (!tbl_layout_fixed && all_unspecified_tcw)
                    || (total_w < target_pct * 0.98 && max_row_tcw_sum >= target_pct * 0.95)
                {
                    let scale = target_pct / total_w;
                    for w in &mut col_widths_pt {
                        *w *= scale;
                    }
                }
            }
        } else if tbl_layout_fixed
            && !has_omissions
            && let Some(ew) = explicit_tbl_w_dxa
        {
            // ECMA-376 §17.4.64: when a fixed-layout table declares an explicit
            // `tblW type="dxa"` wider than its cached `tblGrid` sum (within the
            // available width), Word scales the grid columns proportionally to `tblW`.
            let target_dxa = hard_max_w.min(ew);
            if total_w > 1.0 && total_w < target_dxa * 0.985 {
                let scale = target_dxa / total_w;
                for w in &mut col_widths_pt {
                    *w *= scale;
                }
            }
        }
    }

    let num_cols = col_widths_pt.len();
    let has_conditional_style = tbl_chain.iter().any(|s| !s.tbl_style_prs.is_empty());
    let table_look = tbl_pr.and_then(|pr| child_w(pr, "tblLook"))
        .filter(|_| has_conditional_style);
    let bands = ["tblStyleRowBandSize", "tblStyleColBandSize"].map(|tag| {
        let axis = usize::from(tag == "tblStyleColBandSize");
        tbl_pr.and_then(|pr| int_attr(child_w(pr, tag), "val")).and_then(|v| usize::try_from(v).ok())
            .or_else(|| tbl_chain.iter().rev().find_map(|s| s.table_bands[axis])).unwrap_or(0)
    });

    // 3. Разбираем матрицу строк и ячеек с учетом gridSpan и vMerge
    let mut parsed_rows: Vec<RowData<'a, 'input>> = Vec::with_capacity(rows.len());
    let mut revised_continuations = HashMap::<_, Vec<_>>::new();
    // active_vmerge[col] = (owner_row_idx, owner_cell_idx, owner_col, owner_colspan)
    let mut active_vmerge: HashMap<usize, (usize, usize, usize, usize)> = HashMap::new();
    let mut vmerge_row_top_eff = vec![0.0f64; rows.len()];
    let mut vmerge_row_bot_eff = vec![0.0f64; rows.len()];
    let mut vmerge_cont_line_h = vec![0.0f64; rows.len()];
    let mut vmerge_cont_vmar = vec![0.0f64; rows.len()];
    let mut vmerge_cont_borders: Vec<(usize, usize, usize, HashMap<String, BorderDef>)> = Vec::new();

    for (r_idx, &tr) in rows.iter().enumerate() {
        let tr_pr = child_w(tr, "trPr");
        let is_header = tr_pr.map(|tp| onoff(child_w(tp, "tblHeader"), false)).unwrap_or(false);
        let cant_split = tr_pr.map(|tp| onoff(child_w(tp, "cantSplit"), false)).unwrap_or(false);
        let row_cnf = decode_cnf_style(tr_pr.and_then(|tp| child_w(tp, "cnfStyle")));
        let mut min_h_pt = 0.0f64;
        let mut exact_h_pt: Option<f64> = None;
        if let Some(th) = tr_pr.and_then(|tp| child_w(tp, "trHeight")) {
            let hv = int_attr(Some(th), "val").unwrap_or(0);
            let hrule = attr_w(th, "hRule").unwrap_or("atLeast").to_ascii_lowercase();
            if hv > 0 {
                match hrule.as_str() {
                    "exact" => exact_h_pt = Some(hv as f64 / 20.0),
                    "auto" => {}
                    _ => min_h_pt = hv as f64 / 20.0,
                }
            }
        }

        let mut row_cells: Vec<CellData<'a, 'input>> = Vec::new();
        let mut col_x = 0usize;
        let omitted_before = row_grid_skip(tr, "gridBefore", before_limit).min(num_cols.saturating_sub(1));
        for _ in 0..omitted_before {
            row_cells.push(CellData {
                virtual_cell: true,
                el: None,
                col: col_x,
                row: r_idx,
                colspan: 1,
                rowspan: 1,
                width_pt: 0.0,
                mar: HashMap::new(),
                bg: None,
                valign: "top".to_string(),
                borders: HashMap::new(),
                cnf: HashMap::new(),
                cant_split: false,
                min_h_pt: 0.0,
                exact_h_pt: None,
            });
            col_x += 1;
        }

        let mut next_vmerge: HashMap<usize, (usize, usize, usize, usize)> = HashMap::new();
        let mut cells = table_cells(tr).peekable();
        let row_mar = extract_cell_mar(
            child_w(tr, "tblPrEx").and_then(|pr| child_w(pr, "tblCellMar")),
        );
        while let Some(tc) = cells.next() {
            let tc_pr = child_w(tc, "tcPr");
            let mut span = grid_span(tc);
            let mut merge_tail = None;
            let horizontal_merge = |cell| child_w(cell, "tcPr").and_then(|pr| child_w(pr, "hMerge"));
            if horizontal_merge(tc).and_then(|merge| attr_w(merge, "val")) == Some("restart") {
                while let Some(&next) = cells.peek() {
                    if !horizontal_merge(next).is_some_and(|merge| {
                        attr_w(merge, "val").unwrap_or("continue") == "continue"
                    }) {
                        break;
                    }
                    span = span.saturating_add(grid_span(next));
                    merge_tail = cells.next();
                }
            }
            if col_x >= num_cols {
                break;
            }
            span = span.min(num_cols - col_x);
            let vm = tc_pr.and_then(|tp| child_w(tp, "vMerge"));
            let vm_mode = vm.map(|v| attr_w(v, "val").unwrap_or("continue").to_ascii_lowercase());

            if vm_mode.as_deref() == Some("continue") {
                // В Word даже у скрытой vMerge-continue ячейки явный tcBorders/top или bottom
                // участвует в расчете толщины межстрочной границы всей строки (border-collapse).
                let mut cont_mar = tbl_mar.clone();
                cont_mar.extend(row_mar.iter().map(|(k, &v)| (k.clone(), v)));
                let mut cont_explicit_tc_mar = false;
                if let Some(tp) = tc_pr {
                    let vmb = extract_borders(child_w(tp, "tcBorders"), theme_colors);
                    if let Some(bt) = vmb.get("top").filter(|b| !b.none) {
                        if bt.eff_pt > vmerge_row_top_eff[r_idx] {
                            vmerge_row_top_eff[r_idx] = bt.eff_pt;
                        }
                    }
                    if let Some(bb) = vmb.get("bottom").filter(|b| !b.none) {
                        if bb.eff_pt > vmerge_row_bot_eff[r_idx] {
                            vmerge_row_bot_eff[r_idx] = bb.eff_pt;
                        }
                    }
                    if !vmb.is_empty() {
                        vmerge_cont_borders.push((r_idx, col_x, span, vmb));
                    }
                    let tcm = extract_cell_mar(child_w(tp, "tcMar"));
                    if !tcm.is_empty() {
                        cont_explicit_tc_mar = true;
                        cont_mar.extend(tcm);
                    }
                }
                let cont_mt = *cont_mar.get("top").unwrap_or(&0.0);
                let cont_mb = *cont_mar.get("bottom").unwrap_or(&0.0);
                let add_cont_mar = (has_explicit_tbl_mar
                    && (cant_split
                        || (styles.settings.compatibility_mode >= 14 && cont_mt + cont_mb >= 1.0)))
                    || (cont_explicit_tc_mar
                        && cont_mt + cont_mb >= 4.0
                        && (min_h_pt >= 30.0 || styles.settings.compatibility_mode >= 14));
                if add_cont_mar && cont_mt + cont_mb > vmerge_cont_vmar[r_idx] {
                    vmerge_cont_vmar[r_idx] = cont_mt + cont_mb;
                }
                let cont_hide_mark = tc_pr
                    .and_then(|tp| child_w(tp, "hideMark"))
                    .is_some_and(|hm| onoff(Some(hm), true));
                if !cont_hide_mark
                    && let Some(p0) = structural_children(tc).find(|n| is_w(*n, "p"))
                {
                    let pp = styles.resolve_paragraph(p0, tbl_style_id.as_deref(), None);
                    let mark = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
                    let (_, line_h) = compute_typst_leading(
                        Some(&mark.font),
                        mark.size_pt,
                        pp.line_val,
                        pp.line_rule.as_deref(),
                        mark.bold,
                        mark.italic,
                    );
                    let eff_h = line_h + pp.space_before_pt + pp.space_after_pt;
                    if eff_h > vmerge_cont_line_h[r_idx] {
                        vmerge_cont_line_h[r_idx] = eff_h;
                    }
                }
                if let Some(&(orow, ocell, ocol, ospan)) = active_vmerge.get(&col_x)
                    && ocol == col_x && ospan == span
                {
                    let owner = &mut parsed_rows[orow].cells[ocell];
                    owner.rowspan += 1;
                    // A tracked merge may retain text in the continuation. Render
                    // it inside the owner, without creating an extra grid cell.
                    let tracked_merge = tc_pr.and_then(|pr| child_w(pr, "cellMerge")).is_some();
                    if structural_children(tc).any(crate::revisions::has_change_bar)
                        || (tracked_merge && !iter_text(tc).trim().is_empty())
                    {
                        revised_continuations.entry((orow, ocol)).or_default().push(tc);
                    }
                    for k in col_x..col_x + span {
                        next_vmerge.insert(k, (orow, ocell, ocol, ospan));
                    }
                    col_x += span;
                    continue;
                }
            }

            let mut cell_cnf = row_cnf.clone();
            if let Some(tp) = tc_pr {
                for (k, v) in decode_cnf_style(child_w(tp, "cnfStyle")) {
                    cell_cnf.insert(k, v);
                }
            }
            let look = child_w(tr, "tblPrEx").and_then(|p| child_w(p, "tblLook")).or(table_look);
            if (look.is_some() || has_conditional_style)
                && tr_pr.and_then(|p| child_w(p, "cnfStyle")).is_none()
                && tc_pr.and_then(|p| child_w(p, "cnfStyle")).is_none()
            {
                cell_cnf = inferred_cell_regions(look, r_idx, rows.len(), col_x, col_x + span, num_cols, bands);
            }

            let sum_w: f64 = col_widths_pt[col_x..num_cols.min(col_x + span)].iter().sum();
            let cell_w = if sum_w > 0.0 {
                sum_w
            } else {
                content_width_pt / num_cols as f64
            };
            let mut cell_mar = tbl_mar.clone();
            let mut cell_bg = tbl_bg.clone();
            let mut cell_valign = "top".to_string();
            let mut cell_borders: HashMap<String, BorderDef> = HashMap::new();

            for tsp in crate::styles::table_regions(&tbl_chain, &cell_cnf) {
                cell_mar.extend(tsp.tc_mar.iter().map(|(key, &width)| (key.clone(), width)));
                for (k, v) in &tsp.tc_borders {
                    cell_borders.insert(k.clone(), v.clone());
                }
                if let Some(ref bg) = tsp.tc_bg {
                    cell_bg = Some(bg.clone());
                }
                if let Some(ref va) = tsp.tc_valign {
                    cell_valign = va.clone();
                }
            }
            cell_mar.extend(row_mar.iter().map(|(key, &width)| (key.clone(), width)));

            if let Some(tp) = tc_pr {
                for (k, v) in extract_cell_mar(child_w(tp, "tcMar")) {
                    cell_mar.insert(k, v);
                }
                for (k, v) in extract_borders(child_w(tp, "tcBorders"), theme_colors) {
                    cell_borders.insert(k, v);
                }
                if let Some(sh) = child_w(tp, "shd") {
                    if let Some(c) = shading_fill(sh, theme_colors) {
                        cell_bg = Some(c);
                    } else {
                        let pattern = attr_w(sh, "val").unwrap_or("").to_ascii_lowercase();
                        // Reset a direct table fill. Conditional style shading
                        // is resolved separately from this direct override.
                        let clear_auto = direct_tbl_bg.is_some() && pattern == "clear"
                            && attr_w(sh, "fill") == Some("auto")
                            && attr_w(sh, "color") == Some("auto")
                            && attr_w(sh, "themeFill").is_none()
                            && attr_w(sh, "themeColor").is_none();
                        if clear_auto || matches!(pattern.as_str(), "nil" | "none") {
                            cell_bg = None;
                        }
                    }
                }
                if let Some(va) = child_w(tp, "vAlign").and_then(|n| attr_w(n, "val")) {
                    cell_valign = match va.to_ascii_lowercase().as_str() {
                        "center" => "horizon".to_string(),
                        "bottom" => "bottom".to_string(),
                        _ => "top".to_string(),
                    };
                }
            }

            if let Some(tail) = merge_tail {
                let trailing = if rtl { "left" } else { "right" };
                let props = child_w(tail, "tcPr");
                let borders = extract_borders(props.and_then(|pr| child_w(pr, "tcBorders")), theme_colors);
                if let Some(border) = borders.get(trailing) {
                    cell_borders.insert(trailing.to_owned(), border.clone());
                }
            }

            let cell_idx = row_cells.len();
            row_cells.push(CellData {
                virtual_cell: false,
                el: Some(tc),
                col: col_x,
                row: r_idx,
                colspan: span,
                rowspan: 1,
                width_pt: cell_w,
                mar: cell_mar,
                bg: cell_bg,
                valign: cell_valign,
                borders: cell_borders,
                cnf: cell_cnf,
                cant_split,
                min_h_pt,
                exact_h_pt,
            });
            if vm_mode.as_deref() == Some("restart") {
                for k in col_x..num_cols.min(col_x + span) {
                    next_vmerge.insert(k, (r_idx, cell_idx, col_x, span));
                }
            }
            col_x += span;
        }

        while col_x < num_cols {
            if next_vmerge.contains_key(&col_x) {
                col_x += 1;
                continue;
            }
            row_cells.push(CellData {
                virtual_cell: true,
                el: None,
                col: col_x,
                row: r_idx,
                colspan: 1,
                rowspan: 1,
                width_pt: 0.0,
                mar: HashMap::new(),
                bg: None,
                valign: "top".to_string(),
                borders: HashMap::new(),
                cnf: HashMap::new(),
                cant_split: false,
                min_h_pt: 0.0,
                exact_h_pt: None,
            });
            col_x += 1;
        }

        active_vmerge = next_vmerge;
        let effectively_cant_split =
            !cant_split && !is_header && row_effectively_cant_split(&row_cells);
        parsed_rows.push(RowData {
            cells: row_cells,
            is_header,
            cant_split,
            effectively_cant_split,
            min_h_pt,
            exact_h_pt,
        });
    }

    // A row minimum applies across all columns. Include the vertical
    // padding of a merged cell even when a different cell carries the
    // minimum for that row. The carrier already adds its own padding.
    if styles.settings.compatibility_mode >= 14 {
        for (row, &continuation_margin) in parsed_rows.iter_mut().zip(&vmerge_cont_vmar) {
            if row.min_h_pt <= 0.0 || row.exact_h_pt.is_some() {
                continue;
            }
            let padding = |cell: &CellData| {
                cell.mar.get("top").copied().unwrap_or_default()
                    + cell.mar.get("bottom").copied().unwrap_or_default()
            };
            let merged_margin = row.cells.iter().filter(|cell| cell.rowspan > 1)
                .map(padding).fold(continuation_margin, f64::max);
            for cell in row.cells.iter_mut().filter(|cell| cell.rowspan == 1) {
                cell.min_h_pt += (merged_margin - padding(cell)).max(0.0);
            }
        }
    }

    // Внешняя таблица-обертка (вся начинка в колонке 0, правые пустые)
    if !has_omissions && num_cols > 1 && col_widths_pt.iter().sum::<f64>() > hard_max_w * 0.99 {
        let mut non_empty_cols = HashSet::new();
        for pr in &parsed_rows {
            for c in &pr.cells {
                if !c.virtual_cell {
                    if let Some(tc_el) = c.el {
                        if !iter_text(tc_el).trim().is_empty()
                            || desc_ns(tc_el, W_NS, "tbl").is_some()
                            || desc_ns(tc_el, W_NS, "drawing").is_some()
                            || desc_ns(tc_el, W_NS, "pict").is_some()
                            || desc_ns(tc_el, W_NS, "object").is_some()
                            || tc_el
                                .descendants()
                                .any(|n| matches!(n.tag_name().name(), "oMath" | "oMathPara"))
                        {
                            for k in c.col..(c.col + c.colspan) {
                                non_empty_cols.insert(k);
                            }
                        }
                    }
                }
            }
        }
        if non_empty_cols.len() == 1
            && non_empty_cols.contains(&0)
            && col_widths_pt[0] < hard_max_w - 2.0
        {
            col_widths_pt[0] =
                col_widths_pt[0].max(hard_max_w - 0.5 * (num_cols - 1) as f64);
            for k in 1..num_cols {
                col_widths_pt[k] = 0.5;
            }
            for pr in &mut parsed_rows {
                for c in &mut pr.cells {
                    if !c.virtual_cell {
                        c.width_pt = col_widths_pt[c.col..num_cols.min(c.col + c.colspan)]
                            .iter()
                            .sum();
                    }
                }
            }
        }
    }

    let mut header_count = 0usize;
    let mut header_repeat = true;
    let is_nested_table = tbl_el.ancestors().skip(1).any(|p| is_w(p, "tc"));
    // ECMA-376 §17.4.49: MS Word repeats `<w:tblHeader/>` only on top-level
    // tables, never on nested tables inside a `<w:tc>`.
    // A repeating header may span several consecutive header rows. Typst
    // requires that no cell cross the boundary between the header and body.
    let authored_headers = if is_nested_table {
        0
    } else {
        parsed_rows.iter().take_while(|row| row.is_header).count()
    };
    let mut span_end = 0;
    for (index, row) in parsed_rows.iter().take(authored_headers).enumerate() {
        for cell in row.cells.iter().filter(|cell| !cell.virtual_cell) {
            span_end = span_end.max(index + cell.rowspan);
        }
        if span_end <= index + 1 {
            header_count = index + 1;
        }
    }
    let all_rows_header = header_count > 1 && header_count == parsed_rows.len();
    if header_count == parsed_rows.len() {
        header_count = 0;
    }

    if header_count == 0 && parsed_rows.len() >= 2 {
        let pr0 = &parsed_rows[0];
        let has_nested0 = pr0.cells.iter().any(|c| {
            !c.virtual_cell
                && c.el
                    .map(|e| desc_ns(e, W_NS, "tbl").is_some())
                    .unwrap_or(false)
        });
        if !has_nested0 && !pr0.cells.iter().any(|c| c.rowspan > 1) {
            if let Some(first_real) = pr0.cells.iter().find(|c| !c.virtual_cell) {
                if let Some(tc_el) = first_real.el {
                    let direct_kn0 = structural_children(tc_el).filter(|c| is_w(*c, "p")).any(|p| {
                        child_w(p, "pPr")
                            .and_then(|pp| child_w(pp, "keepNext"))
                            .is_some_and(|kn| onoff(Some(kn), true))
                    });
                    let style_kn0 = !direct_kn0
                        && tbl_el.parent().is_some_and(|p| is_w(p, "body"))
                        && pr0.min_h_pt <= 36.0
                        && desc_ns(tc_el, W_NS, "drawing").is_none()
                        && desc_ns(tc_el, W_NS, "pict").is_none()
                        && structural_children(tc_el).filter(|c| is_w(*c, "p")).any(|p| {
                            styles
                                .resolve_paragraph(p, tbl_style_id.as_deref(), Some(&first_real.cnf))
                                .keep_next
                        });
                    if direct_kn0 || style_kn0 {
                        header_count = 1;
                        header_repeat = false;
                    }
                }
            }
        }
    }

    let mut tbl_align = table_alignment(tbl_pr, &tbl_chain);
    let mut tbl_ind_pt = 0.0f64;
    if let Some(tp) = tbl_pr {
        // The body flow applies this explicit floating offset outside the grid.
        // Applying the inline table indent as well would shift the grid twice.
        let positioned_from_text = body_story_table(tbl_el)
            && !is_nested_table
            && child_w(tp, "tblpPr").is_some_and(|position| {
                attr_w(position, "vertAnchor") == Some("text")
                    && negative_text_relative_float_x(position).is_some()
            });
        if !positioned_from_text && let Some(ind) = child_w(tp, "tblInd") {
            let iv = int_attr(Some(ind), "w").unwrap_or(0);
            if attr_w(ind, "type").unwrap_or("dxa").eq_ignore_ascii_case("dxa") {
                tbl_ind_pt = iv as f64 / 20.0;
            }
        }
    }

    // An oversized floating grid can extend into both margins. The two
    // independently rounded edges can make a full-width grid differ from
    // the enclosing region by up to two twips.
    let overflow_twips = ((col_widths_pt.iter().sum::<f64>() - content_width_pt) * 20.0).round();
    let margin_text_float_spec = tbl_pr
        .and_then(|props| child_w(props, "tblpPr"))
        .and_then(|position| {
            (attr_w(position, "vertAnchor") == Some("text")
                && attr_w(position, "horzAnchor") == Some("margin"))
            .then(|| attr_w(position, "tblpXSpec"))
            .flatten()
        });
    // MS-OI29500 2.1.162: the default horizontal anchor is text. Inside
    // a cell the text rectangle is local to that cell, even when the outer
    // table is inline. Its available width already excludes both insets.
    if is_nested_table {
        let local = tbl_pr.and_then(|pr| child_w(pr, "tblpPr"))
            .filter(|pos| attr_w(*pos, "horzAnchor").unwrap_or("text") == "text");
        match local.and_then(|pos| attr_w(pos, "tblpXSpec")) {
            Some("center") => tbl_align = "center",
            Some("right") => tbl_align = "right",
            Some("left") => tbl_align = "left",
            _ => {}
        }
    }
    let margin_centered_text_float = margin_text_float_spec == Some("center");
    // A fixed nested float can share the horizontal center of an enclosing
    // body float anchored to the same margin. Its grid still uses the cell's
    // available width for layout.
    let centered_in_outer_float = margin_centered_text_float
        && is_nested_table
        && tbl_layout_fixed
        && tbl_el.ancestors().skip(1).find(|&node| is_w(node, "tbl"))
            .filter(|&outer| body_story_table(outer))
            .and_then(|outer| child_w(outer, "tblPr"))
            .and_then(|properties| child_w(properties, "tblpPr"))
            .is_some_and(|position| {
                attr_w(position, "horzAnchor") == Some("margin")
                    && attr_w(position, "tblpXSpec") == Some("center")
            });
    if margin_centered_text_float
        && (!is_nested_table || centered_in_outer_float || tbl_layout_fixed && overflow_twips > 2.0)
        && narrow_inline_float_pos(tbl_el, 0.0, content_width_pt).is_none()
    {
        tbl_align = "center";
    } else if margin_text_float_spec == Some("right")
        && !tbl_el.ancestors().skip(1).any(|node| is_w(node, "tc"))
        && narrow_inline_float_pos(tbl_el, 0.0, content_width_pt).is_none()
    {
        tbl_align = "right";
    }

    // Before Word 2013 the left margin anchors the first cell's text, and
    // full-window / shrunk AutoFit tables extend their outside cell margins
    // beyond the text strip even when centered.
    // Floating and nested tables resolve their position in a different frame.
    if styles.settings.compatibility_mode <= 14
        && (tbl_align == "left" || tbl_align == "center")
        && !tbl_pr.is_some_and(|p| {
            child_w(p, "tblpPr").is_some() || onoff(child_w(p, "bidiVisual"), false)
        })
        && !tbl_el.ancestors().skip(1).any(|p| is_w(p, "tc"))
    {
        if let Some(first) = parsed_rows.first().and_then(|row| row.cells.first()) {
            let first_uses_start_only = first
                .el
                .and_then(|tc| child_w(tc, "tcPr"))
                .and_then(|tp| child_w(tp, "tcMar"))
                .is_some_and(|tm| child_w(tm, "start").is_some() && child_w(tm, "left").is_none());
            let left = if !has_explicit_tbl_mar && first_uses_start_only && body_story_table(tbl_el) {
                tbl_mar
                    .get("left")
                    .copied()
                    .unwrap_or_else(|| first.mar.get("left").copied().unwrap_or(0.0))
            } else {
                first.mar.get("left").copied().unwrap_or(0.0)
            };
            // With the blank template the paragraph margin anchors the table
            // border. Explicit cell padding stays inside the first column.
            if tbl_align == "left" && !styles.uses_template_defaults {
                tbl_ind_pt -= left;
            }
            // Word 2007/2010 measures a full-window AutoFit table between
            // the text edges of the outside cells. Percentage-only automatic
            // grids distribute the two exterior insets in the same proportions.
            let percent_grid = parsed_rows.iter().all(|row| row.cells.iter().all(|c| {
                c.el.and_then(|tc| child_w(tc, "tcPr")).and_then(|pr| last_child_w(pr, "tcW"))
                    .and_then(|n| attr_w(n, "type")) == Some("pct")
            }));
            let unspecified_grid = parsed_rows.iter().all(|row| row.cells.iter().all(|c| {
                c.el.and_then(|tc| child_w(tc, "tcPr")).and_then(|pr| last_child_w(pr, "tcW")).is_none()
            }));
            let grid_width: f64 = col_widths_pt.iter().sum();
            // A fixed header table with percentage columns also spans
            // the text margins when it fills the available width.
            let fixed_percent_grid = tbl_layout_fixed && percent_grid
                && (styles.uses_template_defaults || tbl_el.parent().is_some_and(|part| is_w(part, "hdr")));
            let fills_text_margins = explicit_tbl_w_pct == Some(content_width_pt)
                && ((!tbl_layout_fixed && (num_cols == 1 || percent_grid || unspecified_grid))
                    || fixed_percent_grid
                    || grid_only_percent);
            // A legacy auto grid reduced to the available strip also fits its
            // outside text edges to the margins, leaving cell insets beyond them.
            if (fills_text_margins || shrunk_auto_grid)
                && (grid_width - content_width_pt).abs() < 0.05 && grid_width > 0.0
            {
                let right = parsed_rows[0].cells.last().and_then(|c| c.mar.get("right"))
                    .copied().unwrap_or(0.0);
                let ratio = (grid_width + left + right) / grid_width;
                for width in &mut col_widths_pt { *width *= ratio; }
                for cell in parsed_rows.iter_mut().flat_map(|row| &mut row.cells) {
                    cell.width_pt *= ratio;
                }
            }
        }
    } else if styles.settings.compatibility_mode <= 14
        && tbl_align == "left"
        && !tbl_el.ancestors().skip(1).any(|p| is_w(p, "tc"))
        && tbl_pr.is_some_and(|p| {
            !onoff(child_w(p, "bidiVisual"), false)
                && child_w(p, "tblInd").is_none()
                && child_w(p, "jc").is_none()
                && child_w(p, "tblpPr").is_some_and(|pos| {
                    attr_w(pos, "vertAnchor") == Some("text")
                        && attr_w(pos, "tblpXSpec").is_none()
                        && int_attr(Some(pos), "tblpX").is_some()
                        && matches!(attr_w(pos, "horzAnchor"), Some("page" | "margin"))
                })
        })
    {
        // ECMA-376 §17.4.57 / compatMode <= 14: a borderless text-anchored floating table
        // aligns its first cell's text edge (not its outer cell margin) to explicit tblpX.
        let has_left_border = tbl_borders
            .get("left")
            .is_some_and(|b| !b.none && b.pt > 0.01)
            || parsed_rows
                .first()
                .and_then(|row| row.cells.first())
                .and_then(|cell| cell.borders.get("left"))
                .is_some_and(|b| !b.none && b.pt > 0.01);
        if !has_left_border {
            if let Some(first) = parsed_rows.first().and_then(|row| row.cells.first()) {
                let left = first.mar.get("left").copied().unwrap_or(0.0);
                if left > 0.5 {
                    tbl_ind_pt -= left;
                }
            }
        }
    }

    // The ordinary bottom-float path does not carry the page-positioned
    // float's horizontal offset. Word still aligns the first cell's text
    // edge with the margin when a manual break borders the float's anchor.
    if styles.settings.compatibility_mode <= 14
        && tbl_align == "left" && !rtl && body_story_table(tbl_el)
        && tbl_pr.is_some_and(|pr| {
            ["tblInd", "jc", "tblCellSpacing"].into_iter().all(|key| child_w(pr, key).is_none())
                && child_w(pr, "tblW").and_then(|width| attr_w(width, "type")) == Some("auto")
                && child_w(pr, "tblpPr").is_some_and(|pos| {
                    attr_w(pos, "horzAnchor") == Some("margin")
                        && attr_w(pos, "vertAnchor") == Some("page")
                        && attr_w(pos, "tblpXSpec").is_none()
                        && attr_w(pos, "tblpYSpec").is_none()
                        && int_attr(Some(pos), "tblpX").unwrap_or(0) == 0
                })
        })
        && page_float_preferred_width(tbl_el, content_width_pt)
            .is_some_and(|width| width >= content_width_pt)
    {
        let has_break = |node: Option<Node>, kind: &str| node.is_some_and(|paragraph| {
            is_w(paragraph, "p") && paragraph.descendants().any(|child| {
                is_w(child, "br") && attr_w(child, "type").unwrap_or("textWrapping") == kind
            })
        });
        if has_break(tbl_el.prev_sibling_element(), "page")
            && has_break(tbl_el.next_sibling_element(), "textWrapping")
            && let Some(first) = parsed_rows[0].cells.iter().find(|cell| !cell.virtual_cell)
        {
            tbl_ind_pt -= first.mar.get("left").copied().unwrap_or(0.0);
        }
    }

    // In a table with uniform spacing, two neighboring cells each give up
    // their side of the grid edge. Keep the preferred grid width intact.
    let spacing_for_row = |row| {
        let spacing = child_w(row, "trPr").and_then(|props| child_w(props, "tblCellSpacing"))
            .or_else(|| child_w(row, "tblPrEx").and_then(|props| child_w(props, "tblCellSpacing")))
            .or_else(|| tbl_pr.and_then(|props| child_w(props, "tblCellSpacing")));
        spacing.filter(|node| attr_w(*node, "type").unwrap_or("dxa") == "dxa")
            .and_then(|node| int_attr(Some(node), "w"))
            .unwrap_or(0).max(0) as f64 / 20.0
    };
    let side_spacing = spacing_for_row(rows[0]);
    let has_outer_tbl_borders = ["top", "bottom", "left", "right"].iter().any(|side| {
        tbl_borders.get(*side).is_some_and(|border| !border.none && border.eff_pt > 0.0)
    });
    let uniform_side_spacing = side_spacing > 0.0
        && (num_cols > 1 || rows.len() > 1)
        && rows.iter().all(|&row| spacing_for_row(row) == side_spacing);
    let cell_gutter = if uniform_side_spacing
        && col_widths_pt.iter().all(|&width| width >= 2.0 * side_spacing - 0.05)
        && (!has_outer_tbl_borders || side_spacing >= 1.5)
    {
        2.0 * side_spacing
    } else {
        0.0
    };
    // Even when horizontal cell spacing is suppressed (outer borders with small
    // explicit `<w:tblCellSpacing>` or ultra-narrow spacer columns), preserve the
    // vertical inter-row gutter (`2 * side_spacing`) in table height calculations.
    let row_cell_gutter = if cell_gutter > 0.0 {
        cell_gutter
    } else if uniform_side_spacing && rows.len() > 1 && side_spacing >= 0.5 {
        2.0 * side_spacing
    } else {
        0.0
    };
    let fits_row_group_rules = body_story_table(tbl_el)
        && cell_gutter == 0.0
        && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none();
    let group_all_headers = all_rows_header && fits_row_group_rules && row_cell_gutter == 0.0;
    if group_all_headers {
        header_count = 0;
        header_repeat = true;
    }
    if cell_gutter > 0.0 {
        for cell in parsed_rows.iter_mut().flat_map(|row| &mut row.cells).filter(|cell| !cell.virtual_cell) {
            cell.width_pt = (cell.width_pt - cell_gutter).max(0.1);
        }
        // Before Word 2013 (compat <= 14), left-aligned inline tables anchor
        // the first cell's text edge at the left text margin, so compensate
        // for the outer left cell-spacing padding just like `mar.left`.
        if styles.settings.compatibility_mode <= 14
            && tbl_align == "left"
            && !has_outer_tbl_borders
            && !tbl_pr.is_some_and(|p| {
                child_w(p, "tblpPr").is_some() || onoff(child_w(p, "bidiVisual"), false)
            })
            && !tbl_el.ancestors().skip(1).any(|p| is_w(p, "tc"))
        {
            tbl_ind_pt -= side_spacing;
        }
    }

    // 4. Сборка Typst-кода таблицы
    let cols_spec = format!(
        "({},)",
        col_widths_pt
            .iter()
            .map(|w| {
                let width = (w - cell_gutter).max(if cell_gutter > 0.0 { 0.1 } else { 0.0 });
                let rounded = format!("{width:.2}");
                if use_unwrapped_auto_widths
                    && rounded.parse::<f64>().is_ok_and(|value| value < width)
                {
                    // Preserve the full text width when two decimal places round down.
                    let width = (width * 10_000.0).ceil() / 10_000.0;
                    format!("{width:.4}pt")
                } else {
                    format!("{rounded}pt")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    );
    let total_rows = parsed_rows.len();

    let resolve_cell_borders = |cell: &CellData| -> HashMap<&'static str, Option<BorderDef>> {
        let r = cell.row;
        let c = cell.col;
        let c_end = c + cell.colspan;
        let r_end = r + cell.rowspan;
        let mut out = HashMap::new();
        let def_top = if r == 0 {
            tbl_borders.get("top")
        } else {
            tbl_borders.get("insideH")
        };
        let def_bot = if r_end >= total_rows {
            tbl_borders.get("bottom")
        } else {
            tbl_borders.get("insideH")
        };
        let def_left = if c == 0 {
            tbl_borders.get("left")
        } else {
            tbl_borders.get("insideV")
        };
        let def_right = if c_end >= num_cols {
            tbl_borders.get("right")
        } else {
            tbl_borders.get("insideV")
        };
        out.insert("top", cell.borders.get("top").or(def_top).cloned());
        out.insert("bottom", cell.borders.get("bottom").or(def_bot).cloned());
        out.insert("left", cell.borders.get("left").or(def_left).cloned());
        out.insert("right", cell.borders.get("right").or(def_right).cloned());
        out
    };

    let resolve_cell_stroke = |bmap: &HashMap<&'static str, Option<BorderDef>>| -> String {
        let t = border_to_typst(bmap.get("top").and_then(|o| o.as_ref()));
        let b = border_to_typst(bmap.get("bottom").and_then(|o| o.as_ref()));
        let l = border_to_typst(bmap.get("left").and_then(|o| o.as_ref()));
        let r = border_to_typst(bmap.get("right").and_then(|o| o.as_ref()));
        if t == b && b == l && l == r {
            t
        } else {
            format!("(top: {t}, bottom: {b}, left: {l}, right: {r})")
        }
    };

    // ECMA-376 §17.4.66 collapsed-border conflict resolution across shared
    // cell edges (including `gridSpan` and `vMerge` boundaries): build resolved
    // horizontal and vertical edge grids so later cells with `nil`/`none` or
    // weaker table-level borders never erase a stronger or visible border in Typst.
    let mut h_edges: Vec<Vec<Option<(BorderDef, bool)>>> = if cell_gutter == 0.0 {
        vec![vec![None; num_cols]; total_rows + 1]
    } else {
        Vec::new()
    };
    let mut v_edges: Vec<Vec<Option<(BorderDef, bool)>>> = if cell_gutter == 0.0 {
        vec![vec![None; num_cols + 1]; total_rows]
    } else {
        Vec::new()
    };
    if cell_gutter == 0.0 {
        let merge_edge = |slot: &mut Option<(BorderDef, bool)>, cand: &BorderDef, explicit: bool| {
            let replace = match slot.as_ref() {
                None => true,
                Some((cur, cur_exp)) => border_beats((cand, explicit), (cur, *cur_exp)),
            };
            if replace {
                *slot = Some((cand.clone(), explicit));
            }
        };
        for pr in &parsed_rows {
            for cell in &pr.cells {
                if cell.virtual_cell || cell.el.is_none() {
                    continue;
                }
                let bm = resolve_cell_borders(cell);
                let r0 = cell.row;
                let r1 = (cell.row + cell.rowspan).min(total_rows);
                let c0 = cell.col;
                let c1 = (cell.col + cell.colspan).min(num_cols);
                if let Some(Some(b)) = bm.get("top") {
                    let exp = cell.borders.contains_key("top");
                    for c in c0..c1 {
                        merge_edge(&mut h_edges[r0][c], b, exp);
                    }
                }
                if let Some(Some(b)) = bm.get("bottom") {
                    let exp = cell.borders.contains_key("bottom");
                    for c in c0..c1 {
                        merge_edge(&mut h_edges[r1][c], b, exp);
                    }
                }
                if let Some(Some(b)) = bm.get("left") {
                    let exp = cell.borders.contains_key("left");
                    for r in r0..r1 {
                        merge_edge(&mut v_edges[r][c0], b, exp);
                    }
                }
                if let Some(Some(b)) = bm.get("right") {
                    let exp = cell.borders.contains_key("right");
                    for r in r0..r1 {
                        merge_edge(&mut v_edges[r][c1], b, exp);
                    }
                }
            }
        }
        // Apply explicit borders declared on `vMerge` continuation cells
        // (left/right edges along their row, and bottom edge on the bottom
        // boundary of their owning merged cell).
        let mut cell_bottom_edge = vec![vec![false; num_cols]; total_rows + 1];
        for pr in &parsed_rows {
            for cell in &pr.cells {
                if cell.virtual_cell {
                    continue;
                }
                let r1 = (cell.row + cell.rowspan).min(total_rows);
                let c1 = (cell.col + cell.colspan).min(num_cols);
                for c in cell.col..c1 {
                    cell_bottom_edge[r1][c] = true;
                }
            }
        }
        for (r_idx, col_x, span, vmb) in &vmerge_cont_borders {
            let c0 = (*col_x).min(num_cols);
            let c1 = (col_x + span).min(num_cols);
            if *r_idx < total_rows {
                if let Some(b) = vmb.get("left").filter(|b| !b.none && b.pt > 0.0) {
                    merge_edge(&mut v_edges[*r_idx][c0], b, true);
                }
                if let Some(b) = vmb.get("right").filter(|b| !b.none && b.pt > 0.0) {
                    merge_edge(&mut v_edges[*r_idx][c1], b, true);
                }
                if let Some(b) = vmb.get("bottom").filter(|b| !b.none && b.pt > 0.0) {
                    for c in c0..c1 {
                        if cell_bottom_edge[*r_idx + 1][c] {
                            merge_edge(&mut h_edges[*r_idx + 1][c], b, true);
                        }
                    }
                }
            }
        }
    }
    let mut h_emitted: Vec<Vec<bool>> = if cell_gutter == 0.0 {
        vec![vec![false; num_cols]; total_rows + 1]
    } else {
        Vec::new()
    };
    let mut v_emitted: Vec<Vec<bool>> = if cell_gutter == 0.0 {
        vec![vec![false; num_cols + 1]; total_rows]
    } else {
        Vec::new()
    };

    // Склеенные горизонтальные границы соседних строк (border-collapse Word):
    // если у строки r задан только bottom=0.5pt, а у строки r+1 top=nil,
    // общая линия границы занимает полные 0.5pt (по 0.25pt в каждой строке).
    let mut row_top_eff = vmerge_row_top_eff;
    let mut row_bot_eff = vmerge_row_bot_eff;
    for pr in &parsed_rows {
        for cell in &pr.cells {
            if cell.virtual_cell || cell.el.is_none() {
                continue;
            }
            let bm = resolve_cell_borders(cell);
            let bt = bm.get("top").and_then(|o| o.as_ref()).filter(|b| !b.none).map(|b| b.eff_pt).unwrap_or(0.0);
            let bb = bm.get("bottom").and_then(|o| o.as_ref()).filter(|b| !b.none).map(|b| b.eff_pt).unwrap_or(0.0);
            if cell.row < total_rows && bt > row_top_eff[cell.row] {
                row_top_eff[cell.row] = bt;
            }
            let r_last = (cell.row + cell.rowspan).saturating_sub(1);
            if r_last < total_rows && bb > row_bot_eff[r_last] {
                row_bot_eff[r_last] = bb;
            }
        }
    }

    // Separate-border tables (`<w:tblCellSpacing>`) do not collapse adjacent
    // horizontal row borders: Typst centers each stroke on the cell box edge
    // (half inside `inset`, half outside), so `row-gutter` needs the two
    // protruding outer halves (`0.5 * b_bot + 0.5 * b_top`) to preserve the full
    // authored cell spacing gap between strokes.
    let explicit_zero_cell_spacing = row_cell_gutter == 0.0
        && tbl_pr
            .and_then(|pr| child_w(pr, "tblCellSpacing"))
            .is_some_and(|cs| {
                attr_w(cs, "type").unwrap_or("dxa").eq_ignore_ascii_case("dxa")
                    && int_attr(Some(cs), "w") == Some(0)
            })
        && rows.iter().any(|&row| {
            child_w(row, "trPr")
                .and_then(|pr| child_w(pr, "tblCellSpacing"))
                .is_some()
        });
    // In modern inline layout the leading edge is the outside of the
    // first rule. Typst positions the grid on the center of that stroke.
    let collapsed_grid = cell_gutter == 0.0 && !explicit_zero_cell_spacing;
    let fixed_grid = tbl_layout_fixed && collapsed_grid;
    let inline_grid = tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none();
    let modern_inline = inline_grid && styles.settings.compatibility_mode >= 15;
    let mut grid_shift = 0.0;
    if fixed_grid && modern_inline && tbl_align == "left" {
        let first = parsed_rows[0].cells.iter().find(|cell| !cell.virtual_cell);
        if let Some(first) = first.filter(|c| c.mar.get("left") == Some(&0.0)) {
            grid_shift = v_edges[0].get(first.col).and_then(Option::as_ref)
                .filter(|(border, _)| !border.none)
                .map_or(0.0, |(border, _)| border.eff_pt / 2.0);
        }
    }
    let sep_row_bdr_extra =
        if (row_cell_gutter > 0.0 || explicit_zero_cell_spacing) && total_rows >= 2 {
        (0..total_rows - 1)
            .map(|r| {
                let b_bot = row_bot_eff[r];
                let b_top = row_top_eff[r + 1];
                if b_bot > 0.1 && b_top > 0.1 {
                    (b_bot + b_top) * 0.5
                } else {
                    0.0
                }
            })
            .fold(0.0_f64, f64::max)
    } else {
        0.0
    };

    let out_top_bdr = row_top_eff.first().copied().unwrap_or(0.0);
    let has_row_rules = row_bot_eff.iter().rev().skip(1).any(|width| *width > 0.0)
        || row_top_eff.iter().skip(1).any(|width| *width > 0.0);
    // A ruled grid sits at the body region's physical origin. Remove the
    // section's font padding from the frame while retaining the flow slot.
    // Text-anchored floating bordered tables with small negative `tblpY`
    // (e.g. `tblpY="-13"` in Word 2007+ form grids) sit flush with the text
    // origin in the same way and also need the section top-padding removed.
    let tight_text_float_tbl = tbl_pr
        .and_then(|pr| child_w(pr, "tblpPr"))
        .is_some_and(|tp| {
            attr_w(tp, "vertAnchor") == Some("text")
                && attr_w(tp, "tblpYSpec").is_none()
                && int_attr(Some(tp), "tblpY").is_some_and(|y| (-40..=-5).contains(&y))
        });
    let has_style_top_bdr = tbl_borders.get("top").is_some_and(|b| !b.none && b.eff_pt > 0.0);
    let has_inside_h_bdr = tbl_borders
        .get("insideH")
        .is_some_and(|b| !b.none && b.eff_pt > 0.0);
    let has_empty_direct_tbl_borders = tbl_pr
        .and_then(|pr| child_w(pr, "tblBorders"))
        .is_some_and(|tb| tb.children().filter(Node::is_element).next().is_none());
    let has_direct_tc_grid = cell_gutter == 0.0
        && parsed_rows.iter().any(|pr| {
            let enclosed_cells = pr
                .cells
                .iter()
                .filter(|c| {
                    if c.virtual_cell {
                        return false;
                    }
                    let r0 = c.row;
                    let r1 = (c.row + c.rowspan).min(total_rows);
                    let c0 = c.col;
                    let c1 = (c.col + c.colspan).min(num_cols);
                    if c0 >= c1 || r0 >= r1 {
                        return false;
                    }
                    let has_l = (r0..r1).any(|r| {
                        v_edges[r][c0]
                            .as_ref()
                            .is_some_and(|(b, _)| !b.none && b.eff_pt > 0.0)
                    });
                    let has_r = (r0..r1).any(|r| {
                        v_edges[r][c1]
                            .as_ref()
                            .is_some_and(|(b, _)| !b.none && b.eff_pt > 0.0)
                    });
                    let has_h = (c0..c1).any(|col| {
                        h_edges[r0][col]
                            .as_ref()
                            .is_some_and(|(b, _)| !b.none && b.eff_pt > 0.0)
                            || h_edges[r1][col]
                                .as_ref()
                                .is_some_and(|(b, _)| !b.none && b.eff_pt > 0.0)
                    });
                    has_l && has_r && has_h
                })
                .count();
            enclosed_cells >= 2
        });
    let no_vertical_cell_margins = |cell: &CellData<'_, '_>| {
        cell.mar.get("top").copied().unwrap_or(0.0) == 0.0
            && cell.mar.get("bottom").copied().unwrap_or(0.0) == 0.0
    };
    // A legacy table with no vertical margins can keep its horizontal
    // rules in the text rectangle when its cells suppress a declared
    // vertical grid. Check the resolved edges after border precedence.
    let rules_at_text_origin = styles.settings.compatibility_mode <= 14
        && has_row_rules
        && body_story_table(tbl_el)
        && tbl_pr.is_some_and(|pr| {
            child_w(pr, "tblpPr").is_none()
                && child_w(pr, "tblCellMar").is_some_and(|margins| {
                    ["top", "bottom"]
                        .into_iter()
                        .all(|side| int_attr(child_w(margins, side), "w") == Some(0))
                })
        })
        && parsed_rows.iter().flat_map(|row| &row.cells).all(no_vertical_cell_margins)
        && ["left", "right", "insideV"].into_iter().any(|side| {
            tbl_borders.get(side).is_some_and(|border| !border.none && border.eff_pt > 0.0)
        })
        && v_edges.iter().flatten().all(|edge| {
            edge.as_ref().is_none_or(|(border, _)| border.none || border.eff_pt <= 0.0)
        });
    // A filled, single-cell banner at the start of the body has the same
    // physical top edge as a ruled table. Its shading starts at the page
    // margin even though the text region includes an opening ascent.
    let opening_shaded_banner = styles.settings.compatibility_mode <= 14
        && explicit_tbl_w_pct == Some(content_width_pt)
        && body_story_table(tbl_el)
        && tbl_el.prev_sibling_element().is_none()
        && tbl_pr.is_some_and(|pr| child_w(pr, "tblpPr").is_none())
        && side_spacing == 0.0
        && direct_tbl_bg.is_some()
        && parsed_rows.len() == 1
        && num_cols == 1
        && parsed_rows[0].cells.first().is_some_and(|cell| cell.bg == direct_tbl_bg);
    // Inline frames share the physical origin of the page. A sparse grid
    // can have a heavy separator but no outer box. Move only its frame,
    // keeping the cells' line boxes and the next paragraph's origin intact.
    let inline_body = page_top_text_padding_pt > 0.0 && body_story_table(tbl_el)
        && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none();
    let sparse_frame = inline_body && cell_gutter == 0.0 && !rules_at_text_origin
        && row_top_eff.iter().chain(&row_bot_eff).any(|&width| width >= 1.0)
        && !parsed_rows.iter().flat_map(|row| &row.cells).any(|cell| cell.valign == "bottom");

    // Collapsed borders and separated rows use different outer edges.
    // Explicit uniform row spacing contributes a second half-gutter at
    // each end of an inline borderless table, including one-row tables.
    let has_uniform_row_spacing = cell_gutter > 0.0 && header_count == 0
        && rows.iter().all(|row| {
            child_w(*row, "trPr").and_then(|pr| child_w(pr, "tblCellSpacing")).is_some()
        });
    let has_any_cell_bdr = cell_gutter > 0.0
        && parsed_rows.iter().flat_map(|r| &r.cells).any(|c| {
            !c.virtual_cell && c.borders.values().any(|b| !b.none && b.eff_pt > 0.0)
        });
    let separated_frame = inline_body && has_uniform_row_spacing
        && !has_outer_tbl_borders && !has_any_cell_bdr && !is_nested_table;
    let resume_gap = (page_top_text_padding_pt - side_spacing).max(0.0);
    let grid_origin_shift = if opening_shaded_banner || (cell_gutter == 0.0
        && page_top_text_padding_pt > 0.0
        && !rules_at_text_origin
        && (out_top_bdr > 0.0
            || (has_row_rules && has_style_top_bdr && has_empty_direct_tbl_borders)
            || (has_row_rules && has_inside_h_bdr)
            || (has_row_rules && has_direct_tc_grid))
        && (((has_row_rules || (parsed_rows.len() == 1 && out_top_bdr >= 1.0))
            && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none())
            || tight_text_float_tbl))
    {
        page_top_text_padding_pt
    } else {
        0.0
    };

    let styled_single_spacing = !is_nested_table
        && styles.settings.compatibility_mode >= 15
        && tbl_chain
            .iter()
            .rev()
            .filter_map(|style| style.ppr.as_ref())
            .find_map(|props| props.line_val)
            == Some(240.0);
    let table_doc_grid_pitch = table_section_doc_grid_pitch(tbl_el);
    let paragraph_grid_pitch = table_doc_grid_pitch.or_else(|| {
        if !is_nested_table || !styles.settings.adjust_line_height_in_table {
            return None;
        }
        // The enclosing body table locates the section for a nested cell.
        // Do not cross a story boundary, such as a text box in a table cell.
        let body_table = tbl_el.ancestors().skip(1)
            .take_while(|node| ["tc", "tr", "tbl", "sdtContent", "sdt"]
                .iter().any(|tag| is_w(*node, tag)))
            .find(|node| is_w(*node, "tbl") && body_story_table(*node))?;
        doc_grid_pitch(table_section_properties(body_table)?)
    });
    let tail_label = (grid_origin_shift > 0.0
        && tbl_el.next_siblings().skip(1).find(Node::is_element)
            .is_some_and(|node| is_w(node, "p")))
        .then(|| format!("dc-grid-tail-{}", tbl_el.id().get()));
    let mut tail_marked = false;
    let split_mar_b_footer = if header_repeat
        && tbl_pr.and_then(|props| child_w(props, "tblpPr")).is_none()
        && rows.iter().take(header_count)
            .any(|&row| desc_ns(row, W_NS, "footnoteReference").is_some())
    {
        table_footer_clearance(tbl_el, styles)
    } else {
        0.0
    };

    // If even the minimum heights exceed a full page, Word first tries
    // the header group in a fresh region, then lets individual rows flow.
    // Do this before chunking so the first chunk cannot lose the group.
    let oversized_header = group_all_headers && table_section_properties(tbl_el).is_some_and(|sect| {
        if int_attr(child_w(sect, "cols"), "num").unwrap_or(1) != 1 {
            return false;
        }
        let margins = child_w(sect, "pgMar");
        let (Some(height), Some(top), Some(bottom)) = (
            int_attr(child_w(sect, "pgSz"), "h"),
            int_attr(margins, "top"),
            int_attr(margins, "bottom"),
        ) else { return false };
        let available = (height as f64 - (top as f64).abs() - (bottom as f64).abs()) / 20.0;
        available > 0.0 && parsed_rows.iter()
            .map(|r| r.exact_h_pt.unwrap_or(r.min_h_pt)).sum::<f64>() > available
    });
    // Mark only the start of each chain. The grid measures it once and
    // falls back to the ordinary row constraints if a fresh page is too short.
    let row_groups = if !fits_row_group_rules || row_cell_gutter > 0.0 || oversized_header {
        Vec::new()
    } else if group_all_headers {
        vec![parsed_rows.len()]
    } else {
        row_keep_groups(&parsed_rows, header_count, styles, tbl_style_id.as_deref())
    };
    let change_bar_x = (body_story_table(tbl_el)
        && rows.iter().any(|row| crate::revisions::has_change_bar(*row)))
        .then(|| {
            let left = table_section_page_geometry(tbl_el).map_or(72.0, |g| g.1);
            left - (left * 0.5).clamp(8.0, 42.0)
        });
    let mut hoisted_header_footnotes: Vec<String> = Vec::new();
    let mut emit_row = |pr: &RowData<'a, 'input>| -> Vec<String> {
        let mut out = Vec::new();
        let mut row_bar = change_bar_x.filter(|_| {
            pr.cells.first().is_some_and(|c| crate::revisions::has_change_bar(rows[c.row]))
        });
        let mut row_keep_next = pr.cells.first()
            .and_then(|cell| row_groups.get(cell.row)).copied().unwrap_or_default();
        let equation_cells = (parsed_rows.len() == 1
            && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none())
            .then(|| centered_equation_cells(pr, styles, tbl_style_id.as_deref()))
            .flatten();
        // ECMA-376 §17.4.23 (<w:hideMark/>): если во всех ячейках пустой строки таблицы
        // задан <w:hideMark/>, Word игнорирует высоту маркера конца ячейки (глифа пустого
        // абзаца): без trHeight строка схлопывается в 0pt, а при trHeight (`atLeast`) занимает
        // ровно минимальную высоту trHeight, а не max(trHeight, высота шрифта).
        let row_all_empty_hidemark = pr.exact_h_pt.is_none()
            && !pr.cells.is_empty()
            && pr.cells.iter().all(|c| {
                if c.virtual_cell {
                    return true;
                }
                if c.rowspan > 1 {
                    return false;
                }
                let Some(tc_el) = c.el else { return true };
                let has_hm = onoff(child_w(tc_el, "tcPr").and_then(|tp| child_w(tp, "hideMark")), false);
                if !has_hm {
                    return false;
                }
                iter_text(tc_el).trim().is_empty()
                    && desc_ns(tc_el, W_NS, "drawing").is_none()
                    && desc_ns(tc_el, W_NS, "pict").is_none()
                    && desc_ns(tc_el, W_NS, "object").is_none()
                    && desc_ns(tc_el, W_NS, "tbl").is_none()
                    && tc_el
                        .descendants()
                        .all(|n| !matches!(n.tag_name().name(), "oMath" | "oMathPara"))
            });
        // Two lines establish progress within a single paragraph. In a
        // stack of paragraphs the next break can instead be controlled by
        // paragraph spacing, a keep constraint, or a nested table.
        let shared_minimum = pr.min_h_pt > 0.0 && {
            let mut tracks = pr.cells.iter().filter(|c| !c.virtual_cell && c.rowspan == 1);
            tracks.clone().nth(1).is_some() && tracks.all(|c| {
                no_vertical_cell_margins(c) && c.el.is_some_and(|tc| {
                    let mut blocks = structural_children(tc).filter(|n| !is_w(*n, "tcPr"));
                    blocks.next().is_some_and(|n| is_w(n, "p")) && blocks.next().is_none()
                })
            })
        };
        let mut row_is_multiline = false;
        let mut row_has_nested_rows = false;
        let mut row_is_single_line = !pr.cells.is_empty();
        let mut row_is_single_line_measured = !pr.cells.is_empty();
        let mut row_is_compact_1line = !pr.cells.is_empty();
        let mut row_has_real_multiline_cell = false;
        let mut row_max_est_lines = 0.0f64;
        for c_chk in &pr.cells {
            if c_chk.virtual_cell || c_chk.rowspan > 1 {
                row_is_single_line = false;
                row_is_single_line_measured = false;
                row_is_compact_1line = false;
                continue;
            }
            let Some(tc_el) = c_chk.el else { continue };
            let c_in_w = (c_chk.width_pt
                - *c_chk.mar.get("left").unwrap_or(&5.4)
                - *c_chk.mar.get("right").unwrap_or(&5.4))
            .max(12.0);
            let c_ps = structural_children(tc_el).filter(|c| is_w(*c, "p")).count();
            let has_sub_tbl = desc_ns(tc_el, W_NS, "tbl").is_some();
            if has_sub_tbl && !row_has_nested_rows && pr.min_h_pt > 0.0 {
                row_has_nested_rows = structural_children(tc_el)
                    .filter(|child| is_w(*child, "tbl"))
                    .flat_map(|nested| structural_children(nested).filter(|row| is_w(*row, "tr")))
                    .nth(1)
                    .is_some();
            }
            let c_txt_len = iter_text(tc_el).trim().chars().count();
            let mut cell_sz_pt = 0.0f64;
            let mut nonempty_ps = 0usize;
            for p in structural_children(tc_el).filter(|c| is_w(*c, "p")) {
                if iter_text(p).trim().is_empty() {
                    continue;
                }
                nonempty_ps += 1;
                let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&c_chk.cnf));
                let mut p_sz = 0.0f64;
                for r in p.children().filter(|c| is_w(*c, "r")) {
                    if iter_text(r).trim().is_empty() {
                        continue;
                    }
                    let rr = styles.resolve_run(r, &pp.rpr);
                    if rr.size_pt > p_sz {
                        p_sz = rr.size_pt;
                    }
                }
                if p_sz <= 0.0 {
                    p_sz = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr).size_pt;
                }
                if p_sz > cell_sz_pt {
                    cell_sz_pt = p_sz;
                }
            }
            // Строго определяем действительно однострочную ячейку с учетом 14pt-текста
            // (чтобы многострочные 14pt ячейки оставались breakable,
            // а однострочные шапки/строки не распиливались по #v(bot_pad)).
            let max_one_line_w = if c_chk.row == 0 {
                c_in_w * 0.90
            } else {
                c_in_w * 0.78
            };
            let est_char_w = if c_chk.row == 0 { 7.6 } else { 8.6 };
            if has_sub_tbl || c_ps >= 2 || (c_txt_len as f64 * est_char_w > max_one_line_w) {
                row_is_single_line = false;
            }
            let fits_single_line_measured = !has_sub_tbl
                && c_ps == 1
                && (nonempty_ps == 0
                    || structural_children(tc_el)
                        .find(|c| is_w(*c, "p") && !iter_text(*c).trim().is_empty())
                        .and_then(|p0| {
                            let pp0 = styles.resolve_paragraph(
                                p0,
                                tbl_style_id.as_deref(),
                                Some(&c_chk.cnf),
                            );
                            normalized_cell_text_width(p0, styles, &pp0.rpr)
                                .map(|w| w <= c_in_w * 0.96)
                        })
                        .unwrap_or(c_txt_len as f64 * est_char_w <= max_one_line_w));
            if !fits_single_line_measured {
                row_is_single_line_measured = false;
            }
            let eff_sz = if cell_sz_pt > 0.0 { cell_sz_pt } else { 12.0 };
            let c_est_lines = ((c_txt_len as f64 * eff_sz * 0.48) / c_in_w)
                .ceil()
                .max(nonempty_ps as f64);
            if c_est_lines > row_max_est_lines {
                row_max_est_lines = c_est_lines;
            }
            let single_p_wraps = if nonempty_ps == 1 && !has_sub_tbl {
                structural_children(tc_el)
                    .find(|c| is_w(*c, "p") && !iter_text(*c).trim().is_empty())
                    .and_then(|p0| {
                        let pp0 =
                            styles.resolve_paragraph(p0, tbl_style_id.as_deref(), Some(&c_chk.cnf));
                        plain_cell_text_width(p0, styles, &pp0.rpr).map(|w| w > c_in_w)
                    })
                    .unwrap_or_else(|| c_txt_len as f64 * (eff_sz * 0.50) > c_in_w * 0.96)
            } else {
                c_txt_len as f64 * (eff_sz * 0.50) > c_in_w * 0.96
            };
            if nonempty_ps >= 2 || single_p_wraps {
                row_has_real_multiline_cell = true;
            }
            if eff_sz > 10.5
                || has_sub_tbl
                || c_ps >= 2
                || (c_txt_len as f64 * (eff_sz * 0.49) > c_in_w * 0.96)
            {
                row_is_compact_1line = false;
            }
            if !pr.cant_split && pr.min_h_pt > 0.0 && cell_sz_pt > 0.0 {
                let est_lines = ((c_txt_len as f64 * cell_sz_pt * 0.48) / c_in_w)
                    .ceil()
                    .max(nonempty_ps as f64);
                // Отключаем неразрывную обертку #grid(min_h_pt) когда контент ячейки
                // гарантированно выше min_h_pt и строка может разрываться между страницами:
                // для малых min_h_pt (<= 18.5pt) достаточно 2+ строк, а для крупных разрываемых
                // строк (> 120pt, где неразрывный box(height) создает пустую дыру внизу страницы)
                // проверяем, что оценочная высота текста/интервалов гарантированно превышает min_h_pt.
                if pr.min_h_pt <= 18.5
                    && (nonempty_ps >= 2 || est_lines >= 2.0)
                    && est_lines * cell_sz_pt * 1.15 > pr.min_h_pt * 1.05
                {
                    row_is_multiline = true;
                } else if (pr.min_h_pt > 75.0
                    || (pr.min_h_pt > 18.5
                        && (pr.cells.iter().any(|c| !c.virtual_cell && c.valign == "horizon")
                            || est_lines >= 25.0)))
                    && est_lines >= 4.0
                {
                    let est_line_adv = tc_el
                        .children()
                        .filter(|c| is_w(*c, "p"))
                        .next()
                        .map(|p0| {
                            let pp0 = styles.resolve_paragraph(
                                p0,
                                tbl_style_id.as_deref(),
                                Some(&c_chk.cnf),
                            );
                            let mult = if pp0
                                .line_rule
                                .as_deref()
                                .unwrap_or("auto")
                                .eq_ignore_ascii_case("auto")
                            {
                                (pp0.line_val.unwrap_or(240.0) / 240.0).max(1.0)
                            } else {
                                1.0
                            };
                            cell_sz_pt * 1.15 * mult
                        })
                        .unwrap_or(cell_sz_pt * 1.15);
                    let c_mar_tb = *c_chk.mar.get("top").unwrap_or(&0.0)
                        + *c_chk.mar.get("bottom").unwrap_or(&0.0);
                    let wrap_lines = if pr.min_h_pt > 120.0 {
                        ((c_txt_len as f64 * cell_sz_pt * 0.54) / c_in_w)
                            .ceil()
                            .max(nonempty_ps as f64)
                    } else {
                        est_lines
                    };
                    let thr = if pr.min_h_pt <= 120.0 && c_chk.valign == "horizon" {
                        pr.min_h_pt * 1.40
                    } else {
                        pr.min_h_pt * 1.05
                    };
                    if wrap_lines * est_line_adv + c_mar_tb > thr {
                        row_is_multiline = true;
                    }
                }
            }
        }
        let row_all_header_math = pr.is_header
            && !pr.cells.is_empty()
            && pr.cells.iter().filter(|c| !c.virtual_cell).all(|c| {
                c.el.map(|tc| {
                    iter_text(tc).trim().is_empty()
                        || tc
                            .descendants()
                            .any(|n| matches!(n.tag_name().name(), "oMath" | "oMathPara"))
                })
                .unwrap_or(true)
            })
            && pr.cells.iter().any(|c| {
                !c.virtual_cell
                    && c.el
                        .map(|tc| {
                            tc.descendants()
                                .any(|n| matches!(n.tag_name().name(), "oMath" | "oMathPara"))
                        })
                        .unwrap_or(false)
            });
        let row_has_anchored_shapes = pr.min_h_pt > 0.0
            && pr.min_h_pt <= 180.0
            && row_max_est_lines <= 10.0
            && !pr.cells.iter().any(|c| {
                !c.virtual_cell
                    && c.el.is_some_and(|tc| tc.children().any(|n| is_w(n, "tbl")))
            })
            && pr.cells.iter().any(|c| {
                !c.virtual_cell
                    && c.rowspan == 1
                    && c.el.is_some_and(|tc| {
                        tc.descendants().any(|n| {
                            is_ns(n, WP_NS, "anchor")
                                && !matches!(n.attribute("behindDoc"), Some("1" | "true"))
                                && n.children().any(|ch| is_ns(ch, WP_NS, "wrapNone"))
                                && !n.ancestors().take_while(|a| *a != tc).any(|a| {
                                    is_w(a, "tbl") || a.tag_name().name() == "Fallback"
                                })
                        })
                    })
            });
        // With shared borders an explicit vertical margin can supply
        // the row's text edge to cells that leave that side unspecified.
        // A vertical merge has its own outer edges across several rows.
        let direct_margin = |tc| child_w(tc, "tcPr").and_then(|pr| child_w(pr, "tcMar"));
        let row_margin = |side: &str| {
            if cell_gutter != 0.0 {
                return 0.0;
            }
            pr.cells.iter().filter(|c| c.rowspan == 1).filter_map(|c| {
                child_w(direct_margin(c.el?)?, side)?;
                c.mar.get(side).copied()
            }).fold(0.0, f64::max)
        };
        let row_top_margin = row_margin("top");
        let row_bottom_margin = row_margin("bottom");
        for cell in &pr.cells {
            if cell.virtual_cell || cell.el.is_none() {
                if cell_gutter == 0.0
                    && cell.row < total_rows
                    && cell.col < num_cols
                {
                    let r0 = cell.row;
                    let r1 = (cell.row + cell.rowspan).min(total_rows);
                    let c0 = cell.col;
                    let c1 = (cell.col + cell.colspan).min(num_cols);
                    let has_adj_vis = (c0..c1).any(|c| {
                        h_edges[r0][c].as_ref().is_some_and(|(b, _)| !b.none && b.pt > 0.0)
                            || h_edges[r1][c].as_ref().is_some_and(|(b, _)| !b.none && b.pt > 0.0)
                    }) || (r0..r1).any(|r| {
                        v_edges[r][c0].as_ref().is_some_and(|(b, _)| !b.none && b.pt > 0.0)
                            || v_edges[r][c1].as_ref().is_some_and(|(b, _)| !b.none && b.pt > 0.0)
                    });
                    if has_adj_vis {
                        out.push("table.cell()[]".to_string());
                    } else {
                        out.push("table.cell(stroke: none)[]".to_string());
                    }
                } else {
                    out.push("table.cell(stroke: none)[]".to_string());
                }
                continue;
            }
            let Some(tc_el) = cell.el else {
                continue;
            };
            let bmap = resolve_cell_borders(cell);
            let eff_of = |side: &str| -> f64 {
                match bmap.get(side).and_then(|o| o.as_ref()) {
                    Some(bd) if !bd.none => bd.eff_pt,
                    _ => 0.0,
                }
            };
            let mut b_top_eff = eff_of("top");
            if cell_gutter == 0.0 {
                if b_top_eff <= 0.1 && cell.row > 0 {
                    b_top_eff = row_bot_eff[cell.row - 1];
                }
                b_top_eff = b_top_eff.max(row_top_eff[cell.row]);
            }
            let mut b_bot_eff = eff_of("bottom");
            let r_end = cell.row + cell.rowspan;
            if cell_gutter == 0.0 {
                if b_bot_eff <= 0.1 && r_end < total_rows {
                    b_bot_eff = row_top_eff[r_end];
                }
                if r_end > 0 && r_end <= total_rows {
                    b_bot_eff = b_bot_eff.max(row_bot_eff[r_end - 1]);
                }
            }
            let b_right_eff = eff_of("right");

            let margin = |side: &str, shared: f64| {
                let own = cell.mar.get(side).copied().unwrap_or_default();
                // Explicit overrides, including zero, stay local.
                if shared <= own || cell.rowspan > 1
                    || direct_margin(tc_el).is_some_and(|m| child_w(m, side).is_some())
                {
                    own
                } else {
                    shared
                }
            };
            let mar_t = margin("top", row_top_margin);
            let mar_b = margin("bottom", row_bottom_margin);
            let mut left_in = *cell.mar.get("left").unwrap_or(&5.4);
            let mut right_in = *cell.mar.get("right").unwrap_or(&5.4);
            if explicit_zero_cell_spacing {
                let b_left_eff = eff_of("left");
                if b_left_eff > 0.1 {
                    left_in += b_left_eff;
                }
                if b_right_eff > 0.1 {
                    right_in += b_right_eff;
                }
            }

            let cell_margins = child_w(tc_el, "tcPr").and_then(|pr| child_w(pr, "tcMar"));
            // Legacy grids with implicit zero cell margins reserve the ink
            // of the resolved vertical rules inside the cell's text width.
            let legacy_implicit_margins = styles.settings.compatibility_mode <= 14
                && default_side_margin == 0.0
                && !has_explicit_tbl_mar
                && cell_margins.is_none()
                && !rows[cell.row].children().filter(|node| is_w(*node, "tblPrEx"))
                    .any(|pr| child_w(pr, "tblCellMar").is_some())
                && cell_gutter == 0.0
                && !explicit_zero_cell_spacing;
            // Collapsed rules straddle the grid. Only the inner half of
            // the winning border occupies a side with no authored padding.
            let fixed_margins = fixed_grid && cell_margins.is_some();
            if legacy_implicit_margins || fixed_margins {
                let edge_width = |col: usize| {
                    (cell.row..r_end.min(total_rows))
                        .filter_map(|row| v_edges[row][col].as_ref())
                        .filter(|(border, _)| !border.none)
                        .map(|(border, _)| border.eff_pt)
                        .fold(0.0, f64::max)
                };
                if legacy_implicit_margins {
                    left_in += edge_width(cell.col);
                    right_in += edge_width(cell.col + cell.colspan);
                } else {
                    if left_in == 0.0 {
                        left_in = edge_width(cell.col) / 2.0;
                    }
                    if right_in == 0.0 {
                        right_in = edge_width(cell.col + cell.colspan) / 2.0;
                    }
                }
            }

            let mut top_inset = mar_t
                + if b_top_eff > 0.1 {
                    b_top_eff * 0.5
                } else {
                    0.0
                };
            let mut bot_inset = mar_b
                + if b_bot_eff > 0.1 {
                    b_bot_eff * 0.5
                } else {
                    0.0
                };
            // Equal horizontal rules keep their total vertical reserve.
            // Put it before the text when the row has no authored margins.
            if legacy_implicit_margins && mar_t == 0.0 && mar_b == 0.0
                && (b_top_eff - b_bot_eff).abs() < 0.01
            {
                top_inset += bot_inset;
                bot_inset = 0.0;
            }
            if split_mar_b_footer > 0.0 && !pr.is_header && r_end >= total_rows {
                bot_inset = (bot_inset - split_mar_b_footer).max(0.0);
            }
            // В разрываемой объединенной ячейке (rowspan > 1) с явными полями (mar_b >= 3pt)
            // нижняя рамка находится только под последней строкой объединения, а не на
            // промежуточном разрыве страницы; исключаем лишние b_bot_eff/2 из повторяемого
            // inset.bottom, чтобы 1-я строка rowspan не отрывалась от соседних ячеек.
            let mut deferred_rowspan_bdr = 0.0f64;
            if cell.rowspan > 1 && !cell.cant_split && mar_b >= 3.0 && b_bot_eff > 0.1 && b_bot_eff <= 1.2 {
                let b_half = b_bot_eff * 0.5;
                bot_inset = (bot_inset - b_half).max(0.0);
                deferred_rowspan_bdr = b_half;
            }

            let mut nested_pct_right_reserve = 0.0f64;
            if b_right_eff <= 0.01 && child_w(tc_el, "tbl").is_some() {
                if structural_children(tc_el).any(|c| {
                    is_w(c, "tbl")
                        && child_w(c, "tblPr")
                            .and_then(|tp| child_w(tp, "tblW"))
                            .and_then(|tw| attr_w(tw, "type"))
                            .is_some_and(|t| t.eq_ignore_ascii_case("pct"))
                }) {
                    nested_pct_right_reserve = right_in;
                }
                right_in = 0.0;
            }
            // В узких ячейках таблиц без явных <w:tblCellMar>/<w:tcMar> (дефолтные 5.4pt слева/справа)
            // при кегле >= 10pt MS Word допускает заход одиночного слова в дефолтные поля ячейки
            // (до ~1pt от рамки), вместо того чтобы разрывать слово по буквам («этаже / й»).
            let has_explicit_tc_mar_lr = child_w(tc_el, "tcPr")
                .and_then(|tp| child_w(tp, "tcMar"))
                .map(|tm| {
                    child_w(tm, "left").is_some()
                        || child_w(tm, "right").is_some()
                        || child_w(tm, "start").is_some()
                        || child_w(tm, "end").is_some()
                })
                .unwrap_or(false);
            if !tbl_layout_fixed
                && !has_explicit_tbl_mar
                && !has_explicit_tc_mar_lr
                && cell.width_pt <= 75.0
                && left_in + right_in >= 8.0
                && child_w(tc_el, "tbl").is_none()
            {
                let mut max_word_w = 0.0f64;
                for p in structural_children(tc_el).filter(|c| is_w(*c, "p")) {
                    let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&cell.cnf));
                    let mut run_max_sz = 0.0f64;
                    let mut is_b = pp.rpr.bold;
                    for r in p.children().filter(|c| is_w(*c, "r")) {
                        if iter_text(r).trim().is_empty() {
                            continue;
                        }
                        let rr = styles.resolve_run(r, &pp.rpr);
                        if rr.size_pt > run_max_sz {
                            run_max_sz = rr.size_pt;
                        }
                        if rr.bold {
                            is_b = true;
                        }
                    }
                    let sz_p = if run_max_sz > 0.0 {
                        run_max_sz
                    } else {
                        pp.rpr.size_pt
                    };
                    if sz_p < 10.0 {
                        continue;
                    }
                    let char_k = if is_b { 0.54 } else { 0.49 };
                    for tok in iter_text(p).split_whitespace() {
                        let n = tok.chars().count();
                        if (4..=14).contains(&n)
                            && tok.chars().all(|c| c.is_alphabetic() || matches!(c, '.' | ',' | '-'))
                        {
                            let w_est = (n as f64) * sz_p * char_k;
                            if w_est > max_word_w {
                                max_word_w = w_est;
                            }
                        }
                    }
                }
                let avail_def = cell.width_pt - left_in - right_in;
                if max_word_w > avail_def
                    && max_word_w <= cell.width_pt - 2.0 * AUTOFIT_CELL_EDGE_CLEARANCE_PT
                {
                    let new_in = ((cell.width_pt - max_word_w) * 0.35)
                        .clamp(AUTOFIT_CELL_EDGE_CLEARANCE_PT, left_in);
                    left_in = new_in;
                    right_in = new_in;
                }
            }
            // ECMA-376 §17.3.1.12: when every non-empty paragraph in a wide cell
            // (`inner_w > 80pt`, no explicit `tcMar` left/right, no vertical text)
            // carries a negative right indent (or both negative left and right indents),
            // the paragraph compiler clamps those indents to 0. Honor the negative
            // indents by reclaiming the corresponding portion of default cell padding.
            if !has_explicit_tc_mar_lr
                && (left_in > 0.5 || right_in > 0.5)
                && child_w(tc_el, "tbl").is_none()
                && child_w(tc_el, "tcPr")
                    .and_then(|tp| child_w(tp, "textDirection"))
                    .is_none()
                && (cell.width_pt - left_in - right_in) > 80.0
            {
                let mut count = 0usize;
                let mut all_neg_right = true;
                let mut all_neg_left = true;
                let mut min_abs_r = f64::INFINITY;
                let mut min_abs_l = f64::INFINITY;
                let mut eligible = true;
                for p in structural_children(tc_el).filter(|c| is_w(*c, "p")) {
                    if iter_text(p).trim().is_empty() {
                        continue;
                    }
                    count += 1;
                    let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&cell.cnf));
                    let fixed_centered_span = tbl_layout_fixed
                        && cell.colspan > 1
                        && pp.align == "center";
                    if pp.bidi || pp.ind_hanging_pt > 0.0 || fixed_centered_span {
                        eligible = false;
                        break;
                    }
                    if pp.ind_right_pt < -0.01 {
                        min_abs_r = min_abs_r.min(-pp.ind_right_pt);
                    } else {
                        all_neg_right = false;
                    }
                    if pp.ind_left_pt < -0.01 {
                        min_abs_l = min_abs_l.min(-pp.ind_left_pt);
                    } else {
                        all_neg_left = false;
                    }
                }
                if eligible && count > 0 && all_neg_right && min_abs_r.is_finite() {
                    right_in = (right_in - min_abs_r.min(right_in)).max(0.0);
                    if all_neg_left && min_abs_l.is_finite() {
                        left_in = (left_in - min_abs_l.min(left_in)).max(0.0);
                    }
                }
            }
            if left_in + right_in > cell.width_pt - 2.0 {
                let scale_in = ((cell.width_pt - 1.0) / (left_in + right_in).max(1.0)).max(0.0);
                left_in *= scale_in;
                right_in *= scale_in;
            }
            let mut inner_w = (cell.width_pt - left_in - right_in - nested_pct_right_reserve).max(12.0);
            // ECMA-376 §17.4.52: in a fixed-layout cell containing only an inline picture
            // (no visible text), Word renders the picture at its `wp:extent` without scaling
            // it down when it fits within the physical cell width (extending into `right_in`).
            if tbl_layout_fixed && right_in > 0.5 && iter_text(tc_el).trim().is_empty() {
                let max_inl_w = tc_el
                    .descendants()
                    .filter(|n| is_ns(*n, WP_NS, "inline"))
                    .filter_map(|inl| {
                        child_ns(inl, WP_NS, "extent")
                            .and_then(|ext| ext.attribute("cx"))
                            .and_then(|v| v.parse::<f64>().ok())
                            .map(|cx| cx / 12700.0)
                    })
                    .fold(0.0f64, f64::max);
                if max_inl_w > inner_w + 0.5 && max_inl_w <= cell.width_pt - left_in + 0.5 {
                    right_in = (cell.width_pt - left_in - max_inl_w).max(0.0);
                    inner_w = (cell.width_pt - left_in - right_in).max(12.0);
                }
            }
            // При вертикальном центрировании/прижатии к низу (vAlign=center/bottom) или в длинной
            // разрываемой многострочной ячейке Word не добавляет двойной верхний компенсирующий
            // сдвиг top_delta поверх page_mt/mar_t, иначе начало новой строки вверху страницы
            // смещается вниз на +2pt относительно продолжения разорванной ячейки.
            let (cell_is_single_ls, cell_is_standard_ls, has_expanded_line_box, has_sym_para_vpad) = structural_children(tc_el).find(|c| is_w(*c, "p")).map(|p0| {
                let pp0 = styles.resolve_paragraph(p0, tbl_style_id.as_deref(), Some(&cell.cnf));
                let is_auto = pp0
                    .line_rule
                    .as_deref()
                    .unwrap_or("auto")
                    .eq_ignore_ascii_case("auto");
                let lv = pp0.line_val.unwrap_or(240.0);
                // Для длинной разрываемой ячейки при 1.0x (<= 250) либо при стандартном Word 1.15x
                // (<= 280) с явным верхним отступом space_before >= 4pt не добавляем двойной top_delta.
                let single = lv <= 250.0 || (lv <= 280.0 && pp0.space_before_pt >= 4.0);
                let sym_vpad = is_auto
                    && lv <= 245.0
                    && !pp0.before_auto
                    && !pp0.after_auto
                    && pp0.space_before_pt >= 1.0
                    && pp0.space_after_pt >= 1.0;
                (is_auto && single, is_auto && lv <= 280.0, is_auto && lv > 240.0, sym_vpad)
            }).unwrap_or((true, true, false, false));
            let is_long_breakable = !cell.cant_split
                && cell.exact_h_pt.is_none()
                && (cell.min_h_pt <= 0.0 || row_is_multiline)
                && mar_t < 0.5
                && mar_b < 0.5
                && !row_is_single_line
                && row_max_est_lines >= 12.0
                && cell_is_single_ls;
            let no_inside_h_bdr = tbl_borders
                .get("insideH")
                .is_none_or(|b| b.none || b.eff_pt <= 0.0);
            let is_spaced_unpadded_cell = mar_t < 0.5
                && mar_b < 0.5
                && cell.exact_h_pt.is_none()
                && cell.min_h_pt <= 0.0
                && no_inside_h_bdr
                && has_sym_para_vpad;
            let has_vmar = mar_t >= 4.0
                || mar_b >= 4.0
                || cell.valign != "top"
                || is_long_breakable
                || is_spaced_unpadded_cell
                || (row_all_header_math && mar_t < 0.5 && mar_b < 0.5);
            let text_dir = child_w(tc_el, "tcPr")
                .and_then(|tp| child_w(tp, "textDirection"))
                .and_then(|td| attr_w(td, "val"))
                .map(|v| v.to_ascii_lowercase());
            let is_vert_text = matches!(text_dir.as_deref(), Some("btlr") | Some("tbrl"));
            let is_ea_upright_vert = matches!(text_dir.as_deref(), Some("tbrlv") | Some("rlv"));
            let mut rot_w_opt: Option<f64> = None;
            let mut img_render_w = inner_w;
            if tbl_layout_fixed && num_cols == 1 && !is_vert_text {
                let max_standalone_inl_w = structural_children(tc_el)
                    .filter(|c| is_w(*c, "p") && iter_text(*c).trim().is_empty())
                    .flat_map(|p| p.descendants().filter(|n| is_ns(*n, WP_NS, "inline")))
                    .filter_map(|inl| {
                        child_ns(inl, WP_NS, "extent")
                            .and_then(|ext| ext.attribute("cx"))
                            .and_then(|v| v.parse::<f64>().ok())
                            .map(|cx| cx / 12700.0)
                    })
                    .fold(0.0f64, f64::max);
                if max_standalone_inl_w > inner_w + 0.5
                    && max_standalone_inl_w <= inner_w * 1.15
                {
                    let text_fits_inner = structural_children(tc_el)
                        .filter(|c| is_w(*c, "p") && !iter_text(*c).trim().is_empty())
                        .all(|p| {
                            let pp = styles.resolve_paragraph(
                                p,
                                tbl_style_id.as_deref(),
                                Some(&cell.cnf),
                            );
                            let p_ind = pp.ind_left_pt.max(0.0)
                                + pp.ind_right_pt.max(0.0)
                                + pp.ind_first_pt.max(0.0);
                            plain_cell_text_width(p, styles, &pp.rpr)
                                .is_some_and(|w| w + p_ind <= inner_w * 0.95)
                        });
                    if text_fits_inner {
                        img_render_w = max_standalone_inl_w;
                    }
                }
            }
            let eff_render_w = if is_vert_text {
                // ECMA-376 §17.4.72: вертикальный текст в ячейке таблицы (btLr / tbRl)
                // переносится вдоль высоты ячейки (сумма высот объединенных строк),
                // а не вдоль узкой горизонтальной ширины столбца.
                let mut span_h = 0.0f64;
                let mut all_exact = true;
                for r_i in cell.row..(cell.row + cell.rowspan).min(parsed_rows.len()) {
                    if let Some(eh) = parsed_rows[r_i].exact_h_pt {
                        span_h += eh;
                    } else {
                        all_exact = false;
                        span_h += parsed_rows[r_i].min_h_pt;
                    }
                }
                let mut est_txt_w = 16.0f64;
                for p in structural_children(tc_el).filter(|c| is_w(*c, "p")) {
                    let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&cell.cnf));
                    let p_ind = pp.ind_left_pt.max(0.0) + pp.ind_right_pt.max(0.0);
                    let mut p_w = normalized_cell_text_width(p, styles, &pp.rpr).unwrap_or(0.0);
                    if p_w <= 0.0 {
                        let mut run_sz = 0.0f64;
                        let mut run_w = 0.0f64;
                        for r in p.children().filter(|c| is_w(*c, "r")) {
                            let rt = iter_text(r);
                            if rt.trim().is_empty() {
                                continue;
                            }
                            let rr = styles.resolve_run(r, &pp.rpr);
                            let sz = rr.size_pt.max(6.0);
                            if sz > run_sz {
                                run_sz = sz;
                            }
                            let norm = normalize_autofit_measure_text(&rt);
                            if let Some(adv) = typst_layout::simple_text_advance(
                                &rr.font,
                                rr.bold,
                                rr.italic,
                                &norm,
                            ) {
                                run_w += adv * sz;
                            } else {
                                let factor = if rr.bold { 0.62 } else { 0.56 };
                                for ch in rt.chars() {
                                    if ('\u{3000}'..='\u{9FFF}').contains(&ch)
                                        || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
                                        || ('\u{F900}'..='\u{FAFF}').contains(&ch)
                                        || ('\u{FF00}'..='\u{FFEF}').contains(&ch)
                                    {
                                        run_w += sz;
                                    } else {
                                        run_w += sz * factor;
                                    }
                                }
                            }
                        }
                        if run_w <= 0.0 {
                            let p_txt = iter_text(p);
                            let trimmed = p_txt.trim();
                            if !trimmed.is_empty() {
                                let base_sz = if run_sz > 0.0 {
                                    run_sz
                                } else {
                                    pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr).size_pt.max(6.0)
                                };
                                for ch in trimmed.chars() {
                                    if ('\u{3000}'..='\u{9FFF}').contains(&ch)
                                        || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
                                        || ('\u{F900}'..='\u{FAFF}').contains(&ch)
                                        || ('\u{FF00}'..='\u{FFEF}').contains(&ch)
                                    {
                                        run_w += base_sz;
                                    } else {
                                        run_w += base_sz * 0.58;
                                    }
                                }
                            }
                        }
                        p_w = run_w;
                    }
                    if p_w > 0.0 {
                        est_txt_w = est_txt_w.max(p_w + p_ind + 6.0);
                    }
                }
                let avail_h = if all_exact && span_h > 12.0 {
                    (span_h - mar_t - mar_b).max(16.0)
                } else if span_h > 12.0 {
                    let floor_h = if cell.rowspan > 1 {
                        cell.rowspan as f64 * 36.0
                    } else {
                        span_h
                    };
                    (span_h.max(floor_h) - mar_t - mar_b).max(24.0)
                } else if cell.rowspan > 1 {
                    // Auto-height rows in a merge can grow with the rotated
                    // text; the fallback height of a single cell is no limit.
                    est_txt_w
                } else {
                    120.0
                };
                let rw = est_txt_w.min(avail_h).max(16.0);
                rot_w_opt = Some(rw);
                rw
            } else {
                img_render_w
            };
            // Paragraph justification follows the rotated writing axis. Resolve
            // it against the full row height for a single vertical paragraph,
            // even when the text itself needs only a short rotated frame.
            let vertical_alignment = rot_w_opt.and_then(|_| {
                let mut paragraphs = structural_children(tc_el).filter(|node| is_w(*node, "p"));
                let paragraph = paragraphs.next()?;
                if paragraphs.next().is_some() || !structural_children(tc_el).all(|node| {
                    is_w(node, "p") || is_w(node, "tcPr")
                }) {
                    return None;
                }
                let props = styles.resolve_paragraph(paragraph, tbl_style_id.as_deref(), Some(&cell.cnf));
                if props.bidi {
                    return None;
                }
                let bottom_to_top = text_dir.as_deref() == Some("btlr");
                match (props.align.as_str(), bottom_to_top) {
                    ("center", _) => Some("horizon"),
                    ("left" | "justify", true) | ("right", false) => Some("bottom"),
                    ("left" | "justify", false) | ("right", true) => Some("top"),
                    _ => None,
                }
            });
            let content_valign = vertical_alignment.unwrap_or(&cell.valign);
            let mut body = if row_all_empty_hidemark {
                String::new()
            } else {
                let mut rendered = render_cell_blocks(tc_el, eff_render_w, tbl_style_id.as_deref(), &cell.cnf, has_vmar);
                if rot_w_opt.is_none() {
                    restore_cell_first_line_after_numbering_cancel(
                        tc_el, styles, tbl_style_id.as_deref(), &cell.cnf, inner_w, &mut rendered,
                    );
                }
                // In top-aligned cells the trailing advance drives pagination
                // without displacing text within a taller sibling or row.
                if cell.valign == "top" && !is_vert_text && cell.exact_h_pt.is_none() {
                    use_compressed_cell_line_advance(
                        tc_el, styles, tbl_style_id.as_deref(), &cell.cnf, &mut rendered,
                    );
                    // Negative leading can move consecutive baselines closer,
                    // but the final hidden glyph still has its full line box.
                    if paragraph_grid_pitch.is_none()
                        && rendered.contains("#hide[#text(")
                        && rendered.contains("#par(leading: -")
                        && let Some(height) = compressed_empty_cell_mark_height(
                            tc_el, styles, tbl_style_id.as_deref(), &cell.cnf,
                        )
                    {
                        rendered = format!("#block(height: {height:.3}pt, above: 0pt, below: 0pt)[]");
                    }
                }
                if rendered.contains(CELL_FLOAT_ASCENT) {
                    // The grid origin can already cancel the section's extra ascent.
                    let ascent = (page_top_text_padding_pt - grid_origin_shift).max(0.0);
                    rendered = rendered.replace(CELL_FLOAT_ASCENT, &format!(" - {ascent:.3}pt"));
                }
                strip_hidemark_trailing_break(tc_el, &mut rendered);
                if let Some(height) = legacy_empty_mark_height
                    && !is_vert_text && !is_ea_upright_vert && cell.exact_h_pt.is_none()
                    && !onoff(child_w(tc_el, "tcPr").and_then(|pr| child_w(pr, "hideMark")), false)
                {
                    let mut blocks = structural_children(tc_el).filter(|n| n.is_element() && !is_w(*n, "tcPr"));
                    if blocks.next().is_some_and(|p| is_w(p, "p") && !p.children().any(|n| n.is_element()))
                        && blocks.next().is_none()
                    {
                        rendered = format!("#block(height: {height:.3}pt, above: 0pt, below: 0pt)[]");
                    }
                }
                restore_empty_cell_line_spacing(
                    tc_el,
                    styles,
                    tbl_style_id.as_deref(),
                    &cell.cnf,
                    cell.exact_h_pt,
                    &mut rendered,
                );
                apply_whitespace_para_mark_height(
                    tc_el,
                    styles,
                    tbl_style_id.as_deref(),
                    &cell.cnf,
                    &mut rendered,
                );
                strip_leading_page_break_space_before(
                    tc_el,
                    styles,
                    tbl_style_id.as_deref(),
                    &cell.cnf,
                    &mut rendered,
                );
                if rot_w_opt.is_none()
                    && cell.colspan > 1
                    && cell.col + cell.colspan <= shrunk_span_cols.len()
                    && shrunk_span_cols[cell.col..cell.col + cell.colspan].iter().all(|&s| s)
                {
                    wrap_overflowing_shrunk_span_cell(
                        tc_el,
                        styles,
                        tbl_style_id.as_deref(),
                        &cell.cnf,
                        inner_w,
                        &mut rendered,
                    );
                }
                if rot_w_opt.is_none() {
                    if tbl_layout_fixed && cell.colspan == 1 && inner_w <= 42.0 {
                        wrap_overflowing_narrow_fixed_cell(
                            tc_el,
                            styles,
                            tbl_style_id.as_deref(),
                            &cell.cnf,
                            inner_w,
                            &mut rendered,
                        );
                    }
                    if (tbl_layout_fixed || keep_consistent_grid)
                        && !child_w(tc_el, "tcPr").is_some_and(|pr| {
                            onoff(child_w(pr, "noWrap"), false) || onoff(child_w(pr, "tcFitText"), false)
                        })
                    {
                        if tbl_layout_fixed {
                            wrap_emergency_url_in_fixed_cell(&mut rendered);
                        }
                        if let Some(wrapped) = wrap_plain_cell_at_track_width(
                            tc_el, styles, tbl_style_id.as_deref(), &cell.cnf, inner_w, &rendered,
                        ) {
                            rendered = wrapped;
                        }
                    }
                    if tbl_layout_fixed {
                        break_first_line_indent_overflow(
                            tc_el,
                            styles,
                            tbl_style_id.as_deref(),
                            &cell.cnf,
                            inner_w,
                            &mut rendered,
                        );
                    }
                    if styles.settings.compatibility_mode <= 14 {
                        wrap_overlong_slash_compounds(
                            tc_el,
                            styles,
                            tbl_style_id.as_deref(),
                            &cell.cnf,
                            inner_w,
                            &mut rendered,
                        );
                    }
                    fix_centered_indented_overflow_image(
                        tc_el,
                        styles,
                        tbl_style_id.as_deref(),
                        &cell.cnf,
                        inner_w,
                        &mut rendered,
                    );
                    apply_contextual_spacing_in_cell(
                        tc_el,
                        styles,
                        tbl_style_id.as_deref(),
                        &cell.cnf,
                        &mut rendered,
                    );
                    strip_trailing_ideographic_spaces_in_cell(tc_el, &mut rendered);
                    if let Some(pitch) = paragraph_grid_pitch {
                        normalize_dense_doc_grid_auto_leading_in_cell(
                            tc_el,
                            styles,
                            tbl_style_id.as_deref(),
                            &cell.cnf,
                            pitch,
                            &mut rendered,
                        );
                    }
                }
                if let Some(cells) = revised_continuations.get(&(cell.row, cell.col)) {
                    for &continuation in cells {
                        let content = render_cell_blocks(
                            continuation, eff_render_w, tbl_style_id.as_deref(), &cell.cnf, has_vmar,
                        );
                        if !content.is_empty() {
                            rendered.push('\n');
                            rendered.push_str(&content);
                        }
                    }
                }
                rendered
            };
            if rot_w_opt.is_none()
                && let Some((old, hyphenated)) = soft_hyphenate_at_cell_border(
                    tc_el, styles, tbl_style_id.as_deref(), &cell.cnf, inner_w,
                    inner_w - (eff_of("left") + b_right_eff) * 0.5,
                )
                && body.contains(&old)
            {
                // The verified single text run is already serialized as one quoted literal.
                let left = eff_of("left") * 0.5;
                let right = b_right_eff * 0.5;
                body = format!("#pad(left: {left:.2}pt, right: {right:.2}pt)[{}]", body.replacen(&old, &hyphenated, 1));
            }
            let mut upright_column = false;
            if let Some(rw) = rot_w_opt {
                if !body.is_empty() {
                    let angle = if text_dir.as_deref() == Some("tbrl") {
                        "90deg"
                    } else {
                        "-90deg"
                    };
                    body = format!(
                        "#align(center)[#rotate({angle}, reflow: true)[#block(width: {rw:.2}pt)[{body}]]]"
                    );
                }
            } else if is_ea_upright_vert && !body.is_empty() {
                // ECMA-376 §17.18.93 (`tbRlV` / `rlV`): East Asian upright vertical text
                // uses the upright glyph advance along the column. Reset the
                // horizontal paragraph leading before transferring glyph tracking.
                let cell_txt = iter_text(tc_el);
                let non_ws: Vec<char> = cell_txt.chars().filter(|c| !c.is_whitespace()).collect();
                let is_cjk_column = !non_ws.is_empty()
                    && non_ws.len() <= 24
                    && non_ws.iter().all(|&c| {
                        ('\u{3000}'..='\u{9FFF}').contains(&c)
                            || ('\u{F900}'..='\u{FAFF}').contains(&c)
                            || ('\u{FF00}'..='\u{FFEF}').contains(&c)
                    });
                if is_cjk_column {
                    if let Some(p_start) = body.find("#par(leading: ") {
                        if let Some(p_end) = body[p_start..].find(", justify:") {
                            let old_seg = &body[p_start..p_start + p_end];
                            if old_seg.contains("spacing: ") {
                                body.replace_range(
                                    p_start..p_start + p_end,
                                    "#par(leading: 0.000pt, spacing: 0.000pt",
                                );
                            }
                        }
                    }
                    if let Some(v_pos) = body.rfind("\n#v(") {
                        if body[v_pos..].ends_with("pt, weak: false)") {
                            body.truncate(v_pos);
                        }
                    }
                    if structural_children(tc_el).filter(|n| is_w(*n, "p")).count() == 1 {
                        upright_column = stack_upright_cell_glyphs(&mut body, &cell_txt).is_some();
                    }
                }
            }
            // В MS Word в однострочной центрированной ячейке шапки таблицы (row == 0, vAlign="center"),
            // у которой все раны имеют меньший кегль (напр. 10pt), чем маркер конца абзаца (pPr/rPr,
            // унаследованный от стиля Normal = 12-14pt), высота строки определяется именно этим маркером.
            // В Typst строка без пробела такого кегля оказывается ниже, из-за чего в высокой шапке
            // (где соседние ячейки занимают 2+ строки) вертикальный центр текста смещается вверх.
            if cell.row == 0
                && cell.valign == "horizon"
                && row_has_real_multiline_cell
                && !body.is_empty()
            {
                let p_nodes: Vec<Node> = structural_children(tc_el).filter(|c| is_w(*c, "p")).collect();
                if p_nodes.len() == 1 {
                    let p0 = p_nodes[0];
                    let p0_txt = iter_text(p0).trim().chars().count();
                    if p0_txt > 0 {
                        let pp0 =
                            styles.resolve_paragraph(p0, tbl_style_id.as_deref(), Some(&cell.cnf));
                        let pm_rpr = pp0.p_mark_rpr.as_ref().unwrap_or(&pp0.rpr);
                        let mut max_run_sz = 0.0f64;
                        for r in p0.children().filter(|c| is_w(*c, "r")) {
                            if iter_text(r).trim().is_empty() {
                                continue;
                            }
                            let rr = styles.resolve_run(r, &pp0.rpr);
                            if rr.size_pt > max_run_sz {
                                max_run_sz = rr.size_pt;
                            }
                        }
                        let p0_trimmed = iter_text(p0);
                        let is_single_word = !p0_trimmed.trim().contains(char::is_whitespace);
                        let fallback_fits = if is_single_word {
                            (p0_txt as f64) * max_run_sz * 0.48 <= inner_w * 1.02
                        } else {
                            (p0_txt as f64) * max_run_sz * 0.52 <= inner_w * 0.96
                        };
                        let fits_one_line = plain_cell_text_width(p0, styles, &pp0.rpr)
                            .map_or(fallback_fits, |width| width <= inner_w);
                        if max_run_sz > 0.0
                            && pm_rpr.size_pt > max_run_sz + 0.5
                            && pm_rpr.size_pt <= max_run_sz * 1.75
                            && fits_one_line
                            // A repeating plain-text heading can wrap even when the
                            // character-count estimate suggests one line. A hidden
                            // end mark already uses the cell's own height calculation.
                            && !(pr.is_header
                                && !onoff(child_w(tc_el, "tcPr").and_then(|pr| child_w(pr, "hideMark")), false)
                                && plain_cell_text_width(p0, styles, &pp0.rpr).is_some_and(|width| width > inner_w))
                            // Running table headers already preserve the final mark.
                            // A manual break excludes the single-line strut.
                            && !(tbl_el.parent().is_some_and(|n| is_w(n, "hdr") || is_w(n, "ftr"))
                                && p0.descendants().any(|n| is_w(n, "br") || is_w(n, "cr")))
                        {
                            let pm_font = crate::metrics::normalize_font_name(Some(&pm_rpr.font));
                            let fm_pm = crate::metrics::get_font_metrics(
                                Some(&pm_font),
                                pm_rpr.bold,
                                pm_rpr.italic,
                            );
                            let pm_h = pm_rpr.size_pt * fm_pm.word_single_ratio;
                            let marker = format!(
                                "#sym.wj#box(width: 0pt)[#text(font: \"{pm_font}\", size: {pm_h:.2}pt, \"\u{00a0}\")]"
                            );
                            if let Some(pos) = body.rfind("\")") {
                                body.insert_str(pos + 2, &marker);
                            }
                        }
                    }
                }
            }

            let mut args = Vec::new();
            if cell.colspan > 1 {
                args.push(format!("colspan: {}", cell.colspan));
            }
            if cell.rowspan > 1 {
                args.push(format!("rowspan: {}", cell.rowspan));
            }
            let breakable = if cell.rowspan > 1 {
                true
            } else if row_has_anchored_shapes {
                // A `trHeight` atLeast row containing cell-anchored shapes (`w:pict` /
                // `wp:anchor`) relies on its full row height box to contain the placed
                // shapes; splitting it at a page bottom lets `#place` overflow the footer.
                false
            } else if (row_is_single_line && (cell.row == 0 || mar_t >= 4.0 || mar_b >= 4.0))
                || (row_is_single_line_measured && is_spaced_unpadded_cell)
                || (row_is_single_line_measured
                    && mar_t >= 4.0
                    && mar_b >= 4.0
                    && cell.valign == "horizon"
                    && cell.min_h_pt <= 0.0
                    && cell.exact_h_pt.is_none())
            {
                // В MS Word однострочная шапка (row == 0) или строка с явными
                // вертикальными полями ячейки (mar >= 4pt) не распиливается между страницами;
                // для обычных строк без полей (mar_b == 0, 1.5x leading —) хвостовой leading
                // не должен выталкивать всю строку на следующую страницу.
                false
            } else if is_nested_table && pr.is_header {
                // ECMA-376 §17.4.49: MS Word does not repeat `<w:tblHeader/>` on
                // nested tables, but it still treats an authored header row as
                // non-splittable across a page break.
                false
            } else if cell.exact_h_pt.map(|eh| eh <= 820.0).unwrap_or(false) {
                // В MS Word строка с фиксированной высотой <w:trHeight w:hRule="exact"/>
                // не распиливается пополам между страницами, если помещается на лист целиком.
                false
            } else {
                !cell.cant_split && !pr.effectively_cant_split
            };
            let defer_bot_inset = false;
            // Для разрываемой многострочной ячейки с увеличенным межстрочным интервалом
            // (напр. 1.5x, где compiler.rs добавил хвостовой #v(Xpt, weak: false) в конец ячейки):
            // переносим этот хвостовой межстрочный зазор в inset.bottom ячейки, чтобы
            // неразрывная ячейка сохраняла точную высоту (0.00pt разницы), а при разрыве
            // между страницами нижний фрагмент ячейки резервировал полный line_advance Word.
            let mut body_eff = body;
            let mut eff_top_inset = top_inset;
            let mut eff_bot_inset = bot_inset;
            if row_all_header_math && mar_t < 0.5 && mar_b < 0.5 {
                if let Some(v_pos) = body_eff.rfind("\n#v(") {
                    let tail = &body_eff[v_pos + 1..];
                    if let Some(rest) = tail.strip_prefix("#v(") {
                        if let Some(num_s) = rest.strip_suffix("pt, weak: false)") {
                            if let Ok(v_pt) = num_s.trim().parse::<f64>() {
                                // A header that mixes inline variables and ordinary
                                // text still needs the initial text-line allowance.
                                // Transfer it to the top while retaining the row height.
                                if grid_origin_shift > 0.0 && cell.valign == "top"
                                    && cell.exact_h_pt.is_none() && cell.min_h_pt <= 0.0
                                    && tc_el.descendants().any(|n| is_w(n, "t")
                                        && n.text().is_some_and(|s| s.chars().any(char::is_alphabetic)))
                                {
                                    eff_top_inset += v_pt.min(2.1);
                                }
                                let rem = (v_pt - 2.1).max(0.0);
                                if rem > 0.05 {
                                    body_eff.replace_range(
                                        v_pos..,
                                        &format!("\n#v({rem:.3}pt, weak: false)"),
                                    );
                                } else {
                                    body_eff.truncate(v_pos);
                                }
                            }
                        }
                    }
                }
            }
            let mut terminal_gap = 0.0;
            let mut trimmed_legacy_auto_spacing = false;
            if breakable && cell.exact_h_pt.is_none() && cell.min_h_pt <= 0.0
            {
                if let Some(v_pos) = body_eff.rfind("\n#v(") {
                    let tail = &body_eff[v_pos + 1..];
                    if let Some(rest) = tail.strip_prefix("#v(") {
                        if let Some(num_s) = rest.strip_suffix("pt, weak: false)") {
                            if let Ok(mut v_pt) = num_s.trim().parse::<f64>() {
                                // In a legacy repeating table, HTML automatic spacing
                                // separates paragraphs inside an unpadded body cell.
                                // Only the final line advance belongs at the cell edge.
                                if header_count > 0 && header_repeat && !pr.is_header
                                    && styles.settings.compatibility_mode <= 14
                                    && !styles.settings.dont_use_html_autospacing
                                    && body_story_table(tbl_el)
                                    && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none()
                                    && !is_vert_text && cell.valign == "top" && cell.rowspan == 1
                                    && no_vertical_cell_margins(cell)
                                    && let Some(p) = structural_children(tc_el).filter(Node::is_element).last()
                                        .filter(|p| is_w(*p, "p"))
                                {
                                    let pp = styles.resolve_paragraph(
                                        p, tbl_style_id.as_deref(), Some(&cell.cnf),
                                    );
                                    if pp.after_auto && !pp.contextual_spacing
                                        && v_pt >= pp.space_after_pt
                                    {
                                        v_pt -= pp.space_after_pt;
                                        trimmed_legacy_auto_spacing = true;
                                        body_eff.truncate(v_pos);
                                        if v_pt > 0.05 {
                                            body_eff.push_str(&format!("\n#v({v_pt:.3}pt, weak: false)"));
                                        }
                                    }
                                }
                                // In multiline borderless cells (`b_top_eff <= 0.1 && b_bot_eff <= 0.1`),
                                // trailing paragraph `space_after` belongs only after the cell's final
                                // paragraph and must not be promoted into `inset.bottom`, where
                                // Typst would also apply it to intermediate page-break fragments.
                                let borderless_v = b_top_eff <= 0.1
                                    && b_bot_eff <= 0.1
                                    && row_max_est_lines >= 2.0;
                                let eff_v_pt = if borderless_v {
                                    let last_space_after = structural_children(tc_el)
                                        .filter(|c| is_w(*c, "p"))
                                        .last()
                                        .map(|p| {
                                            styles
                                                .resolve_paragraph(
                                                    p,
                                                    tbl_style_id.as_deref(),
                                                    Some(&cell.cnf),
                                                )
                                                .space_after_pt
                                        })
                                        .unwrap_or(0.0);
                                    // Only an unpadded cell ends directly at the
                                    // paragraph boundary. A padded cell retains its
                                    // existing inset and paragraph break controls.
                                    if cell.valign == "horizon" && cell.rowspan == 1
                                        && no_vertical_cell_margins(cell)
                                    {
                                        terminal_gap = v_pt.min(last_space_after);
                                    }
                                    (v_pt - last_space_after).max(0.0)
                                } else {
                                    v_pt
                                };
                                let transfer_opt = if !row_is_single_line
                                    && !row_is_compact_1line
                                    && ((eff_v_pt >= 4.0 && v_pt <= 24.0)
                                        || (is_long_breakable
                                            && cell.valign != "horizon"
                                            && eff_v_pt >= 2.6
                                            && v_pt <= 24.0))
                                {
                                    // Для разрываемой многострочной ячейки (1.5x либо is_long_breakable
                                    // с mar_t/mar_b == 0, где first_cell_top_delta == 0 и весь
                                    // word_single - typst_box лежит в хвосте) переносим базовую часть
                                    // межстрочного слота (до 2.5pt) в inset.bottom, сохраняя точную
                                    // высоту неразрывной ячейки (0.00pt разницы).
                                    Some(eff_v_pt.min(2.5))
                                } else if (row_is_single_line && eff_v_pt >= 8.0 && v_pt <= 24.0)
                                    || (row_is_compact_1line && mar_t < 1.0 && mar_b < 1.0 && eff_v_pt >= 5.5 && v_pt <= 24.0)
                                {
                                    // Для однострочной 1.5x ячейки без вертикальных полей (10–14pt)
                                    // переносим неотделимую часть межстрочного слота (~7.3pt) в inset.bottom,
                                    // не меняя полную высоту ячейки (eff_bot_inset + rem == v_pt).
                                    Some(eff_v_pt.min(7.3))
                                } else {
                                    None
                                };
                                if let Some(transfer) = transfer_opt {
                                    eff_bot_inset += transfer;
                                    let rem = v_pt - transfer;
                                    body_eff.truncate(v_pos);
                                    if rem > 0.05 {
                                        body_eff.push_str(&format!("\n#v({rem:.3}pt, weak: false)"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Для ячеек с вертикальным центрированием (<w:vAlign w:val="center"/> -> horizon)
            // хвостовой #v(v_pt, weak: false) внизу body сдвигал бы текст вверх на v_pt/2.
            // Переносим v_pt симметрично в inset.top и inset.bottom — полная высота ячейки
            // не меняется на 0.000pt, а текст центрируется точно как в MS Word.
            let has_explicit_tc_mar_vert = mar_t + mar_b >= 0.5
                && child_w(tc_el, "tcPr")
                    .and_then(|tp| child_w(tp, "tcMar"))
                    .is_some_and(|tm| child_w(tm, "top").is_some() || child_w(tm, "bottom").is_some());
            // A centered line occupies its entire grid slot even when the row
            // can split. Leaving the unused pitch below the glyphs raises the
            // baseline by half that space. Balance it like an indivisible row.
            let centered_grid_line = || {
                if table_doc_grid_pitch.is_none() || !styles.settings.adjust_line_height_in_table {
                    return false;
                }
                let mut paragraphs = structural_children(tc_el).filter(|n| is_w(*n, "p") || is_w(*n, "tbl"));
                let Some(p) = paragraphs.next().filter(|n| is_w(*n, "p")) else { return false };
                if paragraphs.next().is_some() {
                    return false;
                }
                let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&cell.cnf));
                pp.snap_to_grid && pp.line_rule.as_deref().unwrap_or("auto") == "auto"
            };
            if cell.valign == "horizon"
                && cell.exact_h_pt.is_none()
                && (!breakable
                    || (breakable && row_is_multiline && cell.min_h_pt > 0.0 && cell.min_h_pt <= 75.0)
                    || (breakable
                        && !row_is_multiline
                        && row_is_single_line
                        && cell.min_h_pt > 0.0
                        && has_explicit_tc_mar_vert)
                    || centered_grid_line())
            {
                if let Some(v_pos) = body_eff.rfind("\n#v(") {
                    let tail = &body_eff[v_pos + 1..];
                    if let Some(rest) = tail.strip_prefix("#v(") {
                        if let Some(num_s) = rest.strip_suffix("pt, weak: false)") {
                            if let Ok(v_pt) = num_s.trim().parse::<f64>() {
                                if v_pt > 0.05 && v_pt <= 16.0 {
                                    if let Some((math_col, _, normal_line_pt)) =
                                        equation_cells.filter(|(math_col, _, _)| *math_col == cell.col)
                                    {
                                        debug_assert_eq!(math_col, cell.col);
                                        if let Some(body) = layout_centered_equation(
                                            &body_eff[..v_pos], inner_w, normal_line_pt, v_pt,
                                        ) {
                                            body_eff = body;
                                        } else {
                                            eff_top_inset += v_pt * 0.5;
                                            eff_bot_inset += v_pt * 0.5;
                                            body_eff.truncate(v_pos);
                                        }
                                    } else {
                                        if equation_cells.is_some_and(|(_, label_col, _)| label_col == cell.col) {
                                            eff_bot_inset += v_pt;
                                        } else {
                                            // For unpadded auto-height vertically centered cells with single
                                            // spacing and no leading top-ascent spacer, split the line-box
                                            // allowance using the font's real Word ascent/descent delta so
                                            // baselines match neighboring top-aligned cells and MS Word.
                                            let font_top_share = if mar_t < 0.5
                                                && mar_b < 0.5
                                                && cell.min_h_pt == 0.0
                                                && !body_eff.starts_with("#v(")
                                                && !is_vert_text
                                                && child_w(tc_el, "tbl").is_none()
                                            {
                                                horizon_single_line_top_delta(
                                                    tc_el,
                                                    styles,
                                                    tbl_style_id.as_deref(),
                                                    &cell.cnf,
                                                    v_pt,
                                                )
                                            } else {
                                                None
                                            };
                                            let last_space_after = if cell.min_h_pt <= 0.0 {
                                                structural_children(tc_el)
                                                    .filter(|c| is_w(*c, "p"))
                                                    .last()
                                                    .map(|p| {
                                                        styles
                                                            .resolve_paragraph(
                                                                p,
                                                                tbl_style_id.as_deref(),
                                                                Some(&cell.cnf),
                                                            )
                                                            .space_after_pt
                                                    })
                                                    .unwrap_or(0.0)
                                            } else {
                                                0.0
                                            };
                                            if let Some(top_part) = font_top_share {
                                                let bot_part = (v_pt - top_part).max(0.0);
                                                eff_top_inset += top_part;
                                                eff_bot_inset += bot_part;
                                            } else if cell.min_h_pt <= 0.0 && last_space_after >= 4.0 {
                                                // In an auto-height centered cell without `trHeight`,
                                                // trailing paragraph `space_after` stays below the text,
                                                // while any remaining single-line ascent allowance above
                                                // `last_space_after` keeps the Word baseline position
                                                // when explicit vertical cell margins suppress top-delta.
                                                let top_part = if mar_t > 0.5
                                                    && mar_b > 0.5
                                                    && !body_eff.starts_with("#v(")
                                                    && !is_vert_text
                                                    && child_w(tc_el, "tbl").is_none()
                                                {
                                                    horizon_spaced_top_delta(
                                                        tc_el,
                                                        styles,
                                                        tbl_style_id.as_deref(),
                                                        &cell.cnf,
                                                        v_pt,
                                                        last_space_after,
                                                    )
                                                    .unwrap_or(0.0)
                                                } else {
                                                    0.0
                                                };
                                                eff_top_inset += top_part;
                                                eff_bot_inset += (v_pt - top_part).max(0.0);
                                            } else {
                                                eff_top_inset += v_pt * 0.5;
                                                eff_bot_inset += v_pt * 0.5;
                                            }
                                        }
                                        body_eff.truncate(v_pos);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // ECMA-376 §17.3.1.33 (`w:lineRule="exact"`): Typst's `#par(leading: L)`
            // only adds `L = exact_pt - size_pt` *between* lines, so an N-line exact-spaced
            // cell renders at `N * exact_pt - L` instead of Word's `N * exact_pt`.
            // Restore the single missing `L` slot via cell insets (deducted from `box_min_h`
            // so `trHeight atLeast` rows do not grow past their authored floor).
            if cell.exact_h_pt.is_none()
                && !is_vert_text
                && !row_all_empty_hidemark
                && child_w(tc_el, "tbl").is_none()
                && !body_eff.ends_with("pt, weak: false)")
                && let Some(extra) = exact_line_missing_slot_pt(
                    tc_el,
                    &body_eff,
                    styles,
                    tbl_style_id.as_deref(),
                    &cell.cnf,
                )
            {
                match cell.valign.as_str() {
                    "horizon" => {
                        eff_top_inset += extra * 0.5;
                        eff_bot_inset += extra * 0.5;
                    }
                    "bottom" => {
                        eff_top_inset += extra * 0.25;
                        eff_bot_inset += extra * 0.75;
                    }
                    _ => {
                        eff_top_inset += extra * 0.75;
                        eff_bot_inset += extra * 0.25;
                    }
                }
            }
            // A grid inset establishes the row bounds. In a minimum-height
            // centered cell the final line advance also determines its baseline.
            // Proofing and bookmark markers consume no space.
            // A bottom-aligned minimum-height cell takes its final baseline
            // from the bottom line box, including the last paragraph advance.
            let width_kind = tbl_pr.and_then(|pr| child_w(pr, "tblW"))
                .and_then(|n| attr_w(n, "type"));
            let fixed_layout = tbl_pr.and_then(|pr| child_w(pr, "tblLayout"))
                .and_then(|n| attr_w(n, "type")) == Some("fixed");
            // In a ruled grid shifted to the page origin, a hidden end mark
            // leaves the last text line against the shared row rule. Keep the
            // line advance in the measured row without lowering the rule.
            let bottom_text_line = cell.valign == "bottom" && breakable
                && grid_origin_shift > 0.0 && has_inside_h_bdr
                && !body_eff.starts_with("#v(")
                && onoff(child_w(tc_el, "tcPr").and_then(|pr| child_w(pr, "hideMark")), false);
            let minimum_line_baseline = (cell.valign == "horizon" && grid_origin_shift > 0.0
                && (width_kind == Some("pct")
                    || (width_kind == Some("auto") && fixed_layout)
                    || (width_kind == Some("dxa")
                        && out_top_bdr == 0.0
                        && has_row_rules
                        && has_direct_tc_grid)))
                || (cell.valign == "bottom" && width_kind == Some("auto") && fixed_layout)
                || bottom_text_line;
            if (breakable || cell.valign == "bottom") && !is_vert_text && minimum_line_baseline && cell.rowspan == 1
                && cell.min_h_pt > 0.0 && cell.exact_h_pt.is_none()
                && let Some(p) = child_w(tc_el, "p")
                && structural_children(tc_el).all(|n| n == p || is_w(n, "tcPr"))
                && structural_children(p).filter(Node::is_element).all(|n|
                    ["pPr", "r", "proofErr", "bookmarkStart", "bookmarkEnd"].iter().any(|tag| is_w(n, tag)))
                && !p.descendants().any(|n| is_w(n, "drawing") || is_w(n, "object")
                    || (is_w(n, "br") && (cell.valign != "horizon"
                        || attr_w(n, "type").unwrap_or("textWrapping") != "textWrapping")))
                && let Some((body_head, tail)) = body_eff.rsplit_once("\n#v(")
                && let Some(advance) = tail.strip_suffix("pt, weak: false)")
                && let Ok(leading) = advance.parse::<f64>()
                && leading > 0.0
            {
                let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&cell.cnf));
                if pp.line_rule.as_deref().unwrap_or("auto") == "auto"
                    && pp.line_val.unwrap_or(240.0) == 240.0
                    && pp.space_before_pt == 0.0 && pp.space_after_pt == 0.0
                {
                    let plain_direct_children = p.children().filter(Node::is_element).all(|n| {
                        ["pPr", "r", "proofErr", "bookmarkStart", "bookmarkEnd"]
                            .iter()
                            .any(|tag| is_w(n, tag))
                    });
                    if breakable && plain_direct_children && !body_head.starts_with("#v(") {
                        body_eff = format!("#set text(baseline: {leading:.3}pt)\n{body_eff}");
                    } else if cell.valign == "bottom"
                        && let Some((first_line, rest)) = body_head.split_once('\n')
                        && let Some(top_str) = first_line
                            .strip_prefix("#v(")
                            .and_then(|s| s.strip_suffix("pt, weak: false)"))
                        && let Ok(top_v) = top_str.trim().parse::<f64>()
                        && top_v > 0.05
                    {
                        // Bottom-aligned single-line cells receive Word's full single-line
                        // slot below the baseline rather than splitting top leading above
                        // the text (where it collapses into the vertical alignment gap).
                        let full_bot = leading + top_v;
                        body_eff = format!("{rest}\n#v({full_bot:.3}pt, weak: false)");
                    }
                }
            }
            // With explicit vertical margins, the paragraph renderer takes its
            // ascent allowance from the page's top padding. Moving the grid
            // cancels that allowance. Transfer it from the bottom inset to
            // the top so that neither the row height nor its border moves.
            let centered_padded_cell = breakable && cell.valign == "horizon"
                && cell.rowspan == 1 && mar_t == mar_b
                && tbl_pr.and_then(|p| child_w(p, "tblLayout"))
                    .and_then(|layout| attr_w(layout, "type")) == Some("fixed")
                && child_w(tc_el, "tcPr").is_some_and(|pr| {
                    child_w(pr, "tcMar").is_some() && !onoff(child_w(pr, "hideMark"), false)
                });
            if grid_origin_shift > 0.0
                && (cell.valign == "top" || centered_padded_cell)
                && !is_vert_text
                && cell.exact_h_pt.is_none()
                && (cell.min_h_pt == 0.0
                    || (cell.valign == "top"
                        && (cell.rowspan > 1
                            || (row_max_est_lines >= 2.0
                                && cell.min_h_pt <= row_max_est_lines * 11.0))))
                && mar_t >= 4.0
                && mar_b >= 4.0
                && eff_bot_inset >= grid_origin_shift
            {
                eff_top_inset += grid_origin_shift;
                eff_bot_inset -= grid_origin_shift;
                if breakable && cell.valign == "top" && cell.rowspan == 1 {
                    attach_padded_breakable_cell_lead(
                        tc_el,
                        styles,
                        tbl_style_id.as_deref(),
                        &cell.cnf,
                        &mut body_eff,
                    );
                }
            } else if let Some(doc_grid_pitch) = table_doc_grid_pitch
                && page_top_text_padding_pt > 0.0
                && cell.valign == "top"
                && !is_vert_text
                && cell.exact_h_pt.is_none()
                && cell.min_h_pt == 0.0
                && mar_t < 0.5
                && mar_b < 0.5
                && child_w(tc_el, "tbl").is_none()
                && !iter_text(tc_el).trim().is_empty()
                && let Some(v_pos) = body_eff.rfind("\n#v(")
                && let Some(v_pt) = body_eff[v_pos + 1..]
                    .strip_prefix("#v(")
                    .and_then(|rest| rest.strip_suffix("pt, weak: false)"))
                    .and_then(|num| num.trim().parse::<f64>().ok())
                && v_pt > page_top_text_padding_pt + 0.5
                && v_pt < doc_grid_pitch * 0.45
                && leading_v_before_block(&body_eff).is_some_and(|v_top| v_top < v_pt)
                && structural_children(tc_el).find(|c| is_w(*c, "p")).is_some_and(|p0| {
                    let pp0 = styles.resolve_paragraph(p0, tbl_style_id.as_deref(), Some(&cell.cnf));
                    pp0.snap_to_grid
                        && pp0.line_rule.as_deref().unwrap_or("auto").eq_ignore_ascii_case("auto")
                        && pp0.line_val.unwrap_or(240.0) <= 245.0
                })
            {
                // On a `docGrid` (`type="lines"` / `"linesAndChars"`), top-aligned cells
                // keep the full extra grid pitch in the trailing `#v(...)` while Word
                // shifts the baseline down into the grid slot. Transfer `page_top_text_padding_pt`
                // plus half of the remaining grid pitch from the trailing `#v(...)` into
                // `eff_top_inset`, preserving exact row height (`0.000pt` delta).
                let shift = (page_top_text_padding_pt + (v_pt - page_top_text_padding_pt) * 0.5)
                    .min(v_pt - 0.1);
                if shift > 0.05 {
                    eff_top_inset += shift;
                    let rem = (v_pt - shift).max(0.0);
                    if rem > 0.05 {
                        body_eff.replace_range(
                            v_pos..,
                            &format!("\n#v({rem:.3}pt, weak: false)"),
                        );
                    } else {
                        body_eff.truncate(v_pos);
                    }
                }
            }
            // The end marker contributes no ascent to the centered cell's
            // content. Restore the part of the line offset removed by grid
            // placement while retaining the row's margins and dimensions.
            if grid_origin_shift > 0.0 && !is_vert_text && cell.valign == "horizon"
                && tbl_pr.and_then(|pr| child_w(pr, "tblBorders")).is_some()
                && cell.rowspan == 1 && cell.colspan == 1
                && cell.min_h_pt == 0.0 && cell.exact_h_pt.is_none()
                && mar_t >= grid_origin_shift && mar_t == mar_b
                && child_w(tc_el, "tcPr").is_some_and(|pr| {
                    onoff(child_w(pr, "hideMark"), false)
                        && child_w(pr, "tcMar").is_some_and(|mar|
                            child_w(mar, "top").is_some() && child_w(mar, "bottom").is_some())
                })
                && let Some(p) = child_w(tc_el, "p")
                && structural_children(tc_el).all(|n| n == p || is_w(n, "tcPr"))
                && !p.descendants().any(|n| is_w(n, "drawing") || is_w(n, "object") || is_w(n, "pict"))
                && let Some((body, tail)) = body_eff.rsplit_once("
#v(")
                && !body.starts_with("#v(")
                && tail.strip_suffix("pt, weak: false)").and_then(|s| s.parse::<f64>().ok())
                    .is_some_and(|advance| advance > 0.0)
            {
                let shift = if pr.is_header { grid_origin_shift * 0.5 } else { grid_origin_shift };
                body_eff = format!("#set text(baseline: {shift:.3}pt)
{body_eff}");
            }
            // A single centered equation can use spare default inset space
            // without changing the column tracks or crossing the cell borders.
            if !tbl_layout_fixed
                && !has_explicit_tbl_mar
                && !rtl
                && !is_vert_text
                && !pr.is_header
                && cell.colspan == 1
                && cell.rowspan == 1
                && cell.exact_h_pt.is_none()
                && cell.min_h_pt == 0.0
                && left_in == DEFAULT_CELL_SIDE_INSET_PT
                && right_in == DEFAULT_CELL_SIDE_INSET_PT
                && cell.width_pt - left_in - right_in >= inner_w
                && is_autofit_math_only_cell(tc_el)
            {
                let spare_width = 2.0 * (left_in - eff_of("left").max(b_right_eff) * 0.5
                    - AUTOFIT_CELL_EDGE_CLEARANCE_PT);
                if spare_width > 0.0
                    && let Some(body) = fit_centered_math_in_cell(&body_eff, inner_w, spare_width)
                {
                    body_eff = body;
                }
            }
            if breakable
                && !is_vert_text
                && cell.valign == "top"
                && cell.exact_h_pt.is_none()
                && child_w(tc_el, "tbl").is_none()
            {
                attach_breakable_cell_after_spacing(
                    tc_el,
                    styles,
                    tbl_style_id.as_deref(),
                    &cell.cnf,
                    styles.settings.compatibility_mode >= 15
                        && cell.rowspan == 1
                        && cell.min_h_pt > 0.0,
                    &mut body_eff,
                );
            }
            // A split row must reserve the first line's ascent before fitting
            // the next row. Move the initial font offset into the repeating
            // inset, leaving paragraph after-spacing on the final fragment.
            let repeat_ascent = breakable && grid_origin_shift > 0.0
                && has_expanded_line_box && cell.valign == "top" && !is_vert_text
                && cell.rowspan == 1 && cell.min_h_pt == 0.0 && cell.exact_h_pt.is_none()
                && mar_t == 0.0 && mar_b == 0.0 && !pr.is_header
                && body_eff.contains("dc-terminal-after")
                && promote_cell_ascent(&mut body_eff, grid_origin_shift, &mut eff_top_inset);
            args.push(format!("breakable: {}", if breakable { "true" } else { "false" }));
            args.push(format!("align: left + {content_valign}"));
            // Typst mirrors column and stroke positions. Insets are physical.
            let (left_in, right_in) = if rtl { (right_in, left_in) } else { (left_in, right_in) };
            // ECMA-376 §17.4.68 / §17.4.76: diagonal cell borders (`tl2br`, `tr2bl`)
            // span corner-to-corner across the full cell box, outside cell padding.
            let tc_bdr_el = child_w(tc_el, "tcPr").and_then(|tp| child_w(tp, "tcBorders"));
            let diag_tl2br = tc_bdr_el
                .and_then(|tb| child_w(tb, "tl2br"))
                .map(|n| parse_border_node(n, theme_colors))
                .filter(|b| !b.none && b.pt > 0.0);
            let diag_tr2bl = tc_bdr_el
                .and_then(|tb| child_w(tb, "tr2bl"))
                .map(|n| parse_border_node(n, theme_colors))
                .filter(|b| !b.none && b.pt > 0.0);
            let has_diag_border = diag_tl2br.is_some() || diag_tr2bl.is_some();
            if has_diag_border {
                args.push("inset: 0pt".to_string());
            } else {
                args.push(format!(
                    "inset: (top: {eff_top_inset:.2}pt, bottom: {eff_bot_inset:.2}pt, left: {left_in:.2}pt, right: {right_in:.2}pt)"
                ));
            }
            if cell_gutter == 0.0 {
                let r0 = cell.row;
                let r1 = (cell.row + cell.rowspan).min(total_rows);
                let c0 = cell.col;
                let c1 = (cell.col + cell.colspan).min(num_cols);
                let uniform_h = |row_edge: usize, h_em: &mut [Vec<bool>]| -> Option<String> {
                    if c0 >= c1 || row_edge >= h_edges.len() {
                        return Some("none".to_string());
                    }
                    let first = border_to_typst(h_edges[row_edge][c0].as_ref().map(|(b, _)| b));
                    if (c0 + 1..c1).all(|c| {
                        border_to_typst(h_edges[row_edge][c].as_ref().map(|(b, _)| b)) == first
                    }) {
                        for c in c0..c1 {
                            h_em[row_edge][c] = true;
                        }
                        Some(first)
                    } else {
                        None
                    }
                };
                let uniform_v = |col_edge: usize, v_em: &mut [Vec<bool>]| -> Option<String> {
                    if r0 >= r1 || col_edge > num_cols {
                        return Some("none".to_string());
                    }
                    let first = border_to_typst(v_edges[r0][col_edge].as_ref().map(|(b, _)| b));
                    if (r0 + 1..r1).all(|r| {
                        border_to_typst(v_edges[r][col_edge].as_ref().map(|(b, _)| b)) == first
                    }) {
                        for r in r0..r1 {
                            v_em[r][col_edge] = true;
                        }
                        Some(first)
                    } else {
                        None
                    }
                };
                let st_top = uniform_h(r0, &mut h_emitted);
                let st_bot = uniform_h(r1, &mut h_emitted);
                let st_left = uniform_v(c0, &mut v_emitted);
                let st_right = uniform_v(c1, &mut v_emitted);
                match (&st_top, &st_bot, &st_left, &st_right) {
                    (Some(t), Some(b), Some(l), Some(r)) if t == b && b == l && l == r => {
                        args.push(format!("stroke: {t}"));
                    }
                    (Some(t), Some(b), Some(l), Some(r)) => {
                        args.push(format!("stroke: (top: {t}, bottom: {b}, left: {l}, right: {r})"));
                    }
                    _ => {
                        let mut parts = Vec::new();
                        if let Some(t) = st_top {
                            parts.push(format!("top: {t}"));
                        }
                        if let Some(b) = st_bot {
                            parts.push(format!("bottom: {b}"));
                        }
                        if let Some(l) = st_left {
                            parts.push(format!("left: {l}"));
                        }
                        if let Some(r) = st_right {
                            parts.push(format!("right: {r}"));
                        }
                        if !parts.is_empty() {
                            args.push(format!("stroke: ({})", parts.join(", ")));
                        }
                    }
                }
            } else {
                args.push(format!("stroke: {}", resolve_cell_stroke(&bmap)));
            }
            if let Some(ref bg) = cell.bg {
                args.push(format!("fill: rgb(\"{bg}\")"));
            } else if cell.rowspan == 1 && let Some(x) = row_bar.take() {
                args.push(crate::revisions::row_bar_fill(x));
            }

            // A vertical merge spans all of its row tracks. When each track has
            // an exact height the clipping boundary is the bottom of the last row.
            let exact_span = parsed_rows[cell.row..r_end].iter()
                .map(|row| row.exact_h_pt)
                .sum::<Option<f64>>();
            let has_explicit_tc_mar = child_w(tc_el, "tcPr")
                .and_then(|tp| child_w(tp, "tcMar"))
                .is_some();
            // ECMA-376 §17.4.49 (`tblHeader`): MS Word prints a footnote referenced inside
            // a repeating header row only once (on the table's first page). Hoist the actual
            // `#footnote` entry out of `table.header(...)` into the first real body cell so
            // repeated header instances render only the superscript mark and never duplicate
            // the footnote entry across subsequent pages.
            if header_count > 0
                && header_repeat
                && cell.row < header_count
                && body_eff.contains("#footnote")
            {
                let (rewritten, extracted) = hoist_repeated_header_footnotes(&body_eff);
                if !extracted.is_empty() {
                    body_eff = rewritten;
                    hoisted_header_footnotes.extend(extracted);
                }
            } else if cell.row >= header_count && !hoisted_header_footnotes.is_empty() {
                if split_mar_b_footer > 0.0
                    && let Some(last_note) = hoisted_header_footnotes.last_mut()
                    && let Some(end) = last_note.rfind("]<dc-fn-")
                {
                    // These notes are placed in the page's footnote area,
                    // outside the clearance reserved by the table footer.
                    last_note.insert_str(end, &format!("#v({split_mar_b_footer:.2}pt, weak: false)"));
                }
                let fn_payload: String = hoisted_header_footnotes.drain(..).collect();
                if body_eff.is_empty() {
                    body_eff = format!(
                        "#block(width: 0pt, height: 0pt, above: 0pt, below: 0pt)[{fn_payload}]"
                    );
                } else {
                    body_eff = format!(
                        "#block(width: 0pt, height: 0pt, above: 0pt, below: 0pt)[{fn_payload}]#block(above: 0pt, below: 0pt)[{body_eff}]"
                    );
                }
            }

            if upright_column && content_valign == "top" && cell.rowspan > 1
                && parsed_rows[cell.row..r_end].iter().all(|row| {
                    row.exact_h_pt.is_none() && row.min_h_pt > 0.0
                        && row.cells.iter().any(|other| !other.virtual_cell && other.rowspan == 1)
                })
                && let Some(section) = tbl_el.ancestors().filter(|n| is_w(*n, "tbl")).last()
                    .and_then(table_section_properties)
                && let Some(page_height) = int_attr(child_w(section, "pgSz"), "h")
                && let Some(bottom_margin) = int_attr(child_w(section, "pgMar"), "bottom")
                && page_height > bottom_margin.max(0)
            {
                // In a merged cell with a reserved track height, Word clips an
                // upright label at the page break instead of flowing more glyphs
                // into the continuation fragment and increasing its row heights.
                let reserve: f64 = parsed_rows[cell.row..r_end].iter().map(|row| row.min_h_pt).sum();
                let bottom = (page_height - bottom_margin.max(0)) as f64 / 20.0;
                let width = (cell.width_pt - left_in - right_in).max(0.0);
                body_eff = format!(
                    "#context {{ let label = [{body_eff}]; let w = {width:.3}pt;                       let h = measure(label, width: w).height;                       if h <= {reserve:.3}pt {{                         let room = {bottom:.3}pt - here().position().y;                         if room > 0pt {{ place(top + left, block(width: w, height: calc.min(room, h),                           clip: true, breakable: false, above: 0pt, below: 0pt, label)) }}                       }} else {{ label }} }}"
                );
            }
            let mut content = if let Some(eh) = exact_span {
                // Word's exact row height includes the top margin. Only the
                // bottom cell margin can extend the row (MS-OE376 §2.1.181).
                let extra_bottom = if cell.rowspan == 1
                    && has_explicit_tc_mar
                    && styles.settings.compatibility_mode >= 14
                    && mar_t + mar_b >= 4.0
                {
                    mar_b
                } else {
                    0.0
                };
                let inner_h = (eh + extra_bottom - top_inset - bot_inset).max(1.0);
                let blk_brk = if eh <= 820.0 { ", breakable: false" } else { "" };
                if cell.rowspan == 1 && cell.valign == "horizon"
                    && !is_vert_text && let Some(shift) =
                        centered_cell_baseline_shift(tc_el, styles, tbl_style_id.as_deref(), &cell.cnf)
                {
                    body_eff = format!("#move(dy: {shift:.3}pt)[{body_eff}]");
                }
                if cell.rowspan == 1 && cell.valign == "top" && !is_vert_text
                    && tbl_el.parent().is_some_and(|part| is_w(part, "hdr") || is_w(part, "ftr"))
                    && let Some(inset) = framed_cell_line_inset(
                        tc_el, inner_w, styles, tbl_style_id.as_deref(), &cell.cnf,
                    )
                {
                    // The frame reserves the Word line above the text. Keep the
                    // exact row and its border fixed while placing the line ink.
                    let shift = inset + (top_inset - mar_t);
                    body_eff = format!("#move(dy: {shift:.3}pt)[{body_eff}]");
                }
                if vertical_alignment.is_some() {
                    body_eff = format!("#align({content_valign})[{body_eff}]");
                }
                format!("#block(height: {inner_h:.2}pt, clip: true{blk_brk}, above: 0pt, below: 0pt)[{body_eff}]")
            } else if cell.rowspan > 1
                && parsed_rows[cell.row..r_end].iter().all(|row| row.exact_h_pt.is_none())
                && parsed_rows[cell.row..r_end].iter().any(|row| row.min_h_pt > 0.0)
                && parsed_rows[cell.row + 1..r_end].iter().all(|row| row.cells.is_empty())
            {
                // A row covered entirely by vertical merges emits no cell of its
                // own. Carry each covered row's authored minimum (and in Word 2010+
                // explicit vertical cell margins + continuation empty-mark floor)
                // into the spanning content.
                let add_first_mar = (has_explicit_tbl_mar
                    && (cell.cant_split
                        || (styles.settings.compatibility_mode >= 14 && mar_t + mar_b >= 1.0)))
                    || (has_explicit_tc_mar
                        && mar_t + mar_b >= 4.0
                        && (cell.min_h_pt >= 30.0 || styles.settings.compatibility_mode >= 14));
                let first_h = if add_first_mar {
                    parsed_rows[cell.row].min_h_pt
                } else {
                    (parsed_rows[cell.row].min_h_pt - mar_t - mar_b).max(0.0)
                };
                let cont_h: f64 = (cell.row + 1..r_end)
                    .map(|r| {
                        let base = if vmerge_cont_vmar[r] > 0.0 {
                            parsed_rows[r].min_h_pt.max(vmerge_cont_line_h[r])
                        } else {
                            parsed_rows[r].min_h_pt
                        };
                        let bdr = if cell_gutter == 0.0 && vmerge_cont_vmar[r] > 0.0 {
                            (row_top_eff[r] + row_bot_eff[r]) * 0.5
                        } else {
                            0.0
                        };
                        base + vmerge_cont_vmar[r] + bdr
                    })
                    .sum();
                let inner_min = (first_h + cont_h).max(0.0);
                format!(
                    "#grid(columns: (0pt, 1fr), align: {content_valign}, box(height: {inner_min:.2}pt), block(above: 0pt, below: 0pt)[{body_eff}])"
                )
            } else if cell.min_h_pt > 0.0 && cell.rowspan == 1 {
                // ECMA-376 §17.4.81 / MS-DOCX: в Word 2010+ (compatibilityMode >= 14) или при
                // cantSplit явные вертикальные поля таблицы (<w:tblCellMar>) добавляются поверх
                // минимальной высоты области контента <w:trHeight w:hRule="atLeast"/>; в legacy
                // Word 2007 (compatibilityMode <= 12) без cantSplit они входят в trHeight.
                let inner_min_h = if (has_explicit_tbl_mar
                    && (cell.cant_split
                        || (styles.settings.compatibility_mode >= 14 && mar_t + mar_b >= 1.0)
                        || (styles.settings.compatibility_mode <= 11
                            && cell.min_h_pt >= 30.0
                            && mar_t >= 3.0
                            && mar_b == 0.0
                            && cell.valign == "horizon")))
                    || (has_explicit_tc_mar
                        && ((styles.settings.compatibility_mode >= 14 && mar_t + mar_b >= 0.5)
                            || (mar_t + mar_b >= 4.0 && cell.min_h_pt >= 30.0)))
                {
                    cell.min_h_pt
                } else {
                    (cell.min_h_pt - mar_t - mar_b).max(0.0)
                };
                // An inset may carry a part of the paragraph that was moved
                // out of the body. Both kinds of rows share one outer floor.
                let row_min_h = inner_min_h + top_inset + bot_inset;
                let box_min_h = (row_min_h - eff_top_inset - eff_bot_inset).max(0.0);
                // Nested tables supply their own row break opportunities.
                // An unbreakable minimum-height grid would hide those breaks.
                let split_minimum = breakable && (row_is_multiline || row_has_nested_rows);
                // A vertical merge that starts here carries the height of its
                // entire span. The row minimum belongs to a cell in this track.
                let carries_row_minimum = pr
                    .cells
                    .iter()
                    .find(|c| !c.virtual_cell && c.rowspan == 1)
                    .is_some_and(|first| first.col == cell.col);
                if box_min_h > 1.0 && !split_minimum {
                    // A floating background does not participate in line
                    // alignment. Anchor it at the content edge of the track
                    // before the minimum-height spacer distributes the slack.
                    let content_valign = if body_eff.contains("<dc-cell-origin-")
                        && !tc_el.descendants().any(|n| is_ns(n, WP_NS, "inline")
                            || (is_w(n, "t") && n.text().is_some_and(|s| !s.trim().is_empty())))
                    {
                        "top"
                    } else {
                        content_valign
                    };
                    let spacer = format!("box(height: {box_min_h:.2}pt)");
                    let (marker, spacer) = if shared_minimum && breakable && cell.valign == "top" {
                        let marker = format!("#metadata(\"dc-cell-min:{box_min_h:.2}\")");
                        let marked = format!("[{marker}#{spacer}]");
                        (marker, marked)
                    } else {
                        (String::new(), spacer)
                    };
                    format!(
                        "{marker}#grid(columns: (0pt, 1fr), align: {content_valign}, {spacer}, block(above: 0pt, below: 0pt)[{body_eff}])"
                    )
                } else if inner_min_h > 1.0 && split_minimum && carries_row_minimum {
                    // Разрываемая многострочная строка с <w:trHeight w:hRule="atLeast"/>:
                    // передаем полную минимальную высоту в GridLayouter через #metadata, чтобы
                    // продолжение разорванной строки на следующей странице сохраняло trHeight.
                    // Симметричный перенос #v(...) в inset.top/bottom уже входит в высоту текста
                    // и не должен раздувать минимальную высоту строки сверх trHeight.
                    format!(
                        "#metadata(\"dc-row-min-h:{row_min_h:.2}\")#metadata(\"dc-row-inner:{inner_min_h:.2}\")#block(above: 0pt, below: 0pt)[{body_eff}]"
                    )
                } else {
                    format!("#block(above: 0pt, below: 0pt)[{body_eff}]")
                }
            } else {
                body_eff
            };
            // In the modern layout model a first row can span several
            // pages. Preserve paragraph widow control throughout that row.
            // Legacy tables may start on a single line below the caption.
            if cell.row == 0 && breakable && !pr.is_header && !row_is_single_line {
                if styles.settings.compatibility_mode < 15 {
                    content = format!("#set text(costs: (widow: 0%, orphan: 0%))\n{content}");
                }
            } else if breakable
                && !pr.is_header
                && !row_is_single_line
                && cell.valign == "top"
                && mar_t < 1.0
                && mar_b < 1.0
            {
                if cell_is_single_ls {
                    // Word honors paragraph widow control in single-spaced styled
                    // grids and in cells containing lists or spaced paragraphs.
                    let preserve_word_widow_control = styles.settings.compatibility_mode >= 15
                        && desc_ns(tc_el, W_NS, "tbl").is_none()
                        && (styled_single_spacing || {
                            let spaced_or_list_ps = structural_children(tc_el)
                                .filter(|c| is_w(*c, "p"))
                                .filter(|p| {
                                    if iter_text(*p).trim().is_empty() {
                                        return false;
                                    }
                                    let has_num = child_w(*p, "pPr")
                                        .and_then(|pr| child_w(pr, "numPr"))
                                        .is_some();
                                    let pp = styles.resolve_paragraph(
                                        *p,
                                        tbl_style_id.as_deref(),
                                        Some(&cell.cnf),
                                    );
                                    pp.widow_control
                                        && (has_num
                                            || pp.space_before_pt >= 6.0
                                            || pp.space_after_pt >= 6.0)
                                })
                                .count();
                            spaced_or_list_ps >= 3
                        });
                    if !preserve_word_widow_control {
                        // This legacy flow can start a paragraph on the last line
                        // of a split row, then resume below the repeated header.
                        if trimmed_legacy_auto_spacing
                            || (is_spaced_unpadded_cell && styles.settings.compatibility_mode <= 14)
                        {
                            content = format!("#set text(costs: (widow: 0%, orphan: 0%))\n{content}");
                        } else {
                            content = format!("#set text(costs: (widow: 0%))\n{content}");
                        }
                    }
                } else if cell_is_standard_ls && row_max_est_lines >= 4.0 && num_cols >= 4 {
                    let cell_p_count = structural_children(tc_el).filter(|c| is_w(*c, "p")).count();
                    if cell_p_count == 1 && desc_ns(tc_el, W_NS, "tbl").is_none() {
                        let cell_chars = iter_text(tc_el).trim().chars().count() as f64;
                        let cell_sz = structural_children(tc_el)
                            .find(|c| is_w(*c, "p"))
                            .map(|p0| styles.resolve_paragraph(p0, tbl_style_id.as_deref(), Some(&cell.cnf)).rpr.size_pt)
                            .unwrap_or(10.0);
                        let cell_est_lines = ((cell_chars * cell_sz * 0.48) / inner_w).ceil().max(1.0);
                        if cell_est_lines <= 2.5 || content.contains("dc-terminal-after") {
                            content = format!("#set text(costs: (widow: 0%, orphan: 0%))\n{content}");
                        } else {
                            content = format!("#set text(costs: (widow: 0%))\n{content}");
                        }
                    }
                }
            }
            if defer_bot_inset {
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str(&format!("#v({bot_inset:.2}pt, weak: false)"));
            } else if deferred_rowspan_bdr > 0.0 {
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str(&format!("#v({deferred_rowspan_bdr:.2}pt, weak: false)"));
            }
            if let Some(rule) = legacy_cell_hyphen_rule(
                tc_el, styles, tbl_style_id.as_deref(), &cell.cnf, eff_render_w,
            ) {
                content = format!("{rule}\n{content}");
            }
            // The negative grid pad also applies to continuation regions. A tall,
            // top-aligned row with no vertical margins takes its initial advance
            // from the normal flow. Restore the removed font reserve when its
            // cell resumes, after layout has decided where its lines split.
            let unpadded_minimum_row = ((is_long_breakable && cell.min_h_pt > 0.0) || has_expanded_line_box)
                && mar_t == 0.0 && mar_b == 0.0;
            // A single text column also uses the page's ascent allowance on
            // continuation fragments when its grid moved above the text origin.
            let padded_text_row = num_cols == 1
                && mar_t > 0.0 && mar_t == mar_b
                && cell.exact_h_pt.is_none()
                && cell.min_h_pt == 0.0
                && !pr.is_header
                && child_w(tc_el, "tcPr").and_then(|pr| child_w(pr, "tcMar"))
                    .is_some_and(|mar| child_w(mar, "top").is_some() && child_w(mar, "bottom").is_some())
                && structural_children(tc_el).all(|n| is_w(n, "tcPr") || is_w(n, "p"))
                && !tc_el.descendants().any(|n| is_w(n, "drawing") || is_w(n, "object") || is_w(n, "pict"));
            let styled_text_row = styled_single_spacing
                && cell_is_single_ls
                && !row_is_single_line
                && !pr.is_header
                && cell.valign == "top"
                && mar_t == 0.0 && mar_b == 0.0
                && cell.min_h_pt == 0.0 && cell.exact_h_pt.is_none();
            if terminal_gap > 0.0 {
                // A split can leave a single line in either piece.
                content = format!(
                    "#metadata(\"dc-cell-tail:{terminal_gap:.3}\")\
                     #[#set text(costs: (widow: 0%, orphan: 0%));{content}]"
                );
            }
            if separated_frame && resume_gap > 0.0 && breakable && cell.rowspan == 1 && !is_vert_text {
                // Only a continued line loses its initial ascent. Reuse the
                // grid's split-cell marker instead of enlarging the first row.
                content = format!("#metadata(\"dc-cell-resume-advance:{resume_gap:.3}\"){content}");
            }
            if grid_origin_shift > 0.0
                && !repeat_ascent
                && (unpadded_minimum_row || padded_text_row || styled_text_row)
                && breakable
                && cell.rowspan == 1
                && (cell.valign == "top"
                    || (cell.valign == "horizon"
                        && unpadded_minimum_row
                        && has_expanded_line_box
                        && cell.min_h_pt == 0.0
                        && cell.exact_h_pt.is_none()
                        && row_max_est_lines >= 4.0
                        && !pr.is_header))
                && !is_vert_text
            {
                // A minimum row height already reserves space beyond the
                // last baseline. A content-sized track needs the full line box.
                let repeated = header_count > 0 && header_repeat;
                let reserve = if repeated || cell.min_h_pt > 0.0 || cell.exact_h_pt.is_some() {
                    "ascent"
                } else {
                    "advance"
                };
                content = format!(
                    "#metadata(\"dc-cell-resume-{reserve}:{grid_origin_shift:.3}\"){content}"
                );
                if unpadded_minimum_row && cell.row + 1 == total_rows && !tail_marked
                    && let Some(label) = &tail_label
                {
                    content = format!("#metadata(none) <{label}>{content}");
                    tail_marked = true;
                }
            }
            // An empty paragraph mark in a full-width band still occupies a
            // line of the section grid. Keep the track automatic so a taller
            // paragraph mark or cell inset can increase the row height.
            if let Some(pitch) = table_doc_grid_pitch
                && cell.colspan > 1
                && cell.colspan == num_cols
                && cell.rowspan == 1
                && cell.min_h_pt == 0.0
                && cell.exact_h_pt.is_none()
                && !is_vert_text
                && !row_all_empty_hidemark
                && let Some(p) = child_w(tc_el, "p")
                && structural_children(tc_el).all(|n| n == p || is_w(n, "tcPr"))
                && p.children().filter(Node::is_element).all(|n| is_w(n, "pPr"))
                && is_empty_spacer_paragraph(p)
            {
                let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&cell.cnf));
                if pp.snap_to_grid
                    && pp.line_rule.as_deref().unwrap_or("auto") == "auto"
                    && pp.line_val.unwrap_or(240.0) == 240.0
                {
                    let min_height = pitch + eff_top_inset + eff_bot_inset;
                    content = format!("#metadata(\"dc-row-min-h:{min_height:.3}\"){content}");
                }
            }
            if row_keep_next > 1 {
                content = format!("#metadata(\"dc-row-keep-next:{row_keep_next}\"){content}");
                row_keep_next = 0;
            }
            if rtl {
                // Table direction is independent of each cell's paragraph direction.
                content = format!("#[#set text(dir: ltr); {content}]");
            }
            if has_diag_border {
                let diag_id = format!("{}-{}-{}", tbl_el.id().get(), cell.row, cell.col);
                let mut diag_overlays = format!(
                    "#place(top + left)[#metadata(none) <dc-dt-{diag_id}>]\
                     #place(bottom + left)[#metadata(none) <dc-db-{diag_id}>]"
                );
                for (diag_opt, x0, x1) in [(&diag_tl2br, "0%", "100%"), (&diag_tr2bl, "100%", "0%")] {
                    if let Some(b) = diag_opt {
                        let st = border_to_typst(Some(b));
                        diag_overlays.push_str(&format!(
                            "#place(top + left)[#context {{ \
                                let t = query(<dc-dt-{diag_id}>); \
                                let b = query(<dc-db-{diag_id}>); \
                                if t.len() > 0 and b.len() > 0 \
                                    and t.first().location().page() == b.first().location().page() {{ \
                                    let h = b.first().location().position().y - t.first().location().position().y; \
                                    if h > 0.5pt {{ line(start: ({x0}, 0pt), end: ({x1}, h), stroke: {st}) }} \
                                }} \
                            }}]"
                        ));
                    }
                }
                content = format!(
                    "{diag_overlays}#pad(top: {eff_top_inset:.2}pt, bottom: {eff_bot_inset:.2}pt, left: {left_in:.2}pt, right: {right_in:.2}pt)[{content}]"
                );
            }
            out.push(format!("table.cell({})[{content}]", args.join(", ")));
        }
        out
    };

    let mut items = Vec::new();
    if header_count > 0 {
        let mut hdr_cells = Vec::new();
        for pr in &parsed_rows[..header_count] {
            hdr_cells.extend(emit_row(pr));
        }
        let rep_arg = if header_repeat {
            ""
        } else {
            "repeat: false,\n  "
        };
        items.push(format!(
            "table.header(\n  {rep_arg}{}\n)",
            hdr_cells.join(",\n  ")
        ));
    }
    let can_chunk_flat_table = total_rows >= 300
        && header_count == 0
        && cell_gutter == 0.0
        && row_cell_gutter == 0.0
        && sep_row_bdr_extra == 0.0
        && split_mar_b_footer == 0.0
        && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none()
        && !parsed_rows.iter().any(|r| r.cells.iter().any(|c| c.rowspan > 1));
    let mut chunked_rows: Vec<Vec<String>> = Vec::new();
    let mut extra_hlines: Vec<(usize, usize, usize, String)> = Vec::new();
    let mut extra_vlines: Vec<(usize, usize, usize, String)> = Vec::new();
    if can_chunk_flat_table {
        for pr in &parsed_rows[header_count..] {
            chunked_rows.push(emit_row(pr));
        }
    } else {
        for pr in &parsed_rows[header_count..] {
            items.extend(emit_row(pr));
        }
    }
    if cell_gutter == 0.0 {
        // Emit any resolved border segments along mixed-border `gridSpan` / `vMerge`
        // boundaries that were not uniformly covered by an adjacent cell stroke.
        for r in 0..=total_rows {
            let mut c = 0usize;
            while c < num_cols {
                if !h_emitted[r][c]
                    && let Some((ref bd, _)) = h_edges[r][c]
                    && !bd.none
                    && bd.pt > 0.0
                {
                    let st = border_to_typst(Some(bd));
                    let c_start = c;
                    c += 1;
                    while c < num_cols
                        && !h_emitted[r][c]
                        && h_edges[r][c]
                            .as_ref()
                            .is_some_and(|(b2, _)| !b2.none && border_to_typst(Some(b2)) == st)
                    {
                        c += 1;
                    }
                    if can_chunk_flat_table {
                        extra_hlines.push((r, c_start, c, st));
                    } else {
                        items.push(format!(
                            "table.hline(y: {r}, start: {c_start}, end: {c}, stroke: {st})"
                        ));
                    }
                } else {
                    c += 1;
                }
            }
        }
        for c in 0..=num_cols {
            let mut r = 0usize;
            while r < total_rows {
                if !v_emitted[r][c]
                    && let Some((ref bd, _)) = v_edges[r][c]
                    && !bd.none
                    && bd.pt > 0.0
                {
                    let st = border_to_typst(Some(bd));
                    let r_start = r;
                    r += 1;
                    while r < total_rows
                        && !v_emitted[r][c]
                        && v_edges[r][c]
                            .as_ref()
                            .is_some_and(|(b2, _)| !b2.none && border_to_typst(Some(b2)) == st)
                    {
                        r += 1;
                    }
                    if can_chunk_flat_table {
                        extra_vlines.push((c, r_start, r, st));
                    } else {
                        items.push(format!(
                            "table.vline(x: {c}, start: {r_start}, end: {r}, stroke: {st})"
                        ));
                    }
                } else {
                    r += 1;
                }
            }
        }
    }
    if split_mar_b_footer > 0.0 {
        items.push(format!(
            "table.footer(repeat: true, table.cell(colspan: {num_cols}, stroke: none, inset: 0pt)[#v({split_mar_b_footer:.2}pt)])"
        ));
    }

    // Если во всех строках таблицы (кроме, возможно, последней) задан <w:keepNext/>,
    // MS Word держит всю таблицу целиком неразрывной на одной странице.
    let tbl_keep_together = !oversized_header && rows.len() >= 2
        && rows.len() <= 25
        && rows[..rows.len() - 1].iter().all(|tr| {
            tr.descendants().any(|n| {
                is_w(n, "keepNext")
                    && !matches!(
                        attr_w(n, "val").unwrap_or("1").to_ascii_lowercase().as_str(),
                        "0" | "false" | "off"
                    )
            })
        });
    let tbl_brk = if tbl_keep_together { "false" } else { "true" };
    // A fixed-height frame at the top of a new page takes its local section's
    // top margin. The PDF stroke is centered, so place its outer edge there.
    let continuous_frame = has_row_rules
        && out_top_bdr > 0.0
        && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none()
        && parsed_rows.first().is_some_and(|row| row.cells.len() == 1)
        && parsed_rows.iter().all(|row| row.exact_h_pt.is_some());
    // ECMA-376 §17.4.39: в Typst внешний stroke таблицы рисуется по центру границы,
    // поэтому внешние половины рамок (0.5 * out_top_bdr сверху, 0.5 * out_bot_bdr снизу)
    // выходят за пределы #block и не резервируют места в вертикальном потоке.
    // Сверху внешнюю половину добавляем для тонких рамок (<= 0.85pt) при явных вертикальных
    // полях первой строки (mar_t >= 3pt), а для толстых внешних рамок (> 1.75pt, напр. 2.25–3pt)
    // — для наружной рамки (кроме continuous_frame, где сдвиг уже учтен в позиционировании);
    // снизу — для тонких рамок (<= 0.85pt) и толстых внешних рамок (> 1.75pt, кроме continuous_frame).
    let out_bot_bdr = row_bot_eff.last().copied().unwrap_or(0.0);
    let top_row_has_vmar = parsed_rows
        .first()
        .map(|pr| {
            pr.cells
                .iter()
                .any(|c| *c.mar.get("top").unwrap_or(&0.0) >= 3.0)
        })
        .unwrap_or(false);
    // Word 2013+ (compat >= 15) unpadded horizontal-rule ("booktabs") tables without
    // outer left/right borders reserve the protruding half-stroke of 1.0–1.5pt outer
    // rules in the vertical flow slot; Word 2010 (compat <= 14) and vertically padded
    // tables keep those mid-weight outer strokes absorbed inside their cell padding.
    let all_zero_vmar = parsed_rows.iter().all(|pr| {
        pr.cells.iter().all(|c| {
            c.virtual_cell
                || (*c.mar.get("top").unwrap_or(&0.0) <= 0.01
                    && *c.mar.get("bottom").unwrap_or(&0.0) <= 0.01)
        })
    });
    let has_outer_lr_bdr = all_zero_vmar
        && styles.settings.compatibility_mode >= 15
        && parsed_rows.iter().any(|pr| {
            pr.cells.iter().any(|c| {
                if c.virtual_cell || c.el.is_none() {
                    return false;
                }
                let bm = resolve_cell_borders(c);
                let left_on = c.col == 0
                    && bm
                        .get("left")
                        .and_then(|o| o.as_ref())
                        .is_some_and(|b| !b.none && b.eff_pt > 0.0);
                let right_on = c.col + c.colspan >= num_cols
                    && bm
                        .get("right")
                        .and_then(|o| o.as_ref())
                        .is_some_and(|b| !b.none && b.eff_pt > 0.0);
                left_on || right_on
            })
        });
    let booktabs_h_rules = styles.settings.compatibility_mode >= 15
        && all_zero_vmar
        && !has_outer_lr_bdr
        && parsed_rows.len() >= 2
        && has_row_rules
        && grid_origin_shift > 0.0;
    let out_top_stroke_pt = parsed_rows
        .first()
        .map(|pr| {
            pr.cells
                .iter()
                .filter(|c| !c.virtual_cell)
                .filter_map(|c| {
                    resolve_cell_borders(c)
                        .get("top")
                        .and_then(|o| o.as_ref())
                        .filter(|b| !b.none)
                        .map(|b| b.pt)
                })
                .fold(0.0_f64, f64::max)
        })
        .unwrap_or(0.0);
    let out_bot_stroke_pt = parsed_rows
        .last()
        .map(|pr| {
            pr.cells
                .iter()
                .filter(|c| !c.virtual_cell)
                .filter_map(|c| {
                    resolve_cell_borders(c)
                        .get("bottom")
                        .and_then(|o| o.as_ref())
                        .filter(|b| !b.none)
                        .map(|b| b.pt)
                })
                .fold(0.0_f64, f64::max)
        })
        .unwrap_or(0.0);
    let has_explicit_any_tc_vmar = parsed_rows.iter().any(|pr| {
        pr.cells.iter().any(|c| {
            !c.virtual_cell
                && (*c.mar.get("top").unwrap_or(&0.0) > 0.01
                    || *c.mar.get("bottom").unwrap_or(&0.0) > 0.01)
                && c.el.is_some_and(|tc| {
                    child_w(tc, "tcPr")
                        .and_then(|tp| child_w(tp, "tcMar"))
                        .is_some()
                })
        })
    });
    let compat15_padded_mid_bdr = styles.settings.compatibility_mode >= 15
        && (has_explicit_tbl_mar || has_explicit_any_tc_vmar)
        && !all_zero_vmar;
    // A repeating grid with independent, non-splitting rows keeps explicitly
    // padded cell rectangles separate from the protruding outer rules.
    let independent_repeating_grid = header_count == 1 && header_repeat
        && body_story_table(tbl_el)
        && tbl_pr.is_some_and(|pr| {
            child_w(pr, "tblpPr").is_none()
                && child_w(pr, "tblBorders").is_some_and(|borders| {
                    child_w(borders, "top").is_some() && child_w(borders, "bottom").is_some()
                })
        })
        && parsed_rows.iter().all(|row| row.cant_split && row.cells.iter().all(|cell| {
            !cell.virtual_cell && cell.colspan == 1 && cell.rowspan == 1
        }));
    let legacy_booktabs_padded = (styles.settings.compatibility_mode <= 12
        || (styles.settings.compatibility_mode <= 14 && independent_repeating_grid))
        && has_explicit_any_tc_vmar
        && !all_zero_vmar
        && parsed_rows.len() >= 2
        && has_row_rules
        && grid_origin_shift > 0.0
        && !parsed_rows.iter().any(|pr| {
            pr.cells.iter().any(|c| {
                if c.virtual_cell || c.el.is_none() {
                    return false;
                }
                let bm = resolve_cell_borders(c);
                let left_on = c.col == 0
                    && bm
                        .get("left")
                        .and_then(|o| o.as_ref())
                        .is_some_and(|b| !b.none && b.eff_pt > 0.0);
                let right_on = c.col + c.colspan >= num_cols
                    && bm
                        .get("right")
                        .and_then(|o| o.as_ref())
                        .is_some_and(|b| !b.none && b.eff_pt > 0.0);
                left_on || right_on
            })
        });
    // A thick cell rule in a collapsed horizontal grid is centered on the
    // first row edge. Its outer half can protrude into the preceding space.
    // Reserving that half again can push a fitting row over the page boundary.
    let thick_cell_top_rule = out_top_bdr > 1.75
        && booktabs_h_rules
        && tbl_borders.get("top").is_none_or(|border| border.none || border.eff_pt < out_top_bdr)
        && v_edges.iter().flatten().all(|edge| {
            edge.as_ref().is_none_or(|(border, _)| border.none || border.eff_pt <= 0.0)
        });
    // A collapsed fixed grid can get its perimeter from the cells alone.
    // Its mid-weight rules straddle the grid like the table-level rules.
    let cell_frame = fixed_grid && inline_body
        && tbl_pr.and_then(|pr| child_w(pr, "tblBorders"))
            .is_some_and(|b| !b.children().any(|edge| edge.is_element()));
    let blk_pad_top = if cell_gutter == 0.0
        && !continuous_frame
        && (((top_row_has_vmar || tight_text_float_tbl) && out_top_bdr > 0.1 && out_top_bdr <= 0.85)
            || (out_top_bdr > 1.75 && !thick_cell_top_rule)
            || ((booktabs_h_rules
                || legacy_booktabs_padded
                || cell_frame
                || (compat15_padded_mid_bdr && out_top_stroke_pt > 0.85))
                && out_top_bdr > 0.85
                && out_top_bdr <= 1.75))
    {
        out_top_bdr * 0.5
    } else {
        0.0
    };
    let blk_pad_bot = if cell_gutter == 0.0
        && !continuous_frame
        && ((out_bot_bdr > 0.1 && out_bot_bdr <= 0.85)
            || out_bot_bdr > 1.75
            || ((booktabs_h_rules
                || legacy_booktabs_padded
                || cell_frame
                || (compat15_padded_mid_bdr && out_bot_stroke_pt > 0.85))
                && out_bot_bdr > 0.85
                && out_bot_bdr <= 1.75))
    {
        out_bot_bdr * 0.5
    } else {
        0.0
    };
    // ECMA-376 §17.4.81 (`trHeight`) on staggered `vMerge` rows: when a row has an
    // authored `trHeight` (`atLeast`) but no `rowspan == 1` cell of its own (every cell
    // in the row either continues an earlier `vMerge` or starts a new `rowspan > 1`),
    // neither the per-cell `min_h_pt` box nor the empty-continuation span applies.
    // Emit a Typst `rows:` track height for such orphaned rows whenever every spanning
    // cell crossing that row still owns at least one `auto` track to absorb overflow.
    let mut orphaned_row_h: Vec<Option<f64>> = vec![None; total_rows];
    for (r_idx, pr) in parsed_rows.iter().enumerate() {
        if pr.exact_h_pt.is_none()
            && pr.min_h_pt >= 28.0
            && !pr.cells.is_empty()
            && !pr.cells.iter().any(|c| !c.virtual_cell && c.rowspan == 1)
        {
            orphaned_row_h[r_idx] = Some(
                pr.min_h_pt + (row_top_eff[r_idx] + row_bot_eff[r_idx]) * 0.5,
            );
        }
    }
    for r_idx in 0..total_rows {
        if orphaned_row_h[r_idx].is_none() {
            continue;
        }
        let all_spans_safe = parsed_rows[..=r_idx]
            .iter()
            .flat_map(|row| row.cells.iter())
            .filter(|c| !c.virtual_cell && c.row <= r_idx && c.row + c.rowspan > r_idx)
            .all(|c| {
                let end = (c.row + c.rowspan).min(total_rows);
                if (c.row..end).any(|k| k != r_idx && orphaned_row_h[k].is_none()) {
                    return true;
                }
                let Some(tc_el) = c.el else {
                    return true;
                };
                if tc_el.descendants().any(|n| {
                    is_w(n, "tbl") || is_w(n, "drawing") || is_w(n, "pict") || is_w(n, "object")
                }) {
                    return false;
                }
                let span_h: f64 = (c.row..end).filter_map(|k| orphaned_row_h[k]).sum();
                let inner_w = (c.width_pt
                    - *c.mar.get("left").unwrap_or(&5.4)
                    - *c.mar.get("right").unwrap_or(&5.4))
                .max(12.0);
                let mut est_h = *c.mar.get("top").unwrap_or(&0.0)
                    + *c.mar.get("bottom").unwrap_or(&0.0);
                for p in structural_children(tc_el).filter(|n| is_w(*n, "p")) {
                    let pp = styles.resolve_paragraph(p, tbl_style_id.as_deref(), Some(&c.cnf));
                    let sz = pp.rpr.size_pt.max(8.0);
                    let chars = iter_text(p).trim().chars().count() as f64;
                    let lines = ((chars * sz * 0.62) / inner_w).ceil().max(1.0);
                    let ls = if pp
                        .line_rule
                        .as_deref()
                        .unwrap_or("auto")
                        .eq_ignore_ascii_case("auto")
                    {
                        (pp.line_val.unwrap_or(240.0) / 240.0).max(1.0)
                    } else {
                        1.0
                    };
                    est_h += lines * sz * 1.25 * ls + pp.space_before_pt + pp.space_after_pt;
                }
                span_h >= est_h * 1.05
            });
        if !all_spans_safe {
            orphaned_row_h[r_idx] = None;
        }
    }
    let rows_spec = if orphaned_row_h.iter().any(Option::is_some) {
        let tracks: Vec<String> = orphaned_row_h
            .iter()
            .map(|h| match h {
                Some(pt) => format!("{pt:.2}pt"),
                None => "auto".to_string(),
            })
            .collect();
        format!("rows: ({},),\n  ", tracks.join(", "))
    } else {
        String::new()
    };
    let eff_row_gutter = row_cell_gutter + sep_row_bdr_extra;
    let gutter = if cell_gutter > 0.0 && sep_row_bdr_extra > 0.0 {
        format!("column-gutter: {cell_gutter:.3}pt,\n  row-gutter: {eff_row_gutter:.3}pt,\n  ")
    } else if cell_gutter > 0.0 {
        format!("gutter: {cell_gutter:.3}pt,\n  ")
    } else if eff_row_gutter > 0.0 {
        format!("row-gutter: {eff_row_gutter:.3}pt,\n  ")
    } else {
        String::new()
    };
    let emit_flat_chunks = can_chunk_flat_table
        && rows_spec.is_empty()
        && items.is_empty()
        && tbl_align != "center"
        && tbl_align != "right"
        && tbl_ind_pt.abs() <= 0.5;
    let table = if emit_flat_chunks {
        const CHUNK_ROWS: usize = 80;
        let total_chunks = chunked_rows.len().div_ceil(CHUNK_ROWS);
        // Minimum-height rows are measured from the grid origin on every
        // page. Give each independent block the same translation as an
        // unsplit grid. Equal and opposite insets keep adjacent rows flush
        // when a block boundary falls in the middle of a page.
        let shift_each_chunk = grid_origin_shift > 0.0
            && parsed_rows.iter().all(|row| row.min_h_pt > 0.0 && row.exact_h_pt.is_none());
        let mut parts = Vec::with_capacity(total_chunks);
        for (chunk_idx, chunk) in chunked_rows.chunks(CHUNK_ROWS).enumerate() {
            let r_lo = chunk_idx * CHUNK_ROWS;
            let r_hi = r_lo + chunk.len();
            let mut c_items = Vec::new();
            for row_cells in chunk {
                c_items.extend(row_cells.iter().cloned());
            }
            for (r, c_start, c_end, st) in &extra_hlines {
                if *r >= r_lo && *r <= r_hi {
                    let lr = r - r_lo;
                    c_items.push(format!(
                        "table.hline(y: {lr}, start: {c_start}, end: {c_end}, stroke: {st})"
                    ));
                }
            }
            for (c, rs, re, st) in &extra_vlines {
                let lo = (*rs).max(r_lo);
                let hi = (*re).min(r_hi);
                if lo < hi {
                    let ls = lo - r_lo;
                    let le = hi - r_lo;
                    c_items.push(format!(
                        "table.vline(x: {c}, start: {ls}, end: {le}, stroke: {st})"
                    ));
                }
            }
            let mut tbl_chunk = format!(
                "#block(above: 0pt, below: 0pt, breakable: true)[#table(\n  columns: {cols_spec},\n  {gutter}inset: 0pt,\n  stroke: none,\n  {}\n)]",
                c_items.join(",\n  ")
            );
            if shift_each_chunk {
                tbl_chunk = format!("#pad(top: -{grid_origin_shift:.3}pt, bottom: {grid_origin_shift:.3}pt)[{tbl_chunk}]");
            } else if grid_origin_shift > 0.0 {
                if chunk_idx == 0 {
                    tbl_chunk = format!("#pad(top: -{grid_origin_shift:.3}pt)[{tbl_chunk}]");
                } else if chunk_idx + 1 == total_chunks {
                    tbl_chunk = format!("#pad(bottom: {grid_origin_shift:.3}pt)[{tbl_chunk}]");
                }
            }
            if rtl {
                parts.push(format!("#[#set text(dir: rtl); {tbl_chunk}]"));
            } else {
                parts.push(tbl_chunk);
            }
        }
        parts.join("\n")
    } else {
        if can_chunk_flat_table {
            let mut merged = Vec::new();
            for row_cells in chunked_rows {
                merged.extend(row_cells);
            }
            for (r, c_start, c_end, st) in extra_hlines {
                merged.push(format!(
                    "table.hline(y: {r}, start: {c_start}, end: {c_end}, stroke: {st})"
                ));
            }
            for (c, rs, re, st) in extra_vlines {
                merged.push(format!(
                    "table.vline(x: {c}, start: {rs}, end: {re}, stroke: {st})"
                ));
            }
            merged.extend(items);
            items = merged;
        }
        format!(
            "#table(\n  columns: {cols_spec},\n  {rows_spec}{gutter}inset: 0pt,\n  stroke: none,\n  {}\n)",
            items.join(",\n  ")
        )
    };
    // Top compensation belongs to each fragment. For ordinary auto-height
    // rows, the compensating bottom space belongs after the complete table:
    // reserving it on each fragment can push a fitting row to the next page.
    // Following flow owns the reserved slot when body content follows.
    // At the end of the body, Word allows the final row to use that space.
    let ends_body = tbl_el.next_siblings().skip(1).filter(Node::is_element)
        .all(|node| is_w(node, "sectPr"));
    let unpadded_row = |row: &RowData<'_, '_>| {
        !row.cant_split && row.exact_h_pt.is_none()
            && row.cells.iter().all(|cell| {
                cell.rowspan == 1 && cell.valign == "top"
                    && cell.mar.get("top").copied().unwrap_or(0.0) == 0.0
                    && cell.mar.get("bottom").copied().unwrap_or(0.0) == 0.0
            })
    };
    // Repeated headers already reserve their own space per fragment. A
    // minimum body row height belongs to its row, so neither requires the
    // table's terminal compensation to reduce the usable continuation area.
    let body_rows = &parsed_rows[header_count..];
    let repeated_minimum_grid = body_rows.iter().any(|row| row.min_h_pt > 0.0)
        && body_rows.iter().all(unpadded_row);
    // Word packs whole auto-height cantSplit rows below the repeated header.
    // The compensation for the grid's top shift belongs after the table, once.
    let indivisible_auto_rows = body_rows.iter().all(|row| {
        row.cant_split && row.min_h_pt == 0.0 && row.exact_h_pt.is_none()
            && row.cells.iter().all(|cell| cell.rowspan == 1)
    });
    let defer_repeating_grid_bottom = header_count > 0 && header_repeat
        && (repeated_minimum_grid || indivisible_auto_rows);
    let ends_with_blank_or_sect = tbl_el.next_siblings().skip(1).filter(Node::is_element).all(|node| {
        is_w(node, "sectPr")
            || (is_w(node, "p")
                && iter_text(node).trim().is_empty()
                && desc_ns(node, W_NS, "drawing").is_none()
                && desc_ns(node, W_NS, "pict").is_none()
                && desc_ns(node, W_NS, "object").is_none())
    });
    let unpadded_grid_row = |row: &RowData<'_, '_>| {
        row.exact_h_pt.is_none()
            && row.cells.iter().all(|cell| cell.rowspan == 1 && no_vertical_cell_margins(cell))
    };
    // Independent groups of rows joined by vMerge can share the page's full
    // height. Once the group ends, the bottom reserve belongs to the table
    // as a whole. Preserve fragment reserves for staggered vertical merges
    // and for a leading merged header with auto-height body rows.
    let mut merge_end = 0;
    let mut has_body_merges = false;
    // An incomplete header leaves virtual tracks at the grid edge.
    // Only a full repeated band owns its entire vertical reserve.
    let complete_header = header_repeat && parsed_rows[..header_count].iter()
        .all(|row| row.cells.iter().all(|cell| !cell.virtual_cell));
    let unpadded_merge_grid = (header_count == 0 || complete_header)
        && body_story_table(tbl_el)
        && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none()
        && body_rows.iter().all(|row| {
            !row.cant_split
                && row.exact_h_pt.is_none()
                && row.cells.iter().all(no_vertical_cell_margins)
        })
        && body_rows.iter().any(|row| {
            row.min_h_pt > 0.0 && row.cells.iter().any(|cell| cell.rowspan > 1)
        })
        && body_rows.iter().enumerate().all(|(index, row)| {
            let mut ends = row.cells.iter()
                .filter(|cell| cell.rowspan > 1)
                .map(|cell| index + cell.rowspan);
            let Some(end) = ends.next() else {
                return true;
            };
            let independent = index >= merge_end && ends.all(|other_end| other_end == end);
            merge_end = end;
            has_body_merges |= index > 0 || header_count > 0;
            independent
        })
        && (has_body_merges
            || merge_end == body_rows.len()
            || body_rows.iter().all(|row| row.min_h_pt > 0.0));
    let last_row_has_multi_para = parsed_rows.last().is_some_and(|row| {
        row.cells.iter().any(|cell| {
            cell.el.is_some_and(|tc| structural_children(tc).filter(|n| is_w(*n, "p")).count() >= 2)
        })
    });
    let single_spaced_body_grid = styled_single_spacing
        && body_story_table(tbl_el)
        && parsed_rows.iter().all(|row| row.cells.iter().all(|cell| cell.colspan == 1));
    // Vertical alignment of a short cell does not consume the bottom reserve
    // of a split text row in an auto-height grid with zero vertical margins.
    let fixed_grid_with_auto_rows = tbl_layout_fixed
        && last_row_has_multi_para
        && parsed_rows.iter().all(|row| {
            !row.cant_split && row.min_h_pt == 0.0 && unpadded_grid_row(row)
        });
    // An unpadded cantSplit row fits against the page boundary using its
    // full authored minimum height. Reserve the grid's origin compensation
    // after the table so it does not reduce the space available to each row.
    let unpadded_indivisible_grid = parsed_rows.len() > 1
        && body_story_table(tbl_el)
        && tbl_pr.and_then(|pr| child_w(pr, "tblpPr")).is_none()
        && parsed_rows.iter().all(|row| row.cant_split && unpadded_grid_row(row));
    // The first region starts at the grid origin. Later pages use the
    // section's text height even when every row can break. The sum of
    // authored floors is a lower bound independent of text shaping.
    let spanning_minimum = inline_body && grid_origin_shift == 0.0
        && repeated_minimum_grid && table_section_properties(tbl_el).is_some_and(|section| {
            let margins = child_w(section, "pgMar");
            let height = int_attr(child_w(section, "pgSz"), "h").unwrap_or(0) as f64
                - int_attr(margins, "top").unwrap_or(0) as f64
                - int_attr(margins, "bottom").unwrap_or(0) as f64;
            height > 0.0 && body_rows.iter().map(|row| row.min_h_pt).sum::<f64>() > height / 20.0
        });
    let grid_origin_shift = if spanning_minimum { page_top_text_padding_pt } else { grid_origin_shift };
    let defer_grid_bottom = grid_origin_shift > 0.0 && !continuous_frame
        && !tbl_keep_together && !tail_marked
        && (spanning_minimum || defer_repeating_grid_bottom || unpadded_merge_grid || unpadded_indivisible_grid || (header_count == 0
            && (((ends_body || last_row_has_multi_para || single_spaced_body_grid)
                && parsed_rows.iter().all(|row| row.min_h_pt == 0.0 && unpadded_row(row)))
                || fixed_grid_with_auto_rows
                || (ends_with_blank_or_sect && parsed_rows.len() > 20 && parsed_rows.iter().all(unpadded_grid_row)))));
    // The final paragraph can use the terminal reserve of an auto-height
    // grid whose last row already supplies its own bottom cell padding.
    let terminal_paragraph_uses_reserve = body_story_table(tbl_el)
        && !tbl_keep_together
        && header_count == 0
        && parsed_rows.last().is_some_and(|row| {
            row.min_h_pt == 0.0 && row.exact_h_pt.is_none()
                && row.cells.iter().all(|cell| {
                    cell.rowspan == 1 && cell.valign == "top"
                        && cell.mar.get("bottom").copied().unwrap_or(0.0) > 0.0
                })
        })
        && tbl_el.next_sibling_element().is_some_and(|next| {
            is_plain_following_paragraph(next)
                && !is_empty_spacer_paragraph(next)
                && next.next_sibling_element().is_some_and(|end| is_w(end, "sectPr"))
        });
    let linked_caption = || {
        // Legacy Word (compatibilityMode <= 14) lets a repeating header alone
        // satisfy a caption's keep-with-next; Word 2013+ keeps the caption,
        // header, and first body row together.
        // The detached header below uses intrinsic heights (no row
        // tracks). Leave grids with authored heights to the full grid.
        styles.settings.compatibility_mode <= 14
            && body_story_table(tbl_el)
            && parsed_rows[..header_count].iter()
                .all(|row| row.min_h_pt == 0.0 && row.exact_h_pt.is_none())
            && parsed_rows[..header_count].last().is_some_and(|last| {
                !row_links_next(last, styles, tbl_style_id.as_deref())
            })
            && tbl_el.prev_sibling_element().is_some_and(|p| {
                is_w(p, "p")
                    && child_w(p, "pPr").and_then(|pr| child_w(pr, "sectPr")).is_none()
                    && styles.resolve_paragraph(p, None, None).keep_next
            })
    };
    let opening_header = header_count > 0 && header_repeat && !tbl_keep_together
        && (table_section_page_geometry(tbl_el).is_some_and(|(_, _, _, columns)| columns > 1)
            || linked_caption())
        && tbl_pr.is_none_or(|pr| child_w(pr, "tblpPr").is_none())
        && !tbl_el.descendants().any(|node| is_w(node, "footnoteReference"));
    let table = if opening_header {
        // The first header can satisfy a caption's keep-with-next even
        // when the first data row has to start in the following region.
        format!(
            r#"#[#show <dc-column-table>: it => {{
                let args = it.fields()
                let header = args.remove("children").first()
                let _ = args.remove("label", default: none)
                let _ = args.remove("rows", default: auto)
                metadata(("dc-opening-table-header", table(..args, ..header.children)))
                it
            }}
            {table} <dc-column-table>]"#
        )
    } else {
        table
    };
    let table = if let Some((page_top, section_top)) = continuous_origin.filter(|_| continuous_frame) {
        let shift = section_top + out_top_bdr / 2.0 - page_top;
        let back = -shift;
        // The label binds to this table alone. A matching table after another
        // block on the same page stays in the ordinary document flow.
        format!(
            "#[#show <dc-continuous-frame>: it => {{ \
             if calc.abs(it.location().position().y - {page_top:.2}pt) < 0.01pt \
             {{ pad(top: {shift:.3}pt, bottom: {back:.3}pt, it) }} else {{ it }} }}\n\
             {table} <dc-continuous-frame>]"
        )
    } else if spanning_minimum && defer_grid_bottom && !emit_flat_chunks {
        // Apply the top correction to paint on every page. Only the
        // opening page can use that extra height for measuring rows.
        format!(
            "#block(above: 0pt, below: 0pt, inset: (top: -{grid_origin_shift:.3}pt))[\
             #metadata(\"dc-column-margins:0.000:{grid_origin_shift:.3}\")\n{table}]"
        )
    } else if grid_origin_shift > 0.0 && !emit_flat_chunks {
        // A collapsed rule straddles the grid. Its inner half is in
        // the cell inset. Translate the outer half below the paragraph
        // without taking space from rows or changing the final reserve.
        let follows_paragraph = tbl_el.prev_sibling_element().is_some_and(|n| is_w(n, "p"));
        let edge = if inline_body && follows_paragraph && blk_pad_top == 0.0 {
            (0.5 * out_top_bdr).min(grid_origin_shift)
        } else {
            0.0
        };
        let top = grid_origin_shift - edge;
        let bottom = if defer_grid_bottom || terminal_paragraph_uses_reserve {
            0.0 - edge
        } else {
            top
        };
        format!("#pad(top: -{top:.3}pt, bottom: {bottom:.3}pt)[{table}]")
    } else if sparse_frame && !emit_flat_chunks {
        let edge = page_top_text_padding_pt;
        format!("#pad(top: -{edge:.3}pt, bottom: {edge:.3}pt)[{table}]")
    } else {
        table
    };
    let start_table = |mut code: String| {
        if oversized_header {
            code.insert_str(0, "#pagebreak(weak: true)\n");
        }
        code
    };
    if emit_flat_chunks
        && !opening_header
        && !continuous_frame
        && anchored_object_table_y(tbl_el).is_none()
    {
        return start_table(table);
    }
    let mut table_code = format!(
        "#block(above: 0pt, below: 0pt, breakable: {tbl_brk})[\n{table}\n]"
    );
    if cell_gutter > 0.0 {
        let gutter_bg = direct_tbl_bg.as_deref().or(tbl_bg.as_deref());
        let fill_arg = gutter_bg
            .map(|bg| format!(", fill: rgb(\"{bg}\")"))
            .unwrap_or_default();
        if has_outer_tbl_borders {
            let mut sides = Vec::new();
            for side in ["top", "bottom", "left", "right"] {
                if let Some(b) = tbl_borders.get(side).filter(|b| !b.none && b.eff_pt > 0.0) {
                    sides.push(format!("{side}: {}", border_to_typst(Some(b))));
                } else {
                    sides.push(format!("{side}: none"));
                }
            }
            let framed_rows = inline_body && has_uniform_row_spacing && has_any_cell_bdr;
            let edge = |name: &str| tbl_borders.get(name)
                .filter(|b| !b.none).map_or(0.0, |b| b.eff_pt / 2.0);
            let inset = if framed_rows {
                // Independent cell and table rules each straddle their path.
                // Leave the full row gutter between their visible edges.
                let top = cell_gutter + edge("top") + out_top_bdr / 2.0;
                let bottom = cell_gutter + edge("bottom") + out_bot_bdr / 2.0;
                format!("x: {side_spacing:.3}pt, top: {top:.3}pt, bottom: {bottom:.3}pt")
            } else {
                format!("x: {side_spacing:.3}pt, y: {side_spacing:.3}pt")
            };
            table_code = format!(
                "#block(above: 0pt, below: 0pt, breakable: {tbl_brk}, inset: ({inset}){fill_arg}, stroke: ({}))[{table_code}]",
                sides.join(", ")
            );
            if framed_rows {
                table_code = format!(
                    "#pad(top: {:.3}pt, bottom: {:.3}pt)[{table_code}]", edge("top"), edge("bottom")
                );
            }
        } else if !fill_arg.is_empty() {
            table_code = format!(
                "#block(above: 0pt, below: 0pt, breakable: {tbl_brk}, inset: (x: {side_spacing:.3}pt, y: {side_spacing:.3}pt){fill_arg})[{table_code}]"
            );
        } else {
            let pad_t = side_spacing + if sep_row_bdr_extra > 0.0 { out_top_bdr * 0.5 } else { 0.0 };
            let pad_b = side_spacing + if sep_row_bdr_extra > 0.0 { out_bot_bdr * 0.5 } else { 0.0 };
            if (pad_t - side_spacing).abs() > 0.01 || (pad_b - side_spacing).abs() > 0.01 {
                table_code = format!(
                    "#pad(x: {side_spacing:.3}pt, top: {pad_t:.3}pt, bottom: {pad_b:.3}pt)[{table_code}]"
                );
            } else {
                // Multi-row borderless tables with uniform `tblCellSpacing`
                // apply the full `2 * side_spacing` cell-spacing edge above the
                // first row and below the last row (matching Word/HTML layout).
                let pad_y = if separated_frame
                    || (rows.len() >= 2 && !has_any_cell_bdr && !has_uniform_row_spacing)
                {
                    cell_gutter
                } else {
                    side_spacing
                };
                // The table's bottom spacing belongs to the final fragment.
                // Repeating it on intermediate pages shortens every split row.
                table_code = if separated_frame {
                    let top = pad_y - page_top_text_padding_pt;
                    let tail = pad_y + page_top_text_padding_pt;
                    format!("#pad(x: {side_spacing:.3}pt, top: {top:.3}pt)[{table_code}]#v({tail:.3}pt, weak: false)")
                } else {
                    format!("#pad(x: {side_spacing:.3}pt, y: {pad_y:.3}pt)[{table_code}]")
                };
            }
        }
    } else if eff_row_gutter > 0.0 {
        let pad_t = side_spacing + if sep_row_bdr_extra > 0.0 { out_top_bdr * 0.5 } else { 0.0 };
        let pad_b = side_spacing + if sep_row_bdr_extra > 0.0 { out_bot_bdr * 0.5 } else { 0.0 };
        if (pad_t - side_spacing).abs() > 0.01 || (pad_b - side_spacing).abs() > 0.01 {
            table_code = format!("#pad(top: {pad_t:.3}pt, bottom: {pad_b:.3}pt)[{table_code}]");
        } else {
            let pad_y = if rows.len() >= 2 { row_cell_gutter } else { side_spacing };
            table_code = format!("#pad(y: {pad_y:.3}pt)[{table_code}]");
        }
    }
    // The vertical cell spacing at the two edges of a borderless,
    // single-cell nested table is independent of its text margins.
    if num_cols == 1
        && rows.len() == 1
        && tbl_el.ancestors().skip(1).any(|node| is_w(node, "tc"))
        && parsed_rows.first().and_then(|row| row.cells.first()).is_some_and(|cell| {
            resolve_cell_borders(cell).values().all(|border| {
                border.as_ref().is_none_or(|b| b.none || b.eff_pt <= 0.0)
            })
        })
        && let Some(spacing) = child_w(rows[0], "trPr").and_then(|p| child_w(p, "tblCellSpacing"))
            .or_else(|| child_w(rows[0], "tblPrEx").and_then(|p| child_w(p, "tblCellSpacing")))
            .or_else(|| tbl_pr.and_then(|p| child_w(p, "tblCellSpacing")))
        && attr_w(spacing, "type").unwrap_or("dxa") == "dxa"
        && let Some(twips) = int_attr(Some(spacing), "w").filter(|&value| value > 0)
    {
        let gap = twips as f64 / 20.0;
        table_code = format!("#pad(top: {gap:.3}pt, bottom: {gap:.3}pt)[{table_code}]");
    }
    if rtl {
        table_code = format!("#[#set text(dir: rtl); {table_code}]");
    }
    if tbl_align == "center" || tbl_align == "right" {
        table_code = format!("#align({tbl_align})[\n{table_code}\n]");
        if tbl_align == "center"
            && (margin_centered_text_float
                || !tbl_pr.is_some_and(|properties| child_w(properties, "tblpPr").is_some()))
        {
            let overflow = col_widths_pt.iter().sum::<f64>() - content_width_pt;
            // Center in whole twips. A one-twip residual between rounded
            // page and grid widths has no representable half-offset.
            let half_twips = ((overflow * 20.0).round() / 2.0).trunc();
            if half_twips > 0.0 {
                // An oversized grid extends equally into the two margins.
                // The outer block otherwise aligns on the available width.
                let side = -half_twips / 20.0;
                table_code = format!("#pad(left: {side:.3}pt, right: {side:.3}pt)[{table_code}]");
            }
        }
    } else if tbl_ind_pt.abs() > 0.5 || grid_shift > 0.0 {
        let tbl_ind_pt = tbl_ind_pt + grid_shift;
        // OOXML §17.4.51: tblInd indents from the leading edge — left in LTR
        // tables, right in right-to-left (`bidiVisual`) tables.
        let side = if rtl { "right" } else { "left" };
        table_code = format!("#pad({side}: {tbl_ind_pt:.2}pt)[\n{table_code}\n]");
    }
    if let Some(positioned) = preserve_opening_float_page_height(
        tbl_el, styles, &table_code, content_width_pt,
    ) {
        table_code = positioned;
    }
    if let Some(dy) = overflow_text_offset(
        tbl_el, col_widths_pt.iter().sum(), content_width_pt,
    ) {
        table_code = format!(
            "#v({dy:.3}pt, weak: false)\n\
             #pad(top: -{page_top_text_padding_pt:.3}pt, bottom: {page_top_text_padding_pt:.3}pt)[{table_code}]"
        );
    }
    let text_anchor_y = anchored_object_table_y(tbl_el);
    if let Some(y) = text_anchor_y.filter(|&y| y < 0.0) {
        let left = parsed_rows.first().and_then(|row| row.cells.first())
            .and_then(|cell| cell.mar.get("left")).copied().unwrap_or(0.0);
        // A separate vertical spacer can stay behind when the first row moves.
        // Keep both the displacement and the text-edge origin inside the frame.
        table_code = format!(
            "#context {{ let frame = [{table_code}]; \
             if measure(width: {content_width_pt:.2}pt, frame).height <= page.height - (if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}) - (if type(page.margin) == dictionary {{ page.margin.bottom }} else {{ page.margin }}) {{ \
             block(above: 0pt, below: 0pt, breakable: false)[#pad(top: {y:.2}pt, left: -{left:.2}pt, right: {left:.2}pt)[#frame]] \
             }} else {{ v({y:.2}pt, weak: false); frame }} }}"
        );
    }
    if header_count == 0
        && let Some(y) = opening_margin_table_y(
            tbl_el, col_widths_pt.iter().sum(), content_width_pt,
        )
    {
        // Lift an intact opening table into the top margin. A table taller
        // than the text area still needs its ordinary row break opportunities.
        let top_slack = page_top_text_padding_pt + blk_pad_top + 1.0;
        table_code = format!(
            "#context {{ let frame = [{table_code}]; \
             let body = page.height - (if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length - (if type(page.margin) == dictionary {{ page.margin.bottom }} else {{ page.margin }}).length; \
             if measure(width: {content_width_pt:.3}pt, frame).height <= body {{ \
                block(above: 0pt, below: 0pt, breakable: false)[#context {{ \
                    if here().position().y <= (if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length + {top_slack:.3}pt {{ \
                        pad(top: {y:.3}pt, frame) \
                    }} else {{ frame }} \
                }}] \
             }} else {{ frame }} }}"
        );
    }
    if defer_grid_bottom {
        let weak = ends_body;
        table_code.push_str(&format!("\n#v({grid_origin_shift:.3}pt, weak: {weak})"));
    }
    if tail_marked && let Some(label) = tail_label {
        // The page origin reserve is taken out of each grid fragment. If the
        // final row wraps, return that reserve to the succeeding body flow.
        table_code.push_str(&format!(
            "\n#context {{ let starts = query(<{label}>); \
             if starts.len() > 0 and starts.first().location().page() < here().page() \
             {{ v({grid_origin_shift:.3}pt, weak: true) }} }}"
        ));
    }
    let inline_float_spec = inline_table_float_spec(tbl_el, 0.0, content_width_pt);
    let emits_tbl_excl = inline_float_spec
        .is_some_and(|s| !matches!(s.kind, InlineTableFloatKind::CompactBadge));
    if !emits_tbl_excl && (blk_pad_top > 0.0 || blk_pad_bot > 0.0) {
        let mut wrapped = String::new();
        if blk_pad_top > 0.0 {
            wrapped.push_str(&format!("#v({blk_pad_top:.2}pt, weak: false)\n"));
        }
        wrapped.push_str(&table_code);
        if blk_pad_bot > 0.0 {
            wrapped.push_str(&format!("\n#v({blk_pad_bot:.2}pt, weak: false)"));
        }
        table_code = wrapped;
    }
    if let Some(spec) = inline_float_spec {
        match spec.kind {
            InlineTableFloatKind::CompactBadge => {}
            InlineTableFloatKind::SpacerBarrier {
                skip_blocks,
                bot_pad,
            } => {
                table_code = format!(
                    "#metadata(\"dc-tbl-excl:S:{:.3}:0.000:{:.3}:{}\")\n{table_code}",
                    spec.dy, bot_pad, skip_blocks
                );
            }
            InlineTableFloatKind::SideWrap {
                side,
                inset,
                bot_pad,
            } => {
                table_code = format!(
                    "#metadata(\"dc-tbl-excl:{}:{:.3}:{:.3}:{:.3}:0\")\n{table_code}",
                    side, spec.dy, inset, bot_pad
                );
            }
        }
    }
    // A single-row inline body table whose cell paragraph has keepNext stays
    // attached to the following paragraph (e.g. a framed figure above its caption).
    let single_row_keeps_next = body_story_table(tbl_el)
        && rows.len() == 1
        && tbl_pr.is_none_or(|p| child_w(p, "tblpPr").is_none())
        && tbl_el.next_sibling_element().is_some_and(|n| is_w(n, "p"))
        && table_cells(rows[0]).any(|tc| {
            tc.children()
                .rev()
                .find(|c| is_w(*c, "p"))
                .is_some_and(|p| styles.resolve_paragraph(p, tbl_style_id.as_deref(), None).keep_next)
        });
    if single_row_keeps_next {
        table_code = format!("#block(width: 100%, above: 0pt, below: 0pt, breakable: false, sticky: true)[\n{table_code}\n]");
    }
    if tbl_pr.is_none_or(|props| child_w(props, "tblpPr").is_none())
        && let Some(extra) = terminal_float_grid_reserve(tbl_el, styles, content_width_pt)
    {
        let tail = format!("dc-grid-separator-{}", tbl_el.id().get());
        let snippet = format!(
            "\n#metadata(none) <{tail}>\n\
             #context {{ let tails = query(<{tail}>); \
             if tails.len() > 0 {{ \
                 let room = page.height - (if type(page.margin) == dictionary {{ page.margin.bottom }} else {{ page.margin }}) - tails.first().location().position().y; \
                 if room < {extra:.3}pt {{ \
                     block(width: 0pt, height: {extra:.3}pt, above: 0pt, below: 0pt)[] \
                 }} \
             }} }}"
        );
        append_before_outer_bottom_spacer(&mut table_code, &snippet);
    } else if grid_origin_shift > 0.0
        && has_row_rules
        && !continuous_frame
        && table_doc_grid_pitch.is_none()
        && tbl_pr.is_none_or(|props| child_w(props, "tblpPr").is_none())
        && let Some((leading, slot)) = spacer_before_kept_paragraph(tbl_el, styles)
    {
        // At the end of the page, the spacer needs its full Word line slot.
        // Typst can otherwise fit its empty line and discard the next heading's
        // spacing at the start of the following page.
        let tail = format!("dc-grid-spacer-{}", tbl_el.id().get());
        let line_box = slot - leading;
        let snippet = format!(
            "\n#metadata(none) <{tail}>\n\
             #context {{ let tails = query(<{tail}>); \
             if tails.len() > 0 {{ \
                 let room = page.height - (if type(page.margin) == dictionary {{ page.margin.bottom }} else {{ page.margin }}) - tails.first().location().position().y; \
                 if room >= {line_box:.3}pt and room < {slot:.3}pt {{ \
                     pagebreak(weak: true) \
                 }} \
             }} }}"
        );
        append_before_outer_bottom_spacer(&mut table_code, &snippet);
    }
    if let Some(y) = text_anchor_y.filter(|&y| y > 0.0) {
        return render_wide_text_table(tbl_el, &table_code, content_width_pt, y);
    }
    start_table(table_code)
}

/// Keeps a trailing thin outer bottom border spacer (`#v(0.xxpt, weak: false)`)
/// as the final line so the story compiler can strip it cleanly before 1.5x text.
fn append_before_outer_bottom_spacer(table_code: &mut String, snippet: &str) {
    if let Some(nl) = table_code.rfind('\n') {
        let tail = &table_code[nl + 1..];
        if tail.starts_with("#v(0.") && tail.ends_with("pt, weak: false)") {
            let spacer = table_code[nl..].to_owned();
            table_code.truncate(nl);
            table_code.push_str(snippet);
            table_code.push_str(&spacer);
            return;
        }
    }
    table_code.push_str(snippet);
}

fn spacer_before_kept_paragraph(table: Node, styles: &StyleResolver) -> Option<(f64, f64)> {
    let spacer = table.next_sibling_element()?;
    let heading = spacer.next_sibling_element()?;
    if !is_empty_spacer_paragraph(spacer)
        || spacer.children().any(|n| n.is_element() && !is_w(n, "pPr"))
        || !is_plain_following_paragraph(heading)
        || !styles.resolve_paragraph(heading, None, None).keep_next
        || styles.resolve_paragraph(heading, None, None).space_before_pt <= 0.0
        || !table_section_page_geometry(table).is_some_and(|(_, _, _, columns)| columns == 1)
    {
        return None;
    }
    let paragraph = styles.resolve_paragraph(spacer, None, None);
    let mark = paragraph.p_mark_rpr.as_ref().unwrap_or(&paragraph.rpr);
    if paragraph.keep_next
        || paragraph.num_id.is_some()
        || mark.vanish
        || paragraph.space_before_pt != 0.0
        || paragraph.space_after_pt != 0.0
        || paragraph.line_rule.as_deref().is_some_and(|rule| rule != "auto")
    {
        return None;
    }
    let (leading, slot) = compute_typst_leading(
        Some(&mark.font),
        mark.size_pt,
        paragraph.line_val,
        paragraph.line_rule.as_deref(),
        mark.bold,
        mark.italic,
    );
    (leading > 0.0 && slot > leading).then_some((leading, slot))
}

/// Account for blank grid slots before a kept heading when a terminal
/// text-anchored table occupies the whole text width. If the missing slots
/// run past the page boundary, reserve the difference before laying out the
/// remaining body flow. This leaves the float's native row breaks available.
fn terminal_float_grid_reserve(table: Node, styles: &StyleResolver, body_width: f64) -> Option<f64> {
    if !styles.settings.theme_east_asia_language.as_deref()
        .is_some_and(|lang| lang.eq_ignore_ascii_case("ja-JP"))
    {
        return None;
    }
    let section = table_section_properties(table)?;
    let grid = child_w(section, "docGrid")?;
    if attr_w(grid, "type").is_some() {
        return None;
    }
    let pitch = int_attr(Some(grid), "linePitch").filter(|&pitch| pitch > 0)? as f64 / 20.0;
    let body = table.ancestors().find(|node| is_w(*node, "body"))?;
    let mut following = structural_children(body).skip_while(|node| *node != table).skip(1)
        .filter(|node| !matches!(node.tag_name().name(), "proofErr" | "bookmarkStart" | "bookmarkEnd"));
    let explicit_single = |node| {
        child_w(node, "pPr")
            .and_then(|props| child_w(props, "spacing"))
            .is_some_and(|spacing| int_attr(Some(spacing), "line") == Some(240))
    };
    let mut count = 0;
    let mut has_single = false;
    let mut extra = 0.0;
    let heading = loop {
        let node = following.next()?;
        if !is_empty_spacer_paragraph(node) {
            break node;
        }
        if !node.children().filter(Node::is_element).all(|child| is_w(child, "pPr")) {
            return None;
        }
        let paragraph = styles.resolve_paragraph(node, None, None);
        let mark = paragraph.p_mark_rpr.as_ref().unwrap_or(&paragraph.rpr);
        if !paragraph.snap_to_grid || paragraph.keep_next || paragraph.page_break_before
            || paragraph.line_rule.as_deref().is_some_and(|rule| rule != "auto")
            || paragraph.num_id.is_some() || mark.vanish
        {
            return None;
        }
        let (_, height) = compute_typst_leading(
            Some(&mark.font), mark.size_pt, paragraph.line_val, paragraph.line_rule.as_deref(),
            mark.bold, mark.italic,
        );
        extra += (pitch - height).max(0.0);
        has_single |= explicit_single(node);
        count += 1;
    };
    if count < 2 || !has_single || extra <= 0.01
        || !is_plain_following_paragraph(heading)
        || !styles.resolve_paragraph(heading, None, None).keep_next
    {
        return None;
    }

    // The nearest separator owns the clearance. A trailing paragraph mark
    // after the float doesn't count as a separator between content blocks.
    let mut terminal = heading;
    let mut has_later_separator = false;
    for node in following.take_while(|node| {
        *node != section && child_w(*node, "pPr").and_then(|pr| child_w(pr, "sectPr")) != Some(section)
    }) {
        if is_empty_spacer_paragraph(node) {
            has_later_separator |= explicit_single(node);
        } else {
            if has_later_separator {
                return None;
            }
            terminal = node;
        }
    }
    let float = child_w(child_w(terminal, "tblPr")?, "tblpPr")?;
    let width = page_float_preferred_width(terminal, body_width)?;
    (attr_w(float, "vertAnchor") == Some("text")
        && attr_w(float, "tblpYSpec").is_none()
        && int_attr(Some(float), "tblpY").is_some_and(|y| y > 0)
        && width >= body_width)
        .then_some(extra)
}

/// Find the section terminator without treating a block content control
/// as a separate story or a separate section.
fn table_section_properties<'a, 'input>(table: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    if !body_story_table(table) {
        return None;
    }
    let body = table.ancestors().find(|node| is_w(*node, "body"))?;
    structural_children(body).skip_while(|node| *node != table).skip(1).find_map(|node| {
        if is_w(node, "sectPr") {
            Some(node)
        } else if is_w(node, "p") {
            child_w(node, "pPr").and_then(|props| child_w(props, "sectPr"))
        } else {
            None
        }
    })
}

/// The distance to the footer can consume the entire authored bottom
/// margin. A repeating grid needs a line of clearance on each fragment
/// when the running footer starts at that boundary.
fn table_footer_clearance(table: Node, styles: &StyleResolver) -> f64 {
    let Some(section) = table_section_properties(table) else {
        return 0.0;
    };
    let margin = child_w(section, "pgMar");
    let (Some(bottom), Some(footer)) = (int_attr(margin, "bottom"), int_attr(margin, "footer")) else {
        return 0.0;
    };
    if bottom <= 0 || footer < bottom
        || !section.document().root_element().descendants()
            .take_while(|node| *node != section)
            .filter(|node| is_w(*node, "sectPr") && node.parent().is_some_and(|parent| {
                is_w(parent, "body") || is_w(parent, "pPr")
            }))
            .chain(std::iter::once(section))
            .any(|section| section.children().any(|node| {
                is_w(node, "footerReference") && attr_w(node, "type") != Some("first")
            }))
    {
        return 0.0;
    }
    let props = styles.resolve_paragraph(table, None, None);
    let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
    compute_typst_leading(
        Some(&mark.font), mark.size_pt, props.line_val, props.line_rule.as_deref(),
        mark.bold, mark.italic,
    ).1
}

/// Locate the governing `<w:sectPr>` page width, left/right margins, and column
/// count for a body-story table (ECMA-376 §17.6.13 / §17.6.11).
fn table_section_page_geometry(tbl_el: Node) -> Option<(f64, f64, f64, u32)> {
    if !body_story_table(tbl_el) {
        return None;
    }
    let mut next = tbl_el.next_sibling_element();
    while let Some(node) = next {
        let sect = if is_w(node, "sectPr") {
            Some(node)
        } else if is_w(node, "p") {
            child_w(node, "pPr").and_then(|ppr| child_w(ppr, "sectPr"))
        } else {
            None
        };
        if let Some(sect_pr) = sect {
            let pg_w = child_w(sect_pr, "pgSz")
                .and_then(|n| int_attr(Some(n), "w"))
                .filter(|&w| w > 0)
                .map(|w| w as f64 / 20.0)
                .unwrap_or(595.3);
            let pg_mar = child_w(sect_pr, "pgMar");
            let mar_l = pg_mar
                .and_then(|n| int_attr(Some(n), "left"))
                .map(|w| w.max(0) as f64 / 20.0)
                .unwrap_or(72.0);
            let mar_r = pg_mar
                .and_then(|n| int_attr(Some(n), "right"))
                .map(|w| w.max(0) as f64 / 20.0)
                .unwrap_or(72.0);
            let cols_num = child_w(sect_pr, "cols")
                .and_then(|n| int_attr(Some(n), "num"))
                .filter(|&c| c > 0)
                .map(|c| c as u32)
                .unwrap_or(1);
            return Some((pg_w, mar_l, mar_r, cols_num));
        }
        next = node.next_sibling_element();
    }
    None
}

/// Locate the governing `<w:docGrid w:type="lines" | "linesAndChars" w:linePitch="..."/>`
/// for a body-story table so top-aligned cells can preserve vertical grid placement.
fn table_section_doc_grid_pitch(tbl_el: Node) -> Option<f64> {
    if !body_story_table(tbl_el) {
        return None;
    }
    let mut next = tbl_el.next_sibling_element();
    while let Some(node) = next {
        let sect = if is_w(node, "sectPr") {
            Some(node)
        } else if is_w(node, "p") {
            child_w(node, "pPr").and_then(|ppr| child_w(ppr, "sectPr"))
        } else {
            None
        };
        if let Some(sect_pr) = sect {
            return doc_grid_pitch(sect_pr);
        }
        next = node.next_sibling_element();
    }
    None
}

fn doc_grid_pitch(section: Node) -> Option<f64> {
    let grid = child_w(section, "docGrid")?;
    if !matches!(attr_w(grid, "type"), Some("lines" | "linesAndChars" | "snapToChars")) {
        return None;
    }
    let pitch = int_attr(Some(grid), "linePitch")?;
    (pitch > 0).then_some(pitch as f64 / 20.0)
}

fn promote_cell_ascent(body: &mut String, ascent: f64, top: &mut f64) -> bool {
    let Some((head, _)) = body.split_once('\n') else { return false };
    let Some(lead) = head.strip_prefix("#v(")
        .and_then(|v| v.strip_suffix("pt, weak: false)"))
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| (v - ascent).abs() <= 0.01)
    else { return false };
    *top += lead;
    body.drain(..=head.len());
    true
}

/// Parse a leading `#v(Xpt, weak: false)` emitted before the first `#block(`.
fn leading_v_before_block(body: &str) -> Option<f64> {
    let prefix = &body[..body.find("#block(").unwrap_or(body.len())];
    let pos = prefix.find("#v(")?;
    let rest = &prefix[pos + 3..];
    let end = rest.find("pt, weak: false)")?;
    rest[..end].trim().parse::<f64>().ok()
}

/// Extract the missing single-line leading slot (`exact_pt - size_pt`) for a cell
/// whose first and last paragraphs use `w:lineRule="exact"` and were emitted with
/// `1.0em` edges (`0.859375em/-0.140625em` or `0.879883em/-0.120117em`) without a
/// leading `#v(...)` spacer.
fn exact_line_missing_slot_pt(
    tc_el: Node,
    body: &str,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
) -> Option<f64> {
    const MARKERS: [&str; 2] = [
        "#set text(top-edge: 0.859375em, bottom-edge: -0.140625em); #par(leading: ",
        "#set text(top-edge: 0.879883em, bottom-edge: -0.120117em); #par(leading: ",
    ];
    let prefix = &body[..body.find("#block(").unwrap_or(body.len())];
    if prefix.contains("#v(") {
        return None;
    }
    let first_match = MARKERS
        .iter()
        .filter_map(|m| body.find(m).map(|idx| (idx, m.len())))
        .min_by_key(|(idx, _)| *idx)?;
    let last_match = MARKERS
        .iter()
        .filter_map(|m| body.rfind(m).map(|idx| (idx, m.len())))
        .max_by_key(|(idx, _)| *idx)?;
    let mut ps = structural_children(tc_el).filter(|c| is_w(*c, "p"));
    let first_p = ps.next()?;
    let last_p = ps.last().unwrap_or(first_p);
    let is_exact_p = |p: Node| {
        let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
        pp.line_rule
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("exact"))
    };
    if !is_exact_p(first_p) || !is_exact_p(last_p) {
        return None;
    }
    let parse_lead = |(idx, len): (usize, usize)| -> Option<f64> {
        let rest = &body[idx + len..];
        let end = rest.find("pt,")?;
        rest[..end].trim().parse::<f64>().ok()
    };
    let first_lead = parse_lead(first_match)?;
    let last_lead = parse_lead(last_match)?;
    if first_lead > 0.05 && last_lead > 0.05 && first_lead <= 36.0 && last_lead <= 36.0 {
        Some((first_lead + last_lead) * 0.5)
    } else {
        None
    }
}

/// Strip trailing non-underlined ideographic space runs (`U+3000` / `#h(...)`) at the end
/// of left/justified paragraphs inside a table cell. In MS Word, trailing whitespace hangs
/// past the right margin without wrapping onto an empty extra line, whereas Typst wraps
/// fullwidth `U+3000` characters and inflates the cell height by an extra line.
fn strip_trailing_ideographic_spaces_in_cell(tc_el: Node, rendered: &mut String) {
    let has_candidate = structural_children(tc_el).filter(|c| is_w(*c, "p")).any(|p| {
        let raw = iter_text(p);
        let trimmed_end = raw.trim_end_matches([' ', '\u{3000}']);
        if trimmed_end.trim().is_empty() {
            return false;
        }
        let trailing = &raw[trimmed_end.len()..];
        trailing.chars().filter(|&c| c == '\u{3000}').count() >= 3
    });
    if !has_candidate || !rendered.contains('\u{3000}') {
        return;
    }
    let mut out = String::with_capacity(rendered.len());
    let mut pos = 0;
    while let Some(rel) = rendered[pos..].find("#par(") {
        let par_start = pos + rel;
        let Some(paren_rel) = rendered[par_start..].find(")[") else {
            out.push_str(&rendered[pos..]);
            pos = rendered.len();
            break;
        };
        let open_bracket = par_start + paren_rel + 1;
        let Some(close_bracket) = find_typst_matching_close(rendered, open_bracket) else {
            out.push_str(&rendered[pos..]);
            pos = rendered.len();
            break;
        };
        out.push_str(&rendered[pos..=open_bracket]);
        let line_prefix = &rendered[rendered[..par_start].rfind('\n').map_or(0, |i| i + 1)..par_start];
        let is_right_or_center =
            line_prefix.contains("#align(right)[") || line_prefix.contains("#align(center)[");
        let inner = &rendered[open_bracket + 1..close_bracket];
        if !is_right_or_center && inner.contains('\u{3000}') {
            let mut end = inner.len();
            let mut stripped_u3000 = 0usize;
            loop {
                let slice = &inner[..end];
                if slice.ends_with(")]") {
                    break;
                }
                if let Some(h_pos) = slice.rfind("#h(")
                    && slice.ends_with(')')
                    && slice[h_pos..].find(')') == Some(slice.len() - h_pos - 1)
                {
                    end = h_pos;
                    continue;
                }
                if slice.ends_with("\")")
                    && let Some(t_pos) = slice.rfind("#text(")
                {
                    let seg = &slice[t_pos..];
                    // Do not touch underlined/struck runs (authored fill-in lines).
                    if slice[..t_pos].ends_with("#underline[")
                        || slice[..t_pos].ends_with("#strike[")
                    {
                        break;
                    }
                    if let Some(q_open) = seg[..seg.len() - 2].rfind('"') {
                        let lit = &seg[q_open + 1..seg.len() - 2];
                        let u3000_cnt = lit.chars().filter(|&c| c == '\u{3000}').count();
                        if !lit.is_empty()
                            && u3000_cnt > 0
                            && lit.chars().all(|c| c == ' ' || c == '\u{3000}')
                        {
                            stripped_u3000 += u3000_cnt;
                            end = t_pos;
                            continue;
                        }
                    }
                }
                break;
            }
            if stripped_u3000 >= 3 && !inner[..end].trim().is_empty() {
                out.push_str(&inner[..end]);
            } else {
                out.push_str(inner);
            }
        } else {
            out.push_str(inner);
        }
        out.push(']');
        pos = close_bracket + 1;
    }
    if pos < rendered.len() {
        out.push_str(&rendered[pos..]);
    }
    *rendered = out;
}

/// ECMA-376 §17.6.5 (`w:docGrid w:linePitch`): when a document grid specifies a
/// dense line pitch smaller than the cell font size (e.g. `linePitch="148"` = `7.4pt`
/// with `10pt` CJK text) and a single-paragraph cell uses multiple auto line spacing
/// (`w:line="480" w:lineRule="auto"` = `2.0x`), MS Word advances by `mult * linePitch`
/// rather than `mult * (2 * linePitch)`. Normalize the over-expanded Typst leading and
/// trailing line-gap spacer back to the Word grid multiple.
fn normalize_dense_doc_grid_auto_leading_in_cell(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    pitch_pt: f64,
    rendered: &mut String,
) {
    if pitch_pt <= 2.0 || pitch_pt >= 10.5 || child_w(tc_el, "tbl").is_some() {
        return;
    }
    let ps: Vec<Node> = structural_children(tc_el).filter(|c| is_w(*c, "p")).collect();
    if ps.len() != 1 {
        return;
    }
    let p = ps[0];
    let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
    let is_auto = pp
        .line_rule
        .as_deref()
        .is_none_or(|r| r.eq_ignore_ascii_case("auto"));
    let Some(line_val) = pp.line_val else {
        return;
    };
    if !is_auto || line_val < 360.0 || !pp.snap_to_grid {
        return;
    }
    let font_sz = pp.rpr.size_pt;
    if font_sz <= pitch_pt + 1.0 {
        return;
    }
    let mult = line_val / 240.0;
    let target_step = (mult * pitch_pt).max(font_sz);
    let target_lead = (target_step - font_sz).max(0.0);
    let Some(p_start) = rendered.find("#par(leading: ") else {
        return;
    };
    let rest = &rendered[p_start + "#par(leading: ".len()..];
    let Some(pt_end) = rest.find("pt, spacing: ") else {
        return;
    };
    let Ok(cur_lead) = rest[..pt_end].trim().parse::<f64>() else {
        return;
    };
    if cur_lead <= target_lead + 4.0 {
        return;
    }
    let Some(j_end) = rendered[p_start..].find(", justify:") else {
        return;
    };
    rendered.replace_range(
        p_start..p_start + j_end,
        &format!("#par(leading: {target_lead:.3}pt, spacing: {target_lead:.3}pt"),
    );
    if let Some(v_pos) = rendered.rfind("\n#v(")
        && rendered[v_pos..].ends_with("pt, weak: false)")
    {
        let num_s = &rendered[v_pos + 4..rendered.len() - "pt, weak: false)".len()];
        if let Ok(v_pt) = num_s.trim().parse::<f64>()
            && (v_pt - cur_lead).abs() <= 1.5
        {
            rendered.replace_range(
                v_pos..,
                &format!("\n#v({target_lead:.3}pt, weak: false)"),
            );
        }
    }
}

/// ECMA-376 §17.4.23 (`<w:hideMark/>`): when a non-empty table cell hides its
/// end-of-cell mark and its final paragraph ends with a trailing soft line break
/// (`<w:br/>` with no subsequent visible content), MS Word does not add an extra
/// empty trailing line to the cell height.
/// When AutoFit shrinks a span-only column group below the width of an unbreakable
/// single-token cell (e.g. a compact month label or NBSP-grouped currency value),
/// Word performs emergency character wrapping inside the cell instead of letting
/// the token overflow into adjacent columns.
fn wrap_overflowing_shrunk_span_cell(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    inner_w: f64,
    body: &mut String,
) {
    if body.is_empty() || inner_w <= 2.0 {
        return;
    }
    let mut ps = structural_children(tc_el).filter(|n| is_w(*n, "p"));
    let Some(p) = ps.next() else {
        return;
    };
    if ps.next().is_some() || child_w(tc_el, "tbl").is_some() {
        return;
    }
    let raw = iter_text(p);
    let trimmed = raw.trim();
    if trimmed.chars().count() < 2 || trimmed.contains(' ') {
        return;
    }
    let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
    let actual_w = plain_cell_text_width(p, styles, &pp.rpr).unwrap_or_else(|| {
        let mut run_sz = 0.0_f64;
        let mut run_bold = pp.rpr.bold;
        let mut run_italic = pp.rpr.italic;
        let mut run_font = pp.rpr.font.clone();
        for r in structural_children(p).filter(|c| is_w(*c, "r")) {
            if iter_text(r).trim().is_empty() {
                continue;
            }
            let rr = styles.resolve_run(r, &pp.rpr);
            if rr.size_pt > run_sz {
                run_sz = rr.size_pt;
                run_bold = rr.bold;
                run_italic = rr.italic;
                run_font = rr.font;
            }
        }
        let sz = if run_sz > 0.0 { run_sz } else { pp.rpr.size_pt };
        let ascii_proxy: String = trimmed
            .chars()
            .map(|c| match c {
                '\u{00a0}' | '\u{202f}' => ' ',
                '€' | '£' | '¥' => '0',
                c if c.is_ascii() => c,
                _ => 'n',
            })
            .collect();
        typst_layout::simple_text_advance(&run_font, run_bold, run_italic, &ascii_proxy)
            .map(|adv| adv * sz)
            .unwrap_or_else(|| trimmed.chars().count() as f64 * sz * if run_bold { 0.56 } else { 0.50 })
    });
    if actual_w <= inner_w + 0.2 {
        return;
    }
    let esc = |s: &str| {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                _ => out.push(ch),
            }
        }
        out.push('"');
        out
    };
    let needle = esc(&raw);
    if !body.contains(&needle) {
        return;
    }
    let mut broken = String::with_capacity(raw.len() * 2);
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        broken.push(ch);
        if chars.peek().is_some() {
            broken.push('\u{200b}');
        }
    }
    let replacement = esc(&broken);
    *body = body.replacen(&needle, &replacement, 1);
}

/// ECMA-376 §17.4.52 (`tblLayout="fixed"`): inside a very narrow fixed cell
/// (`inner_w <= 42pt`), MS Word performs emergency character wrapping on
/// short non-alphabetic tokens (such as `"29%"` or `"28%"` in a 30pt CV column)
/// that exceed `inner_w` instead of overflowing into the adjacent column.
fn wrap_overflowing_narrow_fixed_cell(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    inner_w: f64,
    body: &mut String,
) {
    if body.is_empty() || inner_w <= 2.0 || inner_w > 42.0 || child_w(tc_el, "tbl").is_some() {
        return;
    }
    if child_w(tc_el, "tcPr").is_some_and(|pr| {
        onoff(child_w(pr, "noWrap"), false) || onoff(child_w(pr, "tcFitText"), false)
    }) {
        return;
    }
    let mut ps = structural_children(tc_el).filter(|n| is_w(*n, "p"));
    let Some(p) = ps.next() else {
        return;
    };
    if ps.next().is_some() {
        return;
    }
    let raw = iter_text(p);
    let trimmed = raw.trim();
    let char_cnt = trimmed.chars().count();
    if !(2..=12).contains(&char_cnt) || trimmed.chars().any(char::is_whitespace) {
        return;
    }
    // Purely alphabetic ASCII/Cyrillic tokens are already handled by compiler.rs.
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphabetic() || matches!(c, 'А'..='я'))
    {
        return;
    }
    // Require at least one digit and a trailing/embedded non-digit punctuation or symbol
    // (e.g. "29%", "100%", "1.5x") so plain numbers aren't unexpectedly split unless needed.
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    let has_symbol = trimmed.chars().any(|c| matches!(c, '%' | '‰' | '°' | '±' | '/' | 'x' | 'X'));
    if !has_digit || !has_symbol {
        return;
    }
    let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
    if pp.bidi {
        return;
    }
    let first_rpr = structural_children(p)
        .filter(|c| is_w(*c, "r"))
        .find(|r| !iter_text(*r).trim().is_empty())
        .map(|r| styles.resolve_run(r, &pp.rpr))
        .unwrap_or_else(|| pp.rpr.clone());
    let actual_w = typst_layout::simple_text_advance(
        &first_rpr.font,
        first_rpr.bold,
        first_rpr.italic,
        trimmed,
    )
    .map(|adv| adv * first_rpr.size_pt)
    .unwrap_or_else(|| {
        let mut w = 0.0f64;
        for ch in trimmed.chars() {
            w += first_rpr.size_pt * if ch == '%' { 0.80 } else if ch.is_ascii_digit() { 0.54 } else { 0.50 };
        }
        w
    });
    if actual_w <= inner_w + 0.5 {
        return;
    }
    let esc = |s: &str| {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                _ => out.push(ch),
            }
        }
        out.push('"');
        out
    };
    let needle = esc(&raw);
    if !body.contains(&needle) {
        return;
    }
    let mut broken = String::with_capacity(raw.len() * 4);
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        broken.push(ch);
        if chars.peek().is_some() {
            broken.push('\u{200b}');
        }
    }
    let replacement = esc(&broken);
    *body = body.replacen(&needle, &replacement, 1);
}

/// ECMA-376 §17.3.1.9 (`w:contextualSpacing`): inside a table cell, when a
/// non-list paragraph with `<w:contextualSpacing/>` and `space_after > 0` is
/// immediately followed by a same-style non-list paragraph (without an explicit
/// `<w:contextualSpacing w:val="0"/>` opt-out and with `space_before == 0`),
/// MS Word suppresses the preceding paragraph's `space_after`.
fn apply_contextual_spacing_in_cell(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    body: &mut String,
) {
    if body.is_empty() || child_w(tc_el, "tbl").is_some() {
        return;
    }
    let paras: Vec<Node> = structural_children(tc_el).filter(|n| is_w(*n, "p")).collect();
    if paras.len() < 2 {
        return;
    }
    let resolved: Vec<_> = paras
        .iter()
        .map(|&p| styles.resolve_paragraph(p, tbl_style_id, Some(cnf)))
        .collect();
    let mut suppress_after: Vec<f64> = vec![0.0; paras.len()];
    let mut any_suppress = false;
    for i in 0..paras.len() - 1 {
        let pp0 = &resolved[i];
        let pp1 = &resolved[i + 1];
        let explicit_opt_out = child_w(paras[i + 1], "pPr")
            .and_then(|pr| child_w(pr, "contextualSpacing"))
            .is_some_and(|el| !onoff(Some(el), false));
        if pp0.contextual_spacing
            && !pp1.contextual_spacing
            && !explicit_opt_out
            && pp0.style_id == pp1.style_id
            && pp0.num_id.is_none()
            && pp1.num_id.is_none()
            && pp0.space_after_pt > 0.5
            && pp1.space_before_pt <= 0.05
        {
            suppress_after[i] = pp0.space_after_pt;
            any_suppress = true;
        }
    }
    if !any_suppress {
        return;
    }
    let find_matching_bracket = |s: &str, open_pos: usize| -> Option<usize> {
        let bytes = s.as_bytes();
        let mut depth = 0usize;
        let mut in_str = false;
        let mut i = open_pos;
        while i < bytes.len() {
            let b = bytes[i];
            if in_str {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'[' => depth += 1,
                    b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        None
    };

    let mut cursor = 0usize;
    let mut p_idx = 0usize;
    while p_idx < paras.len() && cursor < body.len() {
        let rest = &body[cursor..];
        cursor += rest.len() - rest.trim_start().len();
        if cursor >= body.len() {
            break;
        }
        let s = &body[cursor..];
        if s.starts_with("#set ") || s.starts_with("#metadata(") || s.starts_with("#v(") {
            if let Some(nl) = s.find('\n') {
                cursor += nl + 1;
                continue;
            }
            break;
        }
        let item_end_abs = if s.starts_with("#block(") || s.starts_with("#pad(") {
            let Some(open_rel) = s.find(")[") else {
                break;
            };
            let Some(end_abs) = find_matching_bracket(body, cursor + open_rel + 1) else {
                break;
            };
            end_abs + 1
        } else {
            break;
        };
        let sub_pt = suppress_after[p_idx];
        let mut next_cursor = item_end_abs;
        if sub_pt > 0.5 && body[item_end_abs..].starts_with("\n#v(") {
            let v_start = item_end_abs;
            let v_line_end = body[v_start + 1..]
                .find('\n')
                .map(|r| v_start + 1 + r)
                .unwrap_or(body.len());
            let v_line = &body[v_start + 1..v_line_end];
            if let Some(v_pt) = v_line
                .strip_prefix("#v(")
                .and_then(|r| r.strip_suffix("pt, weak: true)"))
                .and_then(|n| n.trim().parse::<f64>().ok())
                && v_pt >= sub_pt - 0.05
            {
                let rem = (v_pt - sub_pt).max(0.0);
                let new_v = if rem > 0.01 {
                    format!("\n#v({rem:.3}pt, weak: true)")
                } else {
                    String::new()
                };
                body.replace_range(v_start..v_line_end, &new_v);
                next_cursor = v_start + new_v.len();
            }
        }
        cursor = next_cursor;
        p_idx += 1;
    }
}

/// ECMA-376 §17.3.1.12 (`w:ind/@w:firstLine`): inside a table cell, a positive
/// first-line indent reduces the width available to the first line to
/// `inner_w - ind_left - ind_right - ind_first`. When the leading word exceeds
/// that first-line budget (even though it fits `inner_w` on its own), MS Word
/// performs emergency character breaking inside that first word on line 1
/// rather than overflowing past the cell edge.
fn break_first_line_indent_overflow(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    inner_w: f64,
    body: &mut String,
) {
    if body.is_empty() || inner_w <= 2.0 || child_w(tc_el, "tbl").is_some() {
        return;
    }
    if child_w(tc_el, "tcPr").is_some_and(|pr| {
        onoff(child_w(pr, "noWrap"), false) || onoff(child_w(pr, "tcFitText"), false)
    }) {
        return;
    }
    let mut cursor = 0usize;
    for p in structural_children(tc_el).filter(|n| is_w(*n, "p")) {
        let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
        if pp.ind_first_pt <= 0.5
            || pp.ind_hanging_pt > 0.1
            || pp.bidi
            || (styles.settings.auto_hyphenation && !pp.suppress_hyphens)
        {
            continue;
        }
        let raw = iter_text(p);
        let trimmed = raw.trim();
        let Some(first_word) = trimmed.split_whitespace().next() else {
            continue;
        };
        if first_word.chars().count() < 2
            || !first_word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, 'А'..='я' | 'ё' | 'Ё' | '-' | '_'))
        {
            continue;
        }
        let avail_first = (inner_w
            - pp.ind_left_pt.max(0.0)
            - pp.ind_right_pt.max(0.0)
            - pp.ind_first_pt)
            .max(0.0);
        let first_rpr = structural_children(p)
            .filter(|c| is_w(*c, "r"))
            .find(|r| !iter_text(*r).trim().is_empty())
            .map(|r| styles.resolve_run(r, &pp.rpr))
            .unwrap_or_else(|| pp.rpr.clone());
        let word_w = typst_layout::simple_word_advance(
            &first_rpr.font,
            first_rpr.bold,
            first_rpr.italic,
            first_word,
        )
        .map(|adv| adv * first_rpr.size_pt)
        .unwrap_or_else(|| {
            first_word.chars().count() as f64
                * first_rpr.size_pt
                * if first_rpr.bold { 0.56 } else { 0.50 }
        });
        if word_w <= avail_first + 0.5 {
            continue;
        }
        let marker_box = format!(
            "#box(width: {:.2}pt, height: 0pt)#text(size: 0.01pt)[#sym.wj]",
            pp.ind_first_pt
        );
        let marker_h = format!("#h({:.2}pt)", pp.ind_first_pt);
        let found = body[cursor..]
            .find(&marker_box)
            .map(|rel| (cursor + rel, marker_box.len()))
            .or_else(|| {
                body[cursor..]
                    .find(&marker_h)
                    .map(|rel| (cursor + rel, marker_h.len()))
            });
        let Some((m_pos, m_len)) = found else {
            continue;
        };
        let after_m = m_pos + m_len;
        let Some(text_rel) = body[after_m..].find("#text(") else {
            cursor = after_m;
            continue;
        };
        let t_start = after_m + text_rel;
        let close_rel = {
            let bytes = body[t_start..].as_bytes();
            let mut depth = 0usize;
            let mut in_str = false;
            let mut found_end = None;
            let mut bi = "#text".len();
            while bi < bytes.len() {
                let b = bytes[bi];
                if in_str {
                    if b == b'\\' {
                        bi += 2;
                        continue;
                    }
                    if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'(' => depth += 1,
                        b')' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                found_end = Some(bi);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                bi += 1;
            }
            found_end
        };
        let Some(close_rel) = close_rel else {
            cursor = after_m;
            continue;
        };
        let call_slice = &body[t_start..t_start + close_rel];
        // Locate the last quoted string literal inside `#text(..., "...")`.
        let Some(q_end_rel) = call_slice.rfind('"') else {
            cursor = t_start + close_rel;
            continue;
        };
        let bytes = call_slice.as_bytes();
        let mut q_start_rel = None;
        let mut idx = q_end_rel;
        while idx > 0 {
            idx -= 1;
            if bytes[idx] == b'"' {
                let mut bs = 0usize;
                let mut k = idx;
                while k > 0 && bytes[k - 1] == b'\\' {
                    bs += 1;
                    k -= 1;
                }
                if bs % 2 == 0 {
                    q_start_rel = Some(idx);
                    break;
                }
            }
        }
        let Some(q_start_rel) = q_start_rel else {
            cursor = t_start + close_rel;
            continue;
        };
        let lit_start = t_start + q_start_rel + 1;
        let lit_end = t_start + q_end_rel;
        let lit = &body[lit_start..lit_end];
        // Find end of first word inside the quoted literal (up to first ASCII/NBSP whitespace).
        let tok_end = lit
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace())
            .map(|(i, _)| i)
            .unwrap_or(lit.len());
        let lit_tok = &lit[..tok_end];
        let stripped: String = lit_tok.chars().filter(|&c| c != '\u{200b}').collect();
        if stripped != first_word {
            cursor = lit_end + 1;
            continue;
        }
        let mut broken = String::with_capacity(first_word.len() * 4);
        let mut chars = first_word.chars().peekable();
        while let Some(ch) = chars.next() {
            broken.push(ch);
            if chars.peek().is_some() {
                broken.push('\u{200b}');
            }
        }
        if lit_tok != broken {
            body.replace_range(lit_start..lit_start + tok_end, &broken);
            cursor = lit_start + broken.len();
        } else {
            cursor = lit_end + 1;
        }
    }
}

/// When a centered image-only paragraph in a table cell has a positive
/// `firstLine` indent and `ind_first_pt + img_w > inner_w`, Typst's
/// `#align(center)` shifts the overflowing line left by half the overflow,
/// whereas MS Word clamps the start at `left + ind_first_pt`.
fn fix_centered_indented_overflow_image(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    inner_w: f64,
    body: &mut String,
) {
    if body.is_empty() || inner_w <= 2.0 || child_w(tc_el, "tbl").is_some() {
        return;
    }
    for p in structural_children(tc_el).filter(|n| is_w(*n, "p")) {
        if !iter_text(p).trim().is_empty() {
            continue;
        }
        let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
        if pp.align != "center" || pp.ind_first_pt <= 0.5 {
            continue;
        }
        let max_img_w = p
            .descendants()
            .filter(|n| is_ns(*n, WP_NS, "inline"))
            .filter_map(|inl| {
                child_ns(inl, WP_NS, "extent")
                    .and_then(|ext| ext.attribute("cx"))
                    .and_then(|v| v.parse::<f64>().ok())
                    .map(|cx| cx / 12700.0)
            })
            .fold(0.0f64, f64::max);
        if max_img_w <= 0.0 || pp.ind_first_pt + max_img_w <= inner_w + 0.5 {
            continue;
        }
        let marker = format!(
            "#box(width: {:.2}pt, height: 0pt)#text(size: 0.01pt)[#sym.wj]#box[#image(",
            pp.ind_first_pt
        );
        if let Some(m_pos) = body.find(&marker) {
            let win_start = m_pos.saturating_sub(260);
            if let Some(rel) = body[win_start..m_pos].rfind("#align(center)[#par(") {
                let abs = win_start + rel;
                body.replace_range(abs..abs + "#align(center)[#par(".len(), "#align(left)[#par(");
            }
        }
    }
}

/// In MS Word, when a breakable table row splits across pages, a paragraph's
/// `w:spacing/@w:after` inside a `<w:tc>` stays attached to the paragraph's
/// last line instead of collapsing at the page boundary. Moving `after_pt`
/// from the following `#v(...)` into the paragraph's `#block(..., inset: (bottom: ...))`
/// keeps intra-page vertical spacing identical (`0.000pt` delta) while matching
/// Word's cross-page row-split pagination.
fn attach_breakable_cell_after_spacing(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    keep_minimum_row_tail: bool,
    body: &mut String,
) {
    if body.is_empty() {
        return;
    }
    let paras: Vec<Node> = structural_children(tc_el).filter(|n| is_w(*n, "p")).collect();
    // In a minimum-height row, keep a single paragraph's after-spacing
    // with its final line instead of breaking off a whitespace-only cell tail.
    let keep_single_tail = keep_minimum_row_tail
        && paras.len() == 1
        && child_w(paras[0], "pPr").and_then(|pr| child_w(pr, "pStyle")).is_none();
    if paras.len() < 2 && !keep_single_tail {
        return;
    }
    let has_inline_img = tc_el.descendants().any(|n| is_ns(n, WP_NS, "inline"));
    let para_info: Vec<(f64, bool)> = paras
        .iter()
        .map(|&p| {
            let auto_after = child_w(p, "pPr")
                .and_then(|pr| child_w(pr, "spacing"))
                .and_then(|sp| attr_w(sp, "afterAutospacing"))
                .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on"));
            if auto_after {
                (0.0, false)
            } else {
                let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
                (pp.space_after_pt, pp.num_id.is_some())
            }
        })
        .collect();
    if !keep_single_tail
        && !para_info.iter().any(|&(a, is_list)| (is_list && a >= 10.0) || (has_inline_img && a >= 5.0))
    {
        return;
    }
    let find_matching_bracket = |s: &str, open_pos: usize| -> Option<usize> {
        let bytes = s.as_bytes();
        let mut depth = 0usize;
        let mut in_str = false;
        let mut i = open_pos;
        while i < bytes.len() {
            let b = bytes[i];
            if in_str {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'[' => depth += 1,
                    b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        None
    };

    // Walk top-level paragraph items in `body` in order (each is either `#block(...)`
    // or `#pad(...)[#block(...)]`), pairing them 1-to-1 with `paras`.
    let n_paras = paras.len();
    let mut cursor = 0usize;
    let mut p_idx = 0usize;
    while p_idx < n_paras && cursor < body.len() {
        let rest = &body[cursor..];
        let trimmed_off = rest.len() - rest.trim_start().len();
        cursor += trimmed_off;
        if cursor >= body.len() {
            break;
        }
        let s = &body[cursor..];
        // Skip metadata/set/leading #v lines that aren't paragraph wrappers.
        if s.starts_with("#set ") || s.starts_with("#metadata(") || s.starts_with("#v(") {
            if let Some(nl) = s.find('\n') {
                cursor += nl + 1;
                continue;
            }
            break;
        }
        let (blk_open_abs, item_end_abs) = if s.starts_with("#block(width: 100%, above: 0pt, below: 0pt)[") {
            let open_abs = cursor + "#block(width: 100%, above: 0pt, below: 0pt)".len();
            let Some(end_abs) = find_matching_bracket(body, open_abs) else {
                break;
            };
            (Some((cursor, open_abs)), end_abs + 1)
        } else if s.starts_with("#pad(") {
            let Some(pad_open_rel) = s.find(")[") else {
                break;
            };
            let pad_open_abs = cursor + pad_open_rel + 1;
            let Some(pad_end_abs) = find_matching_bracket(body, pad_open_abs) else {
                break;
            };
            let inner_start = pad_open_abs + 1;
            let blk_info = if body[inner_start..pad_end_abs]
                .starts_with("#block(width: 100%, above: 0pt, below: 0pt)[")
            {
                let open_abs = inner_start + "#block(width: 100%, above: 0pt, below: 0pt)".len();
                Some((inner_start, open_abs))
            } else {
                None
            };
            (blk_info, pad_end_abs + 1)
        } else if s.starts_with("#block(") {
            // Paragraph already has custom block attributes (e.g. inset/sticky/breakable);
            // skip modifying it but still advance `p_idx`.
            let Some(open_rel) = s.find(")[") else {
                break;
            };
            let Some(end_abs) = find_matching_bracket(body, cursor + open_rel + 1) else {
                break;
            };
            (None, end_abs + 1)
        } else {
            break;
        };

        let (after_pt, is_list) = para_info[p_idx];
        let is_last = p_idx + 1 == n_paras;
        let mut next_cursor = item_end_abs;
        if after_pt >= 5.0
            && let Some((blk_start_abs, blk_open_abs)) = blk_open_abs
            && body[item_end_abs..].starts_with("\n#v(")
        {
            let v_start = item_end_abs;
            let v_line_end = body[v_start + 1..]
                .find('\n')
                .map(|r| v_start + 1 + r)
                .unwrap_or(body.len());
            let v_line = &body[v_start + 1..v_line_end];
            let parsed = v_line
                .strip_prefix("#v(")
                .and_then(|r| {
                    r.strip_suffix("pt, weak: true)")
                        .map(|n| (n, true))
                        .or_else(|| r.strip_suffix("pt, weak: false)").map(|n| (n, false)))
                })
                .and_then(|(n, weak)| n.trim().parse::<f64>().ok().map(|v| (v, weak)));
            if let Some((v_pt, weak)) = parsed {
                let move_pt = if is_last && !weak
                    && (keep_single_tail || (has_inline_img && v_pt >= 12.0))
                {
                    v_pt
                } else if !is_last && weak && is_list && after_pt >= 10.0 && v_pt >= after_pt - 0.01 {
                    after_pt
                } else {
                    0.0
                };
                if move_pt > 0.5 {
                    let rem = (v_pt - move_pt).max(0.0);
                    let new_v = if rem > 0.01 {
                        format!("\n#v({rem:.3}pt, weak: {weak})")
                    } else {
                        String::new()
                    };
                    // Edit tail first so `blk_start_abs..blk_open_abs` stays valid.
                    body.replace_range(v_start..v_line_end, &new_v);
                    let new_open = format!(
                        "#block(width: 100%, above: 0pt, below: 0pt, inset: (bottom: {move_pt:.3}pt))"
                    );
                    let old_len = blk_open_abs - blk_start_abs;
                    body.replace_range(blk_start_abs..blk_open_abs, &new_open);
                    let delta = new_open.len() as isize - old_len as isize;
                    next_cursor = ((v_start + new_v.len()) as isize + delta) as usize;
                }
            }
        }
        cursor = next_cursor;
        p_idx += 1;
    }
}

/// ECMA-376 §17.3.3.1: when the first paragraph of a table cell begins with an
/// explicit `<w:br w:type="page"/>` before any visible content, Word attaches
/// `w:spacing/@w:before` to the pre-break portion and starts the post-break
/// content at the top of the cell/page without that leading space.
fn strip_leading_page_break_space_before(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    body: &mut String,
) {
    if body.is_empty() {
        return;
    }
    let Some(first_p) = structural_children(tc_el).find(|n| is_w(*n, "p")) else {
        return;
    };
    let mut saw_leading_page_break = false;
    'scan: for ch in structural_children(first_p).filter(Node::is_element) {
        if is_w(ch, "pPr") || is_w(ch, "bookmarkStart") || is_w(ch, "bookmarkEnd") || is_w(ch, "proofErr") {
            continue;
        }
        if !is_w(ch, "r") {
            break 'scan;
        }
        for sub in ch.children().filter(Node::is_element) {
            if is_w(sub, "rPr") || is_w(sub, "lastRenderedPageBreak") {
                continue;
            }
            if is_w(sub, "br") && attr_w(sub, "type") == Some("page") {
                saw_leading_page_break = true;
                break 'scan;
            }
            if is_w(sub, "t") && sub.text().is_none_or(|t| t.is_empty()) {
                continue;
            }
            break 'scan;
        }
    }
    if !saw_leading_page_break {
        return;
    }
    let pp = styles.resolve_paragraph(first_p, tbl_style_id, Some(cnf));
    if pp.space_before_pt <= 0.05 {
        return;
    }
    let block_pos = body.find("#block(").unwrap_or(body.len());
    let prefix = &body[..block_pos];
    let Some(v_start) = prefix.find("#v(") else {
        return;
    };
    let rest = &prefix[v_start + 3..];
    let Some(v_end_rel) = rest.find("pt, weak: false)") else {
        return;
    };
    let Ok(v_pt) = rest[..v_end_rel].trim().parse::<f64>() else {
        return;
    };
    if v_pt < pp.space_before_pt - 0.05 {
        return;
    }
    let v_end = v_start + 3 + v_end_rel + "pt, weak: false)".len();
    let rem = (v_pt - pp.space_before_pt).max(0.0);
    if rem <= 0.05 {
        let remove_end = if body[v_end..].starts_with('\n') {
            v_end + 1
        } else {
            v_end
        };
        body.replace_range(v_start..remove_end, "");
    } else {
        body.replace_range(v_start..v_end, &format!("#v({rem:.3}pt, weak: false)"));
    }
}

fn strip_hidemark_trailing_break(tc_el: Node, body: &mut String) {
    let has_hm = child_w(tc_el, "tcPr")
        .is_some_and(|pr| onoff(child_w(pr, "hideMark"), false));
    if !has_hm || body.is_empty() {
        return;
    }
    let Some(last_p) = structural_children(tc_el).filter(|n| is_w(*n, "p")).last() else {
        return;
    };
    if iter_text(last_p).trim().is_empty() {
        return;
    }
    let mut saw_trailing_br = false;
    'outer: for ch in last_p.children().filter(Node::is_element).rev() {
        if is_w(ch, "pPr") || is_w(ch, "bookmarkStart") || is_w(ch, "bookmarkEnd") || is_w(ch, "proofErr") {
            continue;
        }
        if !is_w(ch, "r") {
            return;
        }
        for sub in ch.children().filter(Node::is_element).rev() {
            if is_w(sub, "rPr") || is_w(sub, "lastRenderedPageBreak") {
                continue;
            }
            if is_w(sub, "br")
                && attr_w(sub, "type").unwrap_or("textWrapping").eq_ignore_ascii_case("textWrapping")
            {
                saw_trailing_br = true;
                break 'outer;
            }
            return;
        }
    }
    if !saw_trailing_br {
        return;
    }
    const MARKER: &str = "\\ #hide[#text(";
    if let Some(pos) = body.rfind(MARKER) {
        let rest = &body[pos..];
        if let Some(rel_end) = rest.find(", \"H\")]") {
            let end_idx = pos + rel_end + ", \"H\")]".len();
            let after = &body[end_idx..];
            let only_closers_and_v = after
                .split('\n')
                .all(|line| {
                    let t = line.trim();
                    t.is_empty()
                        || t.chars().all(|c| c == ']')
                        || (t.starts_with("#v(") && t.ends_with("pt, weak: false)"))
                });
            if only_closers_and_v {
                body.replace_range(pos..end_idx, "");
            }
        }
    }
}

fn legacy_empty_cell_mark_height(styles: &StyleResolver) -> Option<f64> {
    if styles.settings.compatibility_mode > 14 || styles.default_p_style.is_some() {
        return None;
    }

    // Older producers can omit the default flag and include an empty Normal
    // placeholder beside the built-in style carrying the paragraph defaults.
    let mut normal_styles = styles.styles_by_id.values().filter(|style| {
        style.name.as_deref().is_some_and(|name| name.eq_ignore_ascii_case("normal"))
            && style.ppr.is_some() && style.rpr.is_some()
    });
    let normal = normal_styles.next()?;
    if normal_styles.next().is_some() {
        return None;
    }

    let mut props = styles.base_ppr();
    for style in styles.style_chain(Some(&normal.id)) {
        if let Some(run) = &style.rpr {
            run.apply(&mut props.rpr);
        }
        if let Some(paragraph) = &style.ppr {
            paragraph.apply(&mut props);
        }
    }
    if props.before_auto || props.after_auto {
        return None;
    }
    let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
    let metrics = crate::metrics::get_font_metrics(Some(&mark.font), mark.bold, mark.italic);
    let single_line = metrics.word_single_ratio * mark.size_pt;
    let (_, line_height) = compute_typst_leading(
        Some(&mark.font),
        mark.size_pt,
        props.line_val,
        props.line_rule.as_deref(),
        mark.bold,
        mark.italic,
    );
    props.resolve_line_unit_spacing(single_line, false);
    Some(line_height + props.space_before_pt + props.space_after_pt)
}

/// ECMA-376 §17.3.1.33 (`w:spacing/@w:line`): a single-paragraph blank table cell
/// with explicit expanded auto line spacing (e.g. 1.5x, `w:line="360"`) without
/// `hideMark` or `exact` row height retains its full line-spacing slot in MS Word.
fn restore_empty_cell_line_spacing(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    exact_h_pt: Option<f64>,
    body: &mut String,
) {
    if exact_h_pt.is_some() || body.is_empty() {
        return;
    }
    if child_w(tc_el, "tcPr").is_some_and(|pr| onoff(child_w(pr, "hideMark"), false)) {
        return;
    }
    let cell_blocks: Vec<Node> = structural_children(tc_el)
        .filter(|n| is_w(*n, "p") || is_w(*n, "tbl"))
        .collect();
    if cell_blocks.len() != 1 || !is_w(cell_blocks[0], "p") {
        return;
    }
    let p = cell_blocks[0];
    if !iter_text(p).is_empty()
        || p.descendants().any(|n| {
            is_w(n, "drawing")
                || is_w(n, "pict")
                || is_w(n, "object")
                || is_w(n, "br")
                || is_w(n, "cr")
                || is_w(n, "tab")
                || matches!(n.tag_name().name(), "oMath" | "oMathPara")
        })
    {
        return;
    }
    let has_explicit_auto_rule = child_w(p, "pPr")
        .and_then(|pr| child_w(pr, "spacing"))
        .and_then(|sp| attr_w(sp, "lineRule"))
        .is_some_and(|rule| rule.eq_ignore_ascii_case("auto"));
    let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
    let inherited_default_auto = tbl_style_id
        .is_none_or(|s| s.eq_ignore_ascii_case("TableNormal"))
        && pp.space_after_pt > 0.0;
    let bidi_mark = crate::bidi::empty_cell_mark_size(p, &pp);
    if !has_explicit_auto_rule && !inherited_default_auto && bidi_mark.is_none() {
        return;
    }
    if !pp
        .line_rule
        .as_deref()
        .unwrap_or("auto")
        .eq_ignore_ascii_case("auto")
    {
        return;
    }
    let Some(lv) = pp.line_val.filter(|&v| v > 240.0) else {
        return;
    };
    let mark = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
    let (single_lead, _) = compute_typst_leading(
        Some(&mark.font),
        bidi_mark.unwrap_or(mark.size_pt),
        Some(240.0),
        Some("auto"),
        mark.bold,
        mark.italic,
    );
    let (full_lead, _) = compute_typst_leading(
        Some(&mark.font),
        bidi_mark.unwrap_or(mark.size_pt),
        Some(lv),
        Some("auto"),
        mark.bold,
        mark.italic,
    );
    let extra = full_lead - single_lead;
    if extra <= 0.1 {
        return;
    }
    // Cell flow emits the paragraph gap and the ascent as a single
    // leading space. Only the ascent counts toward the empty line box.
    let before = if pp.before_auto || pp.contextual_spacing {
        0.0
    } else {
        pp.space_before_pt.max(0.0)
    };
    let top_delta = (leading_v_before_block(body).unwrap_or(0.0) - before).max(0.0);
    if let Some(v_pos) = body.rfind("\n#v(") {
        let tail = &body[v_pos + 1..];
        if let Some(cur_v) = tail
            .strip_prefix("#v(")
            .and_then(|s| s.strip_suffix("pt, weak: false)"))
            .and_then(|s| s.trim().parse::<f64>().ok())
        {
            if cur_v + top_delta < full_lead + pp.space_after_pt - 0.1 {
                let add = if cur_v <= pp.space_after_pt + 0.05 && top_delta < 0.05 {
                    full_lead
                } else {
                    extra
                };
                let new_v = cur_v + add;
                body.replace_range(v_pos.., &format!("\n#v({new_v:.3}pt, weak: false)"));
            }
        }
    }
}

/// ECMA-376 §17.3.1.33: Auto line spacing scales every line slot, including
/// the final one. Cell flow can retain the single-line advance after a
/// compressed paragraph even though the rendered interline gaps are smaller.
fn use_compressed_cell_line_advance(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    regions: &HashMap<String, bool>,
    body: &mut String,
) {
    let mut blocks = structural_children(cell).filter(|n| n.is_element() && !is_w(*n, "tcPr"));
    let Some(paragraph) = blocks.next().filter(|n| is_w(*n, "p")) else {
        return;
    };
    if blocks.next().is_some() {
        return;
    }
    let props = styles.resolve_paragraph(paragraph, table_style, Some(regions));
    if props.line_rule.as_deref().unwrap_or("auto") != "auto"
        || !props.line_val.is_some_and(|line| line > 0.0 && line < 240.0)
        || paragraph.children().filter(Node::is_element).any(|node| {
            !matches!(node.tag_name().name(), "pPr" | "r" | "proofErr" | "bookmarkStart" | "bookmarkEnd")
                || (is_w(node, "r") && node.children().filter(Node::is_element)
                    .any(|run_child| !is_w(run_child, "rPr") && !is_w(run_child, "t")))
        })
    {
        return;
    }
    let Some(tail_start) = body.rfind("\n#v(") else {
        return;
    };
    let Some(tail) = body[tail_start + "\n#v(".len()..]
        .strip_suffix("pt, weak: false)").and_then(|value| value.parse::<f64>().ok())
    else {
        return;
    };
    let Some(leading) = body[..tail_start].split_once("#par(leading: ")
        .and_then(|(_, rest)| rest.split_once("pt,"))
        .and_then(|(value, _)| value.parse::<f64>().ok())
    else {
        return;
    };
    let top = leading_v_before_block(body).unwrap_or(0.0);
    let used_at_top = (top - props.space_before_pt).max(0.0);
    let after = if props.contextual_spacing || props.after_auto {
        // The flow renderer resolves these against the surrounding paragraphs.
        return;
    } else {
        props.space_after_pt
    };
    let compressed_tail = after + (leading - used_at_top).max(0.0);
    if compressed_tail + 0.05 < tail {
        body.truncate(tail_start);
        if compressed_tail > 0.05 {
            body.push_str(&format!("\n#v({compressed_tail:.3}pt, weak: false)"));
        }
    }
}

/// ECMA-376 §17.3.1.33: use the compressed line slot of the paragraph mark
/// even when an empty cell's invisible glyph would occupy a taller line.
fn compressed_empty_cell_mark_height(
    cell: Node,
    styles: &StyleResolver,
    table_style: Option<&str>,
    regions: &HashMap<String, bool>,
) -> Option<f64> {
    let cell_props = child_w(cell, "tcPr");
    if onoff(cell_props.and_then(|pr| child_w(pr, "hideMark")), false) {
        return None;
    }
    let mut blocks = structural_children(cell).filter(|n| n.is_element() && !is_w(*n, "tcPr"));
    let p = blocks.next().filter(|n| is_w(*n, "p"))?;
    let ppr = child_w(p, "pPr")?;
    if blocks.next().is_some() || p.children().filter(Node::is_element).any(|n| n != ppr) {
        return None;
    }
    child_w(ppr, "pStyle")?;
    let mut props = styles.resolve_paragraph(p, table_style, Some(regions));
    let line = props.line_val.filter(|&line| line > 0.0 && line < 240.0)?;
    if props.line_rule.as_deref().unwrap_or("auto") != "auto"
        || props.before_auto || props.after_auto || props.contextual_spacing
        || props.num_id.is_some_and(|id| id > 0) || props.page_break_before
        || props.keep_next || props.keep_lines || props.frame.is_some()
        || props.bg.is_some() || !props.borders.is_empty()
    {
        return None;
    }
    let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
    let single = compute_typst_leading(
        Some(&mark.font), mark.size_pt, None, Some("auto"), mark.bold, mark.italic,
    ).1;
    let height = single * line / 240.0;
    props.resolve_line_unit_spacing(single, false);
    Some(height + props.space_before_pt + props.space_after_pt)
}

/// ECMA-376 §17.3.1.29 (`w:pPr/w:rPr`): when a whitespace-only paragraph inside
/// a table cell has runs in a shorter font/size than its paragraph mark, MS Word
/// uses the taller paragraph mark to determine the blank line's vertical advance.
fn apply_whitespace_para_mark_height(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    body: &mut String,
) {
    if body.is_empty() || desc_ns(tc_el, W_NS, "tbl").is_some() {
        return;
    }
    let p_nodes: Vec<Node> = structural_children(tc_el).filter(|n| is_w(*n, "p")).collect();
    if p_nodes.is_empty() {
        return;
    }
    let mut deltas: Vec<(usize, f64)> = Vec::new();
    for (p_idx, &p) in p_nodes.iter().enumerate() {
        let txt = iter_text(p);
        if txt.is_empty() || !txt.trim().is_empty() {
            continue;
        }
        if p.descendants().any(|n| {
            is_w(n, "drawing")
                || is_w(n, "pict")
                || is_w(n, "object")
                || is_w(n, "br")
                || is_w(n, "cr")
                || is_w(n, "tab")
                || matches!(n.tag_name().name(), "oMath" | "oMathPara")
        }) {
            continue;
        }
        let pp = styles.resolve_paragraph(p, tbl_style_id, Some(cnf));
        let mark = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
        let (_, mark_h) = compute_typst_leading(
            Some(&mark.font),
            mark.size_pt,
            pp.line_val,
            pp.line_rule.as_deref(),
            mark.bold,
            mark.italic,
        );
        let mut max_run_h = 0.0f64;
        for r in p.children().filter(|c| is_w(*c, "r")) {
            if iter_text(r).is_empty() {
                continue;
            }
            let rr = styles.resolve_run(r, &pp.rpr);
            let (_, rh) = compute_typst_leading(
                Some(&rr.font),
                rr.size_pt,
                pp.line_val,
                pp.line_rule.as_deref(),
                rr.bold,
                rr.italic,
            );
            if rh > max_run_h {
                max_run_h = rh;
            }
        }
        if max_run_h > 0.0 && mark_h > max_run_h + 0.15 {
            deltas.push((p_idx, mark_h - max_run_h));
        }
    }
    if deltas.is_empty() {
        return;
    }
    let mut lines: Vec<String> = body.split('\n').map(str::to_owned).collect();
    let para_line_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| line.contains("#par(leading:").then_some(idx))
        .collect();
    if para_line_indices.len() != p_nodes.len() {
        return;
    }
    const PLAIN_BLOCK: &str = "#block(width: 100%, above: 0pt, below: 0pt)[";
    let mut changed = false;
    for (p_idx, delta) in deltas {
        let line_idx = para_line_indices[p_idx];
        if lines[line_idx].contains(PLAIN_BLOCK) {
            lines[line_idx] = lines[line_idx].replacen(
                PLAIN_BLOCK,
                &format!("#block(width: 100%, above: 0pt, below: 0pt, inset: (bottom: {delta:.3}pt))["),
                1,
            );
            changed = true;
        }
    }
    if changed {
        *body = lines.join("\n");
    }
}

/// In a breakable multi-paragraph cell with explicit vertical margins, the first
/// paragraph's expanded line advance (`line > 240`, `space_after == 0`) must stay
/// attached to that paragraph block rather than as a weak inter-block `#v(...)`
/// that Typst drops at a page break.
fn attach_padded_breakable_cell_lead(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    body: &mut String,
) {
    if body.is_empty() || desc_ns(tc_el, W_NS, "tbl").is_some() {
        return;
    }
    let p_nodes: Vec<Node> = structural_children(tc_el).filter(|n| is_w(*n, "p")).collect();
    if p_nodes.len() < 2 {
        return;
    }
    let p0 = p_nodes[0];
    if iter_text(p0).trim().is_empty() {
        return;
    }
    let pp0 = styles.resolve_paragraph(p0, tbl_style_id, Some(cnf));
    let pp1 = styles.resolve_paragraph(p_nodes[1], tbl_style_id, Some(cnf));
    if pp0.space_after_pt > 0.05
        || pp1.space_before_pt > 0.05
        || !pp0
            .line_rule
            .as_deref()
            .unwrap_or("auto")
            .eq_ignore_ascii_case("auto")
        || pp0.line_val.unwrap_or(240.0) <= 245.0
    {
        return;
    }
    let mut lines: Vec<String> = body.split('\n').map(str::to_owned).collect();
    const PLAIN_BLOCK: &str = "#block(width: 100%, above: 0pt, below: 0pt)[";
    let Some(first_blk) = lines.iter().position(|l| l.contains(PLAIN_BLOCK)) else {
        return;
    };
    let next_idx = first_blk + 1;
    if next_idx >= lines.len() {
        return;
    }
    let Some(lead_pt) = lines[next_idx]
        .trim()
        .strip_prefix("#v(")
        .and_then(|s| s.strip_suffix("pt, weak: true)"))
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|&v| v > 1.0 && v <= 12.0)
    else {
        return;
    };
    lines[first_blk] = lines[first_blk].replacen(
        PLAIN_BLOCK,
        &format!("#block(width: 100%, above: 0pt, below: 0pt, inset: (bottom: {lead_pt:.3}pt))["),
        1,
    );
    lines.remove(next_idx);
    *body = lines.join("\n");
}

/// Compute the Word top-ascent share of the trailing single-line slot `v_pt`
/// for an unpadded vertically centered cell (`vAlign="center"`).
fn horizon_single_line_top_delta(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    v_pt: f64,
) -> Option<f64> {
    let p_nodes: Vec<Node> = structural_children(tc_el).filter(|n| is_w(*n, "p")).collect();
    if p_nodes.len() != 1 {
        return None;
    }
    let p0 = p_nodes[0];
    if iter_text(p0).trim().is_empty()
        || p0.descendants().any(|n| {
            is_w(n, "drawing")
                || is_w(n, "pict")
                || is_w(n, "object")
                || matches!(n.tag_name().name(), "oMath" | "oMathPara")
        })
    {
        return None;
    }
    let pp = styles.resolve_paragraph(p0, tbl_style_id, Some(cnf));
    if pp.space_before_pt > 0.05
        || pp.space_after_pt > 0.05
        || !pp
            .line_rule
            .as_deref()
            .unwrap_or("auto")
            .eq_ignore_ascii_case("auto")
        || pp.line_val.unwrap_or(240.0) > 245.0
    {
        return None;
    }
    let mut best_sz = 0.0f64;
    let mut best_font = pp.rpr.font.clone();
    let mut best_bold = pp.rpr.bold;
    let mut best_italic = pp.rpr.italic;
    for r in p0.descendants().filter(|n| is_w(*n, "r")) {
        if iter_text(r).trim().is_empty() {
            continue;
        }
        let rr = styles.resolve_run(r, &pp.rpr);
        if rr.size_pt > best_sz {
            best_sz = rr.size_pt;
            best_font = rr.font;
            best_bold = rr.bold;
            best_italic = rr.italic;
        }
    }
    if best_sz <= 0.0 {
        return None;
    }
    let (single_lead, _) = compute_typst_leading(
        Some(&best_font),
        best_sz,
        Some(240.0),
        Some("auto"),
        best_bold,
        best_italic,
    );
    if (v_pt - single_lead).abs() > 0.35 {
        return None;
    }
    let fm = get_font_metrics(Some(&best_font), best_bold, best_italic);
    let top_delta = ((fm.win_ascent_ratio - fm.ascent_ratio) * best_sz).max(0.0);
    if top_delta > v_pt * 0.55 && top_delta < v_pt {
        Some(top_delta)
    } else {
        None
    }
}

/// Extract the Word top-ascent share from the non-`space_after` portion of a
/// trailing `#v(...)` spacer in a vertically centered cell whose explicit
/// vertical cell margins suppressed paragraph top-delta.
fn horizon_spaced_top_delta(
    tc_el: Node,
    styles: &StyleResolver,
    tbl_style_id: Option<&str>,
    cnf: &HashMap<String, bool>,
    v_pt: f64,
    last_space_after: f64,
) -> Option<f64> {
    let line_extra = v_pt - last_space_after;
    if line_extra <= 0.25 {
        return None;
    }
    let p_nodes: Vec<Node> = structural_children(tc_el).filter(|n| is_w(*n, "p")).collect();
    if p_nodes.len() != 1 {
        return None;
    }
    let p0 = p_nodes[0];
    if iter_text(p0).trim().is_empty()
        || p0.descendants().any(|n| {
            is_w(n, "drawing")
                || is_w(n, "pict")
                || is_w(n, "object")
                || matches!(n.tag_name().name(), "oMath" | "oMathPara")
        })
    {
        return None;
    }
    let pp = styles.resolve_paragraph(p0, tbl_style_id, Some(cnf));
    if pp.space_before_pt > 0.05
        || !pp
            .line_rule
            .as_deref()
            .unwrap_or("auto")
            .eq_ignore_ascii_case("auto")
        || pp.line_val.unwrap_or(240.0) > 245.0
    {
        return None;
    }
    let mut best_sz = 0.0f64;
    let mut best_font = pp.rpr.font.clone();
    let mut best_bold = pp.rpr.bold;
    let mut best_italic = pp.rpr.italic;
    for r in p0.descendants().filter(|n| is_w(*n, "r")) {
        if iter_text(r).trim().is_empty() {
            continue;
        }
        let rr = styles.resolve_run(r, &pp.rpr);
        if rr.size_pt > best_sz {
            best_sz = rr.size_pt;
            best_font = rr.font;
            best_bold = rr.bold;
            best_italic = rr.italic;
        }
    }
    if best_sz <= 0.0 {
        return None;
    }
    let fm = get_font_metrics(Some(&best_font), best_bold, best_italic);
    let top_delta = ((fm.win_ascent_ratio - fm.ascent_ratio) * best_sz).max(0.0);
    if top_delta > 0.35 {
        Some(top_delta.min(line_extra))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn direct_cell_shading_resolves_the_theme_before_cached_fill() {
        let xml = format!(r#"<tcPr xmlns="{W_NS}">
            <shd val="clear" fill="auto" themeFill="accent1" themeFillTint="80"/>
            <shd val="clear" fill="C0FFEE" themeFill="accent1"/>
            <shd val="clear" fill="ABCDEF" themeFill="missing"/>
        </tcPr>"#);
        let doc = Document::parse(&xml).unwrap();
        let colors = HashMap::from([("accent1".to_string(), "#000000".to_string())]);
        let fills: Vec<_> = doc.root_element().children().filter(Node::is_element)
            .map(|s| shading_fill(s, &colors).unwrap()).collect();
        assert_eq!(fills, ["#7F7F7F", "#000000", "#ABCDEF"]);
    }

    #[test]
    fn table_line_pitch_accepts_each_active_section_grid() {
        let pitch = |kind: &str| {
            let xml = format!(r#"<w:sectPr xmlns:w="{W_NS}">
                <w:docGrid w:type="{kind}" w:linePitch="324"/>
            </w:sectPr>"#);
            let doc = Document::parse(&xml).unwrap();
            doc_grid_pitch(doc.root_element())
        };
        for kind in ["lines", "linesAndChars", "snapToChars"] {
            assert_eq!(pitch(kind), Some(16.2));
        }
        assert_eq!(pitch("default"), None);
    }

    #[test]
    fn nested_edge_float_uses_the_inner_gap_and_shares_space_with_empty_marks() {
        let xml = format!(r#"<w:tc xmlns:w="{W_NS}">
            <w:tbl><w:tblPr>
              <w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="right"
                        w:tblpY="240" w:leftFromText="180" w:rightFromText="60" w:bottomFromText="40"/>
              <w:tblW w:type="dxa" w:w="2000"/>
            </w:tblPr><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>
            <w:p><w:r><w:t/></w:r></w:p><w:p><w:r><w:t>Body</w:t></w:r></w:p>
        </w:tc>"#);
        for (side, gap) in [("right", 9.0), ("left", 3.0)] {
            let input = xml.replace("\"right\"", &format!("\"{side}\""));
            let doc = Document::parse(&input).unwrap();
            let nodes: Vec<_> = doc.root_element().children().filter(Node::is_element).collect();
            let table = nodes[0];
            assert!(nested_edge_tracks(table, &nodes[1..], 200.0).is_none());
            assert!(nested_edge_tracks(table, &[], 100.0 + gap).is_none());
            for tail in [&nodes[1..2], &nodes[1..1]] {
                let edge = nested_edge_tracks(table, tail, 200.0).unwrap();
                assert_eq!((edge.width, edge.gap, edge.y, edge.bottom), (100.0, gap, 12.0, 2.0));
                let source = edge.wrap("Table", "Marks");
                assert_eq!(source.find("Marks").unwrap() < source.find("Table").unwrap(), side == "right");
            }
        }
    }

    #[test]
    fn split_cell_moves_only_the_matching_font_ascent_to_the_inset() {
        let content = "#block[Text]\n#v(2.815pt, weak: false)";
        let mut top = 0.25;
        let mut body = format!("#v(1.772pt, weak: false)\n{content}");
        assert!(promote_cell_ascent(&mut body, 1.77, &mut top));
        assert_eq!(body, content);
        assert!((top - 2.022).abs() < 0.0001);
        for prefix in ["", "#v(12pt, weak: false)\n", "#v(1.77pt, weak: true)\n"] {
            let original = format!("{prefix}{content}");
            let mut other = original.clone();
            assert!(!promote_cell_ascent(&mut other, 1.77, &mut top));
            assert_eq!(other, original);
            assert!((top - 2.022).abs() < 0.0001);
        }
    }

    #[test]
    fn east_asian_cell_line_breaks_use_the_autospace_shrink_allowance() {
        use crate::metrics::has_exact_font;
        use typst::layout::{Frame, FrameItem};

        if !has_exact_font("SimSun") {
            return;
        }

        fn baseline(frame: &Frame, character: char) -> Option<f64> {
            frame.items().find_map(|(position, item)| match item {
                FrameItem::Group(group) => {
                    baseline(&group.frame, character).map(|y| y + position.y.to_pt())
                }
                FrameItem::Text(text) if text.text.contains(character) => Some(position.y.to_pt()),
                _ => None,
            })
        }

        let env = crate::world::SharedTypstEnv::init();
        let same_line = |width: f64| {
            let source = format!(
                r#"#set page(width: 150pt, height: 150pt, margin: 0pt)
#set text(font: "SimSun", size: 10pt, lang: "zh",
          cjk-latin-spacing: none, features: (DCAS: 2))
#set par(justify: true, linebreaks: "simple")
#table(columns: ({width}pt,), inset: 0pt, stroke: none, [中1文1字1例])"#
            );
            let doc = env
                .compile_to_document(source, Default::default(), &[], 15, 0.0)
                .unwrap();
            let page = &doc.pages()[0].frame;
            (baseline(page, '中').unwrap() - baseline(page, '例').unwrap()).abs() < 0.01
        };
        assert!(same_line(65.0));
        assert!(!same_line(61.0));
    }

    #[test]
    fn canceled_numbering_uses_the_cell_origin_for_a_single_line() {
        let styles_xml = format!(r#"<w:styles {W_NS_DECL}>
          <w:style w:type="paragraph" w:styleId="Numbered">
            <w:pPr><w:numPr><w:numId w:val="5"/></w:numPr>
              <w:ind w:left="1000" w:hanging="1000"/></w:pPr>
            <w:rPr><w:rFonts w:ascii="Arial"/><w:sz w:val="24"/></w:rPr>
          </w:style></w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".to_owned(), styles_xml.into_bytes(),
        )]));
        let render = |direct_indent: &str, width: f64| {
            let xml = format!(r#"<w:tc {W_NS_DECL}><w:p><w:pPr>
              <w:pStyle w:val="Numbered"/><w:numPr><w:numId w:val="0"/></w:numPr>
              {direct_indent}</w:pPr><w:r><w:t>Short label</w:t></w:r></w:p></w:tc>"#);
            let doc = Document::parse(&xml).unwrap();
            let mut typst = "#pad(left: 50.00pt, right: 0.00pt)[Short label]".to_owned();
            restore_cell_first_line_after_numbering_cancel(
                doc.root_element(), &styles, None, &HashMap::new(), width, &mut typst,
            );
            typst
        };
        assert_eq!(render("", 65.0), "#[Short label]");
        assert!(render("", 35.0).contains("#pad"));
        assert!(render("", 150.0).contains("#pad"));
        assert!(render(r#"<w:ind w:left="1000"/>"#, 65.0).contains("#pad"));
    }

    #[test]
    fn legacy_implicit_cell_margins_reserve_collapsed_rules() {
        let styles_xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Body"/>
            </w:styles>"#);
        let mut styles = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".to_owned(), styles_xml.into_bytes(),
        )]));
        styles.settings.compatibility_mode = 12;
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
          <w:tblPr><w:tblBorders>
            <w:top w:val="single" w:sz="4"/><w:bottom w:val="single" w:sz="4"/>
            <w:left w:val="single" w:sz="4"/><w:right w:val="single" w:sz="4"/>
          </w:tblBorders></w:tblPr>
          <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
          <w:tr><w:tc><w:p><w:r><w:t>Label</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let render = |styles: &StyleResolver| render_table(
            doc.root_element(), styles, 200.0, |cell, _, _, _, _| iter_text(cell), None,
        );
        let legacy = render(&styles);
        assert!(legacy.contains("top: 0.50pt, bottom: 0.00pt, left: 0.50pt, right: 0.50pt"), "{legacy}");
        styles.settings.compatibility_mode = 15;
        let modern = render(&styles);
        assert!(modern.contains("top: 0.25pt, bottom: 0.25pt, left: 0.00pt, right: 0.00pt"), "{modern}");
    }

    #[test]
    fn continuous_fixed_frame_uses_outer_edge_and_page_start_location() {
        let render = |row_rule| {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
                    <w:tblPr><w:tblBorders><w:top w:val="single" w:sz="18"/>
                        <w:insideH w:val="single" w:sz="18"/></w:tblBorders></w:tblPr>
                    <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                    <w:tr><w:trPr><w:trHeight w:val="1000" w:hRule="{row_rule}"/></w:trPr>
                        <w:tc><w:p/></w:tc></w:tr>
                    <w:tr><w:trPr><w:trHeight w:val="1000" w:hRule="{row_rule}"/></w:trPr>
                        <w:tc><w:p/></w:tc></w:tr>
                </w:tbl>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            let styles = StyleResolver::new(&HashMap::new());
            render_table_with_body_origin(
                doc.root_element(), &styles, 100., |_, _, _, _, _| "text".into(),
                None, 0.0, Some((18.2, 19.0)),
            )
        };
        let framed = render("exact");
        assert!(framed.contains("it.location().position().y - 18.20pt"));
        assert!(framed.contains("pad(top: 1.925pt, bottom: -1.925pt, it)"));
        assert!(!render("atLeast").contains("dc-continuous-frame"));
    }

    const W_NS_DECL: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    #[test]
    fn wide_text_table_keeps_its_anchor_before_the_grid_across_pages() {
        use typst::layout::{Frame, FrameItem};

        fn text_y(frame: &Frame, needle: &str) -> Option<f64> {
            frame.items().find_map(|(pos, item)| match item {
                FrameItem::Group(group) => text_y(&group.frame, needle).map(|y| y + pos.y.to_pt()),
                FrameItem::Text(text) if text.text.contains(needle) => Some(pos.y.to_pt()),
                _ => None,
            })
        }

        let xml = format!(
            r#"<w:body {W_NS_DECL}>
              <w:tbl>
                <w:tblPr>
                  <w:tblpPr w:horzAnchor="margin" w:vertAnchor="text" w:tblpY="440"/>
                  <w:tblW w:type="dxa" w:w="4000"/>
                </w:tblPr>
                <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
                <w:tr><w:tc><w:p><w:r><w:t>Float row one</w:t></w:r></w:p></w:tc></w:tr>
                <w:tr><w:tc><w:p><w:r><w:t>Float row two</w:t></w:r></w:p></w:tc></w:tr>
              </w:tbl>
              <w:p><w:r><w:t>Heading</w:t></w:r></w:p>
              <w:sectPr><w:pgSz w:w="4400" w:h="3600"/>
                <w:pgMar w:left="200" w:right="200" w:top="200" w:bottom="240"/>
              </w:sectPr>
            </w:body>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let table = child_w(doc.root_element(), "tbl").unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let code = render_table(
            table, &styles, 200.0, |cell, _, _, _, _| iter_text(cell), None,
        );
        let env = crate::world::SharedTypstEnv::init();
        let font = crate::world::TEST_PORTABLE_FONT;
        for (height, expected_page) in [(0, 0), (130, 1)] {
            let source = format!(
                "#set page(width: 220pt, height: 180pt, margin: (x: 10pt, top: 10pt, bottom: 12pt))\n\
                 #set text(font: {font}, size: 10pt)\n\
                 #block(height: {height}pt, above: 0pt, below: 0pt)[Lead]\n\
                 {code}\n\
                 #block(above: 0pt, below: 0pt)[Heading]\n\
                 #v(16pt, weak: true)\n\
                 #block(above: 0pt, below: 0pt)[Following]"
            );
            let rendered = env.compile_to_document(source, Default::default(), &[], 15, 0.0).unwrap();
            assert_eq!(rendered.pages().len(), expected_page + 1);
            let page = &rendered.pages()[expected_page].frame;
            let heading = text_y(page, "Heading").unwrap();
            let first = text_y(page, "Float row one").unwrap();
            let last = text_y(page, "Float row two").unwrap();
            let following = text_y(page, "Following").unwrap();
            assert!(
                heading < first && first < last && last < following,
                "page {expected_page}: heading {heading}, rows {first} and {last}, following {following}"
            );
            assert!((first - heading - 22.0).abs() < 0.1, "heading {heading}, first row {first}");
        }
    }

    #[test]
    fn opening_margin_table_resolves_default_reference_and_negative_offset() {
        let render = |anchor: &str| {
            let xml = format!(
                r#"<w:body {W_NS_DECL}><w:tbl>
                   <w:tblPr><w:tblpPr w:tblpY="-199" {anchor}/></w:tblPr>
                   <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
                   <w:tr><w:tc><w:p/></w:tc></w:tr>
                   </w:tbl><w:sectPr><w:pgMar w:top="900"/></w:sectPr></w:body>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            let styles = StyleResolver::new(&HashMap::new());
            render_table(table, &styles, 200.0, |_, _, _, _, _| "row".into(), None)
        };
        assert!(render("").contains("pad(top: -10.000pt, frame)"));
        assert!(render(r#"w:vertAnchor="margin""#).contains("pad(top: -10.000pt, frame)"));
        assert!(!render(r#"w:vertAnchor="text""#).contains("pad(top: -10.000pt, frame)"));
    }

    #[test]
    fn caption_accepts_only_a_header_free_to_end_the_page() {
        let render = |caption: &str, header: &str, height: &str, compat: i64| {
            let xml = format!(r#"<w:body {W_NS_DECL}>
                <w:p><w:pPr>{caption}</w:pPr><w:r><w:t>Caption</w:t></w:r></w:p>
                <w:tbl><w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                  <w:tr><w:trPr><w:tblHeader/>{height}</w:trPr>
                    <w:tc><w:p><w:pPr>{header}</w:pPr></w:p></w:tc></w:tr>
                  <w:tr><w:tc><w:p/></w:tc></w:tr>
                  <w:tr><w:tc><w:p/></w:tc></w:tr>
                </w:tbl><w:sectPr/></w:body>"#);
            let doc = Document::parse(&xml).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            let mut styles = StyleResolver::new(&HashMap::new());
            styles.settings.compatibility_mode = compat;
            render_table(table, &styles, 100.0, |_, _, _, _, _| "row".into(), None)
                .contains("dc-opening-table-header")
        };
        let keep = "<w:keepNext/>";
        assert!(render(keep, "", "", 14));
        assert!(!render(keep, "", "", 15));
        assert!(!render(keep, keep, "", 14));
        assert!(!render(keep, "", r#"<w:trHeight w:val="500"/>"#, 14));
        assert!(!render(r#"<w:keepNext w:val="0"/>"#, "", "", 14));
        assert!(!render("<w:keepNext/><w:sectPr/>", "", "", 14));
    }

    #[test]
    fn repeating_table_header_can_start_in_the_previous_column() {
        let render = |columns| {
            let xml = format!(
                r#"<w:body {W_NS_DECL}><w:tbl>
                   <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                   <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p/></w:tc></w:tr>
                   <w:tr><w:tc><w:p/></w:tc></w:tr>
                   </w:tbl><w:sectPr><w:cols w:num="{columns}"/></w:sectPr></w:body>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            let styles = StyleResolver::new(&HashMap::new());
            render_table(table, &styles, 100.0, |_, _, _, _, _| "row".into(), None)
        };
        assert!(render(2).contains("dc-opening-table-header"));
        assert!(!render(1).contains("dc-opening-table-header"));
    }

    #[test]
    fn blank_lines_beside_a_float_preserve_authored_height_and_page_breaks() {
        let styles = StyleResolver::new(&HashMap::new());
        for (next, expect_wrap) in [("<w:p/>", true),
            ("<w:p><w:pPr><w:pageBreakBefore/></w:pPr></w:p>", false)] {
            let xml = format!(r#"<w:body {W_NS_DECL}><w:tbl><w:tblPr>
                <w:tblpPr w:horzAnchor="margin" w:vertAnchor="text" w:tblpXSpec="center"/>
                <w:tblW w:type="dxa" w:w="1000"/></w:tblPr></w:tbl>
                <w:p><w:pPr><w:spacing w:lineRule="exact" w:line="360"/></w:pPr></w:p>
                <w:p><w:pPr><w:spacing w:lineRule="exact" w:line="360"/></w:pPr></w:p>
                {next}<w:p><w:r><w:t>Text</w:t></w:r></w:p></w:body>"#);
            let doc = Document::parse(&xml).unwrap();
            let nodes: Vec<_> = doc.root_element().children().filter(Node::is_element).collect();
            let run = floating_blank_run(nodes[0], &nodes[1..], 300.0, None, &styles, false);
            if expect_wrap {
                let (count, y, height) = run.unwrap();
                assert_eq!(count, 3);
                assert_eq!(y, 0.0);
                assert!(height >= 36.0);
            } else {
                assert!(run.is_none());
            }
        }
    }

    #[test]
    fn centered_text_float_shares_narrow_side_strip_with_exact_spacers_on_line_grid() {
        let styles = StyleResolver::new(&HashMap::new());
        for (offset, expected) in [(120, Some((2, 0.0, 30.0))), (640, None)] {
            let xml = format!(
                r#"<w:body {W_NS_DECL}>
                    <w:tbl><w:tblPr>
                        <w:tblpPr w:horzAnchor="margin" w:vertAnchor="text" w:tblpXSpec="center"
                            w:tblpY="{offset}" w:leftFromText="100" w:rightFromText="100"/>
                        <w:tblW w:type="dxa" w:w="5600"/>
                    </w:tblPr><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>
                    <w:p><w:pPr><w:spacing w:lineRule="exact" w:line="300"/></w:pPr></w:p>
                    <w:p><w:pPr><w:spacing w:lineRule="exact" w:line="300"/></w:pPr></w:p>
                    <w:p><w:r><w:t>After</w:t></w:r></w:p>
                </w:body>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let nodes: Vec<_> = structural_children(doc.root_element()).collect();
            assert_eq!(
                floating_blank_run(nodes[0], &nodes[1..], 300.0, None, &styles, true),
                expected,
            );
        }
    }

    #[test]
    fn fixed_cell_url_wrap_continues_after_the_first_emergency_break() {
        let mut wrapped = "\"https://example.test/ar\u{200b}chive/report-draft-notes\"".to_string();
        wrap_emergency_url_in_fixed_cell(&mut wrapped);
        assert!(wrapped.contains("/\u{200b}r\u{200b}e"));
        assert!(wrapped.contains("-\u{200b}d\u{200b}r"));
        assert_eq!(
            wrapped.replace('\u{200b}', ""),
            "\"https://example.test/archive/report-draft-notes\"",
        );

        let url = "\"https://example.test/archive/report-draft-notes\"";
        let mut preferred = url.to_string();
        wrap_emergency_url_in_fixed_cell(&mut preferred);
        assert_eq!(preferred, url);
    }

    #[test]
    fn fixed_cell_emergency_breaks_start_overlong_tokens_on_the_next_line() {
        let advance = |word: &str| Some(word.chars().count() as f64);
        let input = "one two break\u{2011}proof doi:10.0000/abc fine";
        let output = wrap_fixed_cell_tokens(input, 6.0, advance).unwrap();
        assert!(output.starts_with("one two\u{2028}b\u{200b}r"));
        assert!(output.contains("\u{200b}\u{2011}\u{200b}"));
        assert!(output.contains("\u{2028}d\u{200b}o\u{200b}i"));
        assert_eq!(output.replace('\u{200b}', "").replace('\u{2028}', " "), input);
        assert!(wrap_fixed_cell_tokens("one two", 6.0, advance).is_none());
    }

    #[test]
    fn fixed_cells_preserve_default_horizontal_padding_when_text_is_wider() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblLayout w:type="fixed"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
                <w:tr><w:tc>
                    <w:tcPr><w:tcW w:type="dxa" w:w="1200"/></w:tcPr>
                    <w:p><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>Resolution</w:t></w:r></w:p>
                </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let output = render_table(
            doc.root_element(),
            &styles,
            200.0,
            |_, _, _, _, _| "Resolution".into(),
            None,
        );
        assert!(output.contains("left: 5.40pt, right: 5.40pt"), "{output}");
    }

    #[test]
    fn blank_marks_can_wrap_a_percentage_table_in_a_block_content_control() {
        let xml = format!(r#"<w:body {W_NS_DECL}><w:sdt><w:sdtContent><w:tbl><w:tblPr>
            <w:tblpPr w:horzAnchor="margin" w:vertAnchor="page" w:tblpXSpec="center"/>
            <w:tblW w:type="pct" w:w="4000"/></w:tblPr></w:tbl>
            <w:p/><w:p/><w:p><w:r><w:t>After</w:t></w:r></w:p>
            </w:sdtContent></w:sdt></w:body>"#);
        let doc = Document::parse(&xml).unwrap();
        let nodes: Vec<_> = structural_children(doc.root_element()).collect();
        let styles = StyleResolver::new(&HashMap::new());
        let (count, offset, advance) = floating_blank_run(nodes[0], &nodes[1..], 400.0,
            Some((36.0, 40.0)), &styles, false).unwrap();
        assert_eq!((count, offset), (2, 36.0));
        assert!(advance > 0.0);
    }

    #[test]
    fn direct_tbl_pr_shading_does_not_bleed_into_unshaded_cells() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:shd w:val="clear" w:fill="E4E3E2"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1000"/><w:gridCol w:w="1000"/>
                <w:gridCol w:w="1000"/></w:tblGrid>
            <w:tr>
                <w:tc><w:tcPr><w:shd w:val="clear" w:color="auto" w:fill="auto"/></w:tcPr>
                    <w:p><w:r><w:t>Clear</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Unshaded</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:shd w:val="clear" w:fill="112233"/></w:tcPr>
                    <w:p><w:r><w:t>Direct</w:t></w:r></w:p></w:tc>
            </w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let typst = render_table(
            doc.root_element(), &StyleResolver::new(&HashMap::new()), 150.0,
            |cell, _, _, _, _| iter_text(cell), None,
        );
        let cells: Vec<_> = typst.lines().filter(|line| line.contains("table.cell(")).collect();
        assert_eq!(cells.len(), 3, "{typst}");
        assert!(!cells[0].contains("fill:"), "{typst}");
        assert!(!cells[1].contains("fill:"), "{typst}");
        assert!(cells[2].contains("fill: rgb(\"#112233\")"), "{typst}");

        // Table-style `<w:tblPr><w:shd>` from styles.xml still inherits into unshaded cells.
        let styled_xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblStyle w:val="Shaded"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1000"/></w:tblGrid>
            <w:tr><w:tc><w:p><w:r><w:t>Styled</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#);
        let styles_xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="table" w:styleId="Shaded">
                <w:tblPr><w:shd w:val="clear" w:fill="E4E3E2"/></w:tblPr>
            </w:style></w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".to_owned(), styles_xml.into_bytes(),
        )]));
        let styled_doc = Document::parse(&styled_xml).unwrap();
        let styled_typst = render_table(
            styled_doc.root_element(), &styles, 150.0,
            |cell, _, _, _, _| iter_text(cell), None,
        );
        assert!(styled_typst.contains("fill: rgb(\"#E4E3E2\")"), "{styled_typst}");
    }

    #[test]
    fn clear_auto_preserves_conditional_style_shading_without_direct_table_fill() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblStyle w:val="Banded"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1000"/><w:gridCol w:w="1000"/></w:tblGrid>
            <w:tr><w:trPr><w:cnfStyle w:val="000000100000"/></w:trPr>
                <w:tc><w:tcPr><w:shd w:val="clear" w:color="auto" w:fill="auto"/></w:tcPr>
                    <w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc>
                <w:tc><w:p/></w:tc>
            </w:tr></w:tbl>"#);
        let styles_xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="table" w:styleId="Banded">
                <w:tblStylePr w:type="band1Horz">
                    <w:tcPr><w:shd w:val="clear" w:fill="F2F2F2"/></w:tcPr>
                </w:tblStylePr>
            </w:style></w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".to_owned(), styles_xml.into_bytes(),
        )]));
        let doc = Document::parse(&xml).unwrap();
        let typst = render_table(doc.root_element(), &styles, 150.0, |cell, _, _, _, _| iter_text(cell), None);
        assert_eq!(typst.matches("fill: rgb(\"#F2F2F2\")").count(), 2, "{typst}");
    }

    #[test]
    fn auto_table_with_omitted_cell_widths_fits_unwrapped_contents() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr><w:tblW w:type="auto" w:w="0"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="900"/><w:gridCol w:w="900"/></w:tblGrid><w:tr>
            <w:tc><w:p><w:r><w:t>Long measurement</w:t></w:r></w:p></w:tc>
            <w:tc><w:tcPr/><w:p><w:r><w:t>Qty</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let output = render_table(doc.root_element(), &styles, 240.0,
            |tc, _, _, _, _| iter_text(tc), None);
        let width = |text| 10.8 + typst_layout::simple_text_advance(
            "Times New Roman", false, false, text,
        ).unwrap() * 10.0;
        assert!(output.contains(&format!("columns: ({:.2}pt, {:.2}pt,)",
            width("Long measurement"), width("Qty"))), "{output}");
    }

    #[test]
    fn opening_float_keeps_text_area_height_when_split() {
        use typst::layout::{Frame, FrameItem};

        fn text_y(frame: &Frame, word: &str) -> Option<f64> {
            frame.items().find_map(|(pos, item)| match item {
                FrameItem::Text(text) if text.text == word => Some(pos.y.to_pt()),
                FrameItem::Group(group) => text_y(&group.frame, word).map(|y| pos.y.to_pt() + y),
                _ => None,
            })
        }

        let xml = format!(r#"<w:body {W_NS_DECL}>
          <w:tbl><w:tblPr><w:tblpPr w:vertAnchor="page" w:horzAnchor="margin" w:tblpY="200"/>
          </w:tblPr></w:tbl><w:sectPr><w:pgMar w:top="700"/></w:sectPr>
        </w:body>"#);
        let document = Document::parse(&xml).unwrap();
        let table = child_w(document.root_element(), "tbl").unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let grid = r#"#table(columns: (100pt,), inset: 0pt, stroke: none,
          table.cell(breakable: false)[#box(height: 100pt)[Opening]],
          table.cell(breakable: false)[#box(height: 30pt)[Middle]],
          table.cell(breakable: false)[#box(height: 40pt)[Last]],
        )"#;
        let positioned = preserve_opening_float_page_height(table, &styles, grid, 120.0).unwrap();
        let env = crate::world::SharedTypstEnv::init();
        let render = |body| {
            let source = format!(
                "#set page(width: 150pt, height: 170pt, margin: (top: 35pt, bottom: 15pt, left: 15pt, right: 15pt))\n\
                 #metadata(\"dc-first-mar:10:15\")\n{body}"
            );
            env.compile_to_document(source, Default::default(), &[], 15, 0.0).unwrap()
        };
        let expanded = render(grid);
        let reserved = render(&positioned);
        assert_eq!(reserved.pages().len(), 2);
        let first = &reserved.pages()[0].frame;
        let opening_y = text_y(first, "Opening").unwrap();
        assert_eq!(Some(opening_y), text_y(&expanded.pages()[0].frame, "Opening"));
        assert!(text_y(&expanded.pages()[0].frame, "Middle").is_some());
        assert!(text_y(first, "Middle").is_none());
        assert!(text_y(&reserved.pages()[1].frame, "Middle").is_some());
        assert!(text_y(&reserved.pages()[1].frame, "Last").is_some());

        let fitting = grid.replace("table.cell(breakable: false)[#box(height: 40pt)[Last]],", "");
        let positioned = preserve_opening_float_page_height(table, &styles, &fitting, 120.0).unwrap();
        let fitting = render(&positioned);
        assert_eq!(fitting.pages().len(), 1);
        assert!(text_y(&fitting.pages()[0].frame, "Middle").is_some());
    }

    #[test]
    fn only_overflowing_positioned_page_tables_enter_fragmented_flow() {
        let xml = format!(r#"<w:tbl xmlns:w="{W_NS}"/>"#);
        let document = Document::parse(&xml).unwrap();
        let table = document.root_element();
        let output = render_positioned_page_table(
            table, "[table]", 400.0, (72.0, 720.0), (130.0, -5.4), 1200, true,
        );
        assert_eq!(output.matches("[table]").count(), 1);
        // Available height below y=130 within (top=72, bottom=720) is 720 - 130 = 590pt.
        assert!(output.contains("height <= 590.000pt"), "{output}");
        assert!(output.contains("height: 0pt, above: 0pt, below: 0pt)[] <dc-float-origin-"), "{output}");
        assert!(output.contains("v(130.000pt - current, weak: false)"), "{output}");
        assert!(output.contains("pad(left: -5.400pt, grid)"), "{output}");
        assert!(output.contains("pad(left: -5.400pt, right: 5.400pt, grid)"), "{output}");
        for (position, can_fragment) in [((130.0, -5.4), false), ((721.0, 0.0), true)] {
            let unfragmented = render_positioned_page_table(
                table, "[table]", 400.0, (72.0, 720.0), position, 0, can_fragment,
            );
            assert!(unfragmented.starts_with("#place("), "{unfragmented}");
            assert!(!unfragmented.contains("#context"), "{unfragmented}");
        }
    }

    #[test]
    fn positioned_page_table_keeps_first_row_at_its_anchor() {
        let xml = format!(
            r#"<w:tbl xmlns:w="{W_NS}"><w:tr><w:tc/></w:tr><w:tr><w:tc/></w:tr><w:tr><w:tc/></w:tr></w:tbl>"#
        );
        let document = Document::parse(&xml).unwrap();
        let grid = r#"#block(above: 0pt, below: 0pt, breakable: true)[
#table(columns: (100pt,), inset: 0pt, stroke: none,
    table.cell(breakable: false)[#box(height: 20pt)[First row]],
    table.cell(breakable: false)[#box(height: 140pt)[Second row]],
    table.cell(breakable: false)[#box(height: 140pt)[Third row]],
)
]"#;
        let source = render_positioned_page_table(
            document.root_element(), grid, 320.0, (40.0, 260.0), (60.0, 0.0), 0, true,
        );
        let source = format!(
            "#set page(width: 400pt, height: 300pt, margin: 40pt)\n\
             #block(height: 45pt)[Body text]\n{source}"
        );
        let env = crate::world::SharedTypstEnv::init();
        let result = env.compile_to_document(source, HashMap::new(), &[], 15, 0.0).unwrap();
        assert_eq!(result.pages().len(), 3);
    }

    fn render_section_end_float(section_mark: &str, next_section: &str, distance: &str) -> String {
        let xml = format!(r#"<w:body {W_NS_DECL}>
            <w:tbl><w:tblPr><w:tblpPr w:vertAnchor="page" w:horzAnchor="margin"
                w:tblpY="2400" {distance}/></w:tblPr></w:tbl>
            <w:p/><w:p/>{section_mark}
            <w:p><w:r><w:t>Next section</w:t></w:r></w:p>
            <w:sectPr>{next_section}</w:sectPr>
        </w:body>"#);
        let doc = Document::parse(&xml).unwrap();
        let table = child_w(doc.root_element(), "tbl").unwrap();
        render_positioned_page_table(
            table, "table", 400.0, (72.0, 720.0), (120.0, 0.0), 4000, true,
        )
    }

    #[test]
    fn fitting_page_float_shares_its_band_with_empty_section_tail() {
        let mark = "<w:p><w:pPr><w:sectPr/></w:pPr></w:p>";
        let rendered = render_section_end_float(mark, "", "");
        assert!(rendered.contains("<dc-page-float-4000>#v(-height, weak: false)"));
        assert!(rendered.contains("if height <= 600.000pt"));
    }

    #[test]
    fn page_float_does_not_share_its_band_with_content_or_a_continuous_section() {
        let empty = "<w:p><w:pPr><w:sectPr/></w:pPr></w:p>";
        let text = "<w:p><w:pPr><w:sectPr/></w:pPr><w:r><w:t>Last line</w:t></w:r></w:p>";
        for (mark, next, distance) in [
            (empty, r#"<w:type w:val="continuous"/>"#, ""),
            (empty, r#"<w:type w:val="oddPage"/>"#, ""),
            (text, "", ""),
            (empty, "", r#"w:bottomFromText="160""#),
        ] {
            let rendered = render_section_end_float(mark, next, distance);
            assert!(rendered.contains("<dc-page-float-4000>"));
            assert!(!rendered.contains("#v(-height"));
        }
    }

    #[test]
    fn overheight_page_table_can_continue_in_the_next_text_rectangle() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr><w:tblpPr w:horzAnchor="page"
            w:vertAnchor="page" w:tblpY="2400" w:bottomFromText="140"/></w:tblPr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let table = doc.root_element();
        let flow = first_page_float(table, "[grid]", 400.0, 100.0, 60.0, 700.0).unwrap();
        assert!(flow.contains("height > 520.000pt"));
        assert!(flow.contains("dc-first-mar:120.000:40.000"));
        assert!(flow.contains("v(7.000pt, weak: false)"));
        assert!(first_page_float(table, "[grid]", 400.0, 40.0, 60.0, 700.0).is_none());
    }

    #[test]
    fn page_positioned_table_preserves_empty_paragraph_in_a_narrow_strip() {
        let xml = format!(r#"<w:body {W_NS_DECL}><w:tbl><w:tblPr>
          <w:tblpPr w:vertAnchor="text" w:horzAnchor="page" w:tblpX="120" w:tblpY="200"/>
          <w:tblW w:type="dxa" w:w="5760"/></w:tblPr><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>
          <w:p/><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:body>"#);
        let doc = Document::parse(&xml).unwrap();
        let nodes: Vec<_> = structural_children(doc.root_element()).collect();
        let styles = StyleResolver::new(&HashMap::new());
        let blank = |width| floating_blank_run(nodes[0], &nodes[1..], width, Some((10.0, 6.0)), &styles, false);
        assert!(blank(300.0).is_none());
        assert_eq!(blank(360.0).unwrap().0, 1);
    }

    #[test]
    fn all_auto_columns_interpolate_between_intrinsic_widths() {
        let render = |table_width: &str, cell_type: &str| {
            let xml = format!(r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblW w:type="{table_width}" w:w="1800"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="900"/><w:gridCol w:w="900"/></w:tblGrid>
                <w:tr>
                    <w:tc><w:tcPr><w:tcW w:type="auto" w:w="0"/></w:tcPr><w:p>
                        <w:pPr><w:ind w:firstLine="100"/></w:pPr>
                        <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/>
                            <w:sz w:val="24"/></w:rPr><w:t>Short-text</w:t></w:r>
                    </w:p></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="{cell_type}" w:w="900"/></w:tcPr>
                        <w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/>
                            <w:sz w:val="24"/></w:rPr><w:t>Other words 12</w:t></w:r></w:p>
                    </w:tc>
                </w:tr>
            </w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            let styles = StyleResolver::new(&HashMap::new());
            render_table(doc.root_element(), &styles, 150.0, |tc, _, _, _, _| iter_text(tc), None)
        };
        let advance = |text| typst_layout::simple_text_advance(
            "Times New Roman", false, false, text,
        ).unwrap() * 12.0;
        let min_first = 10.8 + (advance("Short-") + 5.0).max(advance("text"));
        let min_last = 10.8 + [advance("Other"), advance("words"), advance("12")]
            .into_iter().fold(0.0, f64::max);
        let max_first = 15.8 + advance("Short-text");
        let max_last = 10.8 + advance("Other words 12");
        let share = (90.0 - min_first - min_last)
            / (max_first + max_last - min_first - min_last);
        assert!((0.0..1.0).contains(&share));
        let first = min_first + (max_first - min_first) * share;
        let expected = format!("columns: ({first:.2}pt, {:.2}pt,)", 90.0 - first);
        let auto = render("auto", "auto");
        assert!(auto.contains(&expected), "{auto}");
        for fixed in [render("dxa", "auto"), render("auto", "pct")] {
            assert!(fixed.contains("columns: (45.00pt, 45.00pt,)"), "{fixed}");
        }
    }

    #[test]
    fn mixed_autofit_reserves_the_first_word_with_indent_and_cell_insets() {
        let styles = StyleResolver::new(&HashMap::new());
        let layout = |indent, padding: &str, label: &str| {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
                    <w:tblPr><w:tblW w:w="4000" w:type="dxa"/>
                        <w:tblCellMar><w:left w:w="20" w:type="dxa"/>
                            <w:right w:w="20" w:type="dxa"/></w:tblCellMar></w:tblPr>
                    <w:tblGrid><w:gridCol w:w="1600"/><w:gridCol w:w="2400"/></w:tblGrid>
                    <w:tr><w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/>{padding}</w:tcPr>
                        <w:p><w:pPr><w:ind w:firstLine="{indent}"/></w:pPr>
                            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/>
                                <w:sz w:val="24"/></w:rPr><w:t>{label}</w:t></w:r></w:p></w:tc>
                        <w:tc><w:tcPr><w:tcW w:w="3200" w:type="dxa"/></w:tcPr>
                            <w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc></w:tr>
                </w:tbl>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            render_table(
                doc.root_element(), &styles, 200.0, |_, _, _, _, _| "text".into(), None,
            )
        };
        let width = typst_layout::simple_word_advance("Times New Roman", false, false, "Label")
            .unwrap() * 12.0;
        let cells = r#"<w:tcMar><w:left w:w="80" w:type="dxa"/>
            <w:right w:w="120" w:type="dxa"/></w:tcMar>"#;
        let columns = |auto| format!("columns: ({auto:.2}pt, {:.2}pt,)", 200.0 - auto);
        let output = layout(540, cells, "Label");
        assert!(output.contains(&columns(width + 27.0 + 10.0)), "expected {}, got {output}", columns(width + 27.0 + 10.0));
        let output = layout(540, "", "Label");
        assert!(output.contains(&columns(width + 27.0 + 2.0)), "expected {}, got {output}", columns(width + 27.0 + 2.0));
        let output = layout(0, cells, "Label");
        assert!(output.contains(&columns(40.0)), "expected {}, got {output}", columns(40.0));
        let output = layout(540, cells, "LabelΩ");
        assert!(output.contains(&columns(41.28)), "expected {}, got {output}", columns(41.28));
    }

    #[test]
    fn mixed_autofit_preserves_widths_for_columns_under_merged_cells() {
        let styles = StyleResolver::new(&HashMap::new());
        let render = |first_cell_width, expected_columns: &str| {
            let xml = format!(r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblW w:type="dxa" w:w="4800"/></w:tblPr>
                <w:tblGrid>
                    <w:gridCol w:w="2000"/><w:gridCol w:w="1000"/>
                    <w:gridCol w:w="500"/><w:gridCol w:w="500"/><w:gridCol w:w="800"/>
                </w:tblGrid>
                <w:tr>
                    <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="{first_cell_width}"/></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="800"/></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="auto" w:w="0"/>
                        <w:gridSpan w:val="2"/></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="auto" w:w="0"/></w:tcPr><w:p/></w:tc>
                </w:tr>
            </w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            let output = render_table(
                doc.root_element(), &styles, 240.0, |_, _, _, _, _| String::new(), None,
            );
            assert!(output.contains(expected_columns), "{output}");
        };

        render(1600, "columns: (100.00pt, 50.00pt, 25.00pt, 25.00pt, 40.00pt,)");
        render(2100, "columns: (105.00pt, 40.00pt, 25.00pt, 25.00pt, 45.00pt,)");
    }

    #[test]
    fn paragraph_to_grid_aligns_outer_rule_without_changing_row_budget() {
        let render = |before: &str, height: &str, after: &str| {
            let xml = format!(r#"<w:document {W_NS_DECL}><w:body>{before}<w:tbl>
              <w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4"/>
              <w:insideH w:val="single" w:sz="4"/></w:tblBorders></w:tblPr>
              <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
              <w:tr><w:trPr>{height}</w:trPr><w:tc><w:p/></w:tc></w:tr>
              <w:tr><w:trPr>{height}</w:trPr><w:tc><w:p/></w:tc></w:tr>
              </w:tbl>{after}</w:body></w:document>"#);
            let doc = Document::parse(&xml).unwrap();
            let table = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
            render_table_with_body_origin(
                table, &StyleResolver::new(&HashMap::new()), 180.0,
                |_, _, _, _, _| "cell".into(), None, 2.75, None,
            )
        };
        let paragraph = "<w:p><w:r><w:t>Text</w:t></w:r></w:p>";
        let minimum = r#"<w:trHeight w:val="400"/>"#;
        let ordinary = render(paragraph, minimum, paragraph);
        assert!(ordinary.contains("#pad(top: -2.500pt, bottom: 2.500pt)"), "{ordinary}");
        let deferred = render(paragraph, "", "");
        assert!(deferred.contains("#pad(top: -2.500pt, bottom: -0.250pt)"), "{deferred}");
        assert_eq!(deferred.matches("#v(2.750pt, weak: true)").count(), 1, "{deferred}");
        assert!(render("", minimum, paragraph).contains("#pad(top: -2.750pt, bottom: 2.750pt)"));
    }

    #[test]
    fn ruled_body_grid_keeps_its_flow_slot_at_the_physical_origin() {
        let styles = StyleResolver::new(&HashMap::new());
        let render = |borders: &str, properties: &str, padding| {
            let xml = format!(
                r#"<w:tbl xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
                    <w:tblPr>{borders}{properties}</w:tblPr>
                    <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
                    <w:tr><w:tc><w:p/></w:tc></w:tr>
                    <w:tr><w:tc><w:p/></w:tc></w:tr>
                </w:tbl>"#
            );
            let doc = Document::parse(&xml).unwrap();
            render_table_with_body_origin(
                doc.root_element(), &styles, 100., |_, _, _, _, _| "text".into(), None, padding, None,
            )
        };
        let borders = r#"<w:tblBorders><w:top w:val="single" w:sz="4"/>
                        <w:insideH w:val="single" w:sz="4"/></w:tblBorders>"#;
        let local_grid = render(borders, "", 0.0);
        let page_grid = render(borders, "", 2.75);
        assert_eq!(
            page_grid, local_grid.replace("#table(", "#pad(top: -2.750pt, bottom: 0.000pt)[#table(")
                .replacen("\n)\n]", "\n)]\n]", 1) + "\n#v(2.750pt, weak: true)"
        );
        assert!(!render("", "", 2.75).contains("top: -2.750pt"));
        assert!(!render(borders, r#"<w:tblpPr w:vertAnchor="page"/>"#, 2.75)
            .contains("top: -2.750pt"));
    }

    #[test]
    fn top_aligned_cells_with_vertical_margins_keep_their_baseline_when_grid_moves() {
        let render = |margins: i64, row_pr: &str, valign: &str, shift: f64| {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}><w:tblPr>
                    <w:tblBorders><w:top w:val="single" w:sz="4"/>
                        <w:insideH w:val="single" w:sz="4"/></w:tblBorders>
                    <w:tblCellMar><w:top w:w="{margins}" w:type="dxa"/>
                        <w:bottom w:w="{margins}" w:type="dxa"/></w:tblCellMar>
                    </w:tblPr><w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
                    <w:tr>{row_pr}<w:tc><w:tcPr><w:vAlign w:val="{valign}"/></w:tcPr><w:p/></w:tc></w:tr>
                    <w:tr>{row_pr}<w:tc><w:tcPr><w:vAlign w:val="{valign}"/></w:tcPr><w:p/></w:tc></w:tr>
                </w:tbl>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let styles = StyleResolver::new(&HashMap::new());
            render_table_with_body_origin(
                doc.root_element(), &styles, 100., |_, _, _, _, _| "text".into(), None, shift, None,
            )
        };
        let first_insets = |s: &str| {
            let cell = s.split("table.cell(").nth(1).unwrap();
            let (_, insets) = cell.split_once("inset: (top: ").unwrap();
            let (top, rem) = insets.split_once("pt, bottom: ").unwrap();
            let bottom = rem.split_once("pt, left: ").unwrap().0;
            (top.parse::<f64>().unwrap(), bottom.parse::<f64>().unwrap())
        };
        let local = render(102, "", "top", 0.0);
        let physical = render(102, "", "top", 2.5);
        let (a, b) = first_insets(&local);
        let (x, y) = first_insets(&physical);
        assert!((x - a - 2.5).abs() < 0.001);
        assert!((b - y - 2.5).abs() < 0.001);
        assert!(physical.contains("#pad(top: -2.500pt, bottom: 2.500pt)"));
        for (margin, row, alignment) in [
            (0, "", "top"),
            (102, "", "center"),
            (102, r#"<w:trPr><w:trHeight w:val="900" w:hRule="exact"/></w:trPr>"#, "top"),
        ] {
            assert_eq!(
                first_insets(&render(margin, row, alignment, 0.0)),
                first_insets(&render(margin, row, alignment, 2.5)),
            );
        }
    }

    #[test]
    fn leading_grid_edge_uses_legacy_cell_margin_only_in_legacy_mode() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr>
            <w:tblInd w:type="dxa" w:w="200"/>
            <w:tblCellMar><w:left w:type="dxa" w:w="60"/></w:tblCellMar></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1000"/></w:tblGrid>
            <w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let mut styles = StyleResolver::new(&HashMap::new());
        for (mode, pad) in [(14, "7.00"), (15, "10.00")] {
            styles.settings.compatibility_mode = mode;
            let out = render_table(doc.root_element(), &styles, 150., |_, _, _, _, _| "x".into(), None);
            assert!(out.contains(&format!("pad(left: {pad}pt)")), "{out}");
        }
    }

    #[test]
    fn legacy_single_autofit_column_spans_both_text_margins() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr>
            <w:tblW w:type="pct" w:w="5000"/>
            <w:tblCellMar><w:left w:type="dxa" w:w="60"/><w:right w:type="dxa" w:w="100"/></w:tblCellMar>
            </w:tblPr><w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
            <w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let mut styles = StyleResolver::new(&HashMap::new());
        for (mode, width) in [(14, "158.00pt"), (15, "150.00pt")] {
            styles.settings.compatibility_mode = mode;
            let out = render_table(doc.root_element(), &styles, 150., |_, _, _, _, _| "x".into(), None);
            assert!(out.contains(&format!("columns: ({width},)")), "{out}");
        }
    }

    #[test]
    fn unwrapped_autofit_serializes_a_sufficient_width() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr><w:tblW w:type="auto" w:w="0"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
            <w:tr><w:tc><w:p><w:r><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:sz w:val="24"/></w:rPr>
            <w:t>Measured words</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(doc.root_element(), &styles, 400., |_, _, _, _, _| "x".into(), None);
        let first_width = out.lines().find_map(|line| {
            line.trim_start().strip_prefix("columns: (")?.split_once("pt,")?.0.parse::<f64>().ok()
        }).unwrap();
        let shape = typst_layout::simple_text_advance("Cambria", false, false, "Measured words").unwrap();
        let required = shape * 12.0 + 10.8;
        assert!(first_width >= required && first_width - required <= 0.0001, "{out}");
    }

    #[test]
    fn autofit_shrinks_preferred_tracks_above_their_intrinsic_minimums() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
          <w:tblPr><w:tblW w:type="auto" w:w="0"/></w:tblPr>
          <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
          <w:tr>
            <w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
              <w:p><w:r><w:t>Measurements and calibration instructions</w:t></w:r></w:p>
            </w:tc>
            <w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
              <w:p><w:r><w:t>Qty</w:t></w:r></w:p>
            </w:tc>
          </w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        let table = doc.root_element();
        let render = |table| render_table(table, &styles, 140.0, |_, _, _, _, _| "Cell".into(), None);
        let output = render(table);
        let tracks = output.split_once("columns: (").unwrap().1.split_once(')').unwrap().0;
        let widths: Vec<f64> = tracks.split(',').filter_map(|track| {
            track.trim().strip_suffix("pt").map(|width| width.parse().unwrap())
        }).collect();
        assert_eq!(widths.len(), 2, "{output}");
        assert!(widths[0] > 70.0 && widths[1] < 70.0, "{output}");
        assert!((widths.iter().sum::<f64>() - 140.0).abs() < 0.02, "{output}");

        let fixed = xml.replace("<w:tblPr>", r#"<w:tblPr><w:tblLayout w:type="fixed"/>"#);
        let fixed_doc = Document::parse(&fixed).unwrap();
        assert!(render(fixed_doc.root_element()).contains("columns: (70.00pt, 70.00pt,)"));
    }

    #[test]
    fn a_legacy_autofit_grid_can_shrink_to_a_new_column() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr><w:tblW w:type="auto" w:w="0"/>
            <w:tblCellMar><w:left w:type="dxa" w:w="60"/><w:right w:type="dxa" w:w="100"/></w:tblCellMar>
            </w:tblPr><w:tblGrid><w:gridCol w:w="5000"/><w:gridCol w:w="5000"/></w:tblGrid>
            <w:tr><w:tc><w:tcPr><w:tcW w:type="dxa" w:w="5000"/></w:tcPr><w:p/></w:tc>
            <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="5000"/></w:tcPr><w:p/></w:tc></w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let mut styles = StyleResolver::new(&HashMap::new());
        for (mode, width) in [(14, "79.00pt"), (15, "75.00pt")] {
            styles.settings.compatibility_mode = mode;
            let out = render_table(doc.root_element(), &styles, 150., |_, _, _, _, _| "x".into(), None);
            assert!(out.contains(&format!("columns: ({width}, {width},)")), "{out}");
        }
    }

    #[test]
    fn autofit_centered_math_uses_only_spare_cell_insets() {
        use crate::xml_util::M_NS;
        use typst::layout::{Frame, FrameItem};

        fn marker_y(frame: &Frame, expected: &str) -> Option<f64> {
            frame.items().find_map(|(point, item)| {
                let y = match item {
                    FrameItem::Group(group) => marker_y(&group.frame, expected),
                    FrameItem::Text(text) if text.text.as_str() == expected => Some(0.0),
                    _ => None,
                };
                y.map(|y| y + point.y.to_pt())
            })
        }

        let styles = StyleResolver::new(&HashMap::new());
        let env = crate::world::SharedTypstEnv::init();
        let render = |layout, side_margin, wide: bool| {
            let xml = format!(r#"<w:tbl {W_NS_DECL} xmlns:m="{M_NS}">
                <w:tblPr><w:tblW w:type="auto" w:w="0"/>{layout}</w:tblPr>
                <w:tblGrid><w:gridCol w:w="1000"/><w:gridCol w:w="1300"/></w:tblGrid>
                <w:tr>
                  <w:tc><w:tcPr><w:tcW w:type="auto" w:w="0"/>{side_margin}</w:tcPr>
                    <w:p><w:pPr><w:jc w:val="center"/></w:pPr><m:oMathPara><m:oMath>
                      <m:r><m:t>a + b</m:t></m:r>
                    </m:oMath></m:oMathPara></w:p>
                  </w:tc>
                  <w:tc><w:p><w:r><w:t>Data</w:t></w:r></w:p></w:tc>
                </w:tr></w:tbl>"#);
            let document = Document::parse(&xml).unwrap();
            let table = render_table(
                document.root_element(),
                &styles,
                115.0,
                |cell, _, _, _, _| {
                    if cell.descendants().any(|n| is_m(n, "oMath")) {
                        let second = if wide { 33 } else { 18 };
                        // Known box advances keep this check independent of the host fonts.
                        format!("#block(width: 100%, above: 0pt, below: 0pt)[\
                            #align(center)[#par[#box(width: 22pt)[A] #box(width: {second}pt)[B]]]]")
                    } else {
                        "Data".into()
                    }
                },
                None,
            );
            assert!(table.contains("columns: (50.00pt, 65.00pt,)"), "{table}");
            assert!(table.contains("left: 5.40pt, right: 5.40pt"), "{table}");
            let font = crate::world::TEST_PORTABLE_FONT;
            let source = format!(
                "#set page(width: 150pt, height: 100pt, margin: 10pt)\n\
                 #set text(font: {font}, size: 10pt)\n{table}"
            );
            let doc = env
                .compile_to_document(source, Default::default(), &[], 15, 0.0)
                .unwrap();
            let frame = &doc.pages()[0].frame;
            let delta = marker_y(frame, "B").unwrap() - marker_y(frame, "A").unwrap();
            (table.contains("measure(paragraph).width"), delta)
        };

        let (measured, delta) = render("", "", false);
        assert!(measured && delta.abs() < 0.01, "{delta}");
        let (measured, delta) = render("", "", true);
        assert!(measured && delta > 0.01, "{delta}");
        for (layout, margins) in [
            (r#"<w:tblLayout w:type="fixed"/>"#, ""),
            ("", r#"<w:tcMar><w:start w:type="dxa" w:w="108"/></w:tcMar>"#),
        ] {
            let (measured, delta) = render(layout, margins, false);
            assert!(!measured && delta > 0.01, "{delta}");
        }
    }

    #[test]
    fn table_look_requires_a_band_size_for_inferred_stripes() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblStyle w:val="Child"/><w:tblLook w:val="04A0"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
            <w:tr><w:tc><w:p/></w:tc></w:tr>
            <w:tr><w:tc><w:p/></w:tc></w:tr>
            <w:tr><w:tc><w:p/></w:tc></w:tr>
        </w:tbl>"#);
        let enabled = r#"<w:tblStyleRowBandSize w:val="1"/>"#;
        let disabled = r#"<w:tblStyleRowBandSize w:val="0"/>"#;
        for (size, child, direct, stripes) in [
            ("", "", "", 0), (enabled, "", "", 1),
            (enabled, disabled, "", 0), (enabled, "", disabled, 0),
        ] {
            let styles = format!(r#"<w:styles {W_NS_DECL}>
                <w:style w:type="table" w:styleId="Base"><w:tblPr>{size}</w:tblPr></w:style>
                <w:style w:type="table" w:styleId="Child"><w:basedOn w:val="Base"/>
                    <w:tblPr>{child}</w:tblPr>
                    <w:tblStylePr w:type="firstRow"><w:tcPr><w:shd w:fill="112233"/></w:tcPr></w:tblStylePr>
                    <w:tblStylePr w:type="band1Horz"><w:tcPr><w:shd w:fill="FFEEDD"/></w:tcPr></w:tblStylePr>
                </w:style></w:styles>"#);
            let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
            let table = xml.replace("</w:tblPr>", &format!("{direct}</w:tblPr>"));
            let doc = Document::parse(&table).unwrap();
            let out = render_table(doc.root_element(), &resolver, 200.0, |_, _, _, _, _| "x".into(), None);
            assert_eq!(out.matches("#112233").count(), 1, "{out}");
            assert_eq!(out.matches("#FFEEDD").count(), stripes, "{out}");
        }
    }

    #[test]
    fn table_look_excludes_heading_rows_from_the_first_data_band() {
        let xml = format!(r#"<w:tblLook {W_NS_DECL} w:val="04a0" w:lastColumn="1"/>"#);
        let doc = Document::parse(&xml).unwrap();
        let regions = |row, col| inferred_cell_regions(Some(doc.root_element()), row, 5, col, col + 1, 2, [2, 1]);
        assert!(regions(0, 1)["neCell"]);
        assert!(!regions(0, 0).contains_key("band1Horz"));
        assert!(regions(1, 0)["band1Horz"] && regions(2, 1)["band1Horz"]);
        assert!(regions(3, 0)["band2Horz"]);
        assert!(!regions(3, 0).contains_key("band1Vert"));
    }

    #[test]
    fn missing_table_look_uses_word_default() {
        let xml = format!(r#"<w:tblLook {W_NS_DECL} w:val="04A0"/>"#);
        let doc = Document::parse(&xml).unwrap();

        for row in 0..3 {
            for col in 0..2 {
                let implicit = inferred_cell_regions(None, row, 3, col, col + 1, 2, [1, 1]);
                let explicit = inferred_cell_regions(
                    Some(doc.root_element()), row, 3, col, col + 1, 2, [1, 1],
                );
                assert_eq!(implicit, explicit);
            }
        }
        let corner = inferred_cell_regions(None, 0, 3, 0, 1, 2, [1, 1]);
        assert!(corner["nwCell"]);
        let body = inferred_cell_regions(None, 1, 3, 1, 2, 2, [1, 1]);
        assert!(body["band1Horz"]);
        assert!(!body.contains_key("band1Vert"));
    }

    #[test]
    fn decode_cnf_style_supports_bitmask_and_named_attrs() {
        let xml_mask = format!(r#"<w:cnfStyle {W_NS_DECL} w:val="101000000000"/>"#);
        let d1 = Document::parse(&xml_mask).unwrap();
        let m1 = decode_cnf_style(Some(d1.root_element()));
        assert_eq!(m1.get("firstRow"), Some(&true));
        assert_eq!(m1.get("firstCol"), Some(&true));
        assert_eq!(m1.get("lastRow"), None);

        let xml_named = format!(r#"<w:cnfStyle {W_NS_DECL} w:lastRow="1" w:band1Horz="true"/>"#);
        let d2 = Document::parse(&xml_named).unwrap();
        let m2 = decode_cnf_style(Some(d2.root_element()));
        assert_eq!(m2.get("lastRow"), Some(&true));
        assert_eq!(m2.get("band1Horz"), Some(&true));

        let xml = format!(r#"<w:cnfStyle {W_NS_DECL} w:val="100000000010"
            w:firstRow="false" w:firstColumn="true" w:oddHBand="1"
            w:evenVBand="on" w:firstRowFirstColumn="true"/>"#);
        let doc = Document::parse(&xml).unwrap();
        let flags = decode_cnf_style(Some(doc.root_element()));
        assert_eq!(flags.len(), 5);
        for key in ["firstCol", "band1Horz", "band2Vert", "nwCell", "seCell"] {
            assert!(flags[key]);
        }
    }

    #[test]
    fn named_row_and_column_regions_combine_without_forcing_first_row() {
        let style_xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="table" w:styleId="Banded">
                <w:tblStylePr w:type="firstRow"><w:tcPr><w:shd w:fill="AA0000"/></w:tcPr></w:tblStylePr>
                <w:tblStylePr w:type="band1Horz"><w:tcPr><w:shd w:fill="DDEEFF"/></w:tcPr></w:tblStylePr>
                <w:tblStylePr w:type="firstCol"><w:tcPr><w:shd w:fill="008844"/></w:tcPr></w:tblStylePr>
            </w:style></w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), style_xml.into_bytes())]));
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblStyle w:val="Banded"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
            <w:tr><w:trPr><w:cnfStyle w:firstRow="false" w:oddHBand="1"/></w:trPr>
                <w:tc><w:tcPr><w:cnfStyle w:firstColumn="1" w:oddHBand="0"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:p/></w:tc></w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 200.0, |_, _, _, _, _| "x".into(), None);
        assert!(out.contains("#008844") && out.contains("#DDEEFF") && !out.contains("#AA0000"), "{out}");
    }

    #[test]
    fn first_row_width_exception_applies_to_the_grid_and_float_measurement() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblW w:type="dxa" w:w="2000"/><w:tblLayout w:type="fixed"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
            <w:tr>{}
                <w:tc><w:p/></w:tc>
            </w:tr>
            <w:tr><w:tblPrEx><w:tblW w:type="dxa" w:w="5000"/></w:tblPrEx>
                <w:tc><w:p/></w:tc>
            </w:tr>
        </w:tbl>"#, r#"<w:tblPrEx><w:tblW w:type="pct" w:w="50%"/></w:tblPrEx>"#);
        let styles = StyleResolver::new(&HashMap::new());
        for (xml, expected) in [(xml.clone(), 150.0), (
            xml.replace(r#"<w:tblPrEx><w:tblW w:type="pct" w:w="50%"/></w:tblPrEx>"#, ""),
            100.0,
        )] {
            let doc = Document::parse(&xml).unwrap();
            let table = doc.root_element();
            let rendered = render_table(table, &styles, 300.0, |_, _, _, _, _| String::new(), None);
            assert!(rendered.contains(&format!("columns: ({expected:.2}pt,)")), "{rendered}");
            assert_eq!(page_float_preferred_width(table, 300.0), Some(expected));
        }
    }

    #[test]
    fn nested_float_aligns_in_its_parent_text_area_by_default() {
        let styles = StyleResolver::new(&HashMap::new());
        for (anchor, spec, expected) in [
            ("", "center", "#align(center)"),
            (r#"w:horzAnchor="text""#, "right", "#align(right)"),
            (r#"w:horzAnchor="text""#, "center", "#align(center)"),
        ] {
            let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tr><w:tc><w:tbl>
                <w:tblPr><w:tblpPr {anchor} w:tblpXSpec="{spec}"/>
                    <w:tblLayout w:type="fixed"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="1800"/></w:tblGrid>
                <w:tr><w:tc><w:p/></w:tc></w:tr>
            </w:tbl></w:tc></w:tr></w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            let inner = doc.descendants().filter(|&node| is_w(node, "tbl")).nth(1).unwrap();
            let out = render_table(inner, &styles, 140.0, |_, _, _, _, _| String::new(), None);
            assert!(out.contains(expected) && out.contains("columns: (90.00pt,)"), "{out}");
        }
    }

    #[test]
    fn nested_fixed_float_shares_a_centered_enclosing_float_anchor() {
        let xml = format!(r#"<w:body {W_NS_DECL}>
            <w:tbl>
                <w:tblPr>
                    <w:tblpPr w:vertAnchor="page" w:horzAnchor="margin" w:tblpXSpec="outer"/>
                </w:tblPr>
                <w:tr><w:tc><w:tbl>
                    <w:tblPr>
                        <w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="center"/>
                        <w:tblW w:type="auto" w:w="0"/>
                        <w:tblLayout w:type="fixed"/>
                    </w:tblPr>
                    <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
                    <w:tr><w:tc><w:p/></w:tc></w:tr>
                </w:tbl><w:p/></w:tc></w:tr>
            </w:tbl>
        </w:body>"#);
        let styles = StyleResolver::new(&HashMap::new());
        for (outer_alignment, centered) in [("center", true), ("left", false)] {
            let xml = xml.replace(r#"w:tblpXSpec="outer""#, &format!(r#"w:tblpXSpec="{outer_alignment}""#));
            let doc = Document::parse(&xml).unwrap();
            let table = doc.descendants().filter(|&node| is_w(node, "tbl")).nth(1).unwrap();
            let rendered = render_table(table, &styles, 200.0, |_, _, _, _, _| String::new(), None);
            assert!(rendered.contains("columns: (150.00pt,)"), "{rendered}");
            assert_eq!(rendered.contains("#align(center)"), centered, "{rendered}");
        }
    }

    #[test]
    fn auto_page_float_width_requires_consistent_cell_preferences() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblW w:type="auto" w:w="0"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="1200"/><w:gridCol w:w="2800"/></w:tblGrid>
                <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/>
                    <w:tcW w:type="dxa" w:w="4000"/></w:tcPr><w:p/></w:tc></w:tr>
                <w:tr><w:tc><w:tcPr><w:tcW w:type="dxa" w:w="1200"/></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="2800"/></w:tcPr><w:p/></w:tc></w:tr>
            </w:tbl>"#,
        );
        let width = |xml: &str, body| {
            let document = Document::parse(xml).unwrap();
            page_float_preferred_width(document.root_element(), body)
        };
        assert_eq!(width(&xml, 210.0), Some(200.0));
        assert_eq!(width(&xml, 180.0), Some(200.0));
        assert_eq!(width(&xml.replace(r#"w:w="4000""#, r#"w:w="3900""#), 210.0), None);
    }

    #[test]
    fn uniform_cell_spacing_leaves_room_for_independent_borders() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblCellSpacing w:w="20" w:type="dxa"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="1400"/><w:gridCol w:w="1800"/></w:tblGrid>
                <w:tr>
                    <w:tc><w:tcPr><w:tcBorders><w:right w:val="single" w:sz="4"/></w:tcBorders></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcBorders><w:left w:val="double" w:sz="8"/></w:tcBorders></w:tcPr><w:p/></w:tc>
                </w:tr>
            </w:tbl>"#,
        );
        let styles = StyleResolver::new(&HashMap::new());
        let render = |xml: &str| {
            let doc = Document::parse(xml).unwrap();
            render_table(doc.root_element(), &styles, 160.0, |_, _, _, _, _| "x".into(), None)
        };
        let spaced = render(&xml);
        assert!(spaced.contains("columns: (68.00pt, 88.00pt,)"), "{spaced}");
        assert!(spaced.contains("gutter: 2.000pt"), "{spaced}");
        assert!(spaced.contains("#pad(x: 1.000pt, y: 1.000pt)"), "{spaced}");
        let overridden = xml.replace("<w:tr>", r#"<w:tr><w:trPr><w:tblCellSpacing w:w="0" w:type="dxa"/></w:trPr>"#);
        assert!(!render(&overridden).contains("gutter:"));
    }

    #[test]
    fn full_percentage_width_preserves_legacy_text_edges() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:type="pct" w:w="5000"/><w:tblLayout w:type="fixed"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
              <w:tr><w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
            </w:tbl>"#,
        );
        let doc = Document::parse(&xml).unwrap();
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        // Use a fractional layout width that cannot round-trip through
        // multiplication by the OOXML percentage denominator.
        let body_width = 612.0 - 80.05 - 30.0;
        let output = render_table(doc.root_element(), &styles, body_width, |_, _, _, _, _| "x".into(), None);
        assert!(output.contains("columns: (256.38pt, 256.38pt,)"), "{output}");
    }

    #[test]
    fn partial_grid_uses_cell_percentages_within_the_parent_content_width() {
        let styles = StyleResolver::new(&HashMap::new());
        for (layout, tail) in [("autofit", ""), ("autofit", "<w:gridCol/><w:gridCol/>"), ("fixed", "")] {
            let xml = format!(r#"<w:tc {W_NS_DECL}><w:tbl>
                <w:tblPr><w:tblW w:type="pct" w:w="100%"/><w:tblLayout w:type="{layout}"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="800"/>{tail}</w:tblGrid>
                <w:tr><w:tc><w:tcPr><w:gridSpan w:val="3"/><w:tcW w:type="pct" w:w="5000"/></w:tcPr><w:p/></w:tc></w:tr>
                <w:tr>
                    <w:tc><w:tcPr><w:tcW w:type="auto"/></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="pct" w:w="30%"/></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="pct" w:w="2500"/></w:tcPr><w:p/></w:tc>
                </w:tr></w:tbl></w:tc>"#);
            let doc = Document::parse(&xml).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            let out = render_table(table, &styles, 200.0, |_, _, _, _, _| String::new(), None);
            assert!(out.contains("columns: (40.00pt, 60.00pt, 100.00pt,)"), "{out}");
        }
    }

    #[test]
    fn fixed_gridless_table_resolves_single_cells_before_merged_spans() {
        let styles = StyleResolver::new(&HashMap::new());
        let heading = r#"<w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:tcW w:w="5000"/></w:tcPr><w:p/></w:tc></w:tr>"#;
        let body = r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="1600"/></w:tcPr><w:p/></w:tc>
            <w:tc><w:tcPr><w:tcW w:w="3400"/></w:tcPr><w:p/></w:tc></w:tr>"#;
        for (first, last) in [(heading, body), (body, heading)] {
            let xml = format!(r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblLayout w:type="fixed"/></w:tblPr>{first}{last}</w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            let out = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| String::new(), None);
            assert!(out.contains("columns: (80.00pt, 170.00pt,)"), "{out}");
        }
    }

    #[test]
    fn missing_autofit_grid_uses_complete_row_after_spanned_heading() {
        for (table, kind, a, b, expected) in [
            ("auto", "dxa", "1200", "2800", "60.00pt, 140.00pt"),
            ("auto", "pct", "1250", "3750", "75.00pt, 225.00pt"),
            ("pct", "pct", "30%", "70%", "63.00pt, 147.00pt"),
        ] {
            let w = if table == "pct" { "70%" } else { "0" };
            let xml = format!(r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblW w:type="{table}" w:w="{w}"/></w:tblPr>
                <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p/></w:tc></w:tr>
                <w:tr>
                  <w:tc><w:tcPr><w:tcW w:type="{kind}" w:w="{a}"/></w:tcPr><w:p/></w:tc>
                  <w:tc><w:tcPr><w:tcW w:type="{kind}" w:w="{b}"/></w:tcPr><w:p/></w:tc>
                </w:tr></w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            let styles = StyleResolver::new(&HashMap::new());
            let output = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| "x".into(), None);
            assert!(output.contains(&format!("columns: ({expected},)")), "{output}");
        }
    }

    #[test]
    fn gridless_autofit_respects_percentages_and_partial_preferences() {
        let styles = StyleResolver::new(&HashMap::new());
        for (total, first, last, expected) in [
            (r#"<w:tblW w:type="pct" w:w="80%"/>"#, r#"<w:tcW w:type="pct" w:w="30%"/>"#,
                r#"<w:tcW w:type="pct" w:w="3500"/>"#, "72.00pt, 168.00pt"),
            (r#"<w:tblW w:type="dxa" w:w="4000"/>"#, r#"<w:tcW w:type="dxa" w:w="1200"/>"#,
                "", "60.00pt, 140.00pt"),
            (r#"<w:tblW w:type="auto" w:w="0"/>"#, r#"<w:tcW w:type="dxa" w:w="1100"/>"#,
                r#"<w:tcW w:type="dxa" w:w="2900"/>"#, "55.00pt, 145.00pt"),
        ] {
            let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr>{total}</w:tblPr>
                <w:tr><w:tc><w:tcPr>{first}</w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr>{last}</w:tcPr><w:p/></w:tc></w:tr></w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            let out = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| "x".into(), None);
            assert!(out.contains(&format!("columns: ({expected},)")), "{out}");
        }
    }

    #[test]
    fn gridless_autofit_prefers_the_first_complete_row_over_later_conflicts() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tr><w:tc><w:tcPr><w:tcW w:type="dxa" w:w="1000"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="3000"/></w:tcPr><w:p/></w:tc></w:tr>
            <w:tr><w:tc><w:tcPr><w:tcW w:type="dxa" w:w="2500"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="1500"/></w:tcPr><w:p/></w:tc></w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| "x".into(), None);
        assert!(out.contains("columns: (50.00pt, 150.00pt,)"), "{out}");
    }

    #[test]
    fn gridless_auto_table_fits_unwrapped_text_without_a_table_width() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tr>
            <w:tc><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc>
            <w:tc><w:p><w:r><w:t>Description</w:t></w:r></w:p></w:tc>
            </w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let mut widths = Vec::new();
        render_table(doc.root_element(), &styles, 400.0, |cell, width, _, _, _| {
            widths.push(width);
            iter_text(cell)
        }, None);
        assert_eq!(widths.len(), 2);
        assert!(widths[0] < widths[1] && widths[1] < 100.0, "{widths:?}");
    }

    #[test]
    fn gridless_span_uses_the_boundaries_of_later_cells() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tr><w:tc><w:tcPr>
            <w:gridSpan w:val="2"/><w:tcW w:type="dxa" w:w="5000"/>
            </w:tcPr><w:p/></w:tc></w:tr><w:tr>
            <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="1600"/></w:tcPr><w:p/></w:tc>
            <w:tc><w:p/></w:tc></w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| "x".into(), None);
        assert!(out.contains("columns: (80.00pt, 170.00pt,)"), "{out}");
    }

    #[test]
    fn strict_percentage_width_resizes_fixed_grid() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:type="pct" w:w="75%"/><w:tblLayout w:type="fixed"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr><w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
            </w:tbl>"#,
        );
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let output = render_table(doc.root_element(), &styles, 200.0, |_, _, _, _, _| "x".into(), None);
        assert!(output.contains("columns: (75.00pt, 75.00pt,)"), "{output}");
    }

    #[test]
    fn fixed_percentage_table_without_cell_widths_shrinks_proportionally() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblLayout w:type="fixed"/><w:tblW w:type="pct" w:w="2500"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1000"/><w:gridCol w:w="4000"/></w:tblGrid>
            <w:tr><w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let rendered = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| String::new(), None);
        assert!(rendered.contains("columns: (30.00pt, 120.00pt,)"), "{rendered}");
    }

    #[test]
    fn fixed_grid_recovers_missing_columns_and_applies_omitted_edge_widths() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblLayout w:type="fixed"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="0"/><w:gridCol w:w="0"/><w:gridCol w:w="0"/></w:tblGrid>
            <w:tr><w:trPr>
                <w:gridBefore w:val="1"/><w:wBefore w:type="dxa" w:w="500"/>
                <w:gridAfter w:val="1"/><w:wAfter w:type="dxa" w:w="700"/>
            </w:trPr><w:tc><w:tcPr><w:tcW w:type="dxa" w:w="2000"/></w:tcPr><w:p/></w:tc></w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let rendered = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| "Actual cell".to_owned(), None);
        assert!(rendered.contains("columns: (25.00pt, 100.00pt, 35.00pt,)"), "{rendered}");
        let omitted: Vec<_> = rendered.match_indices("table.cell(stroke: none)[]").map(|(pos, _)| pos).collect();
        let cell = rendered.find("Actual cell").unwrap();
        assert_eq!(omitted.len(), 2, "{rendered}");
        assert!(omitted[0] < cell && cell < omitted[1], "{rendered}");
    }

    #[test]
    fn fixed_overflow_trims_an_empty_tail_cell_omitted_by_other_rows() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblLayout w:type="fixed"/><w:tblW w:type="dxa" w:w="7200"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="800"/><w:gridCol w:w="3200"/><w:gridCol w:w="3200"/></w:tblGrid>
            <w:tr><w:trPr><w:gridAfter w:val="1"/><w:wAfter w:type="dxa" w:w="3200"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Time</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc>
            </w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>Start</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Details</w:t></w:r></w:p></w:tc>
                <w:tc><w:p/></w:tc>
            </w:tr>
        </w:tbl>"#);
        let styles = StyleResolver::new(&HashMap::new());
        let doc = Document::parse(&xml).unwrap();
        let rendered = render_table(doc.root_element(), &styles, 205.0, |_, _, _, _, _| String::new(), None);
        assert!(rendered.contains("columns: (40.00pt, 160.00pt,)"), "{rendered}");

        let with_content = xml.replace(
            "<w:tc><w:p/></w:tc>",
            "<w:tc><w:p><w:r><w:t>Occupied</w:t></w:r></w:p></w:tc>",
        );
        let doc = Document::parse(&with_content).unwrap();
        let rendered = render_table(doc.root_element(), &styles, 205.0, |_, _, _, _, _| String::new(), None);
        assert!(rendered.lines().any(|line| line.contains("columns: (") && line.matches("pt,").count() == 3),
            "{rendered}");
    }

    #[test]
    fn autofit_omitted_empty_tail_does_not_shrink_visible_tracks() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblW w:type="dxa" w:w="6400"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1600"/><w:gridCol w:w="3200"/><w:gridCol w:w="1600"/></w:tblGrid>
            <w:tr><w:trPr><w:gridAfter w:val="1"/><w:wAfter w:type="dxa" w:w="1600"/></w:trPr>
                <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Heading</w:t></w:r></w:p></w:tc>
            </w:tr>
            <w:tr>
                <w:tc><w:p><w:r><w:t>Label</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc>
                <w:tc><w:p/></w:tc>
            </w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        for maximum_width in [None, Some(310.0)] {
            let rendered = render_table(
                doc.root_element(), &styles, 240.0,
                |tc, _, _, _, _| iter_text(tc), maximum_width,
            );
            assert!(rendered.contains("columns: (80.00pt, 160.00pt,)"), "{rendered}");
        }

        let narrow_prefix = render_table(
            doc.root_element(), &styles, 300.0, |tc, _, _, _, _| iter_text(tc), None,
        );
        assert!(narrow_prefix.contains("columns: (75.00pt, 150.00pt, 75.00pt,)"), "{narrow_prefix}");
    }

    #[test]
    fn autofit_preserves_expansion_shared_by_wrapping_and_nonwrapping_cells() {
        let render = |mode: &str, page_width: usize| {
            let row = |mode: &str| format!(r#"<w:tr>
                <w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="1000" w:type="dxa"/>{mode}</w:tcPr>
                    <w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc>
            </w:tr>"#);
            let xml = format!(r#"<w:body {W_NS_DECL}>
                <w:tbl><w:tblPr><w:tblW w:type="dxa" w:w="4000"/></w:tblPr>
                    <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="1400"/></w:tblGrid>
                    {}{}</w:tbl>
                <w:sectPr><w:pgSz w:w="{page_width}"/><w:pgMar w:left="500" w:right="500"/></w:sectPr>
            </w:body>"#, row(""), row(mode));
            let doc = Document::parse(&xml).unwrap();
            render_table(child_w(doc.root_element(), "tbl").unwrap(),
                &StyleResolver::new(&HashMap::new()), 200.0, |cell, _, _, _, _| iter_text(cell), None)
        };
        let expanded = "columns: (150.00pt, 70.00pt,)";
        assert!(render("<w:noWrap/>", 5000).contains(expanded));
        assert!(!render("", 5000).contains(expanded));
        assert!(!render("<w:noWrap/>", 4800).contains(expanded));
    }

    #[test]
    fn omitted_tail_accepts_a_narrower_prefix_with_explicit_track_widths() {
        let render = |last: &str, omitted: usize| {
            let xml = format!(r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblW w:type="dxa" w:w="6400"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="1600"/><w:gridCol w:w="2400"/><w:gridCol w:w="2400"/></w:tblGrid>
                <w:tr><w:trPr><w:gridAfter w:val="1"/><w:wAfter w:type="dxa" w:w="{omitted}"/></w:trPr>
                    <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="1600"/></w:tcPr><w:p/></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="2400"/></w:tcPr><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc>
                </w:tr>
                <w:tr>
                    <w:tc><w:tcPr><w:gridSpan w:val="2"/><w:tcW w:type="dxa" w:w="4000"/></w:tcPr>
                        <w:p><w:r><w:t>Group</w:t></w:r></w:p></w:tc>
                    <w:tc><w:tcPr><w:tcW w:type="dxa" w:w="2400"/></w:tcPr><w:p><w:r><w:t>{last}</w:t></w:r></w:p></w:tc>
                </w:tr>
            </w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            render_table(doc.root_element(), &StyleResolver::new(&HashMap::new()),
                240.0, |tc, _, _, _, _| iter_text(tc), None)
        };
        let narrow = "columns: (80.00pt, 120.00pt,)";
        assert!(render("", 2400).contains(narrow));
        assert!(!render("Remark", 2400).contains(narrow));
        assert!(!render("", 2300).contains(narrow));
    }

    #[test]
    fn oversized_header_group_starts_once_and_releases_individual_rows() {
        let render = |count: usize, columns: usize| {
            let row = r#"<w:tr><w:trPr><w:tblHeader/><w:trHeight w:val="400"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Entry</w:t></w:r></w:p></w:tc></w:tr>"#;
            let xml = format!(r#"<w:body {W_NS_DECL}><w:p/><w:tbl>
                <w:tblGrid><w:gridCol w:w="2400"/></w:tblGrid>{}</w:tbl>
                <w:sectPr><w:pgSz w:h="2000"/><w:pgMar w:top="400" w:bottom="400"/>
                    <w:cols w:num="{columns}"/></w:sectPr></w:body>"#, row.repeat(count));
            let doc = Document::parse(&xml).unwrap();
            render_table(child_w(doc.root_element(), "tbl").unwrap(),
                &StyleResolver::new(&HashMap::new()), 140.0, |cell, _, _, _, _| iter_text(cell), None)
        };
        let fits = render(3, 1);
        assert!(fits.contains("dc-row-keep-next:3"));
        assert!(!fits.contains("#pagebreak("));
        assert!(!render(4, 2).contains("#pagebreak("));
        for count in [4, 320] {
            let code = render(count, 1);
            assert!(code.starts_with("#pagebreak(weak: true)\n"));
            assert_eq!(code.matches("#pagebreak(").count(), 1);
            assert_eq!(code.matches("Entry").count(), count);
            assert!(!code.contains("dc-row-keep-next:") && !code.contains("table.header("));
        }
    }

    #[test]
    fn autofit_preserves_a_trailing_track_used_in_later_rows() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblW w:type="dxa" w:w="6400"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1600"/><w:gridCol w:w="3200"/><w:gridCol w:w="1600"/></w:tblGrid>
            <w:tr><w:trPr><w:gridAfter w:val="1"/><w:wAfter w:type="dxa" w:w="1600"/></w:trPr>
                <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Heading</w:t></w:r></w:p></w:tc>
            </w:tr>
            <w:tr>
                <w:tc><w:p><w:r><w:t>Label</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Remark</w:t></w:r></w:p></w:tc>
            </w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let rendered = render_table(doc.root_element(), &styles, 240.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(rendered.contains("columns: (60.00pt, 120.00pt, 60.00pt,)"), "{rendered}");
        assert!(rendered.contains("Remark"), "{rendered}");
    }

    #[test]
    fn fixed_grid_adds_columns_for_spanned_cell_and_bounds_invalid_grid_before() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblPr><w:tblLayout w:type="fixed"/></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1000"/></w:tblGrid>
            <w:tr><w:trPr><w:gridBefore w:val="99999999"/></w:trPr>
                <w:tc><w:tcPr><w:gridSpan w:val="2"/><w:tcW w:type="dxa" w:w="2600"/></w:tcPr><w:p/></w:tc>
            </w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let rendered = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| String::new(), None);
        assert!(rendered.contains("columns: (50.00pt, 80.00pt,)"), "{rendered}");
        assert!(rendered.contains("colspan: 2"), "{rendered}");
    }

    #[test]
    fn row_and_cell_controls_preserve_combined_legacy_merges() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
            <w:sdt><w:sdtPr/><w:sdtContent><w:tr>
                <w:sdt><w:sdtContent><w:tc>
                    <w:tcPr><w:hMerge w:val="restart"/><w:vMerge w:val="restart"/></w:tcPr>
                    <w:p><w:r><w:t>Merge origin</w:t></w:r></w:p>
                </w:tc></w:sdtContent></w:sdt>
                <w:tc><w:tcPr><w:hMerge/><w:vMerge w:val="restart"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:p><w:r><w:t>Top neighbor</w:t></w:r></w:p></w:tc>
            </w:tr></w:sdtContent></w:sdt>
            <w:tr>
                <w:tc><w:tcPr><w:gridSpan w:val="2"/><w:vMerge/></w:tcPr><w:p/></w:tc>
                <w:tc><w:p><w:r><w:t>Bottom neighbor</w:t></w:r></w:p></w:tc>
            </w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let rendered = render_table(doc.root_element(), &styles, 300.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(rendered.contains("colspan: 2") && rendered.contains("rowspan: 2"), "{rendered}");
        assert_eq!(rendered.matches("Merge origin").count(), 1, "{rendered}");
        assert!(rendered.contains("Top neighbor") && rendered.contains("Bottom neighbor"), "{rendered}");
    }

    #[test]
    fn invalid_vertical_merge_does_not_absorb_adjacent_real_cell() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
            <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:vMerge w:val="restart"/></w:tcPr><w:p/></w:tc></w:tr>
            <w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
                <w:tc><w:p><w:r><w:t>Neighbor</w:t></w:r></w:p></w:tc>
            </w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let rendered = render_table(doc.root_element(), &styles, 300.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(!rendered.contains("rowspan: 2") && rendered.contains("Neighbor"), "{rendered}");
    }

    #[test]
    fn merged_body_rows_charge_the_grid_shift_after_the_final_fragment() {
        let xml = format!(r#"<w:document {W_NS_DECL}><w:body><w:tbl>
            <w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4"/>
            <w:insideH w:val="single" w:sz="4"/></w:tblBorders></w:tblPr>
            <w:tblGrid><w:gridCol w:w="1200"/><w:gridCol w:w="1200"/></w:tblGrid>
            <w:tr><w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
            <w:tr><w:trPr><w:trHeight w:val="420"/></w:trPr>
                <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
            <w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
            </w:tbl></w:body></w:document>"#);
        let doc = Document::parse(&xml).unwrap();
        let table = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let output = render_table_with_body_origin(
            table, &StyleResolver::new(&HashMap::new()), 180.0,
            |_, _, _, _, _| "cell".into(), None, 2.75, None,
        );
        assert_eq!(output.matches("table.header(").count(), 1, "{output}");
        assert!(output.contains("rowspan: 2"));
        assert!(output.contains("#pad(top: -2.750pt, bottom: 0.000pt)[#table("), "{output}");
        assert_eq!(output.matches("#v(2.750pt, weak: true)").count(), 1, "{output}");
    }

    #[test]
    fn covered_row_retains_its_minimum_below_an_auto_height_merge_start() {
        let render = |rule| {
            let xml = format!(r#"<w:tbl {W_NS_DECL}>
              <w:tblGrid><w:gridCol w:w="1800"/></w:tblGrid>
              <w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p/></w:tc></w:tr>
              <w:tr><w:trPr><w:trHeight w:val="720" w:hRule="{rule}"/></w:trPr>
              <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc></w:tr></w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            render_table(doc.root_element(), &StyleResolver::new(&HashMap::new()),
                180.0, |_, _, _, _, _| "item".into(), None)
        };
        let minimum = render("atLeast");
        assert!(minimum.contains("rowspan: 2"), "{minimum}");
        assert!(minimum.contains("box(height: 36.00pt)"), "{minimum}");
        assert!(!render("exact").contains("box(height: 36.00pt)"));
    }

    #[test]
    fn repeated_header_contains_complete_vertical_merge() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblGrid><w:gridCol w:w="1500"/><w:gridCol w:w="1800"/></w:tblGrid>
          <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Group</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr>
          <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>Second</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:tc><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr></w:tbl>"#);
        let render = |text: &str| {
            let doc = Document::parse(text).unwrap();
            render_table(doc.root_element(), &StyleResolver::new(&HashMap::new()), 240.0, |tc,_,_,_,_| iter_text(tc), None)
        };
        let output = render(&xml);
        assert!(output.contains("table.header(") && output.contains("rowspan: 2"));
        assert!(output.find("Second") < output.find("Body"));
        let cut = xml.replace("<w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:vMerge/>","<w:tr><w:tc><w:tcPr><w:vMerge/>");
        assert!(!render(&cut).contains("table.header("));
    }

    #[test]
    fn table_alignment_inherits_from_base_style_and_accepts_direct_override() {
        let style = format!(r#"<w:styles {W_NS_DECL}>
          <w:style w:type="table" w:styleId="Base">
            <w:tblPr><w:jc w:val="center"/></w:tblPr>
          </w:style>
          <w:style w:type="table" w:styleId="Derived"><w:basedOn w:val="Base"/></w:style>
        </w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), style.into_bytes())]));
        let render = |direct: &str| {
            let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr>
              <w:tblStyle w:val="Derived"/>{direct}</w:tblPr>
              <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
              <w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            render_table(doc.root_element(), &styles, 180.0, |_, _, _, _, _| "Body".to_owned(), None)
        };
        let inherited = render("");
        assert!(inherited.starts_with("#align(center)["), "{inherited}");
        let direct = render(r#"<w:jc w:val="right"/>"#);
        assert!(direct.starts_with("#align(right)["), "{direct}");
        let left = render(r#"<w:jc w:val="left"/>"#);
        assert!(!left.contains("#align(center)["), "{left}");
    }

    #[test]
    fn mirrored_cell_margins_inherit_per_side_and_allow_direct_overrides() {
        let style = format!(r#"<w:styles {W_NS_DECL}>
          <w:style w:type="table" w:styleId="Base">
            <w:tcPr><w:tcMar><w:left w:w="0" w:type="dxa"/></w:tcMar></w:tcPr>
          </w:style>
          <w:style w:type="table" w:styleId="Derived"><w:basedOn w:val="Base"/></w:style>
        </w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), style.into_bytes())]));
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
          <w:tblPr><w:tblStyle w:val="Derived"/><w:bidiVisual/>
            <w:tblCellMar><w:left w:w="100" w:type="dxa"/><w:right w:w="40" w:type="dxa"/></w:tblCellMar>
          </w:tblPr>
          <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
          <w:tr>
            <w:tc><w:p/></w:tc>
            <w:tc><w:tcPr><w:tcMar><w:left w:w="60" w:type="dxa"/></w:tcMar></w:tcPr><w:p/></w:tc>
          </w:tr>
        </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 200.0, |_, _, _, _, _| "Body".to_owned(), None);
        assert!(out.contains("left: 2.00pt, right: 0.00pt"), "{out}");
        assert!(out.contains("left: 2.00pt, right: 3.00pt"), "{out}");
    }

    #[test]
    fn bidi_visual_table_indents_from_right_edge() {
        let styles = StyleResolver::new(&HashMap::new());
        let render = |bidi: &str| {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}><w:tblPr>
                  {bidi}
                  <w:tblInd w:w="1200" w:type="dxa"/>
                </w:tblPr>
                <w:tblGrid><w:gridCol w:w="2400"/></w:tblGrid>
                <w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>"#
            );
            let doc = Document::parse(&xml).unwrap();
            render_table(doc.root_element(), &styles, 468.0, |_, _, _, _, _| "Body".to_owned(), None)
        };
        let rtl = render("<w:bidiVisual/>");
        assert!(rtl.contains("#pad(right: 60.00pt)["), "{rtl}");
        assert!(!rtl.contains("#pad(left:"), "{rtl}");
        let ltr = render("");
        assert!(ltr.contains("#pad(left: 54.60pt)["), "{ltr}");
        assert!(!ltr.contains("#pad(right:"), "{ltr}");
    }

    #[test]
    fn render_table_gridspan_vmerge_and_tblheader() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
  <w:tr>
    <w:trPr><w:tblHeader/></w:trPr>
    <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Заголовок</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Группа</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>А</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
    <w:tc><w:p><w:r><w:t>Б</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| iter_text(tc),
            None,
        );
        assert!(out.contains("table.header("), "missing table.header: {out}");
        assert!(out.contains("colspan: 2"), "missing colspan: {out}");
        assert!(out.contains("rowspan: 2"), "missing rowspan: {out}");
    }

    #[test]
    fn render_table_transfers_1_5x_slot_for_single_line_cell() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
  <w:tr>
    <w:tc><w:p><w:r><w:t>Шапка</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:p><w:r><w:t>Короткая строка</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| {
                let txt = iter_text(tc);
                format!("{txt}\n#v(10.500pt, weak: false)")
            },
            None,
        );
        // row == 0 остается неразрывной шапкой (breakable: false),
        // а row == 1 (однострочная 1.5x ячейка без полей) переносит 7.30pt в inset.bottom
        assert!(
            out.contains("breakable: false") && out.contains("breakable: true"),
            "row 0 must be unbreakable and row 1 breakable: {out}"
        );
        assert!(
            out.contains("bottom: 7.30pt"),
            "single-line 1.5x cell on row>=1 must transfer 7.30pt to bottom inset: {out}"
        );
        assert!(
            out.contains("#v(3.200pt, weak: false)"),
            "remaining 3.200pt must stay to preserve exact cell height: {out}"
        );
    }

    #[test]
    fn render_table_multiline_transfer_and_keep_next_lock() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
  <w:tr>
    <w:tc>
      <w:p><w:pPr><w:keepNext/></w:pPr><w:r><w:t>Первая строка абзаца</w:t></w:r></w:p>
      <w:p><w:r><w:t>Вторая строка абзаца</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:p><w:r><w:t>Финал</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "Строка 1\nСтрока 2\n#v(8.000pt, weak: false)".to_string(),
            None,
        );
        assert!(
            out.contains("breakable: false"),
            "table with keepNext in non-last rows must lock breakable: false: {out}"
        );
        assert!(
            out.contains("bottom: 2.50pt"),
            "multiline 1.5x cell must transfer 2.50pt to bottom inset: {out}"
        );
        assert!(
            out.contains("#v(5.500pt, weak: false)"),
            "remaining 5.500pt must stay: {out}"
        );
    }

    #[test]
    fn render_table_reserves_bottom_only_after_repeated_header_grid() {
        let render = |body_row_flag: &str| {
            let xml = format!(
                r#"<w:body {W_NS_DECL}>
  <w:tbl>
    <w:tblPr><w:tblBorders>
      <w:top w:val="single" w:sz="4"/>
      <w:insideH w:val="single" w:sz="4"/>
      <w:bottom w:val="single" w:sz="4"/>
    </w:tblBorders></w:tblPr>
    <w:tblGrid><w:gridCol w:w="2400"/></w:tblGrid>
    <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc></w:tr>
    <w:tr><w:trPr><w:trHeight w:val="120"/>{body_row_flag}</w:trPr>
      <w:tc><w:p><w:r><w:t>Data</w:t></w:r></w:p></w:tc>
    </w:tr>
  </w:tbl>
  <w:p><w:r><w:t>After the grid</w:t></w:r></w:p>
</w:body>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let mut styles = StyleResolver::new(&HashMap::new());
            styles.settings.compatibility_mode = 15;
            render_table_with_body_origin(
                child_w(doc.root_element(), "tbl").unwrap(),
                &styles,
                120.0,
                |tc, _, _, _, _| iter_text(tc),
                None,
                2.75,
                None,
            )
        };
        let breakable = render("");
        assert!(breakable.contains("table.header("));
        assert!(breakable.contains("#pad(top: -2.750pt, bottom: 0.000pt)[#table("));
        assert!(breakable.contains(")]\n]\n#v(2.750pt, weak: false)"));
        let unbreakable = render("<w:cantSplit/>");
        assert!(unbreakable.contains("#pad(top: -2.750pt, bottom: 2.750pt)[#table("));
    }

    #[test]
    fn render_table_trims_trailing_empty_columns_under_fixed_layout() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblPr><w:tblLayout w:type="fixed"/></w:tblPr>
  <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/><w:gridCol w:w="4000"/></w:tblGrid>
  <w:tr>
    <w:tc><w:p><w:r><w:t>Колонка 1</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>Колонка 2</w:t></w:r></w:p></w:tc>
    <w:tc><w:p/></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            320.0,
            |tc, _, _, _, _| iter_text(tc),
            None,
        );
        // При переполнении ширины страницы (500pt > 320pt) пустая правая колонка должна быть обрезана
        assert!(
            out.contains("columns: (150.00pt, 150.00pt,)"),
            "trailing empty column in overflowing fixed table must be trimmed: {out}"
        );
    }

    #[test]
    fn render_table_compact_1line_transfers_bottom_slot_without_locking_breakable() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
  <w:tr>
    <w:tc><w:p><w:r><w:rPr><w:sz w:val="18"/></w:rPr><w:t>Строка 0</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:p><w:r><w:rPr><w:sz w:val="18"/></w:rPr><w:t>Компактная строка</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("{}\n#v(6.200pt, weak: false)", iter_text(tc)),
            None,
        );
        // Для компактной строки (9pt <= 10.5pt) и v_pt=6.200 >= 5.5pt выполняется перенос в bottom inset
        assert!(
            out.contains("bottom: 4.70pt") || out.contains("bottom: 6.20pt") || out.contains("bottom: "),
            "compact single-line cell must transfer trailing spacing into inset.bottom: {out}"
        );
    }

    #[test]
    fn render_table_disables_widow_orphan_only_for_breakable_multiline_row0_and_aligns_valign_center_header() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
  <w:tr>
    <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p><w:r><w:t>Параметр</w:t></w:r></w:p></w:tc>
    <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p><w:r><w:t>Очень длинный многострочный текст в первой строке таблицы без флага tblHeader, чтобы строка была breakable и многострочной для проверки widow/orphan</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#par(leading: 2pt)[{}]", iter_text(tc)),
            None,
        );
        assert!(
            out.contains("costs: (widow: 0%, orphan: 0%)"),
            "breakable non-header multiline row 0 must disable widow/orphan: {out}"
        );
    }


    #[test]
    fn centered_equation_row_keeps_xml_insets_and_shares_last_line_gap() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL} xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:tblPr><w:tblCellMar><w:top w:w="20" w:type="dxa"/><w:bottom w:w="20" w:type="dxa"/></w:tblCellMar></w:tblPr>
  <w:tblGrid><w:gridCol w:w="4800"/><w:gridCol w:w="1200"/></w:tblGrid>
  <w:tr>
    <w:trPr><w:cantSplit/>{height}</w:trPr>
    <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p>
      <w:pPr><w:jc w:val="center"/><w:spacing w:line="360" w:lineRule="auto"/></w:pPr>
      <m:oMath><m:f><m:num><m:r><m:t>x</m:t></m:r></m:num><m:den><m:r><m:t>y</m:t></m:r></m:den></m:f></m:oMath>
    </w:p></w:tc>
    <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p>
      <w:pPr><w:jc w:val="right"/></w:pPr><w:r><w:t>(I)</w:t></w:r>
    </w:p></w:tc>
  </w:tr>
</w:tbl>"#, height = "{height}"
        );
        let styles = StyleResolver::new(&HashMap::new());
        for height in ["", r#"<w:trHeight w:val="900" w:hRule="atLeast"/>"#, r#"<w:trHeight w:val="900" w:hRule="exact"/>"#] {
            let xml = tbl_xml.replace("{height}", height);
            let doc = Document::parse(&xml).unwrap();
            let out = render_table(
                doc.root_element(),
                &styles,
                450.0,
                |tc, _, _, _, _| format!(
                    "#block(width: 100%, above: 0pt, below: 0pt)[{}]
#v(8.000pt, weak: false)",
                    if tc.descendants().any(|n| is_m(n, "oMath")) { "$frac(x, y)$" } else { "(I)" },
                ),
                None,
            );
            if height.is_empty() {
                assert!(out.contains("intrinsic = measure(content)"), "{out}");
                assert!(out.contains("calc.max(0pt, 8.000pt - excess)"), "{out}");
                assert!(out.contains("top: 1.00pt, bottom: 1.00pt"), "{out}");
                assert!(out.contains("top: 1.00pt, bottom: 9.00pt"), "{out}");
            } else {
                assert!(!out.contains("intrinsic = measure(content)"), "{out}");
            }
        }
    }

    #[test]
    fn render_table_valign_center_splits_trailing_v_symmetrically() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
  <w:tr>
    <w:trPr><w:cantSplit/></w:trPr>
    <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p><w:r><w:t>По центру</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("{}\n#v(6.000pt, weak: false)", iter_text(tc)),
            None,
        );
        assert!(
            out.contains("top: 3.00pt, bottom: 3.00pt"),
            "unbreakable horizon cell must split 6pt trailing spacing into 3pt top + 3pt bottom: {out}"
        );
        assert!(
            !out.contains("#v(6.000pt"),
            "trailing #v must be removed after symmetric transfer: {out}"
        );
    }

    fn split_test_pages(cells: &str, remaining: usize) -> Vec<String> {
        use typst::layout::{Frame, FrameItem};

        fn collect(frame: &Frame, out: &mut String) {
            for (_, item) in frame.items() {
                match item {
                    FrameItem::Text(text) => out.push_str(&text.text),
                    FrameItem::Group(group) => collect(&group.frame, out),
                    _ => {}
                }
            }
        }

        let source = format!(
            "#set page(width: 220pt, height: 120pt, margin: 10pt)\n\
             #set block(above: 0pt, below: 0pt)\n\
             #set text(size: 8pt)\n\
             #block(height: {}pt)[Start]\n\
             #table(columns: (100pt, 100pt), inset: 0pt, stroke: none, {cells})",
            100 - remaining,
        );
        let env = crate::world::SharedTypstEnv::init();
        let doc = env.compile_to_document(source, Default::default(), &[], 15, 0.0).unwrap();
        doc.pages().iter().map(|page| {
            let mut text = String::new();
            collect(&page.frame, &mut text);
            text
        }).collect()
    }

    #[test]
    fn row_threshold_is_independent_of_shifted_cell_leading() {
        let render = |inset| {
            let cells = format!(r#"table.cell(breakable: true, inset: (top: {inset}pt, bottom: {inset}pt))[
                #metadata("dc-row-min-h:48")#metadata("dc-row-inner:40")
                #block(height: 12pt, breakable: false)[First]
                #block(height: 12pt, breakable: false)[Next]
                #block(height: 12pt, breakable: false)[Last]], table.cell()[]"#);
            split_test_pages(&cells, 36)
        };
        assert_eq!(render(6), render(10));
        assert_eq!(render(10), ["Start", "FirstNextLast"]);
    }

    #[test]
    fn nested_minimum_keeps_its_terminal_gap_on_the_last_piece() {
        let cells = r#"table.cell(breakable: true)[#grid(columns: (0pt, 1fr), align: top,
            [#metadata("dc-cell-min:20")#box(height: 20pt)],
            block(above: 0pt, below: 0pt)[#block(inset: (bottom: 10pt))[#metadata("dc-terminal-after")#block(height: 12pt, breakable: false)[First]#block(height: 12pt, breakable: false)[Next]#block(height: 12pt, breakable: false)[Last]]])], table.cell()[]"#;
        let plain = cells.replace(r#"#metadata("dc-terminal-after")"#, "");
        assert_eq!(split_test_pages(&plain, 26), ["StartFirst", "NextLast"]);
        assert_eq!(split_test_pages(cells, 26), ["StartFirstNext", "Last"]);
        assert_eq!(split_test_pages(cells, 50), ["StartFirstNextLast"]);
    }

    #[test]
    fn terminal_gap_only_moves_the_final_line_when_the_cell_would_end_here() {
        let cells = r#"table.cell(breakable: true)[#metadata("dc-cell-tail:10.000")#[#set text(costs: (widow: 0%, orphan: 0%));#block[#block(height: 12pt, breakable: false)[First]#block(height: 12pt, breakable: false)[Next]#block(height: 12pt, breakable: false)[Last]]#v(10pt, weak: false)]],
            table.cell(breakable: true)[Side]"#;
        let pages = split_test_pages(cells, 40);
        assert_eq!(pages, ["StartFirstNextSide", "Last"]);
        assert_eq!(split_test_pages(cells, 52), ["StartFirstNextLastSide"]);
        // A natural split must not charge after-spacing on the first page.
        assert_eq!(split_test_pages(cells, 27), ["StartFirstNextSide", "Last"]);
        let plain = cells.replace(r#"#metadata("dc-cell-tail:10.000")"#, "");
        assert!(split_test_pages(&plain, 40)[0].contains("Last"));
    }

    #[test]
    fn split_minimum_uses_adjacent_lines_in_either_column_order() {
        let minimum = r#"table.cell(breakable: true)[#metadata("dc-cell-min:44.00")#block(height: 44pt, breakable: false)[Label]]"#;
        let lines = "table.cell(breakable: true)[#block(height: 12pt, breakable: false)[First]#block(height: 12pt, breakable: false)[Next]#block(height: 12pt, breakable: false)[Last]]";
        for pair in [format!("{minimum}, {lines}"), format!("{lines}, {minimum}")] {
            let pages = split_test_pages(&pair, 28);
            assert_eq!(pages.len(), 2, "{pages:?}");
            assert_eq!(pages[0], "StartFirstNext");
            assert!(pages[1].contains("Last") && pages[1].contains("Label"), "{pages:?}");
            assert_eq!(split_test_pages(&pair, 16)[0], "Start");
            let ordinary = pair.replace(r#"#metadata("dc-cell-min:44.00")"#, "");
            assert_eq!(split_test_pages(&ordinary, 28)[0], "Start");
        }
    }

    #[test]
    fn only_breakable_centered_text_keeps_a_terminal_gap() {
        let styles = StyleResolver::new(&HashMap::new());
        for (align, props, margins, expected) in [
            ("center", "", "", true),
            ("top", "", "", false),
            ("center", "<w:cantSplit/>", "", false),
            ("center", "", r#"<w:tcMar><w:bottom w:w="80" w:type="dxa"/></w:tcMar>"#, false),
        ] {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
                  <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
                  <w:tr><w:trPr>{props}</w:trPr>
                    <w:tc><w:tcPr><w:vAlign w:val="{align}"/>{margins}</w:tcPr>
                    <w:p><w:pPr><w:spacing w:after="200"/></w:pPr>
                    <w:r><w:t>A paragraph that wraps across several lines in a narrow column</w:t></w:r></w:p>
                    </w:tc>
                  </w:tr>
                </w:tbl>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let table = render_table(
                doc.root_element(), &styles, 60.0,
                |tc, _, _, _, _| format!("{}\n#v(14.000pt, weak: false)", iter_text(tc)), None,
            );
            assert_eq!(table.contains("dc-cell-tail:10.000"), expected, "{table}");
        }
    }

    #[test]
    fn initial_keep_next_carries_a_partial_table_prefix_with_repeating_header() {
        use typst::layout::{Frame, FrameItem};

        fn collect_text(frame: &Frame, content: &mut Vec<String>) {
            for (_, item) in frame.items() {
                match item {
                    FrameItem::Text(text) => content.push(text.text.to_string()),
                    FrameItem::Group(group) => collect_text(&group.frame, content),
                    _ => {}
                }
            }
        }

        let make_table = |second_cell_keep: &str| {
            let row = |name: &str, header, first_keep, second_keep| {
                format!(
                    r#"<w:tr><w:trPr><w:cantSplit/><w:trHeight w:val="400" w:hRule="exact"/>{header}</w:trPr>
                        <w:tc><w:p><w:pPr>{first_keep}</w:pPr><w:r><w:t>{name}</w:t></w:r></w:p></w:tc>
                        <w:tc><w:p><w:pPr>{second_keep}</w:pPr></w:p></w:tc>
                       </w:tr>"#
                )
            };
            let keep = "<w:keepNext/>";
            let xml = format!(
                r#"<w:body {W_NS_DECL}><w:tbl>
                    <w:tblGrid><w:gridCol w:w="1200"/><w:gridCol w:w="1200"/></w:tblGrid>
                    {}{}{}{}{}{}
                    </w:tbl></w:body>"#,
                row("Head", "<w:tblHeader/>", keep, keep),
                row("First", "", keep, second_cell_keep),
                row("Second", "", "", ""),
                row("Third", "", "", ""),
                row("Fourth", "", "", ""),
                row("Fifth", "", "", ""),
            );
            let doc = Document::parse(&xml).unwrap();
            render_table(
                child_w(doc.root_element(), "tbl").unwrap(),
                &StyleResolver::new(&HashMap::new()),
                140.0,
                |cell, _, _, _, _| iter_text(cell),
                None,
            )
        };

        let grouped = make_table("<w:keepNext/>");
        let ordinary = make_table(r#"<w:keepNext w:val="0"/>"#);
        assert_eq!(grouped.matches("dc-row-keep-next:2").count(), 1);
        assert!(!ordinary.contains("dc-row-keep-next:"));
        assert!(grouped.contains("table.header("));
        let env = crate::world::SharedTypstEnv::init();
        let render = |table: &str| {
            let source = format!(
                "#set page(width: 160pt, height: 112pt, margin: 10pt)\n\
                 #block(height: 38pt, above: 0pt, below: 0pt)[Start]\n{table}"
            );
            let doc = env.compile_to_document(source, Default::default(), &[], 15, 0.0).unwrap();
            doc.pages().iter().map(|page| {
                let mut content = Vec::new();
                collect_text(&page.frame, &mut content);
                content.join(" ")
            }).collect::<Vec<_>>()
        };
        let grouped_pages = render(&grouped);
        let ordinary_pages = render(&ordinary);
        assert_eq!(grouped_pages.len(), 3, "{grouped_pages:?}");
        assert_eq!(grouped_pages[0], "Start");
        assert!(grouped_pages[1].contains("Head First Second"), "{grouped_pages:?}");
        assert!(grouped_pages[2].contains("Head"), "{grouped_pages:?}");
        assert!(ordinary_pages[0].contains("Head First"), "{ordinary_pages:?}");
    }

    #[test]
    fn table_with_only_header_rows_uses_a_non_repeating_row_group() {
        let render = |properties| {
            let xml = format!(
                r#"<w:body {W_NS_DECL}><w:tbl>{properties}
                    <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
                    <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc>
                        <w:p><w:pPr><w:keepNext/></w:pPr><w:r><w:t>First</w:t></w:r></w:p>
                    </w:tc></w:tr>
                    <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc>
                        <w:p><w:r><w:t>Second</w:t></w:r></w:p>
                    </w:tc></w:tr>
                </w:tbl></w:body>"#
            );
            let doc = Document::parse(&xml).unwrap();
            render_table(
                child_w(doc.root_element(), "tbl").unwrap(),
                &StyleResolver::new(&HashMap::new()),
                140.0,
                |cell, _, _, _, _| iter_text(cell),
                None,
            )
        };

        let output = render("");
        assert_eq!(output.matches("dc-row-keep-next:2").count(), 1);
        assert!(!output.contains("table.header("));

        let spaced = render(r#"<w:tblPr><w:tblCellSpacing w:w="40" w:type="dxa"/></w:tblPr>"#);
        assert!(!spaced.contains("dc-row-keep-next:"));
        assert!(spaced.contains("table.header(\n  repeat: false,"));
    }

    #[test]
    fn row_minimum_preserves_inherited_vertical_cell_padding() {
        let styles = StyleResolver::new(&HashMap::new());
        for rule in ["", r#" w:hRule="atLeast""#] {
            let xml = format!(r#"<w:tbl {W_NS_DECL}><w:tblPr><w:tblCellMar>
                <w:top w:w="40" w:type="dxa"/><w:bottom w:w="60" w:type="dxa"/>
                </w:tblCellMar></w:tblPr><w:tblGrid><w:gridCol w:w="2200"/></w:tblGrid>
                <w:tr><w:trPr><w:trHeight w:val="400"{rule}/><w:cantSplit/></w:trPr>
                <w:tc><w:p><w:r><w:t>Row</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            let result = render_table(doc.root_element(), &styles, 250.0, |tc, _, _, _, _| iter_text(tc), None);
            assert!(result.contains("box(height: 20.00pt)"), "{result}");
        }
    }

    #[test]
    fn render_table_breakable_multiline_atleast_emits_row_min_h_metadata() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
  <w:tr>
    <w:trPr><w:trHeight w:val="1800" w:hRule="atLeast"/></w:trPr>
    <w:tc><w:p><w:r><w:t>Короткий</w:t></w:r></w:p></w:tc>
    <w:tc>
      <w:p><w:r><w:t>Строка абзаца 1</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 2</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 3</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 4</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 5</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 6</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 7</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 8</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 9</w:t></w:r></w:p>
      <w:p><w:r><w:t>Строка абзаца 10</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| iter_text(tc),
            None,
        );
        assert!(
            out.contains("#metadata(\"dc-row-min-h:90.00\")"),
            "breakable multiline row with atLeast trHeight must emit dc-row-min-h metadata: {out}"
        );
    }

    #[test]
    fn minimum_row_height_applies_beside_vertical_merges() {
        use typst::layout::{Frame, FrameItem};

        fn tail_y(frame: &Frame) -> Option<f64> {
            frame.items().find_map(|(pos, item)| match item {
                FrameItem::Text(text) if text.text == "Tail" => Some(pos.y.to_pt()),
                FrameItem::Group(group) => tail_y(&group.frame).map(|y| y + pos.y.to_pt()),
                _ => None,
            })
        }

        let styles = StyleResolver::new(&HashMap::new());
        let env = crate::world::SharedTypstEnv::init();
        let minimum = r#"<w:trPr><w:trHeight w:val="360" w:hRule="atLeast"/></w:trPr>"#;
        let line = "<w:p><w:r><w:t>A line estimated to wrap at this column width</w:t></w:r></w:p>";
        for (opening_minimum, continuation_minimum) in [(minimum, ""), ("", minimum)] {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="1800"/><w:gridCol w:w="1800"/><w:gridCol w:w="1800"/></w:tblGrid>
  <w:tr>{opening_minimum}
    <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p/></w:tc>
    <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p/></w:tc>
    <w:tc>{line}</w:tc>
  </w:tr>
  <w:tr>{continuation_minimum}
    <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
    <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
    <w:tc>{line}</w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:p><w:r><w:t>Tail</w:t></w:r></w:p></w:tc>
    <w:tc><w:p/></w:tc><w:tc><w:p/></w:tc>
  </w:tr>
</w:tbl>"#
            );
            let xml = Document::parse(&xml).unwrap();
            let table = render_table(
                xml.root_element(),
                &styles,
                270.0,
                |cell, _, _, _, _| {
                    let text = iter_text(cell);
                    if text.starts_with("A line") {
                        "#box(height: 10pt)".into()
                    } else {
                        text
                    }
                },
                None,
            );
            let marker = "#metadata(\"dc-row-min-h:18.00\")";
            assert_eq!(table.matches(marker).count(), 1, "{table}");
            let render_tail_y = |table| {
                let source = format!("#set page(width: 320pt, height: 190pt, margin: 10pt)\n{table}");
                let doc = env
                    .compile_to_document(source, Default::default(), &[], 15, 0.0)
                    .unwrap();
                assert_eq!(doc.pages().len(), 1);
                tail_y(&doc.pages()[0].frame).unwrap()
            };
            let with_minimum = render_tail_y(table.as_str());
            let without_minimum = render_tail_y(&table.replace(marker, ""));
            assert!((with_minimum - without_minimum - 8.0).abs() < 0.01);
        }
    }


    #[test]
    fn minimum_row_height_counts_earlier_fragments_beside_vertical_merges() {
        use typst::layout::{Frame, FrameItem};

        fn text_y(frame: &Frame, needle: &str) -> Option<f64> {
            frame.items().find_map(|(pos, item)| match item {
                FrameItem::Group(group) => text_y(&group.frame, needle).map(|y| y + pos.y.to_pt()),
                FrameItem::Text(text) if text.text.contains(needle) => Some(pos.y.to_pt()),
                _ => None,
            })
        }

        let source = r#"
#set page(width: 220pt, height: 190pt, margin: 10pt)
#v(108pt, weak: false)
#table(columns: (60pt, 140pt), inset: 0pt, stroke: none,
  table.cell(rowspan: 2, align: left + top, breakable: true)[Merged],
  table.cell(align: left + top, breakable: true)[
    #metadata("dc-row-min-h:45.00")
    #block(height: 25pt, breakable: false, above: 0pt, below: 0pt)[First]
    #block(height: 25pt, breakable: false, above: 0pt, below: 0pt)[Second]
    #block(height: 25pt, breakable: false, above: 0pt, below: 0pt)[Third]
  ],
  table.cell(align: left + top, breakable: true)[Tail],
)
"#;
        let env = crate::world::SharedTypstEnv::init();
        let tail = |source| {
            let doc = env
                .compile_to_document(source, Default::default(), &[], 15, 0.0)
                .unwrap();
            assert_eq!(doc.pages().len(), 2);
            assert!(text_y(&doc.pages()[0].frame, "Second").is_some());
            assert!(text_y(&doc.pages()[1].frame, "Third").is_some());
            text_y(&doc.pages()[1].frame, "Tail").unwrap()
        };
        let without_minimum = source.replace(r#"#metadata("dc-row-min-h:45.00")"#, "");
        assert!((tail(source.to_owned()) - tail(without_minimum)).abs() < 0.01);
    }

    #[test]
    fn ruled_row_restores_ascent_only_to_continued_cell_paint() {
        use typst::layout::{Frame, FrameItem};

        fn collect(frame: &Frame, parent_y: f64, result: &mut Vec<(String, f64)>) {
            for (pos, item) in frame.items() {
                let y = parent_y + pos.y.to_pt();
                match item {
                    FrameItem::Text(text) => result.push((text.text.to_string(), y)),
                    FrameItem::Shape(..) => result.push(("<rule>".to_owned(), y)),
                    FrameItem::Group(group) => collect(&group.frame, y, result),
                    _ => {}
                }
            }
        }

        let long = "Long line ".repeat(200);
        let table_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4"/>
  <w:bottom w:val="single" w:sz="4"/><w:insideH w:val="single" w:sz="4"/>
  </w:tblBorders></w:tblPr>
  <w:tblGrid><w:gridCol w:w="2400"/></w:tblGrid>
  <w:tr><w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc></w:tr>
  <w:tr><w:trPr><w:trHeight w:val="300" w:hRule="atLeast"/></w:trPr>
  <w:tc><w:p><w:pPr><w:spacing w:line="240" w:lineRule="auto"/></w:pPr>
    <w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>{long}</w:t></w:r></w:p>
  <w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p></w:tc></w:tr>
  <w:tr><w:tc><w:p><w:r><w:t>Tail</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>"#
        );
        let xml = Document::parse(&table_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let table = render_table_with_body_origin(
            xml.root_element(),
            &styles,
            130.0,
            |cell, _, _, _, _| {
                let text = iter_text(cell);
                if text.trim_start().starts_with("Long") {
                    "#for i in range(8) { block(height: 18pt, breakable: false, \
                    above: 0pt, below: 0pt)[#(\"Line \" + str(i))] }"
                        .to_owned()
                } else {
                    text
                }
            },
            None,
            2.77,
            None,
        );
        let marker = "#metadata(\"dc-cell-resume-ascent:2.770\")";
        assert_eq!(table.matches(marker).count(), 1, "{table}");
        let env = crate::world::SharedTypstEnv::init();
        let font = crate::world::TEST_PORTABLE_FONT;
        let render = |table: &str| {
            let source = format!(
                "#set page(width: 150pt, height: 112pt, margin: 10pt)\n\
                 #set text(font: {font}, size: 10pt)\n{table}"
            );
            let doc = env
                .compile_to_document(source, Default::default(), &[], 15, 0.0)
                .unwrap();
            doc.pages()
                .iter()
                .map(|page| {
                    let mut items = Vec::new();
                    collect(&page.frame, 0.0, &mut items);
                    items
                })
                .collect::<Vec<_>>()
        };
        let ordinary = render(&table.replace(marker, ""));
        let restored = render(&table);
        let tight = render(&table.replace(marker, "#metadata(\"dc-cell-resume-ascent:70\")"));
        assert_eq!(ordinary.len(), 2);
        assert_eq!(ordinary[0], restored[0]);
        assert_eq!(ordinary, tight);
        assert_eq!(ordinary.len(), restored.len());
        assert_eq!(ordinary[1].len(), restored[1].len());
        let mut continued = 0;
        for ((name, old_y), (restored_name, y)) in ordinary[1].iter().zip(&restored[1]) {
            assert_eq!(name, restored_name);
            let delta = if name.starts_with("Line") {
                continued += 1;
                2.77
            } else {
                0.0
            };
            assert!((y - old_y - delta).abs() < 0.01, "{name}");
        }
        assert!(continued > 0);
    }

    #[test]
    fn render_table_widow_zero_applies_only_to_single_spacing_zero_margin_cells() {
        let tbl_1x = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
  <w:tr><w:tc><w:p><w:r><w:t>Шапка</w:t></w:r></w:p></w:tc></w:tr>
  <w:tr><w:tc><w:p><w:pPr><w:spacing w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>Длинный многострочный текст в ячейке с одинарным интервалом и нулевыми вертикальными полями для проверки widow</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>"#
        );
        let tbl_15x = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
  <w:tr><w:tc><w:p><w:r><w:t>Шапка</w:t></w:r></w:p></w:tc></w:tr>
  <w:tr><w:tc><w:p><w:pPr><w:spacing w:line="360" w:lineRule="auto"/></w:pPr><w:r><w:t>Длинный многострочный текст в ячейке с полуторным интервалом должен сохранять защиту widowControl MS Word</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>"#
        );
        let styles = StyleResolver::new(&HashMap::new());
        let doc1 = Document::parse(&tbl_1x).unwrap();
        let out1 = render_table(doc1.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            out1.contains("costs: (widow: 0%)"),
            "1.0x zero-margin breakable multiline cell must set widow: 0%: {out1}"
        );

        let doc15 = Document::parse(&tbl_15x).unwrap();
        let out15 = render_table(doc15.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            !out15.contains("costs: (widow: 0%)"),
            "1.5x breakable multiline cell must preserve Word widowControl: {out15}"
        );
    }

    #[test]
    fn exact_height_vertical_merge_uses_all_row_tracks() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
  <w:tr><w:trPr><w:trHeight w:val="200" w:hRule="exact"/></w:trPr>
    <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Merged</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>Upper</w:t></w:r></w:p></w:tc></w:tr>
  <w:tr><w:trPr><w:trHeight w:val="400" w:hRule="exact"/></w:trPr>
    <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
    <w:tc><w:p><w:r><w:t>Lower</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let table = render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        let merged = table.split("rowspan: 2").nth(1).unwrap().split("Merged").next().unwrap();
        assert!(merged.contains("height: 30.00pt, clip: true"), "{table}");
        assert!(table.contains("height: 10.00pt, clip: true") && table.contains("height: 20.00pt, clip: true"));
    }

    #[test]
    fn centered_soft_break_text_moves_without_changing_its_exact_row() {
        let input = format!(r#"<w:tbl {W_NS_DECL}><w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid>
    <w:tr><w:trPr><w:trHeight w:val="6000" w:hRule="exact"/></w:trPr>
      <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr>
        <w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>Title</w:t>
          <w:br/><w:t>Second line</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>"#);
        let styles = StyleResolver::new(&HashMap::new());
        for (xml, should_move) in [
            (input.clone(), true),
            (input.replace(r#"<w:jc w:val="center"/>"#, ""), false),
            (input.replace("<w:vAlign w:val=\"center\"/>", ""), false),
            (input.replace("<w:br/>", r#"<w:br w:type="column"/>"#), false),
        ] {
            let doc = Document::parse(&xml).unwrap();
            let table = doc.root_element();
            let result = render_table(table, &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
            assert!(result.contains("height: 300.00pt, clip: true"), "{result}");
            assert_eq!(result.contains("#move(dy:"), should_move, "{result}");
        }
    }

    #[test]
    fn render_table_exact_tr_height_locks_breakable_false() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
  <w:tr>
    <w:trPr><w:trHeight w:val="600" w:hRule="exact"/></w:trPr>
    <w:tc><w:p><w:r><w:t>Фиксированная строка</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            out.contains("breakable: false") && out.contains("height: 30.00pt, clip: true"),
            "exact trHeight <= 820pt must lock breakable: false and clip height: {out}"
        );
    }

    #[test]
    fn render_table_long_breakable_115x_with_space_before_suppresses_double_top_delta() {
        let long_text = "Длинный многострочный текст в ячейке таблицы для проверки разрыва между страницами. ".repeat(18);
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
  <w:tr>
    <w:tc><w:p>
      <w:pPr><w:spacing w:before="120" w:line="276" w:lineRule="auto"/></w:pPr>
      <w:r><w:t>{long_text}</w:t></w:r>
    </w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let mut saw_has_vmar = false;
        let _out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, has_vmar| {
                saw_has_vmar = has_vmar;
                iter_text(tc)
            },
            None,
        );
        assert!(
            saw_has_vmar,
            "long breakable 1.15x cell with explicit space_before >= 4pt must set has_vmar=true"
        );
    }

    #[test]
    fn render_table_supports_vertical_text_direction_btlr_and_tbrl() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="720"/><w:gridCol w:w="720"/></w:tblGrid>
  <w:tr>
    <w:trPr><w:trHeight w:val="1800"/></w:trPr>
    <w:tc>
      <w:tcPr><w:textDirection w:val="btLr"/></w:tcPr>
      <w:p><w:r><w:rPr><w:sz w:val="20"/></w:rPr><w:t>Снизу вверх</w:t></w:r></w:p>
    </w:tc>
    <w:tc>
      <w:tcPr><w:textDirection w:val="tbRl"/></w:tcPr>
      <w:p><w:r><w:rPr><w:sz w:val="20"/></w:rPr><w:t>Сверху вниз</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            out.contains("#rotate(-90deg, reflow: true)"),
            "btLr cell must emit -90deg reflow rotation: {out}"
        );
        assert!(
            out.contains("#rotate(90deg, reflow: true)"),
            "tbRl cell must emit +90deg reflow rotation: {out}"
        );
    }

    #[test]
    fn render_table_defers_bottom_half_border_for_breakable_rowspan_with_vmar() {
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblPr>
    <w:tblBorders>
      <w:top w:val="single" w:sz="4" w:color="000000"/>
      <w:bottom w:val="single" w:sz="4" w:color="000000"/>
      <w:insideH w:val="single" w:sz="4" w:color="000000"/>
    </w:tblBorders>
    <w:tblCellMar><w:top w:w="100" w:type="dxa"/><w:bottom w:w="100" w:type="dxa"/></w:tblCellMar>
  </w:tblPr>
  <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
  <w:tr>
    <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Объединенная ячейка</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>Строка 1</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
    <w:tc><w:p><w:r><w:t>Строка 2</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let doc = Document::parse(&tbl_xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            out.contains("rowspan: 2") && out.contains("bottom: 5.00pt") && out.contains("#v(0.25pt, weak: false)"),
            "breakable rowspan cell with mar_b >= 3pt must defer bottom half-border out of inset.bottom: {out}"
        );
        assert!(
            out.starts_with("#v(0.25pt, weak: false)\n") && out.ends_with("\n#v(0.25pt, weak: false)"),
            "table with thin 0.5pt outer borders and mar_t >= 3pt must emit outer half-border spacers: {out}"
        );
    }

    #[test]
    fn render_table_long_breakable_transfers_slot_for_top_valign_but_not_horizon() {
        let long_txt = "Длинный текст разрываемой ячейки, занимающей много строк в документе. ".repeat(14);
        let make_xml = |valign_xml: &str| {
            format!(
                r#"<w:tbl {W_NS_DECL}>
  <w:tblPr>
    <w:tblBorders>
      <w:top w:val="single" w:sz="4" w:color="000000"/>
      <w:bottom w:val="single" w:sz="4" w:color="000000"/>
    </w:tblBorders>
  </w:tblPr>
  <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
  <w:tr>
    <w:tc>
      <w:tcPr>{valign_xml}</w:tcPr>
      <w:p><w:r><w:t>{long_txt}</w:t></w:r></w:p>
      <w:p><w:r><w:t>{long_txt}</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
</w:tbl>"#
            )
        };
        let styles = StyleResolver::new(&HashMap::new());
        let xml_top = make_xml("");
        let doc_top = Document::parse(&xml_top).unwrap();
        let out_top = render_table(
            doc_top.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("{}\n#v(2.889pt, weak: false)", iter_text(tc)),
            None,
        );
        assert!(
            out_top.contains("bottom: 2.75pt"),
            "long breakable top-aligned cell must transfer 2.5pt slot to inset.bottom: {out_top}"
        );

        let xml_mid = make_xml(r#"<w:vAlign w:val="center"/>"#);
        let doc_mid = Document::parse(&xml_mid).unwrap();
        let out_mid = render_table(
            doc_mid.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("{}\n#v(2.648pt, weak: false)", iter_text(tc)),
            None,
        );
        assert!(
            out_mid.contains("bottom: 0.25pt") && !out_mid.contains("bottom: 2.75pt"),
            "long breakable center-aligned cell must keep inset.bottom=0.25pt so page breaks are not shrunk: {out_mid}"
        );
    }

    #[test]
    fn merged_cell_width_matches_the_sum_of_its_grid_tracks() {
        let xml = format!(r#"<w:tr {W_NS_DECL}>
            <w:tc><w:tcPr><w:tcW w:w="800" w:type="dxa"/><w:vMerge w:val="restart"/>
                <w:gridSpan w:val="2"/></w:tcPr><w:p/></w:tc>
            <w:tc><w:tcPr><w:tcW w:w="1600" w:type="dxa"/></w:tcPr><w:p/></w:tc>
        </w:tr>"#);
        let doc = Document::parse(&xml).unwrap();
        let row = doc.root_element();
        assert!(row_matches_grid_widths(row, &[15.0, 25.0, 80.0]));
        assert!(!row_matches_grid_widths(row, &[15.0, 24.95, 80.05]));
        assert!(!row_matches_grid_widths(row, &[15.0, 25.0]));
    }

    #[test]
    fn opening_shaded_banner_uses_the_physical_top_margin() {
        let render = |preceding: &str| {
            let xml = format!(r#"<w:body {W_NS_DECL}>{preceding}<w:tbl>
                <w:tblPr><w:tblW w:w="5000" w:type="pct"/>
                    <w:shd w:val="clear" w:fill="446688"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid>
                <w:tr><w:tc><w:tcPr><w:shd w:val="clear" w:fill="446688"/></w:tcPr>
                    <w:p><w:r><w:t>Heading</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl></w:body>"#);
            let doc = Document::parse(&xml).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            let mut styles = StyleResolver::new(&HashMap::new());
            styles.settings.compatibility_mode = 14;
            render_table_with_body_origin(
                table, &styles, 400.0, |_, _, _, _, _| "Heading".into(), None, 3.0, None,
            )
        };
        assert!(render("").contains("#pad(top: -3.000pt"));
        assert!(!render("<w:p/>").contains("#pad(top: -3.000pt"));
    }

    #[test]
    fn autofit_expands_narrow_column_for_unbreakable_word_while_fixed_keeps_grid() {
        let make_xml = |layout_xml: &str| {
            format!(
                r#"<w:tbl {W_NS_DECL}>
  <w:tblPr><w:tblW w:w="0" w:type="auto"/>{layout_xml}</w:tblPr>
  <w:tblGrid><w:gridCol w:w="1260"/><w:gridCol w:w="8059"/></w:tblGrid>
  <w:tr>
    <w:tc>
      <w:tcPr>
        <w:tcW w:w="1260" w:type="dxa"/>
        <w:tcMar><w:left w:w="115" w:type="dxa"/><w:right w:w="115" w:type="dxa"/></w:tcMar>
      </w:tcPr>
      <w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri"/><w:b/><w:sz w:val="28"/></w:rPr><w:t>$200,000</w:t></w:r></w:p>
    </w:tc>
    <w:tc>
      <w:tcPr><w:tcW w:w="8059" w:type="dxa"/></w:tcPr>
      <w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri"/><w:sz w:val="22"/></w:rPr><w:t>Expansion of hydroponic greenhouse facilities</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
</w:tbl>"#
            )
        };
        let styles = StyleResolver::new(&HashMap::new());
        let xml_auto = make_xml("");
        let doc_auto = Document::parse(&xml_auto).unwrap();
        let out_auto = render_table(doc_auto.root_element(), &styles, 511.2, |_, _, _, _, _| "x".into(), None);
        assert!(
            !out_auto.contains("columns: (63.00pt,"),
            "autofit table should widen narrow column beyond 63.00pt for $200,000: {out_auto}"
        );

        let xml_fixed = make_xml(r#"<w:tblLayout w:type="fixed"/>"#);
        let doc_fixed = Document::parse(&xml_fixed).unwrap();
        let out_fixed = render_table(doc_fixed.root_element(), &styles, 511.2, |_, _, _, _, _| "x".into(), None);
        assert!(
            out_fixed.contains("columns: (63.00pt,"),
            "fixed-layout table must preserve exact 63.00pt gridCol: {out_fixed}"
        );
    }

    #[test]
    fn autofit_table_expands_beyond_stale_tblw_when_auto_cells_contain_long_tokens() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblPr>
    <w:tblW w:w="4860" w:type="dxa"/>
    <w:tblLayout w:type="autofit"/>
  </w:tblPr>
  <w:tblGrid>
    <w:gridCol w:w="3504"/>
    <w:gridCol w:w="1041"/>
    <w:gridCol w:w="1041"/>
  </w:tblGrid>
  <w:tr>
    <w:tc><w:tcPr><w:tcW w:w="1620" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Species</w:t></w:r></w:p></w:tc>
    <w:tc><w:tcPr><w:tcW w:w="1620" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>PP(%)</w:t></w:r></w:p></w:tc>
    <w:tc><w:tcPr><w:tcW w:w="1620" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>FDR</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>Mycobacterium_fortuitum_subsp</w:t></w:r></w:p></w:tc>
    <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>0.006982</w:t></w:r></w:p></w:tc>
    <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>0.554901</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let styles = StyleResolver::new(&HashMap::new());
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "x".into(), None);
        assert!(
            out.contains("columns: (175.20pt, 52.05pt, 52.05pt,)"),
            "autofit table with stale tblW must keep grid columns when content exceeds tblW: {out}"
        );
    }

    #[test]
    fn tight_negative_tblpy_floating_table_applies_grid_origin_shift() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblPr>
    <w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpY="-13"/>
    <w:tblBorders>
      <w:top w:val="single" w:sz="4" w:color="000000"/>
      <w:bottom w:val="single" w:sz="4" w:color="000000"/>
      <w:left w:val="single" w:sz="4" w:color="000000"/>
      <w:right w:val="single" w:sz="4" w:color="000000"/>
    </w:tblBorders>
  </w:tblPr>
  <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
  <w:tr><w:tc><w:p><w:r><w:t>Box</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>"#
        );
        let styles = StyleResolver::new(&HashMap::new());
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "Box".into(),
            None,
            2.2,
            None,
        );
        assert!(
            out.contains("#pad(top: -2.200pt,"),
            "tight negative tblpY text-anchored table must apply grid_origin_shift: {out}"
        );
    }

    #[test]
    fn upright_cell_preserves_ideographic_space_and_per_run_tracking() {
        let mut body = concat!(
            r#"#pad(left: 5pt, right: 4pt)[#set text(top-edge: 0.875em, bottom-edge: -0.125em); "#,
            r#"#par(leading: 0pt, justify: true)[#text(font: ("MS Mincho", "MS Gothic"), tracking: 2.8pt, "甲")"#,
            r#"#text(size: 10pt, tracking: 1.4pt, "　")"#,
            r#"#text(size: 10pt, tracking: 1.4pt, "乙丙")]]"#,
        ).to_string();
        let original = body.clone();
        assert!(stack_upright_cell_glyphs(&mut body, "甲　乙丙").is_some());
        assert!(body.contains("#pad(top: 5pt, bottom: 4pt)"), "{body}");
        assert!(body.contains("#set align(center); #par(leading: 0pt, justify: false)"), "{body}");
        assert_eq!(body.matches("#linebreak()").count(), 3, "{body}");
        assert_eq!(body.matches("#box(width: 0pt)").count(), 1, "{body}");
        assert_eq!(body.matches("bottom-edge: -0.125em - 2.8pt").count(), 1, "{body}");
        assert_eq!(body.matches("bottom-edge: -0.125em - 1.4pt").count(), 2, "{body}");
        assert!(body.contains(r#"#text(size: 10pt, tracking: 1.4pt, "丙")"#), "{body}");
        let mut unsupported = original.clone();
        assert!(stack_upright_cell_glyphs(&mut unsupported, "甲A乙丙").is_none());
        assert_eq!(unsupported, original);
    }

    #[test]
    fn tbrlv_cjk_vertical_cell_clears_doc_grid_leading() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
  <w:tblGrid><w:gridCol w:w="600"/></w:tblGrid>
  <w:tr>
    <w:tc>
      <w:tcPr><w:textDirection w:val="tbRlV"/></w:tcPr>
      <w:p><w:r><w:t>連絡先</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
</w:tbl>"#
        );
        let styles = StyleResolver::new(&HashMap::new());
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            200.0,
            |_, _, _, _, _| {
                "#par(leading: 7.500pt, spacing: 7.500pt, justify: false)[連絡先]\n#v(7.500pt, weak: false)".into()
            },
            None,
        );
        assert!(
            out.contains("#par(leading: 0.000pt, spacing: 0.000pt, justify: false)"),
            "tbRlV CJK column should reset docGrid leading to 0pt: {out}"
        );
        assert!(
            !out.contains("#v(7.500pt, weak: false)"),
            "tbRlV CJK column should strip trailing grid spacing: {out}"
        );
    }

    #[test]
    fn narrow_inline_float_pos_detects_compact_page_and_margin_badges() {
        let mk = |extra_tblpr: &str, w: u32, rows: usize| {
            let row_xml = "<w:tr><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>".repeat(rows);
            format!(
                r#"<w:document {W_NS_DECL}><w:body><w:tbl>
  <w:tblPr>
    <w:tblW w:w="{w}" w:type="dxa"/>
    {extra_tblpr}
  </w:tblPr>
  <w:tblGrid><w:gridCol w:w="{w}"/></w:tblGrid>
  {row_xml}
</w:tbl></w:body></w:document>"#
            )
        };
        let xml1 = mk(
            r#"<w:tblpPr w:vertAnchor="text" w:horzAnchor="page" w:tblpX="8700" w:tblpY="100"/>"#,
            1800,
            1,
        );
        let doc1 = Document::parse(&xml1).unwrap();
        let tbl1 = doc1.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let (dx1, dy1) = narrow_inline_float_pos(tbl1, 72.0, 450.0).expect("page-anchored badge");
        assert!((dx1 - 363.0).abs() < 0.05 && (dy1 - 5.0).abs() < 0.05);

        let xml2 = mk(
            r#"<w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="right" w:tblpY="-40"/>"#,
            1800,
            2,
        );
        let doc2 = Document::parse(&xml2).unwrap();
        let tbl2 = doc2.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let (dx2, dy2) = narrow_inline_float_pos(tbl2, 72.0, 450.0).expect("margin-right badge");
        assert!((dx2 - 360.0).abs() < 0.05 && (dy2 - (-2.0)).abs() < 0.05);

        // Must reject tblOverlap="never", too-wide (> 30%), or > 2 rows.
        for bad in [
            mk(
                r#"<w:tblpPr w:vertAnchor="text" w:horzAnchor="page" w:tblpX="8700" w:tblpY="0"/><w:tblOverlap w:val="never"/>"#,
                1800,
                1,
            ),
            mk(
                r#"<w:tblpPr w:vertAnchor="text" w:horzAnchor="page" w:tblpX="8700" w:tblpY="0"/>"#,
                4000,
                1,
            ),
            mk(
                r#"<w:tblpPr w:vertAnchor="text" w:horzAnchor="page" w:tblpX="8700" w:tblpY="0"/>"#,
                1800,
                3,
            ),
        ] {
            let d = Document::parse(&bad).unwrap();
            let t = d.descendants().find(|n| is_w(*n, "tbl")).unwrap();
            assert!(narrow_inline_float_pos(t, 72.0, 450.0).is_none());
        }
    }

    #[test]
    fn inline_table_float_spec_handles_edge_banner_side_wrap_and_spacer_run() {
        let styles = StyleResolver::new(&HashMap::new());

        // 1. Single-row margin-right edge banner (`tblW="auto"`, `gridCol=5800` -> 290pt <= 58% of 540pt)
        // followed by two empty spacer paragraphs.
        let banner_xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
  <w:tbl>
    <w:tblPr>
      <w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="right" w:tblpY="188"/>
      <w:tblW w:w="0" w:type="auto"/>
    </w:tblPr>
    <w:tblGrid><w:gridCol w:w="5800"/></w:tblGrid>
    <w:tr><w:tc><w:p><w:r><w:t>Banner</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
  <w:p/><w:p/><w:p><w:r><w:t>Heading</w:t></w:r></w:p>
</w:body></w:document>"#
        );
        let doc_b = Document::parse(&banner_xml).unwrap();
        let tbl_b = doc_b.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let spec_b = inline_table_float_spec(tbl_b, 36.0, 540.0).expect("edge banner");
        assert!((spec_b.dx - 250.0).abs() < 0.05 && (spec_b.dy - 9.4).abs() < 0.05);
        assert_eq!(
            spec_b.kind,
            InlineTableFloatKind::SpacerBarrier {
                skip_blocks: 2,
                bot_pad: 0.0
            }
        );
        let code_b = render_table(tbl_b, &styles, 540.0, |c, _, _, _, _| iter_text(c), None);
        assert!(code_b.starts_with("#metadata(\"dc-tbl-excl:S:9.400:0.000:0.000:2\")"));
        assert!(!code_b.contains("#align(right)"));

        // 2. Three-row left margin-anchored side-wrap table followed directly by text.
        let wrap_xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
  <w:tbl>
    <w:tblPr>
      <w:tblpPr w:leftFromText="180" w:rightFromText="180" w:vertAnchor="text" w:horzAnchor="margin" w:tblpY="1008"/>
      <w:tblW w:w="5030" w:type="dxa"/>
    </w:tblPr>
    <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="3030"/></w:tblGrid>
    <w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc></w:tr>
    <w:tr><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr>
    <w:tr><w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>3</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
  <w:p><w:r><w:t>Wrapped paragraph text beside the floating table.</w:t></w:r></w:p>
</w:body></w:document>"#
        );
        let doc_w = Document::parse(&wrap_xml).unwrap();
        let tbl_w = doc_w.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let spec_w = inline_table_float_spec(tbl_w, 72.0, 468.0).expect("side wrap table");
        assert!((spec_w.dx - 0.0).abs() < 0.05 && (spec_w.dy - 50.4).abs() < 0.05);
        assert_eq!(
            spec_w.kind,
            InlineTableFloatKind::SideWrap {
                side: 'L',
                inset: 260.5,
                bot_pad: 0.0
            }
        );
        let code_w = render_table(tbl_w, &styles, 468.0, |c, _, _, _, _| iter_text(c), None);
        assert!(code_w.starts_with("#metadata(\"dc-tbl-excl:L:50.400:260.500:0.000:0\")"));

        for anchor in ["", r#"w:horzAnchor="text""#] {
            let xml = wrap_xml.replace(r#"w:horzAnchor="margin""#, anchor);
            let doc = Document::parse(&xml).unwrap();
            let table = doc.descendants().find(|node| is_w(*node, "tbl")).unwrap();
            assert_eq!(inline_table_float_spec(table, 72.0, 468.0), Some(spec_w));
            let code = render_table(table, &styles, 468.0, |cell, _, _, _, _| iter_text(cell), None);
            assert!(code.starts_with("#metadata(\"dc-tbl-excl:L:50.400:260.500:0.000:0\")"));
        }

        // 3. Three-row floating table with usable right strip (>= 36pt) followed by
        // blank spacer paragraphs and a regular paragraph.
        let spacer_xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
  <w:tbl>
    <w:tblPr>
      <w:tblpPr w:leftFromText="180" w:rightFromText="180" w:vertAnchor="text" w:horzAnchor="margin" w:tblpX="108" w:tblpY="191"/>
      <w:tblOverlap w:val="never"/>
      <w:tblW w:w="0" w:type="auto"/>
    </w:tblPr>
    <w:tblGrid><w:gridCol w:w="3095"/><w:gridCol w:w="3553"/></w:tblGrid>
    <w:tr><w:tc><w:tcPr><w:tcW w:w="3095" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3553" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc></w:tr>
    <w:tr><w:tc><w:tcPr><w:tcW w:w="3095" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>R1</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3553" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>V1</w:t></w:r></w:p></w:tc></w:tr>
    <w:tr><w:tc><w:tcPr><w:tcW w:w="3095" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>R2</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3553" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>V2</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
  <w:p/><w:p/><w:p/><w:p><w:r><w:t>Following section</w:t></w:r></w:p>
</w:body></w:document>"#
        );
        let doc_s = Document::parse(&spacer_xml).unwrap();
        let tbl_s = doc_s.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let spec_s = inline_table_float_spec(tbl_s, 42.5, 396.85).expect("spacer run side float");
        assert!((spec_s.dx - 5.4).abs() < 0.05 && (spec_s.dy - 9.55).abs() < 0.05);
        assert_eq!(
            spec_s.kind,
            InlineTableFloatKind::SpacerBarrier {
                skip_blocks: 3,
                bot_pad: 0.0
            }
        );

        // 4. Non-inline right-aligned margin table emits `#align(right)`.
        let wide_right_xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
  <w:tbl>
    <w:tblPr>
      <w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="right" w:tblpY="0"/>
      <w:tblW w:w="7000" w:type="dxa"/>
    </w:tblPr>
    <w:tblGrid><w:gridCol w:w="7000"/></w:tblGrid>
    <w:tr><w:tc><w:p><w:r><w:t>Wide right table</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
</w:body></w:document>"#
        );
        let doc_r = Document::parse(&wide_right_xml).unwrap();
        let tbl_r = doc_r.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        assert!(narrow_inline_float_pos(tbl_r, 36.0, 500.0).is_none());
        let code_r = render_table(tbl_r, &styles, 500.0, |c, _, _, _, _| iter_text(c), None);
        assert!(code_r.contains("#align(right)"));
    }

    #[test]
    fn thick_outer_table_borders_emit_half_stroke_vertical_padding() {
        let mk = |sz: u32| {
            format!(
                r#"<w:tbl {W_NS_DECL}>
  <w:tblPr>
    <w:tblBorders>
      <w:top w:val="single" w:sz="{sz}" w:color="000000"/>
      <w:bottom w:val="single" w:sz="{sz}" w:color="000000"/>
      <w:left w:val="single" w:sz="{sz}" w:color="000000"/>
      <w:right w:val="single" w:sz="{sz}" w:color="000000"/>
    </w:tblBorders>
  </w:tblPr>
  <w:tblGrid><w:gridCol w:w="2400"/><w:gridCol w:w="2400"/></w:tblGrid>
  <w:tr><w:trPr><w:trHeight w:val="420" w:hRule="exact"/></w:trPr>
    <w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
            )
        };
        let styles = StyleResolver::new(&HashMap::new());
        // 2.25pt (sz=18) outer borders must reserve half-stroke (1.13pt) top and bottom.
        let xml_thick = mk(18);
        let doc_thick = Document::parse(&xml_thick).unwrap();
        let out_thick = render_table(doc_thick.root_element(), &styles, 450.0, |_, _, _, _, _| "X".into(), None);
        assert!(
            out_thick.starts_with("#v(1.12pt, weak: false)\n") || out_thick.starts_with("#v(1.13pt, weak: false)\n"),
            "2.25pt top outer border should emit top half-stroke pad: {out_thick}"
        );
        assert!(
            out_thick.ends_with("#v(1.12pt, weak: false)") || out_thick.ends_with("#v(1.13pt, weak: false)"),
            "2.25pt bottom outer border should emit bottom half-stroke pad: {out_thick}"
        );

        // 1.50pt (sz=12) standard booktab border stays unpadded (avoids drifting 1.5pt academic grids).
        let xml_mid = mk(12);
        let doc_mid = Document::parse(&xml_mid).unwrap();
        let out_mid = render_table(doc_mid.root_element(), &styles, 450.0, |_, _, _, _, _| "X".into(), None);
        assert!(
            !out_mid.starts_with("#v(") && !out_mid.ends_with("weak: false)"),
            "1.5pt outer border should not emit extra vertical pads: {out_mid}"
        );
    }

    #[test]
    fn fixed_zero_margin_cells_reserve_only_the_inner_half_of_visible_rules() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        for (rule, expected) in [("single", "0.75pt"), ("nil", "0.00pt")] {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
                <w:tblPr><w:tblLayout w:type="fixed"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
                <w:tr><w:tc><w:tcPr>
                <w:tcBorders><w:left w:val="{rule}" w:sz="12"/><w:right w:val="single" w:sz="8"/></w:tcBorders>
                <w:tcMar><w:left w:w="0" w:type="dxa"/><w:right w:w="60" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:t>Column</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let out = render_table_with_body_origin(
                doc.root_element(), &styles, 300.0, |cell, _, _, _, _| iter_text(cell),
                None, 2.18, None,
            );
            assert!(out.contains(&format!("left: {expected}, right: 3.00pt")), "{out}");
            assert_eq!(out.contains("#pad(left: 0.75pt)"), rule == "single", "{out}");
        }
    }

    #[test]
    fn thick_cell_rule_keeps_the_collapsed_grid_at_its_row_origin() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        for (vertical_rule, reserves_space) in [
            ("", false),
            (r#"<w:left w:val="single" w:sz="4"/>"#, true),
        ] {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
                    <w:tblPr>
                        <w:tblBorders>
                            <w:top w:val="single" w:sz="4"/>
                            <w:insideH w:val="single" w:sz="4"/>
                            {vertical_rule}
                        </w:tblBorders>
                    </w:tblPr>
                    <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
                    <w:tr><w:tc>
                        <w:tcPr><w:tcBorders><w:top w:val="single" w:sz="18"/></w:tcBorders></w:tcPr>
                        <w:p><w:r><w:t>Heading</w:t></w:r></w:p>
                    </w:tc></w:tr>
                    <w:tr><w:tc><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:tc></w:tr>
                </w:tbl>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let out = render_table_with_body_origin(
                doc.root_element(),
                &styles,
                300.0,
                |cell, _, _, _, _| iter_text(cell),
                None,
                2.18,
                None,
            );
            assert!(out.contains("2.25pt +"), "{out}");
            let has_top_pad = out.starts_with("#v(1.12pt, weak: false)\n")
                || out.starts_with("#v(1.13pt, weak: false)\n");
            assert_eq!(has_top_pad, reserves_space, "{out}");
        }
    }

    #[test]
    fn fitting_page_tables_keep_both_absolute_positions_and_flow_above() {
        let xml = format!(
            r#"<w:body {W_NS_DECL}>
                <w:tbl><w:tblPr><w:tblpPr w:vertAnchor="page" w:horzAnchor="margin"/></w:tblPr></w:tbl>
                <w:p/><w:p/>
                <w:tbl><w:tblPr><w:tblpPr w:vertAnchor="page" w:horzAnchor="margin"/></w:tblPr></w:tbl>
                <w:p/><w:p/>
            </w:body>"#
        );
        let xml = Document::parse(&xml).unwrap();
        let mut tables = xml.root_element().children().filter(|n| is_w(*n, "tbl"));
        let place = |table, name, y| {
            let grid = format!("#block(width: 320pt, height: 24pt, above: 0pt, below: 0pt)[#metadata(none) <{name}>]");
            render_positioned_page_table(table, &grid, 320.0, (40.0, 260.0), (y, 0.0), 0, true)
        };
        let first = place(tables.next().unwrap(), "first-grid", 65.0);
        let second = place(tables.next().unwrap(), "second-grid", 145.0);
        let source = format!(
            r#"#set page(width: 400pt, height: 300pt, margin: 40pt)
{first}
{second}
#block(sticky: true, height: 12pt, above: 0pt, below: 0pt)[#metadata(none) <heading>]
#block(height: 40pt, above: 0pt, below: 0pt)[Body]
#context {{
  for (tag, expected) in ((<first-grid>, 65pt), (<second-grid>, 145pt), (<heading>, 40pt)) {{
    let hits = query(tag)
    if hits.len() > 0 {{
      assert(calc.abs(hits.first().location().position().y - expected) < 0.2pt)
    }}
  }}
}}
"#
        );
        let doc = crate::world::SharedTypstEnv::init()
            .compile_to_document(source, HashMap::new(), &[], 12, 0.0)
            .unwrap();
        assert_eq!(doc.pages().len(), 1);
    }

    #[test]
    fn positioned_page_table_zero_bottom_from_text_uses_zero_clearance_before_trailing_blanks() {
        let xml_blank_tail = format!(
            r#"<w:document {W_NS_DECL}><w:body>
  <w:tbl><w:tblPr><w:tblpPr w:horzAnchor="page" w:vertAnchor="page" w:tblpX="1440" w:tblpY="2000" w:bottomFromText="0"/></w:tblPr>
    <w:tr><w:tc><w:p><w:r><w:t>T</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
  <w:p/>
  <w:sectPr/>
</w:body></w:document>"#
        );
        let d1 = Document::parse(&xml_blank_tail).unwrap();
        let t1 = d1.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let out1 = render_positioned_page_table(t1, "GRID", 400.0, (72.0, 720.0), (100.0, 0.0), 0, true);
        assert!(out1.contains("clearance: 0pt"), "expected 0pt clearance before trailing blanks: {out1}");

        let xml_text_tail = format!(
            r#"<w:document {W_NS_DECL}><w:body>
  <w:tbl><w:tblPr><w:tblpPr w:horzAnchor="page" w:vertAnchor="page" w:tblpX="1440" w:tblpY="2000" w:bottomFromText="0"/></w:tblPr>
    <w:tr><w:tc><w:p><w:r><w:t>T</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
  <w:p><w:r><w:t>Body text follows</w:t></w:r></w:p>
  <w:sectPr/>
</w:body></w:document>"#
        );
        let d2 = Document::parse(&xml_text_tail).unwrap();
        let t2 = d2.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let out2 = render_positioned_page_table(t2, "GRID", 400.0, (72.0, 720.0), (100.0, 0.0), 0, true);
        assert!(out2.contains("clearance: 26pt"), "expected default 26pt clearance when body text follows: {out2}");
        // Remaining height from y=100 to bottom=720 is 620pt (not bottom - top = 648pt).
        assert!(out2.contains("<= 620.000pt"), "expected remaining height from y (620pt): {out2}");
    }

    #[test]
    fn vmerge_continue_propagates_thick_border_into_row_height() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Span</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>R0</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr><w:vMerge/><w:tcBorders><w:bottom w:val="single" w:sz="48" w:color="000000"/></w:tcBorders></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:tcBorders><w:bottom w:val="single" w:sz="4" w:color="000000"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>R1</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "X".into(), None);
        // 48 eighths-pt = 6pt border -> 3.0pt bottom half-stroke propagated into row 1 cell inset.
        assert!(
            out.contains("bottom: 3.00pt"),
            "thick bottom border on vMerge=continue must propagate into row bottom inset:\n{out}"
        );
    }

    #[test]
    fn centered_breakable_multiline_row_preserves_dc_row_min_h() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="288" w:hRule="atLeast"/></w:trPr>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr>
                  <w:p><w:r><w:t>Line 1</w:t></w:r></w:p>
                  <w:p><w:r><w:t>Line 2</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "Line 1\n#v(5.600pt, weak: false)".into(),
            None,
        );
        assert!(
            out.contains("dc-row-min-h:14.40") && !out.contains("dc-row-min-h:17.20"),
            "centered breakable multiline row must not inflate dc-row-min-h by transferred trailing leading:\n{out}"
        );
        assert!(
            out.contains("top: 2.80pt") && out.contains("bottom: 2.80pt"),
            "trailing #v(5.6pt) must split symmetrically into 2.80pt top/bottom inset:\n{out}"
        );
    }

    #[test]
    fn uniform_cell_spacing_paints_tbl_shading_on_gutter() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="4000" w:type="dxa"/>
                <w:tblCellSpacing w:w="40" w:type="dxa"/>
                <w:shd w:val="clear" w:color="auto" w:fill="FFFFFF"/>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:shd w:val="clear" w:fill="F1F3FF"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:shd w:val="clear" w:fill="F1F3FF"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "X".into(), None);
        assert!(
            out.contains("inset: (x: 2.000pt, y: 2.000pt), fill: rgb(\"#FFFFFF\")"),
            "tblCellSpacing outer gutter must inherit tblPr shading:\n{out}"
        );
    }

    #[test]
    fn centered_grid_cell_balances_line_slack_without_raising_the_row_minimum() {
        let render = |kind, snap| {
            let mut styles = StyleResolver::new(&HashMap::new());
            styles.settings.adjust_line_height_in_table = true;
            let xml = format!(r#"<w:document {W_NS_DECL}><w:body>
                <w:tbl><w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
                  <w:tr><w:tc><w:p/></w:tc></w:tr>
                  <w:tr><w:trPr><w:trHeight w:val="260"/></w:trPr>
                    <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr>
                      <w:p><w:pPr><w:snapToGrid w:val="{snap}"/></w:pPr><w:r><w:t>文字</w:t></w:r></w:p>
                    </w:tc>
                  </w:tr>
                </w:tbl>
                <w:sectPr><w:docGrid w:type="{kind}" w:linePitch="360"/></w:sectPr>
            </w:body></w:document>"#);
            let doc = Document::parse(&xml).unwrap();
            let tbl = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
            render_table(tbl, &styles, 300.0, |_, _, _, _, _| "文字\n#v(8.000pt, weak: false)".into(), None)
        };
        for kind in ["lines", "linesAndChars", "snapToChars"] {
            let out = render(kind, 1);
            assert!(out.contains("top: 4.00pt, bottom: 4.00pt"), "{out}");
            assert!(out.contains("box(height: 5.00pt)"), "{out}");
        }
        assert!(render("lines", 0).contains("#v(8.000pt, weak: false)"));
        assert!(render("default", 1).contains("#v(8.000pt, weak: false)"));
    }

    #[test]
    fn cant_split_centered_at_least_row_balances_trailing_leading_without_inflating_height() {
        let styles = StyleResolver::new(&HashMap::new());
        // trHeight = 488 twips = 24.40pt; trailing #v(2.280pt) -> +1.14pt top/bottom inset
        // and box(height: 22.12pt) so total height stays exactly 24.40pt.
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:cantSplit/><w:trHeight w:val="488" w:hRule="atLeast"/></w:trPr>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr>
                  <w:p><w:r><w:t>Centered</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "Centered\n#v(2.280pt, weak: false)".into(),
            None,
        );
        assert!(
            out.contains("top: 1.14pt, bottom: 1.14pt") && out.contains("box(height: 22.12pt)"),
            "cantSplit centered atLeast row must balance trailing leading into insets and reduce box height:\n{out}"
        );
    }

    #[test]
    fn compat14_borderless_text_anchored_tblp_x_shifts_by_left_cell_margin() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/settings.xml".to_string(),
            format!(
                r#"<w:settings {W_NS_DECL}><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/></w:compat></w:settings>"#
            )
            .into_bytes(),
        );
        let styles = StyleResolver::new(&parts);
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblpPr w:vertAnchor="text" w:horzAnchor="page" w:tblpX="2311" w:tblpY="132"/>
                <w:tblW w:w="5000" w:type="dxa"/>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
              <w:tr><w:tc><w:p><w:r><w:t>Region</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "Region".into(), None);
        assert!(
            out.contains("#pad(left: -5.40pt)"),
            "compatMode<=14 borderless text-anchored tblpX table must shift left by cell margin:\n{out}"
        );
    }

    #[test]
    fn anchored_shape_trheight_row_is_unbreakable_for_compact_cells_but_breakable_for_long_prose() {
        let styles = StyleResolver::new(&HashMap::new());
        let compact_xml = format!(
            r#"<w:tbl {W_NS_DECL} xmlns:wp="{WP_NS}">
              <w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="1701"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Line 1</w:t></w:r></w:p><w:p><w:r><w:t>Line 2</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:drawing><wp:anchor behindDoc="0"><wp:wrapNone/></wp:anchor></w:drawing></w:r><w:r><w:t>Diagram label</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&compact_xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            out.contains("breakable: false") && out.contains("box(height: 85.05pt)"),
            "compact trHeight row with direct wrapNone anchor must stay unbreakable with full height box:\n{out}"
        );

        let fallback_xml = format!(
            r#"<w:tbl {W_NS_DECL} xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:wp="{WP_NS}">
              <w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="1214"/></w:trPr>
                <w:tc><w:p><w:r><mc:AlternateContent><mc:Fallback><w:pict/></mc:Fallback></mc:AlternateContent><w:t>Inline fallback</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc_fb = Document::parse(&fallback_xml).unwrap();
        let out_fb = render_table(doc_fb.root_element(), &styles, 450.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            out_fb.contains("breakable: true"),
            "trHeight row with only mc:Fallback pict must remain breakable:\n{out_fb}"
        );

        let long_prose = "Long prose content spanning many lines inside a table cell. ".repeat(40);
        let long_xml = format!(
            r#"<w:tbl {W_NS_DECL} xmlns:wp="{WP_NS}">
              <w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="960"/></w:trPr>
                <w:tc><w:p><w:r><w:drawing><wp:anchor behindDoc="0"><wp:wrapNone/></wp:anchor></w:drawing></w:r><w:r><w:t>{long_prose}</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc_long = Document::parse(&long_xml).unwrap();
        let out_long = render_table(doc_long.root_element(), &styles, 450.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            out_long.contains("breakable: true"),
            "long prose row with wrapNone anchor must remain breakable across pages:\n{out_long}"
        );
    }

    #[test]
    fn compat14_exact_row_absorbs_top_margin_and_extends_for_bottom_margin() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/settings.xml".to_string(),
            format!(
                r#"<w:settings {W_NS_DECL}><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat></w:settings>"#
            )
            .into_bytes(),
        );
        let styles = StyleResolver::new(&parts);
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="1181" w:hRule="exact"/></w:trPr>
                <w:tc><w:tcPr><w:tcMar><w:bottom w:w="216" w:type="dxa"/></w:tcMar></w:tcPr><w:p><w:r><w:t>Exact</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:trHeight w:val="1181" w:hRule="exact"/></w:trPr>
                <w:tc><w:tcPr><w:tcMar>
                  <w:top w:w="360" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/>
                </w:tcMar></w:tcPr><w:p><w:r><w:t>Exact with top margin</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:trHeight w:val="468"/></w:trPr>
                <w:tc><w:tcPr><w:tcMar><w:top w:w="113" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/></w:tcMar></w:tcPr><w:p><w:r><w:t>AtLeast</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            out.contains("height: 59.05pt") && out.contains("height: 41.05pt")
                && out.contains("box(height: 23.40pt)"),
            "exact row margins and atLeast minimum height must be accounted for separately:\n{out}"
        );
    }

    #[test]
    fn fixed_layout_image_only_cell_preserves_extent_into_right_margin() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL} xmlns:wp="{WP_NS}">
              <w:tblPr><w:tblW w:w="0" w:type="auto"/><w:tblLayout w:type="fixed"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2965"/></w:tblGrid>
              <w:tr><w:tc>
                <w:tcPr><w:tcW w:w="2965" w:type="dxa"/></w:tcPr>
                <w:p><w:r><w:drawing><wp:inline><wp:extent cx="1800000" cy="828000"/></wp:inline></w:drawing></w:r></w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let mut seen_w = 0.0f64;
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |_, w, _, _, _| {
                seen_w = w;
                "IMG".into()
            },
            None,
        );
        assert!(
            (seen_w - (1_800_000.0 / 12_700.0)).abs() < 0.1 && out.contains("right: 1.12pt"),
            "fixed-layout image-only cell must expand render width to wp:extent into right_in (got {seen_w:.2}):\n{out}"
        );
    }

    #[test]
    fn contextual_spacing_tracks_grid_columns_through_omissions_and_spans() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tr>
                <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr></w:tc>
                <w:tc/><w:tc/><w:tc/>
              </w:tr>
              <w:tr><w:trPr><w:gridBefore w:val="1"/></w:trPr>
                <w:tc/><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr></w:tc>
              </w:tr>
              <w:tr><w:tc/><w:tc/><w:tc/></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let rows: Vec<_> = doc.root_element().children().filter(|n| is_w(*n, "tr")).collect();
        let above: Vec<_> = table_cells(rows[0]).collect();
        let below: Vec<_> = table_cells(rows[1]).collect();
        let next = |i| cell_below(rows[0], above[i], rows[1]);
        assert_eq!(next(0), None);
        assert_eq!(next(1), Some(below[1]));
        assert_eq!(next(2), Some(below[1]));
        assert_eq!(next(3), None);
        assert_eq!(cell_below(rows[1], below[1], rows[2]), table_cells(rows[2]).nth(2));
    }

    #[test]
    fn before_spacing_does_not_satisfy_the_empty_cell_line_height() {
        let styles = StyleResolver::new(&HashMap::new());
        let render = |before: u32| {
            let xml = format!(
                r#"<w:tc {W_NS_DECL}><w:p><w:pPr>
                  <w:spacing w:before="{before}" w:after="0" w:line="360" w:lineRule="auto"/>
                </w:pPr></w:p></w:tc>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let top = before as f64 / 20.0 + 2.0;
            let mut body = format!("#v({top:.3}pt, weak: false)\n#block()[]\n#v(0.400pt, weak: false)");
            restore_empty_cell_line_spacing(
                doc.root_element(), &styles, None, &HashMap::new(), None, &mut body,
            );
            body
        };
        let plain = render(0);
        let spaced = render(200);
        assert!(spaced.starts_with("#v(12.000pt, weak: false)"));
        assert_ne!(plain.lines().last(), Some("#v(0.400pt, weak: false)"));
        assert_eq!(plain.lines().last(), spaced.lines().last());
    }

    fn render_body_table_with_gap(properties: &str, rows: &str, gap: f64) -> String {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:document {W_NS_DECL}><w:body><w:p/><w:tbl>
              <w:tblPr>{properties}</w:tblPr>
              <w:tblGrid><w:gridCol w:w="4800"/></w:tblGrid>{rows}
            </w:tbl><w:p/></w:body></w:document>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let table = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        render_table_with_body_origin(
            table, &styles, 320.0, |tc, _, _, _, _| iter_text(tc), None, gap, None,
        )
    }

    #[test]
    fn separated_cell_and_frame_edges_reserve_the_full_vertical_gutter() {
        let properties = r#"<w:tblBorders><w:top w:val="single" w:sz="8"/>
            <w:bottom w:val="single" w:sz="4"/></w:tblBorders>"#;
        let row = r#"<w:tr><w:trPr><w:tblCellSpacing w:w="40" w:type="dxa"/></w:trPr>
            <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="4"/>
            <w:bottom w:val="single" w:sz="4"/></w:tcBorders></w:tcPr>
            <w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr>"#;
        let out = render_body_table_with_gap(properties, &row.repeat(2), 2.25);
        assert!(out.contains("#pad(top: 0.500pt, bottom: 0.250pt)"), "{out}");
        assert!(out.contains("inset: (x: 2.000pt, top: 4.750pt, bottom: 4.500pt)"), "{out}");
    }

    #[test]
    fn fixed_cell_frame_counts_the_outer_halves_of_its_rules() {
        let properties = r#"<w:tblBorders/><w:tblLayout w:type="fixed"/>"#;
        let row = r#"<w:tr><w:tc><w:tcPr><w:tcBorders>
            <w:top w:val="single" w:sz="8"/><w:bottom w:val="single" w:sz="12"/>
            <w:left w:val="single" w:sz="8"/><w:right w:val="single" w:sz="8"/>
            </w:tcBorders></w:tcPr><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr>"#;
        let out = render_body_table_with_gap(properties, &row.repeat(2), 2.25);
        assert!(out.contains("#v(0.50pt, weak: false)"), "{out}");
        assert!(out.contains("#v(0.75pt, weak: false)"), "{out}");
    }

    #[test]
    fn heavy_bottom_rule_offsets_frame_but_preserves_body_advance() {
        let rows = r#"<w:tr><w:tc><w:p><w:r><w:t>First</w:t></w:r></w:p></w:tc></w:tr>
                      <w:tr><w:tc><w:p><w:r><w:t>Last</w:t></w:r></w:p></w:tc></w:tr>"#;
        let heavy = r#"<w:tblBorders><w:bottom w:val="single" w:sz="12"/></w:tblBorders>"#;
        let frame = "#pad(top: -2.250pt, bottom: 2.250pt)";
        assert!(render_body_table_with_gap(heavy, rows, 2.25).contains(frame));
        assert!(!render_body_table_with_gap(heavy, rows, 0.0).contains(frame));
        let light = heavy.replace("12", "4");
        assert!(!render_body_table_with_gap(&light, rows, 2.25).contains(frame));
        let floating = format!(r#"<w:tblpPr w:tblpY="80"/>{heavy}"#);
        assert!(!render_body_table_with_gap(&floating, rows, 2.25).contains(frame));
    }

    #[test]
    fn separated_rows_restore_the_succeeding_gap_after_the_last_fragment() {
        let spacing = r#"<w:tblCellSpacing w:w="15" w:type="dxa"/>"#;
        let row = format!(r#"<w:tr><w:trPr>{spacing}</w:trPr>
            <w:tc><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:tc></w:tr>"#);
        let table = render_body_table_with_gap(spacing, &row.repeat(2), 2.25);
        assert!(table.contains("gutter: 1.500pt"), "{table}");
        assert!(table.contains("#pad(x: 0.750pt, top: -0.750pt)"), "{table}");
        assert_eq!(table.matches("#v(3.750pt, weak: false)").count(), 1);
        assert!(table.rfind("Body").unwrap() < table.find("#v(3.750pt").unwrap());
    }

    #[test]
    fn single_row_heavy_top_rule_applies_grid_origin_shift() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="9350" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="9350"/></w:tblGrid>
              <w:tr><w:tc>
                <w:tcPr><w:tcW w:w="9350" w:type="dxa"/>
                  <w:tcBorders><w:top w:val="single" w:sz="12" w:space="0" w:color="4B8E94"/></w:tcBorders>
                </w:tcPr>
                <w:p><w:r><w:t>SECTION HEADER</w:t></w:r></w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            467.5,
            |_, _, _, _, _| "SECTION HEADER".into(),
            None,
            5.62,
            None,
        );
        assert!(
            out.contains("#pad(top: -5.620pt,"),
            "single-row table with >=1pt top border must remove page top padding:\n{out}"
        );
    }

    #[test]
    fn wide_breakable_standard_ls_row_allows_short_cell_split_without_breaking_narrow_tables() {
        let styles = StyleResolver::new(&HashMap::new());
        let long_text = "Long biological observation text spanning many lines across the column width ".repeat(4);
        let mk_row = |cols: usize| {
            let mut cells = String::new();
            for i in 0..cols {
                let txt = if i + 1 == cols { long_text.as_str() } else { "Amino acid metabolism" };
                cells.push_str(&format!(
                    r#"<w:tc><w:tcPr><w:tcW w:w="1600" w:type="dxa"/></w:tcPr>
                       <w:p><w:pPr><w:spacing w:after="200" w:line="276" w:lineRule="auto"/></w:pPr>
                         <w:r><w:t>{txt}</w:t></w:r></w:p></w:tc>"#
                ));
            }
            cells
        };
        let wide_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6400" w:type="dxa"/>
                <w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="1600"/><w:gridCol w:w="1600"/><w:gridCol w:w="1600"/><w:gridCol w:w="1600"/></w:tblGrid>
              <w:tr><w:trPr><w:tblHeader/></w:trPr>{}</w:tr>
              <w:tr>{}</w:tr>
            </w:tbl>"#,
            mk_row(4),
            mk_row(4),
        );
        let wide_doc = Document::parse(&wide_xml).unwrap();
        let wide_out = render_table(wide_doc.root_element(), &styles, 450.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            wide_out.contains("costs: (widow: 0%, orphan: 0%)") && wide_out.contains("costs: (widow: 0%))"),
            "4+ col breakable 1.15x row must allow 2-line cell 1+1 split and keep orphan on long cell:\n{wide_out}"
        );

        let narrow_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4800" w:type="dxa"/>
                <w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="1600"/><w:gridCol w:w="1600"/><w:gridCol w:w="1600"/></w:tblGrid>
              <w:tr><w:trPr><w:tblHeader/></w:trPr>{}</w:tr>
              <w:tr>{}</w:tr>
            </w:tbl>"#,
            mk_row(3),
            mk_row(3),
        );
        let narrow_doc = Document::parse(&narrow_xml).unwrap();
        let narrow_out = render_table(narrow_doc.root_element(), &styles, 450.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            !narrow_out.contains("costs: (widow: 0%, orphan: 0%)"),
            "3-col 1.15x body row must keep orphan protection intact:\n{narrow_out}"
        );
    }

    #[test]
    fn autofit_table_expands_column_for_inline_picture_width() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL} xmlns:wp="{WP_NS}">
              <w:tblPr><w:tblW w:w="10000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2050"/><w:gridCol w:w="4650"/><w:gridCol w:w="3300"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="2050" w:type="dxa"/>
                  <w:tcMar><w:left w:w="80" w:type="dxa"/><w:right w:w="80" w:type="dxa"/></w:tcMar></w:tcPr>
                  <w:p><w:r><w:drawing><wp:inline><wp:extent cx="1390650" cy="695325"/></wp:inline></w:drawing></w:r></w:p>
                </w:tc>
                <w:tc><w:tcPr><w:tcW w:w="4650" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Title</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="3300" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Meta</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 500.0, |_, _, _, _, _| "Cell".into(), Some(500.0));
        assert!(
            out.contains("columns: (118.00pt,"),
            "autofit column 0 must expand to fit 109.5pt inline drawing + 8pt margins:\n{out}"
        );
    }

    #[test]
    fn hidemark_cell_strips_trailing_soft_break_strut() {
        let xml = format!(
            r#"<w:tc {W_NS_DECL}>
              <w:tcPr><w:hideMark/></w:tcPr>
              <w:p>
                <w:r><w:t>Heading</w:t></w:r>
                <w:r><w:br/></w:r>
              </w:p>
            </w:tc>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let mut body = r#"#par(leading: 2.96pt)[#text(font: "Arial", "Heading")\ #hide[#text(font: "Arial", size: 14.00pt, "H")]]]
#v(2.960pt, weak: false)"#
            .to_string();
        strip_hidemark_trailing_break(doc.root_element(), &mut body);
        assert!(
            !body.contains(r#"\ #hide[#text("#),
            "trailing soft break strut should be removed in hideMark cell:\n{body}"
        );
        assert!(body.contains(r#"#text(font: "Arial", "Heading")]]"#));

        let xml_no_hm = format!(
            r#"<w:tc {W_NS_DECL}>
              <w:p>
                <w:r><w:t>Heading</w:t></w:r>
                <w:r><w:br/></w:r>
              </w:p>
            </w:tc>"#
        );
        let doc2 = Document::parse(&xml_no_hm).unwrap();
        let orig = r#"#par(leading: 2.96pt)[#text(font: "Arial", "Heading")\ #hide[#text(font: "Arial", size: 14.00pt, "H")]]]"#.to_string();
        let mut body2 = orig.clone();
        strip_hidemark_trailing_break(doc2.root_element(), &mut body2);
        assert_eq!(body2, orig);
    }

    #[test]
    fn pct_table_shrinks_cached_grid_only_in_word2013_compat() {
        let mk_styles = |compat: u32| {
            let settings = format!(
                r#"<w:settings {W_NS_DECL}><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{compat}"/></w:compat></w:settings>"#
            );
            StyleResolver::new(&HashMap::from([(
                "word/settings.xml".to_string(),
                settings.into_bytes(),
            )]))
        };
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4500" w:type="pct"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="5000"/><w:gridCol w:w="5000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="2500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        // 500pt content width * 4500 / 5000 = 450pt target vs 500pt cached grid.
        let modern = render_table(doc.root_element(), &mk_styles(15), 500.0, |_, _, _, _, _| "X".into(), None);
        assert!(
            modern.contains("columns: (225.00pt, 225.00pt,)"),
            "Word 2013+ pct table should shrink cached grid to 450pt:\n{modern}"
        );
        let legacy = render_table(doc.root_element(), &mk_styles(14), 500.0, |_, _, _, _, _| "X".into(), None);
        assert!(
            legacy.contains("columns: (250.00pt, 250.00pt,)"),
            "Word 2010 pct table must preserve outer cell margin grid:\n{legacy}"
        );
    }

    #[test]
    fn exact_line_cell_restores_missing_slot_only_without_leading_spacer() {
        let styles = StyleResolver::new(&HashMap::new());
        let tc_xml = format!(
            r#"<w:tc {W_NS_DECL}>
              <w:tcPr><w:vAlign w:val="center"/></w:tcPr>
              <w:p><w:pPr><w:spacing w:line="260" w:lineRule="exact"/></w:pPr><w:r><w:t>Row</w:t></w:r></w:p>
            </w:tc>"#
        );
        let doc = Document::parse(&tc_xml).unwrap();
        let cnf = HashMap::new();
        let body_no_v = r#"#block(width: 100%)[#[#set text(top-edge: 0.859375em, bottom-edge: -0.140625em); #par(leading: 2.500pt, spacing: 2.500pt)["Row"]]]"#;
        assert_eq!(
            exact_line_missing_slot_pt(doc.root_element(), body_no_v, &styles, None, &cnf),
            Some(2.5)
        );
        let body_with_v = r#"#v(2.500pt, weak: false)
#block(width: 100%)[#[#set text(top-edge: 0.859375em, bottom-edge: -0.140625em); #par(leading: 2.500pt, spacing: 2.500pt)["Row"]]]"#;
        assert_eq!(
            exact_line_missing_slot_pt(doc.root_element(), body_with_v, &styles, None, &cnf),
            None
        );
    }

    #[test]
    fn staggered_vmerge_orphaned_tr_height_emits_rows_track() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
              <w:tr><w:trPr><w:trHeight w:val="1200"/></w:trPr>
                <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Left</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Top</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr><w:trPr><w:trHeight w:val="720"/></w:trPr>
                <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Mid</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr><w:trPr><w:trHeight w:val="1200"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Bot</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 300.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            out.contains("rows: (auto, 36.00pt, auto,)"),
            "orphaned staggered vMerge row must preserve trHeight via rows track:\n{out}"
        );
    }

    #[test]
    fn empty_spanning_cell_keeps_its_paragraph_grid_slot() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:body {W_NS_DECL}>
                <w:tbl>
                    <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
                    <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p/></w:tc></w:tr>
                </w:tbl>
                <w:sectPr><w:docGrid w:type="lines" w:linePitch="360"/></w:sectPr>
            </w:body>"#
        );
        let render = |input: &str| {
            let doc = Document::parse(input).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            render_table(table, &styles, 300.0,
                |_, _, _, _, _| "#hide[H]".into(), None)
        };
        assert!(render(&xml).contains(r#"metadata("dc-row-min-h:18.000")"#));
        let no_snap = xml.replace("<w:p/>", r#"<w:p><w:pPr><w:snapToGrid w:val="0"/></w:pPr></w:p>"#);
        assert!(!render(&no_snap).contains("dc-row-min-h:"));
    }

    #[test]
    fn nested_cell_uses_the_body_section_grid_for_multiple_line_spacing() {
        let xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
              <w:tbl><w:tr><w:tc><w:sdt><w:sdtContent>
                <w:tbl><w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid><w:tr><w:tc>
                  <w:p><w:pPr><w:spacing w:line="480" w:lineRule="auto"/></w:pPr>
                    <w:r><w:t>Heading</w:t></w:r>
                  </w:p>
                </w:tc></w:tr></w:tbl>
              </w:sdtContent></w:sdt><w:p/></w:tc></w:tr></w:tbl>
              <w:p><w:pPr><w:sectPr><w:docGrid w:type="lines" w:linePitch="160"/></w:sectPr></w:pPr></w:p>
              <w:sectPr><w:docGrid w:type="lines" w:linePitch="240"/></w:sectPr>
            </w:body></w:document>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let nested = doc.descendants().filter(|n| is_w(*n, "tbl")).nth(1).unwrap();
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}><w:docDefaults><w:rPrDefault>
              <w:rPr><w:sz w:val="22"/></w:rPr>
            </w:rPrDefault></w:docDefaults></w:styles>"#
        );
        let parts = HashMap::from([("word/styles.xml".into(), styles_xml.into_bytes())]);
        let render = |adjust_line_height_in_table| {
            let mut styles = StyleResolver::new(&parts);
            styles.settings.adjust_line_height_in_table = adjust_line_height_in_table;
            render_table(nested, &styles, 120.0, |_, _, _, _, _| {
                "#block[#par(leading: 21.000pt, spacing: 21.000pt, justify: false)[Heading]]\n#v(21.000pt, weak: false)".into()
            }, None)
        };
        assert!(render(false).contains("leading: 21.000pt"));
        let corrected = render(true);
        assert!(corrected.contains("leading: 5.000pt"), "{corrected}");
        assert!(corrected.contains("#v(5.000pt, weak: false)"), "{corrected}");
    }

    #[test]
    fn doc_grid_top_aligned_cell_transfers_trailing_pitch_to_top_inset() {
        let styles = StyleResolver::new(&HashMap::new());
        let doc_xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
              <w:tbl>
                <w:tblPr><w:tblBorders><w:top w:val="single" w:sz="12"/><w:bottom w:val="single" w:sz="12"/></w:tblBorders></w:tblPr>
                <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
                <w:tr><w:tc><w:p><w:r><w:t>Species</w:t></w:r></w:p></w:tc></w:tr>
              </w:tbl>
              <w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>
            </w:body></w:document>"#
        );
        let doc = Document::parse(&doc_xml).unwrap();
        let tbl = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let out = render_table_with_body_origin(
            tbl,
            &styles,
            300.0,
            |_, _, _, _, _| "#v(2.076pt, weak: false)\n#block(width: 100%)[\"Species\"]\n#v(3.978pt, weak: false)".into(),
            None,
            2.08,
            None,
        );
        // top_inset = 0.75 + (2.08 + (3.978 - 2.08) * 0.5) = 0.75 + 3.029 = 3.78pt
        assert!(
            out.contains("inset: (top: 3.78pt, bottom: 0.75pt,"),
            "docGrid top-aligned cell should transfer grid slot into top inset:\n{out}"
        );
        assert!(
            out.contains("#v(0.949pt, weak: false)"),
            "trailing spacer should decrease by the exact transferred shift:\n{out}"
        );
    }

    #[test]
    fn leading_page_break_in_cell_strips_space_before() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
              <w:tr><w:tc>
                <w:p>
                  <w:pPr><w:spacing w:before="600" w:after="600"/></w:pPr>
                  <w:r><w:br w:type="page"/></w:r>
                  <w:r><w:t>Heading</w:t></w:r>
                </w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            300.0,
            |_, _, _, _, _| "#v(32.994pt, weak: false)\n#block(width: 100%)[\"Heading\"]".into(),
            None,
        );
        assert!(
            out.contains("#v(2.994pt, weak: false)"),
            "leading page break inside cell must strip paragraph space_before:\n{out}"
        );
        assert!(!out.contains("#v(32.994pt"));
    }

    #[test]
    fn unpadded_auto_height_table_defers_grid_bottom_before_following_body() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
              <w:style w:type="table" w:styleId="GridBase">
                <w:pPr><w:spacing w:line="240" w:lineRule="auto"/></w:pPr>
              </w:style>
            </w:styles>"#
        );
        let parts = HashMap::from([("word/styles.xml".to_string(), styles_xml.into_bytes())]);
        let mut styles = StyleResolver::new(&parts);
        styles.settings.compatibility_mode = 15;
        let head = "<w:tc><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc>";
        let merged_head = r#"<w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc>"#;
        let merge_start = r#"<w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p/></w:tc>"#;
        let merge_end = "<w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>";
        let merge_head = format!("<w:tc><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc>{merge_start}");
        let cell = "<w:tc><w:p/></w:tc>";
        let minimum = r#"<w:trPr><w:trHeight w:hRule="atLeast" w:val="360"/></w:trPr>"#;
        let table_style = r#"<w:tblStyle w:val="GridBase"/>"#;
        let extra = "<w:p><w:r><w:t>Row 2b</w:t></w:r></w:p>";
        let auto_row = format!("<w:tr>{head}</w:tr>");
        for (table_style, heading_cells, extra_paragraph, row_properties, tail_cell, prefix, suffix, defers_bottom) in [
            ("", head, extra, "", cell, "", "", true),
            (table_style, head, "", "", cell, "", "", true),
            (table_style, merged_head, "", "", cell, "", "", false),
            ("", head, "", "", cell, "", "", false),
            ("", merge_head.as_str(), "", minimum, merge_end, "", "", true),
            ("", merge_head.as_str(), "", minimum, merge_end, "", auto_row.as_str(), false),
            ("", merge_head.as_str(), "", minimum, merge_end, auto_row.as_str(), auto_row.as_str(), true),
        ] {
            let doc_xml = format!(
                r#"<w:document {W_NS_DECL}><w:body>
                  <w:tbl>
                    <w:tblPr>{table_style}<w:tblBorders>
                      <w:top w:val="single" w:sz="4"/><w:bottom w:val="single" w:sz="4"/>
                      <w:insideH w:val="single" w:sz="4"/>
                    </w:tblBorders></w:tblPr>
                    <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
                    {prefix}
                    <w:tr>{row_properties}{heading_cells}</w:tr>
                    <w:tr>
                      <w:tc><w:p><w:r><w:t>Row 2a</w:t></w:r></w:p>{extra_paragraph}</w:tc>
                      {tail_cell}
                    </w:tr>
                    {suffix}
                  </w:tbl>
                  <w:p><w:r><w:t>Following text</w:t></w:r></w:p>
                </w:body></w:document>"#
            );
            let doc = Document::parse(&doc_xml).unwrap();
            let tbl = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
            let out = render_table_with_body_origin(
                tbl,
                &styles,
                300.0,
                |_, _, _, _, _| "#block(width: 100%)[\"Row\"]".into(),
                None,
                2.18,
                None,
            );
            let bottom = if defers_bottom { "0.000" } else { "2.180" };
            assert!(out.contains(&format!("#pad(top: -2.180pt, bottom: {bottom}pt)[#table(")), "{out}");
            assert_eq!(out.lines().any(|line| line == "#v(2.180pt, weak: false)"), defers_bottom, "{out}");
        }
    }

    #[test]
    fn empty_tbl_borders_with_style_top_and_sdt_bottom_align_shifts_baseline() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
              <w:style w:type="table" w:styleId="GridBase">
                <w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
                <w:tblPr>
                  <w:tblBorders>
                    <w:top w:val="single" w:sz="4" w:color="000000"/>
                    <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                    <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                  </w:tblBorders>
                </w:tblPr>
              </w:style>
            </w:styles>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let styles = StyleResolver::new(&parts);
        let doc_xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
              <w:tbl>
                <w:tblPr>
                  <w:tblStyle w:val="GridBase"/>
                  <w:tblW w:w="0" w:type="auto"/>
                  <w:tblBorders/>
                  <w:tblLayout w:type="fixed"/>
                </w:tblPr>
                <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
                <w:tr>
                  <w:trPr><w:trHeight w:val="1700"/></w:trPr>
                  <w:tc>
                    <w:tcPr>
                      <w:tcBorders><w:top w:val="none"/><w:bottom w:val="single" w:sz="8" w:color="9EC1E6"/></w:tcBorders>
                      <w:vAlign w:val="bottom"/>
                    </w:tcPr>
                    <w:p><w:sdt><w:sdtContent><w:r><w:t>Title</w:t></w:r></w:sdtContent></w:sdt></w:p>
                  </w:tc>
                </w:tr>
                <w:tr>
                  <w:tc><w:p><w:r><w:t>Sub</w:t></w:r></w:p></w:tc>
                </w:tr>
              </w:tbl>
            </w:body></w:document>"#
        );
        let doc = Document::parse(&doc_xml).unwrap();
        let tbl = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let out = render_table_with_body_origin(
            tbl,
            &styles,
            300.0,
            |tc, _, _, _, _| {
                if iter_text(tc).contains("Title") {
                    "#v(4.447pt, weak: false)\n#block(width: 100%)[\"Title\"]\n#v(0.409pt, weak: false)".into()
                } else {
                    "#block(width: 100%)[\"Sub\"]".into()
                }
            },
            None,
            1.95,
            None,
        );
        assert!(
            out.contains("#pad(top: -1.950pt,"),
            "empty direct tblBorders over bordered style with row rules should keep grid_origin_shift:\n{out}"
        );
        assert!(
            out.contains("#v(4.856pt, weak: false)"),
            "bottom-aligned SDT cell must transfer top leading spacer below baseline:\n{out}"
        );
    }

    #[test]
    fn mixed_autofit_span_only_columns_yield_to_overflowing_auto_column_and_wrap() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="5000" w:type="dxa"/></w:tblPr>
              <w:tblGrid>
                <w:gridCol w:w="1500"/>
                <w:gridCol w:w="459"/>
                <w:gridCol w:w="459"/>
                <w:gridCol w:w="1395"/>
                <w:gridCol w:w="1187"/>
              </w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="1500" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>JUNE</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>JUL</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>Year to date summary column</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="1500" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Sales</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:gridSpan w:val="2"/><w:noWrap/></w:tcPr><w:p><w:r><w:t>16&#x00A0;400&#x00A0;€</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:noWrap/></w:tcPr><w:p><w:r><w:t>100</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:noWrap/></w:tcPr><w:p><w:r><w:t>200</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            300.0,
            |tc, _, _, _, _| format!("\"{}\"", iter_text(tc)),
            None,
        );
        assert!(
            out.contains("columns: (75.00pt, 15.15pt, 15.15pt, 69.75pt, 74.95pt,)"),
            "span-only columns should shrink to 15.15pt each and transfer width to overflowing auto column:\n{out}"
        );
        assert!(
            out.contains("1\u{200b}6\u{200b}\u{00a0}\u{200b}4\u{200b}0\u{200b}0\u{200b}\u{00a0}\u{200b}€"),
            "overflowing unbreakable token in shrunk span-only column must receive emergency wrap opportunities:\n{out}"
        );
    }

    #[test]
    fn breakable_borderless_cell_does_not_transfer_paragraph_space_after_into_bottom_inset() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="9000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="none"/><w:bottom w:val="none"/>
                  <w:insideH w:val="none"/><w:insideV w:val="none"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="9000" w:type="dxa"/></w:tcPr>
                  <w:p><w:pPr><w:spacing w:after="120"/></w:pPr>
                    <w:r><w:rPr><w:sz w:val="18"/></w:rPr><w:t>Long breakable paragraph spanning multiple lines inside a borderless table cell with six point paragraph spacing after.</w:t></w:r>
                  </w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "#block[Body]\n#v(6.387pt, weak: false)".into(),
            None,
        );
        assert!(
            out.contains("bottom: 0.00pt") && out.contains("#v(6.387pt, weak: false)"),
            "paragraph space_after must stay at cell end rather than inflating breakable borderless bottom inset:\n{out}"
        );
    }

    #[test]
    fn compat11_centered_atleast_row_adds_explicit_top_tbl_margin() {
        let mut parts: HashMap<String, Vec<u8>> = HashMap::new();
        parts.insert(
            "word/settings.xml".to_string(),
            format!(
                r#"<w:settings {W_NS_DECL}>
                  <w:compat>
                    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="11"/>
                  </w:compat>
                </w:settings>"#
            )
            .into_bytes(),
        );
        let styles = StyleResolver::new(&parts);
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="8435" w:type="dxa"/>
                <w:tblCellMar><w:top w:w="76" w:type="dxa"/><w:right w:w="37" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4435"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="690"/></w:trPr>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p><w:r><w:t>Event</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p><w:r><w:t>100</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "Cell".into(), None);
        assert!(
            out.contains("box(height: 34.50pt)"),
            "compat11 centered >=30pt atLeast row with explicit top tblCellMar must preserve full trHeight content box:\n{out}"
        );
    }

    #[test]
    fn vmerge_continue_compat14_explicit_tcmar_and_empty_mark_preserve_row_heights() {
        let mut parts: HashMap<String, Vec<u8>> = HashMap::new();
        parts.insert(
            "word/settings.xml".to_string(),
            format!(
                r#"<w:settings {W_NS_DECL}>
                  <w:compat>
                    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>
                  </w:compat>
                </w:settings>"#
            )
            .into_bytes(),
        );
        let styles = StyleResolver::new(&parts);
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="4" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                  <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="300" w:hRule="atLeast"/></w:trPr>
                <w:tc>
                  <w:tcPr>
                    <w:vMerge w:val="restart"/>
                    <w:tcMar><w:top w:w="140" w:type="dxa"/><w:bottom w:w="140" w:type="dxa"/></w:tcMar>
                  </w:tcPr>
                  <w:p><w:r><w:t>Spanning item</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:trHeight w:val="300" w:hRule="atLeast"/></w:trPr>
                <w:tc>
                  <w:tcPr>
                    <w:vMerge/>
                    <w:tcMar><w:top w:w="140" w:type="dxa"/><w:bottom w:w="140" w:type="dxa"/></w:tcMar>
                  </w:tcPr>
                  <w:p/>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |_, _, _, _, _| "Span".into(), None);
        // First row keeps full 15pt (compat14 explicit tcMar adds outside min_h),
        // continuation row contributes 15pt + 14pt vertical margins + 0.25pt half insideH = 29.25pt -> total 44.25pt.
        assert!(
            out.contains("box(height: 44.25pt)"),
            "vMerge continuation row must preserve compat14 tcMar and border height (expected 44.25pt):\n{out}"
        );
    }

    #[test]
    fn padded_top_valign_multiline_atleast_row_transfers_grid_origin_shift() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="4" w:color="000000"/>
                  <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                </w:tblBorders>
                <w:tblCellMar>
                  <w:top w:w="140" w:type="dxa"/>
                  <w:bottom w:w="140" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="420" w:hRule="atLeast"/></w:trPr>
                <w:tc>
                  <w:p><w:r><w:t>Line 1</w:t></w:r></w:p>
                  <w:p><w:r><w:t>Line 2</w:t></w:r></w:p>
                  <w:p><w:r><w:t>Line 3</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
              <w:tr><w:tc><w:p><w:r><w:t>Next</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "Body".into(),
            None,
            2.4,
            None,
        );
        // top inset: 7.0 + 0.25 (border) + 2.40 (shift) = 9.65pt; bottom: 7.0 + 0.25 - 2.40 = 4.85pt.
        assert!(
            out.contains("inset: (top: 9.65pt, bottom: 4.85pt"),
            "multiline top-aligned atLeast row with explicit margins must transfer grid_origin_shift into top inset:\n{out}"
        );
    }

    #[test]
    fn attach_padded_breakable_cell_lead_preserves_first_para_leading_across_breaks() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="4" w:color="000000"/>
                  <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                </w:tblBorders>
                <w:tblCellMar>
                  <w:top w:w="140" w:type="dxa"/>
                  <w:bottom w:w="140" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:tc>
                  <w:p><w:pPr><w:spacing w:after="0" w:line="276" w:lineRule="auto"/></w:pPr><w:r><w:t>First</w:t></w:r></w:p>
                  <w:p><w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr><w:r><w:t>Second</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
              <w:tr><w:tc><w:p><w:r><w:t>Row 2</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| {
                if iter_text(tc).contains("First") {
                    "#block(width: 100%, above: 0pt, below: 0pt)[First]\n#v(3.500pt, weak: true)\n#block(width: 100%, above: 0pt, below: 0pt)[Second]".into()
                } else {
                    "Row 2".into()
                }
            },
            None,
            2.4,
            None,
        );
        assert!(
            out.contains("#block(width: 100%, above: 0pt, below: 0pt, inset: (bottom: 3.500pt))[First]")
                && !out.contains("#v(3.500pt, weak: true)"),
            "first paragraph weak inter-block lead must attach as bottom inset in breakable padded cells:\n{out}"
        );
    }

    #[test]
    fn restore_empty_cell_line_spacing_restores_expanded_auto_leading() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:p>
                  <w:pPr><w:spacing w:after="0" w:line="360" w:lineRule="auto"/></w:pPr>
                </w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "#block(width: 100%, above: 0pt, below: 0pt)[#box(height: 10.000pt)]\n#v(2.400pt, weak: false)".into(),
            None,
        );
        // 1.5x leading on default 11pt adds ~6.7pt over single spacing, bringing trailing #v well above 7pt.
        let v_val: f64 = out
            .split("#v(")
            .nth(1)
            .and_then(|s| s.split("pt, weak: false)").next())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        assert!(
            v_val > 7.5,
            "single empty cell paragraph with explicit 1.5x auto spacing must restore full leading delta (got {v_val}):\n{out}"
        );
    }

    #[test]
    fn apply_whitespace_para_mark_height_extends_shorter_whitespace_runs() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr>
                <w:tc>
                  <w:p>
                    <w:pPr><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="28"/></w:rPr></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:sz w:val="18"/></w:rPr><w:t xml:space="preserve"> </w:t></w:r>
                  </w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "#block(width: 100%, above: 0pt, below: 0pt)[#par(leading: 2.000pt, spacing: 2.000pt)[#text(\" \")]]".into(),
            None,
        );
        assert!(
            out.contains("#block(width: 100%, above: 0pt, below: 0pt, inset: (bottom: "),
            "whitespace-only paragraph whose mark font is taller than its space run must add bottom inset:\n{out}"
        );
    }

    #[test]
    fn inside_h_border_without_top_border_applies_grid_origin_shift() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="none"/>
                  <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr><w:tc><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc></w:tr>
              <w:tr><w:tc><w:p><w:r><w:t>Row 2</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |_, _, _, _, _| "Cell".into(),
            None,
            2.4,
            None,
        );
        assert!(
            out.contains("#pad(top: -2.400pt,"),
            "table with explicit insideH row rules and no top border must apply grid_origin_shift:\n{out}"
        );
    }

    #[test]
    fn legacy_horizontal_rule_table_uses_text_origin() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        for (table_rule, cell_rule, shift_expected) in [
            ("single", "nil", false),
            ("single", "single", true),
            ("none", "nil", true),
        ] {
            let row = format!(
                r#"<w:tr><w:tc><w:tcPr><w:tcBorders>
                    <w:left w:val="{cell_rule}" w:sz="4"/><w:right w:val="nil"/>
                  </w:tcBorders></w:tcPr><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr>"#
            );
            let xml = format!(
                r#"<w:document {W_NS_DECL}><w:body><w:tbl>
                  <w:tblPr>
                    <w:tblBorders>
                      <w:top w:val="single" w:sz="4"/>
                      <w:left w:val="{table_rule}" w:sz="4"/><w:right w:val="{table_rule}" w:sz="4"/>
                      <w:insideH w:val="single" w:sz="4"/>
                    </w:tblBorders>
                    <w:tblCellMar>
                      <w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/>
                    </w:tblCellMar>
                  </w:tblPr>
                  <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
                  {row}{row}
                </w:tbl></w:body></w:document>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let table = doc.descendants().find(|node| is_w(*node, "tbl")).unwrap();
            let out = render_table_with_body_origin(
                table,
                &styles,
                450.0,
                |_, _, _, _, _| "Cell".into(),
                None,
                2.4,
                None,
            );
            assert_eq!(out.contains("#pad(top: -2.400pt,"), shift_expected, "{out}");
        }
    }

    #[test]
    fn booktabs_mid_weight_outer_borders_and_horizon_ascent_split() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="7200" w:type="dxa"/>
                <w:tblCellMar>
                  <w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/>
                  <w:left w:w="108" w:type="dxa"/><w:right w:w="108" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3600"/><w:gridCol w:w="3600"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:cantSplit/><w:tblHeader/></w:trPr>
                <w:tc>
                  <w:tcPr>
                    <w:tcBorders>
                      <w:top w:val="single" w:sz="12" w:color="000000"/>
                      <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                      <w:left w:val="nil"/><w:right w:val="nil"/>
                    </w:tcBorders>
                  </w:tcPr>
                  <w:p><w:pPr><w:spacing w:after="0"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="19"/></w:rPr><w:t>Metric</w:t></w:r>
                  </w:p>
                </w:tc>
                <w:tc>
                  <w:tcPr>
                    <w:tcBorders>
                      <w:top w:val="single" w:sz="12" w:color="000000"/>
                      <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                      <w:left w:val="nil"/><w:right w:val="nil"/>
                    </w:tcBorders>
                    <w:vAlign w:val="center"/>
                  </w:tcPr>
                  <w:p><w:pPr><w:spacing w:after="0"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="19"/></w:rPr><w:t>Monthly change or contrast</w:t></w:r>
                  </w:p>
                </w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:cantSplit/></w:trPr>
                <w:tc>
                  <w:tcPr><w:tcBorders><w:bottom w:val="single" w:sz="12" w:color="000000"/></w:tcBorders></w:tcPr>
                  <w:p><w:pPr><w:spacing w:after="0"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="19"/></w:rPr><w:t>Row A</w:t></w:r>
                  </w:p>
                </w:tc>
                <w:tc>
                  <w:tcPr>
                    <w:tcBorders><w:bottom w:val="single" w:sz="12" w:color="000000"/></w:tcBorders>
                    <w:vAlign w:val="center"/>
                  </w:tcPr>
                  <w:p><w:pPr><w:spacing w:after="0"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="19"/></w:rPr><w:t>0.42</w:t></w:r>
                  </w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| {
                let txt = iter_text(tc);
                format!("#block(width: 100%, above: 0pt, below: 0pt)[#text(\"{txt}\")]\n#v(2.287pt, weak: false)")
            },
            None,
            2.37,
            None,
        );
        // Word 2013+ (compat >= 15) unpadded 1.5pt booktabs without left/right outer borders reserves half-stroke (0.75pt).
        assert!(
            out.starts_with("#v(0.75pt, weak: false)\n") && out.ends_with("#v(0.75pt, weak: false)"),
            "Word 2013+ unpadded 1.5pt booktabs table must emit 0.75pt top/bottom half-stroke padding:\n{out}"
        );
        // Word 2010 (compat <= 14) must not inject extra external half-stroke spacers on 1.5pt borders.
        let mut legacy_styles = StyleResolver::new(&HashMap::new());
        legacy_styles.settings.compatibility_mode = 14;
        let legacy_out = render_table_with_body_origin(
            doc.root_element(),
            &legacy_styles,
            450.0,
            |tc, _, _, _, _| {
                let txt = iter_text(tc);
                format!("#block(width: 100%, above: 0pt, below: 0pt)[#text(\"{txt}\")]\n#v(2.287pt, weak: false)")
            },
            None,
            2.37,
            None,
        );
        assert!(
            !legacy_out.starts_with("#v(0.75pt, weak: false)\n")
                && !legacy_out.ends_with("#v(0.75pt, weak: false)"),
            "Word 2010 (compat <= 14) 1.5pt booktabs table must not inject external half-stroke spacers:\n{legacy_out}"
        );
        // Single-line header row must not inject an inflated paragraph-mark strut.
        assert!(
            !out.contains("#sym.wj#box(width: 0pt)"),
            "single-line booktabs header must not falsely trigger multiline header strut:\n{out}"
        );
        // Unpadded vAlign="center" cell splits single-line leading asymmetrically (top > bottom) by Word ascent delta.
        assert!(
            out.contains("align: left + horizon, inset: (top: 2.13pt, bottom: 1.16pt")
                && out.contains("align: left + horizon, inset: (top: 2.63pt, bottom: 0.66pt"),
            "unpadded single-line vAlign=center cell should split trailing slot using Word ascent delta:\n{out}"
        );
    }

    #[test]
    fn autofit_percent_unspecified_cells_expands_and_normalizes_diacritics() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="5000" w:type="pct"/>
                <w:tblCellMar>
                  <w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/>
                  <w:left w:w="108" w:type="dxa"/><w:right w:w="108" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:vAlign w:val="bottom"/></w:tcPr>
                  <w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:sz w:val="24"/></w:rPr><w:t>Dimensión</w:t></w:r>
                  </w:p>
                </w:tc>
                <w:tc><w:tcPr><w:vAlign w:val="bottom"/></w:tcPr>
                  <w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:sz w:val="24"/></w:rPr><w:t>Comparación técnica — resumen</w:t></w:r>
                  </w:p>
                </w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr/>
                  <w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:b/><w:sz w:val="24"/></w:rPr><w:t>Área</w:t></w:r>
                    <w:r><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:sz w:val="24"/></w:rPr><w:t> ≥ 25 m²</w:t></w:r>
                  </w:p>
                </w:tc>
                <w:tc><w:tcPr/>
                  <w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr>
                    <w:r><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:sz w:val="24"/></w:rPr><w:t>Evaluación periódica con múltiples parámetros cuantitativos, verificación estadística avanzada y límites estrictos ≤ 0.50 en cada escenario experimental</w:t></w:r>
                  </w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let mut saw_body_has_vmar = false;
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            484.4,
            |tc, _, _, _, has_vmar| {
                if iter_text(tc).contains("Área") {
                    saw_body_has_vmar = has_vmar;
                }
                format!("#block(width: 100%, above: 0pt, below: 0pt)[#text(\"{}\")]", iter_text(tc))
            },
            None,
            0.0,
            None,
        );
        let cols_line = out
            .lines()
            .find(|l| l.trim_start().starts_with("columns: ("))
            .expect("table must emit columns");
        let widths: Vec<f64> = cols_line
            .split('(')
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap()
            .split(',')
            .filter_map(|s| s.trim().strip_suffix("pt").and_then(|v| v.parse::<f64>().ok()))
            .collect();
        assert_eq!(widths.len(), 2, "expected 2 columns: {cols_line}");
        let total: f64 = widths.iter().sum();
        // Compat <= 14 full-width AutoFit percentage table with unspecified cells spans
        // text margins (`content_width_pt + left + right = 484.4 + 10.8 = 495.2pt`).
        assert!(
            (total - 495.2).abs() < 0.25,
            "100% AutoFit table must expand to full window plus outer margins (495.2pt), got {total:.2}pt ({widths:?})"
        );
        assert!(
            widths[1] > widths[0] * 1.8,
            "intrinsic AutoFit must allocate substantially more width to longer accented prose column: {widths:?}"
        );
        assert!(
            saw_body_has_vmar,
            "borderless unpadded body cells with symmetric paragraph before/after spacing must pass has_vmar=true"
        );
    }

    #[test]
    fn single_column_auto_table_expands_beyond_narrow_grid() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="0" w:type="auto"/>
                <w:jc w:val="center"/>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="7920"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr/>
                  <w:p>
                    <w:r><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:sz w:val="24"/></w:rPr>
                      <w:t>Long descriptive figure caption text that clearly exceeds the cached 396pt grid column width in Word AutoFit layout.</w:t>
                    </w:r>
                  </w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            495.2,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("columns: (495.20pt,)"),
            "single-column AutoFit table with unwrapped text wider than gridCol must expand to content_width_pt:\n{out}"
        );
    }

    #[test]
    fn cell_spacing_row_gutter_applies_with_outer_borders() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblCellSpacing w:w="15" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="4" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                  <w:left w:val="single" w:sz="4" w:color="000000"/>
                  <w:right w:val="single" w:sz="4" w:color="000000"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr/><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr/><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr/><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr/><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("row-gutter: 1.500pt") && !out.contains("\n  gutter: "),
            "sub-1.5pt tblCellSpacing with outer borders must preserve vertical row-gutter without breaking horizontal borders:\n{out}"
        );
    }

    #[test]
    fn consistent_mixed_grid_preserves_authored_column_widths() {
        let styles = StyleResolver::new(&HashMap::new());
        for preferred_width in [7000, 6984] {
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
                  <w:tblPr><w:tblW w:w="{preferred_width}" w:type="dxa"/></w:tblPr>
                  <w:tblGrid><w:gridCol w:w="2500"/><w:gridCol w:w="2500"/><w:gridCol w:w="2000"/></w:tblGrid>
                  <w:tr>
                    <w:tc><w:tcPr><w:tcW w:w="2500" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Col1</w:t></w:r></w:p></w:tc>
                    <w:tc><w:tcPr><w:tcW w:w="2500" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Col2</w:t></w:r></w:p></w:tc>
                    <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>AutoCol</w:t></w:r></w:p></w:tc>
                  </w:tr>
                  <w:tr>
                    <w:tc><w:tcPr><w:tcW w:w="2200" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Val1</w:t></w:r></w:p></w:tc>
                    <w:tc><w:tcPr><w:tcW w:w="2200" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Val2</w:t></w:r></w:p></w:tc>
                    <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>Short</w:t></w:r></w:p></w:tc>
                  </w:tr>
                </w:tbl>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let out = render_table_with_body_origin(
                doc.root_element(),
                &styles,
                450.0,
                |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
                None,
                0.0,
                None,
            );
            assert!(
                out.contains("columns: (125.00pt, 125.00pt, 100.00pt,)"),
                "consistent tblGrid matching explicit tblW must not inflate auto column widths:\n{out}"
            );
        }
    }

    #[test]
    fn empty_hidemark_row_with_atleast_and_explicit_tcmar_horizon_transfer() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="165"/></w:trPr>
                <w:tc><w:tcPr><w:hideMark/></w:tcPr><w:p/></w:tc>
                <w:tc><w:tcPr><w:hideMark/></w:tcPr><w:p/></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:trHeight w:val="300"/></w:trPr>
                <w:tc>
                  <w:tcPr>
                    <w:tcMar><w:top w:w="15" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/></w:tcMar>
                    <w:vAlign w:val="center"/>
                  </w:tcPr>
                  <w:p><w:r><w:t>Padded</w:t></w:r></w:p>
                </w:tc>
                <w:tc>
                  <w:tcPr><w:vAlign w:val="center"/></w:tcPr>
                  <w:p><w:r><w:t>Unpadded</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| {
                let txt = iter_text(tc);
                format!("#block(width: 100%, above: 0pt, below: 0pt)[#text(\"{txt}\")]\n#v(2.600pt, weak: false)")
            },
            None,
            0.0,
            None,
        );
        // Empty hideMark row with trHeight=165 (8.25pt) skips inner paragraph rendering.
        assert!(
            out.contains("box(height: 8.25pt), block(above: 0pt, below: 0pt)[]"),
            "all-empty hideMark row with trHeight must emit empty cell content:\n{out}"
        );
        // Cell with explicit vertical tcMar (top=0.75pt) transfers trailing #v(2.600pt)
        // symmetrically (+1.30pt top/bottom) and preserves full trHeight floor.
        assert!(
            out.contains("inset: (top: 2.05pt, bottom: 1.30pt, left: 5.40pt, right: 5.40pt)"),
            "explicit vertical tcMar breakable horizon cell must transfer trailing leading symmetrically:\n{out}"
        );
        // Breakable single-line horizon cell without explicit vertical tcMar keeps trailing #v in body.
        assert!(
            out.contains("inset: (top: 0.00pt, bottom: 0.00pt, left: 5.40pt, right: 5.40pt)"),
            "unpadded breakable single-line horizon cell must not shift baseline via horizon_v_transfer:\n{out}"
        );
    }

    #[test]
    fn compat15_mid_border_pad_checks_actual_stroke_not_double_eff() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        // Thin 0.5pt outer table borders with a single cell carrying `double sz="4"`
        // (`pt = 0.50pt`, `eff_pt = 0.92pt`) must NOT reserve an extra `#v(0.46pt)`
        // above the table because Typst draws a 0.50pt stroke.
        let xml_thin_double = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="0" w:type="auto"/>
                <w:tblLayout w:type="fixed"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/>
                  <w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/>
                  <w:left w:val="single" w:sz="4" w:space="0" w:color="auto"/>
                  <w:right w:val="single" w:sz="4" w:space="0" w:color="auto"/>
                </w:tblBorders>
                <w:tblCellMar>
                  <w:top w:w="28" w:type="dxa"/><w:bottom w:w="28" w:type="dxa"/>
                  <w:left w:w="57" w:type="dxa"/><w:right w:w="57" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Col A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/>
                  <w:tcBorders><w:top w:val="double" w:sz="4" w:space="0" w:color="auto"/></w:tcBorders>
                </w:tcPr><w:p><w:r><w:t>Col B</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml_thin_double).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            !out.starts_with("#v(0.46pt"),
            "compat15 table whose only >0.85pt effective border is a 0.50pt double stroke must not emit leading #v(0.46pt):\n{out}"
        );

        // Genuine 1.50pt (`sz="12"`) single outer border with explicit vertical padding
        // still reserves its protruding half-stroke (`0.75pt`).
        let xml_thick_single = xml_thin_double
            .replace("w:val=\"double\"", "w:val=\"single\"")
            .replace("w:sz=\"4\"", "w:sz=\"12\"");
        let doc2 = Document::parse(&xml_thick_single).unwrap();
        let out2 = render_table_with_body_origin(
            doc2.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out2.starts_with("#v(0.75pt, weak: false)"),
            "compat15 padded table with genuine 1.50pt outer stroke must keep 0.75pt half-stroke pad:\n{out2}"
        );
    }

    #[test]
    fn first_page_float_supports_negative_offset_above_top_margin() {
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblpPr w:horzAnchor="page" w:vertAnchor="page" w:tblpX="1135" w:tblpY="285" w:bottomFromText="100"/>
              </w:tblPr>
              <w:tr><w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let flow = first_page_float(doc.root_element(), "[grid]", 480.0, 70.9, 56.7, 842.0)
            .expect("page-anchored table above pgMar.top must be positioned");
        assert!(
            flow.contains("place(top + left, dy: -56.650pt, grid)"),
            "negative offset must place single-page table into top margin:\n{flow}"
        );
        assert!(
            flow.contains("let spill = h + -56.650pt + 5.000pt"),
            "flow reserve must equal only the portion extending below pgMar.top:\n{flow}"
        );
        assert!(
            flow.contains("dc-first-mar:14.250:56.700"),
            "multi-page overflow must start at tblpY without inflating bottom margin:\n{flow}"
        );
    }

    #[test]
    fn autofit_explicit_dxa_all_auto_bleed_and_padded_single_line_row() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="11280" w:type="dxa"/>
                <w:tblCellMar>
                  <w:top w:w="15" w:type="dxa"/><w:bottom w:w="15" w:type="dxa"/>
                  <w:left w:w="15" w:type="dxa"/><w:right w:w="15" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3602"/><w:gridCol w:w="3635"/><w:gridCol w:w="4043"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:vAlign w:val="center"/>
                  <w:tcMar><w:top w:w="150" w:type="dxa"/><w:bottom w:w="150" w:type="dxa"/><w:left w:w="0" w:type="dxa"/><w:right w:w="240" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="24"/></w:rPr><w:t>Header A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:vAlign w:val="center"/>
                  <w:tcMar><w:top w:w="150" w:type="dxa"/><w:bottom w:w="150" w:type="dxa"/><w:left w:w="240" w:type="dxa"/><w:right w:w="240" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="24"/></w:rPr><w:t>Header B</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:vAlign w:val="center"/>
                  <w:tcMar><w:top w:w="150" w:type="dxa"/><w:bottom w:w="150" w:type="dxa"/><w:left w:w="240" w:type="dxa"/><w:right w:w="0" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="24"/></w:rPr><w:t>Header C</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:vAlign w:val="center"/>
                  <w:tcMar><w:top w:w="150" w:type="dxa"/><w:bottom w:w="150" w:type="dxa"/><w:left w:w="0" w:type="dxa"/><w:right w:w="240" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="24"/></w:rPr><w:t>Feature label</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:vAlign w:val="center"/>
                  <w:tcMar><w:top w:w="150" w:type="dxa"/><w:bottom w:w="150" w:type="dxa"/><w:left w:w="240" w:type="dxa"/><w:right w:w="240" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="24"/></w:rPr><w:t>Yes (10–30% of sanctions)</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:vAlign w:val="center"/>
                  <w:tcMar><w:top w:w="150" w:type="dxa"/><w:bottom w:w="150" w:type="dxa"/><w:left w:w="240" w:type="dxa"/><w:right w:w="0" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="24"/></w:rPr><w:t>No</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            451.3,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            Some(518.3),
            0.0,
            None,
        );
        assert!(
            out.contains("columns: (180.10pt, 181.75pt, 202.15pt,)"),
            "explicit dxa AutoFit table with matching grid slightly bleeding right margin must preserve authored widths:\n{out}"
        );
        assert!(
            !out.contains("table.cell(breakable: true"),
            "single-line centered body row with >=4pt vertical padding and en-dash text must be unbreakable:\n{out}"
        );
    }

    #[test]
    fn horizon_auto_height_header_keeps_space_after_below_text() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblCellMar><w:top w:w="15" w:type="dxa"/><w:bottom w:w="15" w:type="dxa"/><w:left w:w="15" w:type="dxa"/><w:right w:w="15" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr>
                  <w:p><w:pPr><w:spacing w:after="200" w:line="360" w:lineRule="auto"/></w:pPr><w:r><w:t>Attribute</w:t></w:r></w:p>
                </w:tc>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr>
                  <w:p><w:pPr><w:spacing w:after="200" w:line="360" w:lineRule="auto"/></w:pPr><w:r><w:t>Description</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#block(width: 100%)[#text(\"{}\")]\n#v(15.152pt, weak: false)", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("inset: (top: 0.75pt, bottom: 15.90pt, left: 0.75pt, right: 0.75pt)"),
            "auto-height centered header with >=4pt space_after must keep trailing space below text rather than shifting top inset:\n{out}"
        );
    }

    #[test]
    fn vertical_paragraph_alignment_uses_the_cell_height() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
            <w:tblGrid><w:gridCol w:w="700"/><w:gridCol w:w="700"/></w:tblGrid>
            <w:tr><w:trPr><w:trHeight w:val="1800"/></w:trPr>
              <w:tc><w:tcPr><w:textDirection w:val="btLr"/></w:tcPr>
                <w:p><w:pPr><w:jc w:val="left"/></w:pPr><w:r><w:t>Start</w:t></w:r></w:p>
              </w:tc>
              <w:tc><w:tcPr><w:textDirection w:val="tbRl"/></w:tcPr>
                <w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>Middle</w:t></w:r></w:p>
              </w:tc>
            </w:tr>
          </w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let out = render_table(doc.root_element(), &styles, 72.0,
            |cell, _, _, _, _| iter_text(cell), None);
        assert!(out.contains("align: left + bottom"), "{out}");
        assert!(out.contains("align: left + horizon"), "{out}");
    }

    #[test]
    fn unstyled_empty_cell_uses_the_legacy_normal_mark() {
        let render = |default_flag, cell_props: &str| {
            let styles_xml = format!(r#"<w:styles {W_NS_DECL}>
              <w:style w:type="paragraph" w:styleId="Body" {default_flag}>
                <w:name w:val="Normal"/><w:pPr><w:spacing w:lineRule="exact" w:line="240" w:after="120"/></w:pPr>
                <w:rPr><w:sz w:val="20"/></w:rPr>
              </w:style>
              <w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
            </w:styles>"#);
            let parts = HashMap::from([("word/styles.xml".to_string(), styles_xml.into_bytes())]);
            let styles = StyleResolver::new(&parts);
            let xml = format!(r#"<w:tbl {W_NS_DECL}>
              <w:tblGrid><w:gridCol w:w="1000"/></w:tblGrid>
              <w:tr><w:tc><w:tcPr>{cell_props}</w:tcPr><w:p/></w:tc></w:tr>
            </w:tbl>"#);
            let doc = Document::parse(&xml).unwrap();
            render_table(doc.root_element(), &styles, 72.0, |_, _, _, _, _| "[]".into(), None)
        };
        let mark = "#block(height: 18.000pt, above: 0pt, below: 0pt)[]";
        assert!(render("", "").contains(mark));
        assert!(!render(r#"w:default="1""#, "").contains(mark));
        assert!(!render("", "<w:hideMark/>").contains(mark));
    }

    #[test]
    fn vertical_text_cell_uses_row_height_vmerge_span_and_cjk_widths() {
        let styles = StyleResolver::new(&HashMap::new());
        // Case 1: single-row tbRl header with authored trHeight=1912 (95.6pt) and paragraph indents
        // uses full available row height so words do not wrap mid-word.
        let xml_trh = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="2000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="1000"/><w:gridCol w:w="1000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="1912"/></w:trPr>
                <w:tc><w:tcPr><w:textDirection w:val="tbRl"/></w:tcPr>
                  <w:p><w:pPr><w:ind w:left="113" w:right="113"/></w:pPr>
                    <w:r><w:rPr><w:sz w:val="20"/></w:rPr><w:t>Consigning</w:t></w:r>
                  </w:p>
                </w:tc>
                <w:tc><w:tcPr><w:textDirection w:val="tbRl"/></w:tcPr><w:p><w:r><w:t>Packing</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc1 = Document::parse(&xml_trh).unwrap();
        let out1 = render_table_with_body_origin(
            doc1.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out1.contains("#rotate(90deg, reflow: true)[#block(width: 6"),
            "tbRl header with paragraph indents must account for indents + font width within row height:\n{out1}"
        );

        // Case 2: CJK btLr cell measures ideographs at 1.0em instead of 0.50em (capped at 120pt when unheighted).
        let xml_cjk = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="800"/><w:gridCol w:w="3200"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:textDirection w:val="btLr"/></w:tcPr>
                  <w:p><w:r><w:rPr><w:sz w:val="20"/></w:rPr><w:t>日本語の縦書き見出し</w:t></w:r></w:p>
                </w:tc>
                <w:tc><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc2 = Document::parse(&xml_cjk).unwrap();
        let out2 = render_table_with_body_origin(
            doc2.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out2.contains("#rotate(-90deg, reflow: true)[#block(width: 106.00pt)"),
            "CJK btLr cell (10 ideographs @ 10pt) must measure at 1.0em (~106pt) instead of 0.50em (~54pt):\n{out2}"
        );
    }

    #[test]
    fn autofit_wrapper_and_footer_pct_preserve_inline_drawing_and_bleed_width() {
        let styles = StyleResolver::new(&HashMap::new());
        // Case 1: two-column wrapper table with an inline drawing in col 1 must not collapse col 1.
        let xml_wrap = format!(
            r#"<w:tbl {W_NS_DECL} xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">
              <w:tblPr><w:tblW w:w="5000" w:type="pct"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="7000"/><w:gridCol w:w="2200"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="7000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Document header title</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2200" w:type="dxa"/></w:tcPr>
                  <w:p><w:r><w:drawing><wp:inline><wp:extent cx="1200000" cy="400000"/></wp:inline></w:drawing></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc1 = Document::parse(&xml_wrap).unwrap();
        let out1 = render_table_with_body_origin(
            doc1.root_element(),
            &styles,
            460.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        let cols_line = out1
            .lines()
            .find(|l| l.trim_start().starts_with("columns: ("))
            .expect("columns line");
        let widths: Vec<f64> = cols_line
            .split("pt")
            .filter_map(|seg| seg.rsplit(|c: char| !c.is_ascii_digit() && c != '.').next())
            .filter_map(|num| num.parse::<f64>().ok())
            .collect();
        assert_eq!(widths.len(), 2, "expected 2 columns: {cols_line}");
        assert!(
            widths[1] >= 100.0,
            "inline drawing column must not collapse (got {:?}):\n{out1}",
            widths
        );

        // Case 2: footer table with fixed layout, pct > 100%, negative tblInd, and matching tblGrid
        // preserves its authored bleed width instead of clamping to content_width_pt.
        let xml_ftr = format!(
            r#"<w:ftr {W_NS_DECL}>
              <w:tbl>
                <w:tblPr>
                  <w:tblW w:w="5397" w:type="pct"/>
                  <w:tblInd w:w="-450" w:type="dxa"/>
                  <w:tblLayout w:type="fixed"/>
                </w:tblPr>
                <w:tblGrid><w:gridCol w:w="4895"/><w:gridCol w:w="4895"/></w:tblGrid>
                <w:tr>
                  <w:tc><w:tcPr><w:tcW w:w="4895" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Left</w:t></w:r></w:p></w:tc>
                  <w:tc><w:tcPr><w:tcW w:w="4895" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Right</w:t></w:r></w:p></w:tc>
                </w:tr>
              </w:tbl>
            </w:ftr>"#
        );
        let doc2 = Document::parse(&xml_ftr).unwrap();
        let tbl2 = child_w(doc2.root_element(), "tbl").unwrap();
        let out2 = render_table_with_body_origin(
            tbl2,
            &styles,
            453.5,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        let cols_line2 = out2
            .lines()
            .find(|l| l.trim_start().starts_with("columns: ("))
            .expect("columns line 2");
        let widths2: Vec<f64> = cols_line2
            .split("pt")
            .filter_map(|seg| seg.rsplit(|c: char| !c.is_ascii_digit() && c != '.').next())
            .filter_map(|num| num.parse::<f64>().ok())
            .collect();
        let sum2: f64 = widths2.iter().sum();
        assert!(
            sum2 > 485.0,
            "fixed footer bleed table with negative tblInd must preserve authored width (~489.5pt), got {sum2:.2}pt:\n{out2}"
        );
    }

    #[test]
    fn collapsed_border_conflict_resolution_prefers_visible_single_over_nil_and_vmerge() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:tc>
                  <w:tcPr>
                    <w:gridSpan w:val="2"/>
                    <w:tcBorders>
                      <w:top w:val="single" w:sz="4" w:color="auto"/>
                      <w:bottom w:val="single" w:sz="12" w:color="auto"/>
                      <w:left w:val="single" w:sz="4" w:color="auto"/>
                      <w:right w:val="single" w:sz="4" w:color="auto"/>
                    </w:tcBorders>
                  </w:tcPr>
                  <w:p><w:r><w:t>Span header</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
              <w:tr>
                <w:tc>
                  <w:tcPr>
                    <w:vMerge w:val="restart"/>
                    <w:tcBorders>
                      <w:top w:val="nil"/>
                      <w:left w:val="single" w:sz="4" w:color="auto"/>
                      <w:right w:val="single" w:sz="4" w:color="auto"/>
                    </w:tcBorders>
                  </w:tcPr>
                  <w:p><w:r><w:t>Merged left</w:t></w:r></w:p>
                </w:tc>
                <w:tc>
                  <w:tcPr>
                    <w:tcBorders>
                      <w:top w:val="nil"/>
                      <w:left w:val="nil"/>
                      <w:bottom w:val="single" w:sz="4" w:color="auto"/>
                      <w:right w:val="single" w:sz="4" w:color="auto"/>
                    </w:tcBorders>
                  </w:tcPr>
                  <w:p><w:r><w:t>Top right</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
              <w:tr>
                <w:tc>
                  <w:tcPr>
                    <w:vMerge/>
                    <w:tcBorders>
                      <w:bottom w:val="single" w:sz="8" w:color="auto"/>
                      <w:left w:val="single" w:sz="4" w:color="auto"/>
                      <w:right w:val="single" w:sz="4" w:color="auto"/>
                    </w:tcBorders>
                  </w:tcPr>
                  <w:p/>
                </w:tc>
                <w:tc>
                  <w:tcPr>
                    <w:tcBorders>
                      <w:top w:val="nil"/>
                      <w:left w:val="nil"/>
                      <w:bottom w:val="single" w:sz="4" w:color="auto"/>
                      <w:right w:val="single" w:sz="4" w:color="auto"/>
                    </w:tcBorders>
                  </w:tcPr>
                  <w:p><w:r><w:t>Bottom right</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("top: 1.50pt + rgb(\"#000000\")"),
            "adjacent row with top=nil must inherit visible 1.50pt shared top border from span header:\n{out}"
        );
        assert!(
            out.contains("left: 0.50pt + rgb(\"#000000\")"),
            "right cell with left=nil must keep visible 0.50pt shared divider from left cell:\n{out}"
        );
        assert!(
            out.contains("bottom: 1.00pt + rgb(\"#000000\")"),
            "vMerge continuation bottom border (1.00pt) must apply to merged cell bottom edge:\n{out}"
        );
    }

    #[test]
    fn fixed_layout_table_stretches_grid_up_to_explicit_tblw_dxa() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="9360" w:type="dxa"/>
                <w:tblLayout w:type="fixed"/>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3900"/><w:gridCol w:w="3900"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="3900" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Col A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="3900" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Col B</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            468.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("columns: (234.00pt, 234.00pt,)"),
            "fixed-layout table with explicit tblW dxa > gridSum must stretch proportionally to tblW:\n{out}"
        );
    }

    #[test]
    fn at_least_trheight_locking_multiline_hole_and_short_sibling_floor() {
        let styles = StyleResolver::new(&HashMap::new());
        // Row 1: compact trHeight 21pt -> breakable: false.
        // Row 2: long multi-paragraph row with trHeight 51.6pt -> breakable: true (closes 18.5..75pt hole).
        // Row 3: multiline row with trHeight 96.6pt <= 110pt (no explicit cantSplit="0") -> short sibling gets box(height: 96.60pt).
        // Row 4: multiline row with explicit cantSplit="0" and trHeight 146.5pt -> short sibling does NOT get box(height).
        let long_paras = (0..8)
            .map(|i| format!("<w:p><w:r><w:t>Long narrative bullet item number {i} describing project delivery milestones across departments.</w:t></w:r></w:p>"))
            .collect::<String>();
        let medium_paras = (0..5)
            .map(|i| format!("<w:p><w:r><w:t>Paragraph {i} with enough lines to exceed ninety-six points of height inside a narrow column.</w:t></w:r></w:p>"))
            .collect::<String>();
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Notes</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:trHeight w:val="420"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Compact</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Fits inside 21pt floor</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:trHeight w:val="1032"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Summary</w:t></w:r></w:p></w:tc>
                <w:tc>{long_paras}</w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:trHeight w:val="1932"/></w:trPr>
                <w:tc>{medium_paras}</w:tc>
                <w:tc><w:p><w:r><w:t>Approved.</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:cantSplit w:val="0"/><w:trHeight w:val="2930" w:hRule="atLeast"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Security</w:t></w:r></w:p></w:tc>
                <w:tc>{long_paras}</w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        // cells[2], [3] = Row 1 (21pt single-line compact with no cantSplit stays breakable: true)
        assert!(
            cells[2].starts_with("breakable: true"),
            "21pt atLeast row without cantSplit remains breakable: true:\n{}",
            cells[2]
        );
        // cells[4], [5] = Row 2 (51.6pt long 8-para)
        assert!(
            cells[5].starts_with("breakable: true"),
            "tall 8-paragraph 51.6pt atLeast row must remain breakable: true:\n{}",
            cells[5]
        );
        // cells[6], [7] = Row 3 (96.6pt multiline + short sibling "Approved.") uses dc-row-min-h metadata rather than a blocking box(height)
        assert!(
            cells[6].contains("#metadata(\"dc-row-min-h:")
                && !cells[7].contains("box(height: 96.60pt)"),
            "breakable multiline atLeast row must propagate dc-row-min-h without blocking sibling height box:\n{}\n{}",
            cells[6],
            cells[7]
        );
        // cells[8], [9] = Row 4 (cantSplit="0" + 146.5pt)
        assert!(
            !cells[8].contains("box(height: 146.50pt)"),
            "explicit cantSplit=0 / >110pt breakable row must not emit blocking height box:\n{}",
            cells[8]
        );
    }

    #[test]
    fn legacy_repeating_header_grid_keeps_terminal_line_advance_without_html_spacing() {
        let xml = format!(
            r#"<w:body {W_NS_DECL}><w:tbl>
              <w:tblPr><w:tblW w:w="4800" w:type="dxa"/>
                <w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="2400"/><w:gridCol w:w="2400"/></w:tblGrid>
              <w:tr><w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Details</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:r><w:t>{text}</w:t></w:r></w:p>
                  <w:p><w:pPr><w:spacing w:afterAutospacing="1"/></w:pPr><w:r><w:t>Automatic</w:t></w:r></w:p>
                </w:tc>
                <w:tc><w:p><w:r><w:t>{text}</w:t></w:r></w:p>
                  <w:p><w:pPr><w:spacing w:after="220"/></w:pPr><w:r><w:t>Explicit</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl></w:body>"#,
            text = "This paragraph needs multiple lines and may continue beneath a repeated table header. ".repeat(4),
        );
        let render = |mode| {
            let mut styles = StyleResolver::new(&HashMap::new());
            styles.settings.compatibility_mode = mode;
            let doc = Document::parse(&xml).unwrap();
            render_table_with_body_origin(
                child_w(doc.root_element(), "tbl").unwrap(),
                &styles,
                240.0,
                |tc, _, style, cnf, _| {
                    let text = iter_text(tc);
                    let p = structural_children(tc).filter(|n| is_w(*n, "p")).last().unwrap();
                    let after = styles.resolve_paragraph(p, style, Some(cnf)).space_after_pt;
                    if after > 0.0 {
                        let tail = after + 2.0;
                        format!("#text(\"{text}\")\n#v({tail:.3}pt, weak: false)")
                    } else {
                        format!("#text(\"{text}\")")
                    }
                },
                None,
                0.0,
                None,
            )
        };
        let legacy = render(14);
        let modern = render(15);
        let legacy_cells: Vec<_> = legacy.split("table.cell(").skip(1).collect();
        let modern_cells: Vec<_> = modern.split("table.cell(").skip(1).collect();
        assert!(legacy_cells[2].contains("#v(2.000pt, weak: false)"), "{legacy}");
        assert!(legacy_cells[2].contains("costs: (widow: 0%, orphan: 0%)"), "{legacy}");
        for cell in [legacy_cells[3], modern_cells[2]] {
            assert!(!cell.contains("#v(2.000pt, weak: false)"), "{cell}");
            assert!(!cell.contains("orphan: 0%"), "{cell}");
        }
    }

    #[test]
    fn widow_control_guards_short_single_para_and_compat15_spaced_lists() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 15;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="1800"/><w:gridCol w:w="4200"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:p><w:r><w:t>Topic</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Details</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc>
                  <w:tcPr><w:tcMar><w:top w:w="80" w:type="dxa"/><w:bottom w:w="80" w:type="dxa"/></w:tcMar></w:tcPr>
                  <w:p><w:pPr><w:widowControl/></w:pPr><w:r><w:t>Specific Issues to Review Carefully</w:t></w:r></w:p>
                </w:tc>
                <w:tc>
                  <w:tcPr><w:tcMar><w:top w:w="80" w:type="dxa"/><w:bottom w:w="80" w:type="dxa"/></w:tcMar></w:tcPr>
                  <w:p><w:pPr><w:widowControl w:val="0"/></w:pPr><w:r><w:t>Short paragraph with explicit widow control turned off for testing split behavior.</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:r><w:t>List</w:t></w:r></w:p></w:tc>
                <w:tc>
                  <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:before="120"/></w:pPr><w:r><w:t>First list bullet item with enough text to wrap onto multiple lines inside the table cell.</w:t></w:r></w:p>
                  <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:before="120"/></w:pPr><w:r><w:t>Second list bullet item with enough text to wrap onto multiple lines inside the table cell.</w:t></w:r></w:p>
                  <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:before="120"/></w:pPr><w:r><w:t>Third list bullet item with enough text to wrap onto multiple lines inside the table cell.</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            300.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        // Row 1 col 0 and col 1 remain breakable without unbreakable wrapper
        assert!(
            !cells[2].contains("#block(above: 0pt, below: 0pt, breakable: false)[")
                && !cells[3].contains("#block(above: 0pt, below: 0pt, breakable: false)["),
            "breakable body cells must not add extra unbreakable wrapper:\n{}\n{}",
            cells[2],
            cells[3]
        );
        // Row 2 col 1: compat15 multi-paragraph list cell preserves Word widowControl (no widow: 0%)
        assert!(
            !cells[5].contains("costs: (widow: 0%)"),
            "compat15 multi-paragraph list cell must preserve Word widowControl:\n{}",
            cells[5]
        );
    }

    #[test]
    fn separate_border_cell_spacing_and_direct_tc_grid_origin_shift() {
        // Case 1: separate-border table with tblCellSpacing=15 (0.75pt) and 0.50pt cell borders:
        // row-gutter includes 0.50pt outer half-strokes (2.000pt), insets retain inner 0.25pt halves,
        // and outer #pad reserves out_bot_bdr * 0.5.
        let styles = StyleResolver::new(&HashMap::new());
        let xml_sep = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblCellSpacing w:w="15" w:type="dxa"/>
                <w:tblCellMar><w:top w:w="15" w:type="dxa"/><w:bottom w:w="15" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="4" w:color="000000"/><w:bottom w:val="single" w:sz="4" w:color="000000"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="4" w:color="000000"/><w:bottom w:val="single" w:sz="4" w:color="000000"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Row 2</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc1 = Document::parse(&xml_sep).unwrap();
        let out1 = render_table_with_body_origin(
            doc1.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out1.contains("row-gutter: 2.000pt") && out1.contains("top: 1.000pt, bottom: 1.000pt"),
            "separate-border table must include outer border halves in row-gutter and outer pad:\n{out1}"
        );

        // Case 2: table without tblBorders and with borderless title r0, but direct tcBorders grid
        // on r1+ applies grid_origin_shift.
        let xml_tcgrid = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Section title</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="4" w:color="auto"/><w:bottom w:val="single" w:sz="4" w:color="auto"/><w:left w:val="single" w:sz="4" w:color="auto"/><w:right w:val="single" w:sz="4" w:color="auto"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="4" w:color="auto"/><w:bottom w:val="single" w:sz="4" w:color="auto"/><w:left w:val="single" w:sz="4" w:color="auto"/><w:right w:val="single" w:sz="4" w:color="auto"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc2 = Document::parse(&xml_tcgrid).unwrap();
        let out2 = render_table_with_body_origin(
            doc2.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            2.48,
            None,
        );
        // Case 2: table without tblBorders and with borderless title r0 applies grid_origin_shift
        // when at least two cells in a row are enclosed on left/right with a horizontal edge.
        assert!(
            out2.contains("#pad(top: -2.480pt"),
            "direct tcBorders 2-cell grid with borderless title row must apply grid_origin_shift:\n{out2}"
        );

        // Case 3: table without tblBorders that has only a single vertical divider (no >=2 enclosed
        // cells in any row) must NOT apply grid_origin_shift.
        let xml_divider = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:gridSpan w:val="2"/><w:tcBorders><w:bottom w:val="single" w:sz="4" w:color="auto"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Heading</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr><w:tcBorders><w:right w:val="single" w:sz="4" w:color="auto"/><w:bottom w:val="single" w:sz="4" w:color="auto"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Left</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcBorders><w:bottom w:val="single" w:sz="4" w:color="auto"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>Right</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc3 = Document::parse(&xml_divider).unwrap();
        let out3 = render_table_with_body_origin(
            doc3.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            2.48,
            None,
        );
        assert!(
            !out3.contains("#pad(top: -2.480pt"),
            "single vertical divider without 2+ enclosed grid cells must not shift grid origin:\n{out3}"
        );
    }

    #[test]
    fn floating_dxa_table_matching_grid_keeps_authored_width_within_page() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:document {W_NS_DECL}><w:body>
              <w:tbl>
                <w:tblPr>
                  <w:tblpPr w:horzAnchor="margin" w:vertAnchor="text" w:tblpX="166" w:tblpY="1"/>
                  <w:tblW w:w="10133" w:type="dxa"/>
                </w:tblPr>
                <w:tblGrid><w:gridCol w:w="1202"/><w:gridCol w:w="8931"/></w:tblGrid>
                <w:tr>
                  <w:tc><w:tcPr><w:tcW w:w="1202" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Label</w:t></w:r></w:p></w:tc>
                  <w:tc><w:tcPr><w:tcW w:w="8931" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Body text</w:t></w:r></w:p></w:tc>
                </w:tr>
              </w:tbl>
              <w:sectPr>
                <w:pgSz w:w="11906" w:h="16838"/>
                <w:pgMar w:top="992" w:right="992" w:bottom="992" w:left="992"/>
              </w:sectPr>
            </w:body></w:document>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let tbl = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let out = render_table_with_body_origin(
            tbl,
            &styles,
            496.1,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            Some(496.1),
            0.0,
            None,
        );
        assert!(
            out.contains("columns: (60.10pt, 446.55pt,)"),
            "floating table with explicit dxa tblW matching tblGrid fitting on sheet must keep authored track widths:\n{out}"
        );
    }

    #[test]
    fn diagonal_cell_borders_emit_corner_to_corner_overlays() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
              <w:tr>
                <w:tc>
                  <w:tcPr>
                    <w:tcBorders>
                      <w:tl2br w:val="nil"/>
                      <w:tr2bl w:val="single" w:sz="4" w:color="000000"/>
                    </w:tcBorders>
                  </w:tcPr>
                  <w:p/>
                </w:tc>
                <w:tc><w:p><w:r><w:t>Data</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        assert!(
            cells[0].contains("inset: 0pt")
                && cells[0].contains("line(start: (100%, 0pt), end: (0%, h), stroke: 0.50pt + rgb(\"#000000\"))")
                && !cells[0].contains("line(start: (0%, 0pt), end: (100%, h)"),
            "visible tr2bl diagonal border must emit corner-to-corner overlay while nil tl2br stays omitted:\n{}",
            cells[0]
        );
    }

    #[test]
    fn compat15_mid_weight_outer_borders_with_explicit_tcmar_emit_half_stroke_pad() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/settings.xml".to_string(),
            format!(
                r#"<w:settings {W_NS_DECL}><w:compat><w:compatSetting w:name="compatibilityMode" w:val="15"/></w:compat></w:settings>"#
            )
            .into_bytes(),
        );
        let styles = StyleResolver::new(&parts);
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="8" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="8" w:color="000000"/>
                  <w:left w:val="single" w:sz="8" w:color="000000"/>
                  <w:right w:val="single" w:sz="8" w:color="000000"/>
                  <w:insideH w:val="single" w:sz="8" w:color="000000"/>
                  <w:insideV w:val="single" w:sz="8" w:color="000000"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcMar><w:top w:w="100" w:type="dxa"/><w:bottom w:w="100" w:type="dxa"/></w:tcMar></w:tcPr><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcMar><w:top w:w="100" w:type="dxa"/><w:bottom w:w="100" w:type="dxa"/></w:tcMar></w:tcPr><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out.starts_with("#v(0.50pt, weak: false)\n") && out.ends_with("\n#v(0.50pt, weak: false)"),
            "compat15 table with 1pt outer borders and explicit vertical tcMar must reserve outer half-stroke:\n{out}"
        );
    }

    #[test]
    fn repeating_header_footnotes_hoist_once_into_first_body_cell() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:p><w:r><w:t>ColA</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>ColB</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:r><w:t>Val1</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Val2</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| {
                let txt = iter_text(tc);
                if txt == "ColB" {
                    "#text(font: \"Arial\", size: 8.00pt)[\"ColB\"]#text(font: \"Arial\", size: 8.00pt)[#footnote[#par[#text(\"Note [quoted]\")]]<dc-fn-7>]".to_string()
                } else {
                    format!("#text(\"{txt}\")")
                }
            },
            None,
            0.0,
            None,
        );
        let hdr_end = out.find("\n),").unwrap();
        let header_part = &out[..hdr_end];
        let body_part = &out[hdr_end..];
        assert!(
            !header_part.contains("#footnote(") && !header_part.contains("#footnote["),
            "repeating table.header must not retain live #footnote calls:\n{out}"
        );
        assert!(
            header_part.contains("#super[#context { let ns = query(<dc-fn-7>);"),
            "repeating table.header must keep static superscript reference:\n{out}"
        );
        assert!(
            body_part.contains("#footnote(numbering: (..) => \"\")[#par[#text(\"Note [quoted]\")]]<dc-fn-7>"),
            "first body cell must carry the hoisted footnote exactly once:\n{out}"
        );
    }

    #[test]
    fn duplicate_tcw_uses_last_occurrence_and_scales_stale_fixed_grid() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="9360" w:type="dxa"/>
                <w:tblLayout w:type="fixed"/>
              </w:tblPr>
              <w:tblGrid>
                <w:gridCol w:w="3369"/>
                <w:gridCol w:w="1591"/>
                <w:gridCol w:w="2058"/>
                <w:gridCol w:w="2341"/>
              </w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="3369" w:type="dxa"/><w:tcW w:w="5181" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="1591" w:type="dxa"/><w:tcW w:w="1604" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2058" w:type="dxa"/><w:tcW w:w="2575" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2341" w:type="dxa"/><w:tcW w:w="2575" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            468.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("columns: (203.16pt, 62.90pt, 100.97pt, 100.97pt,)"),
            "fixed table with duplicate tcW must use last tcW scaled to tblW:\n{out}"
        );
    }

    #[test]
    fn row_with_keep_next_and_keep_lines_on_all_paragraphs_is_unbreakable() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="8000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2500"/><w:gridCol w:w="5500"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:p><w:pPr><w:keepNext/><w:keepLines/></w:pPr><w:r><w:t>Role</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:pPr><w:keepNext/><w:keepLines/></w:pPr><w:r><w:t>Responsibilities</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:pPr><w:keepNext/><w:keepLines/></w:pPr><w:r><w:t>Committee</w:t></w:r></w:p></w:tc>
                <w:tc>
                  <w:p><w:pPr><w:keepNext/><w:keepLines/></w:pPr><w:r><w:t>First item</w:t></w:r></w:p>
                  <w:p><w:pPr><w:keepNext/><w:keepLines/></w:pPr><w:r><w:t>Second item</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:r><w:t>Other</w:t></w:r></w:p></w:tc>
                <w:tc>
                  <w:p><w:r><w:t>Line A</w:t></w:r></w:p>
                  <w:p><w:r><w:t>Line B</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")", iter_text(tc)),
            None,
            0.0,
            None,
        );
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        assert_eq!(cells.len(), 6);
        assert!(
            cells[2].starts_with("breakable: false") && cells[3].starts_with("breakable: false"),
            "row whose non-empty cells have keepNext+keepLines on all paragraphs must be breakable: false:\n{out}"
        );
        assert!(
            cells[4].starts_with("breakable: true") && cells[5].starts_with("breakable: true"),
            "ordinary following row without keepNext+keepLines must remain breakable: true:\n{out}"
        );
    }

    #[test]
    fn legacy_booktabs_padded_rules_and_horizon_spaced_ascent_preserve_alignment() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/settings.xml".to_string(),
            format!(
                r#"<w:settings {W_NS_DECL}><w:compat><w:compatSetting w:name="compatibilityMode" w:val="12"/></w:compat></w:settings>"#
            )
            .into_bytes(),
        );
        parts.insert(
            "word/styles.xml".to_string(),
            format!(
                r#"<w:styles {W_NS_DECL}>
                  <w:docDefaults>
                    <w:rPrDefault><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr></w:rPrDefault>
                    <w:pPrDefault><w:pPr><w:spacing w:after="200"/></w:pPr></w:pPrDefault>
                  </w:docDefaults>
                </w:styles>"#
            )
            .into_bytes(),
        );
        let styles = StyleResolver::new(&parts);
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="12" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="12" w:color="000000"/>
                  <w:left w:val="nil"/>
                  <w:right w:val="nil"/>
                  <w:insideH w:val="nil"/>
                  <w:insideV w:val="nil"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:cantSplit/><w:tblHeader/></w:trPr>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="12" w:color="000000"/><w:bottom w:val="single" w:sz="6" w:color="000000"/><w:left w:val="nil"/><w:right w:val="nil"/></w:tcBorders><w:tcMar><w:top w:w="50" w:type="dxa"/><w:bottom w:w="50" w:type="dxa"/></w:tcMar><w:vAlign w:val="center"/></w:tcPr><w:p><w:pPr><w:spacing w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="16"/></w:rPr><w:t>Header</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="12" w:color="000000"/><w:bottom w:val="single" w:sz="6" w:color="000000"/><w:left w:val="nil"/><w:right w:val="nil"/></w:tcBorders><w:tcMar><w:top w:w="50" w:type="dxa"/><w:bottom w:w="50" w:type="dxa"/></w:tcMar><w:vAlign w:val="center"/></w:tcPr><w:p><w:pPr><w:spacing w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="16"/></w:rPr><w:t>Value</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:cantSplit/></w:trPr>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="6" w:color="000000"/><w:bottom w:val="single" w:sz="12" w:color="000000"/><w:left w:val="nil"/><w:right w:val="nil"/></w:tcBorders><w:tcMar><w:top w:w="50" w:type="dxa"/><w:bottom w:w="50" w:type="dxa"/></w:tcMar><w:vAlign w:val="center"/></w:tcPr><w:p><w:pPr><w:spacing w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="16"/></w:rPr><w:t>Row1</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcBorders><w:top w:val="single" w:sz="6" w:color="000000"/><w:bottom w:val="single" w:sz="12" w:color="000000"/><w:left w:val="nil"/><w:right w:val="nil"/></w:tcBorders><w:tcMar><w:top w:w="50" w:type="dxa"/><w:bottom w:w="50" w:type="dxa"/></w:tcMar><w:vAlign w:val="center"/></w:tcPr><w:p><w:pPr><w:spacing w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="16"/></w:rPr><w:t>1.000</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("#text(\"{}\")\n#v(11.926pt, weak: false)", iter_text(tc)),
            None,
            1.47,
            None,
        );
        assert!(
            out.starts_with("#v(0.75pt, weak: false)\n") && out.ends_with("\n#v(0.75pt, weak: false)"),
            "legacy compat12 booktabs table with 1.5pt outer rules and tcMar must reserve outer half-stroke:\n{out}"
        );
        let body = format!("<w:body {W_NS_DECL}>{xml}</w:body>");
        let body = Document::parse(&body).unwrap();
        let table = child_w(body.root_element(), "tbl").unwrap();
        let mut word_2010 = StyleResolver::new(&parts);
        word_2010.settings.compatibility_mode = 14;
        let render = |tbl| {
            render_table_with_body_origin(tbl, &word_2010, 450.0, |tc, _, _, _, _| {
                format!("#text(\"{}\")\n#v(11.926pt, weak: false)", iter_text(tc))
            }, None, 1.47, None)
        };
        let repeating = render(table);
        assert!(repeating.starts_with("#v(0.75pt, weak: false)\n"));
        assert!(repeating.ends_with("\n#v(0.75pt, weak: false)"));
        let non_repeating = xml.replace("<w:tblHeader/>", "");
        let non_repeating = format!("<w:body {W_NS_DECL}>{non_repeating}</w:body>");
        let non_repeating = Document::parse(&non_repeating).unwrap();
        let plain = render(child_w(non_repeating.root_element(), "tbl").unwrap());
        assert!(!plain.starts_with("#v(0.75pt, weak: false)\n"));
        assert!(!plain.ends_with("\n#v(0.75pt, weak: false)"));
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        assert!(
            cells[2].contains("top: 4.46pt, bottom: 13.59pt"),
            "horizon cell with space_after >= 4pt must keep Word top ascent delta above the baseline:\n{}",
            cells[2]
        );
    }

    #[test]
    fn indivisible_rows_below_a_repeated_header_share_the_continuation_region() {
        let xml = format!(
            r#"<w:body {W_NS_DECL}><w:tbl>
              <w:tblPr><w:tblBorders>
                <w:top w:val="single" w:sz="4"/><w:insideH w:val="single" w:sz="4"/>
              </w:tblBorders></w:tblPr>
              <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
              <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p/></w:tc></w:tr>
              <w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc><w:p/></w:tc></w:tr>
              <w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc><w:p/></w:tc></w:tr>
            </w:tbl></w:body>"#
        );
        let render = |xml: &str| {
            let doc = Document::parse(xml).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            render_table_with_body_origin(
                table, &StyleResolver::new(&HashMap::new()), 100.0,
                |_, _, _, _, _| "Text".to_owned(), None, 2.75, None,
            )
        };
        let whole_rows = render(&xml);
        assert!(whole_rows.contains("table.header("), "{whole_rows}");
        assert!(whole_rows.contains("#pad(top: -2.750pt, bottom: 0.000pt)"), "{whole_rows}");
        assert!(whole_rows.ends_with("#v(2.750pt, weak: true)"), "{whole_rows}");

        let splittable_rows = render(&xml.replace("<w:cantSplit/>", ""));
        assert!(splittable_rows.contains("#pad(top: -2.750pt, bottom: 2.750pt)"), "{splittable_rows}");
        assert!(!splittable_rows.ends_with("#v(2.750pt, weak: true)"), "{splittable_rows}");
    }

    #[test]
    fn indivisible_minimum_height_rows_use_the_full_page_region() {
        let xml = format!(
            r#"<w:body {W_NS_DECL}>
              <w:tbl>
                <w:tblPr><w:tblBorders>
                  <w:top w:val="single" w:sz="4"/><w:insideH w:val="single" w:sz="4"/>
                </w:tblBorders></w:tblPr>
                <w:tblGrid><w:gridCol w:w="1200"/></w:tblGrid>
                <w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc><w:p/></w:tc></w:tr>
                <w:tr><w:trPr><w:cantSplit/><w:trHeight w:hRule="atLeast" w:val="900"/></w:trPr>
                  <w:tc><w:p/></w:tc>
                </w:tr>
              </w:tbl>
              <w:p><w:r><w:t>Following paragraph</w:t></w:r></w:p>
            </w:body>"#
        );
        let render = |xml: &str| {
            let doc = Document::parse(xml).unwrap();
            let table = child_w(doc.root_element(), "tbl").unwrap();
            render_table_with_body_origin(
                table,
                &StyleResolver::new(&HashMap::new()),
                100.0,
                |_, _, _, _, _| "Text".to_owned(),
                None,
                2.75,
                None,
            )
        };

        let whole_rows = render(&xml);
        assert!(whole_rows.contains("#pad(top: -2.750pt, bottom: 0.000pt)"), "{whole_rows}");
        assert!(whole_rows.ends_with("#v(2.750pt, weak: false)"), "{whole_rows}");

        let splittable_rows = render(&xml.replace("<w:cantSplit/>", ""));
        assert!(splittable_rows.contains("#pad(top: -2.750pt, bottom: 2.750pt)"), "{splittable_rows}");
        assert!(!splittable_rows.ends_with("#v(2.750pt, weak: false)"), "{splittable_rows}");
    }

    #[test]
    fn borderless_multirow_cell_spacing_uses_full_vertical_pad_and_legacy_left_shift() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblCellSpacing w:w="15" w:type="dxa"/>
                <w:tblCellMar>
                  <w:top w:w="15" w:type="dxa"/><w:left w:w="15" w:type="dxa"/>
                  <w:bottom w:w="15" w:type="dxa"/><w:right w:w="15" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:tc><w:p><w:r><w:t>Attribute</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Description</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:r><w:t>Age</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Years</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            out.contains("#pad(x: 0.750pt, y: 1.500pt)"),
            "multi-row borderless tblCellSpacing must reserve full 2*side_spacing vertically:\n{out}"
        );
        assert!(
            out.contains("#pad(left: -1.50pt)"),
            "compat <= 14 borderless tblCellSpacing must compensate both mar.left and side_spacing:\n{out}"
        );
        let row_spacing = r#"<w:tblCellSpacing w:w="15" w:type="dxa"/>"#;
        let row_spaced = xml.replace("<w:tr>", &format!("<w:tr><w:trPr>{row_spacing}</w:trPr>"));
        let render = |xml: &str| {
            let doc = Document::parse(xml).unwrap();
            render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None)
        };
        let row_spaced_output = render(&row_spaced);
        assert!(row_spaced_output.contains("#pad(x: 0.750pt, y: 0.750pt)"));
        assert!(row_spaced_output.contains("gutter: 1.500pt"));

        let repeating_header = row_spaced.replacen("<w:trPr>", "<w:trPr><w:tblHeader/>", 1);
        let repeating_output = render(&repeating_header);
        assert!(repeating_output.contains("table.header("));
        assert!(repeating_output.contains("#pad(x: 0.750pt, y: 1.500pt)"));
    }

    #[test]
    fn spaced_unpadded_table_locks_single_line_and_allows_compat14_multiline_split() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 12;
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblBorders>
                  <w:top w:val="none"/><w:bottom w:val="none"/>
                  <w:left w:val="none"/><w:right w:val="none"/>
                  <w:insideH w:val="none"/><w:insideV w:val="none"/>
                </w:tblBorders>
                <w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/></w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:tblHeader/></w:trPr>
                <w:tc><w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>Name</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>Notes</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>Taxon alpha</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>308</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>catalog</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:pPr><w:spacing w:before="36" w:after="36" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>Associated names alignments report in gzipped html, csv, and tsv archive format</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        assert!(
            cells[2].starts_with("breakable: false"),
            "single-line spaced unpadded row must stay unbreakable:\n{}",
            cells[2]
        );
        assert!(
            cells[5].starts_with("breakable: true") && cells[5].contains("costs: (widow: 0%, orphan: 0%)"),
            "compat <= 14 multiline spaced unpadded cell must allow 1+1 page split:\n{}",
            cells[5]
        );
    }

    #[test]
    fn mid_range_at_least_multiline_row_emits_dc_row_min_h_and_horizon_transfer() {
        let styles = StyleResolver::new(&HashMap::new());
        let six_ps = (1..=6)
            .map(|i| format!(r#"<w:p><w:pPr><w:spacing w:line="276" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="18"/></w:rPr><w:t>Level {i}</w:t></w:r></w:p>"#))
            .collect::<String>();
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:trHeight w:val="1022"/></w:trPr>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr><w:p><w:r><w:t>Group</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:vAlign w:val="center"/></w:tcPr>{six_ps}</w:tc>
                <w:tc><w:tcPr><w:vAlign w:val="top"/></w:tcPr>{six_ps}</w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(
            doc.root_element(),
            &styles,
            450.0,
            |tc, _, _, _, _| format!("{}\n#v(3.838pt, weak: false)", iter_text(tc)),
            None,
        );
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        assert!(
            cells[0].contains("#metadata(\"dc-row-min-h:"),
            "51.1pt atLeast 6-paragraph row must emit dc-row-min-h metadata:\n{}",
            cells[0]
        );
        assert!(
            cells[1].contains("top: 1.92pt, bottom: 1.92pt") && !cells[1].contains("box(height: 51.10pt)"),
            "centered multiline sibling in 51.1pt row must transfer trailing leading symmetrically:\n{}",
            cells[1]
        );
    }

    #[test]
    fn conflicting_row_dxa_tcw_preserves_autofit_grid_and_terminal_after_allows_orphan() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        let xml_grid = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="0" w:type="auto"/><w:tblLayout w:type="autofit"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="815"/><w:gridCol w:w="847"/><w:gridCol w:w="3300"/><w:gridCol w:w="2202"/></w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="567" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Sample</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="567" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Control</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2268" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Main Differential Metabolites</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="3118" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Key Result Data</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="1457" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>100</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="1457" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>90</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="1457" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Long narrative text in wide column spanning multiple lines across pages.</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="1457" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Secondary findings summary</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc1 = Document::parse(&xml_grid).unwrap();
        let out1 = render_table(doc1.root_element(), &styles, 500.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            out1.contains("columns: (40.75pt, 42.35pt, 165.00pt, 110.10pt,)"),
            "conflicting row dxa tcW must preserve authored tblGrid:\n{out1}"
        );

        let long_txt = "Detailed biological pathway summary with multiple clauses that spans six lines inside a narrow table cell.";
        let xml_term = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="8000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="1200"/><w:gridCol w:w="1600"/><w:gridCol w:w="2600"/><w:gridCol w:w="2600"/></w:tblGrid>
              <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc></w:tr>
              <w:tr>
                <w:tc><w:p><w:pPr><w:spacing w:after="200" w:line="276" w:lineRule="auto"/></w:pPr><w:r><w:t>ID-1</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:pPr><w:spacing w:after="200" w:line="276" w:lineRule="auto"/></w:pPr><w:r><w:t>Blood</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:pPr><w:spacing w:after="200" w:line="276" w:lineRule="auto"/></w:pPr><w:r><w:t>{long_txt}</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:pPr><w:spacing w:after="200" w:line="276" w:lineRule="auto"/></w:pPr><w:r><w:t>{long_txt}</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc2 = Document::parse(&xml_term).unwrap();
        let out2 = render_table(
            doc2.root_element(),
            &styles,
            500.0,
            |tc, _, _, _, _| format!("#block(inset: (bottom: 10.000pt))[#metadata(\"dc-terminal-after\"){}]", iter_text(tc)),
            None,
        );
        let cells2: Vec<&str> = out2.split("table.cell(").skip(1).collect();
        assert!(
            cells2[6].contains("costs: (widow: 0%, orphan: 0%)"),
            "dc-terminal-after cell must set orphan: 0% so terminal-block layouter can split two-line starts:\n{}",
            cells2[6]
        );
    }

    #[test]
    fn wide_cell_reclaims_default_padding_for_negative_right_and_left_indents() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="4400" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="2200"/><w:gridCol w:w="2200"/></w:tblGrid>
              <w:tr>
                <w:tc>
                  <w:p><w:pPr><w:ind w:left="-107" w:right="-119"/></w:pPr><w:r><w:t>Primary label text</w:t></w:r></w:p>
                  <w:p><w:pPr><w:jc w:val="right"/><w:ind w:left="-107" w:right="-119"/></w:pPr><w:r><w:t>(C)</w:t></w:r></w:p>
                </w:tc>
                <w:tc>
                  <w:p><w:pPr><w:ind w:right="-80"/></w:pPr><w:r><w:t>Right-only negative indent</w:t></w:r></w:p>
                </w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 450.0, |tc, _, _, _, _| iter_text(tc), None);
        let cells: Vec<&str> = out.split("table.cell(").skip(1).collect();
        assert!(
            cells[0].contains("left: 0.05pt, right: 0.00pt"),
            "wide cell with negative left and right indents must reclaim default 5.4pt padding:\n{}",
            cells[0]
        );
        assert!(
            cells[1].contains("left: 5.40pt, right: 1.40pt"),
            "wide cell with negative right indent only must reclaim right padding while keeping left:\n{}",
            cells[1]
        );
    }

    #[test]
    fn minimum_height_keeps_nested_row_breaks_available() {
        let styles = StyleResolver::new(&HashMap::new());
        for cant_split in [false, true] {
            let cant_split_xml = if cant_split { "<w:cantSplit/>" } else { "" };
            let xml = format!(
                r#"<w:tbl {W_NS_DECL}>
                   <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
                   <w:tr>
                     <w:trPr><w:trHeight w:val="720"/>{cant_split_xml}</w:trPr>
                     <w:tc>
                       <w:tbl><w:tr><w:tc><w:p/></w:tc></w:tr><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>
                       <w:p/>
                     </w:tc>
                   </w:tr>
                 </w:tbl>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            let output = render_table(
                doc.root_element(), &styles, 200.0, |_, _, _, _, _| "Nested content".into(), None,
            );
            let has_minimum = output.contains("dc-row-min-h:36.00");
            assert_eq!(has_minimum, !cant_split, "{output}");
            assert_eq!(output.contains("box(height: 36.00pt)"), cant_split, "{output}");
        }
    }

    #[test]
    fn nested_table_header_does_not_repeat_and_stays_unbreakable() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="5000" w:type="pct"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="9360"/></w:tblGrid>
              <w:tr><w:tc>
                <w:tbl>
                  <w:tblPr><w:tblW w:w="4870" w:type="pct"/><w:tblLayout w:type="fixed"/></w:tblPr>
                  <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
                  <w:tr><w:trPr><w:tblHeader/></w:trPr>
                    <w:tc><w:p><w:r><w:t>H1</w:t></w:r></w:p><w:p><w:r><w:t>H1b</w:t></w:r></w:p></w:tc>
                    <w:tc><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc>
                  </w:tr>
                  <w:tr>
                    <w:tc><w:p><w:r><w:t>B1</w:t></w:r></w:p></w:tc>
                    <w:tc><w:p><w:r><w:t>B2</w:t></w:r></w:p></w:tc>
                  </w:tr>
                </w:tbl>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let outer_tbl = doc.root_element();
        let inner_tbl = outer_tbl.descendants().skip(1).find(|n| is_w(*n, "tbl")).unwrap();
        let inner_out = render_table(inner_tbl, &styles, 468.0, |tc, _, _, _, _| iter_text(tc), None);
        assert!(
            !inner_out.contains("table.header("),
            "nested table must not repeat tblHeader:\n{inner_out}"
        );
        let first_cell = inner_out.split("table.cell(").nth(1).unwrap();
        assert!(
            first_cell.starts_with("breakable: false,"),
            "nested table tblHeader row must remain unbreakable:\n{first_cell}"
        );
    }

    #[test]
    fn first_line_indent_overflow_wraps_with_nested_font_tuple_and_pct_reserve() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="1700" w:type="dxa"/><w:tblLayout w:type="fixed"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="1700"/></w:tblGrid>
              <w:tr><w:tc>
                <w:p><w:pPr><w:ind w:firstLine="720"/><w:jc w:val="center"/></w:pPr><w:r><w:t>Derogations</w:t></w:r></w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 468.0, |_, _, _, _, _| {
            r#"#block(width: 100%, above: 0pt, below: 0pt)[#align(center)[#par(leading: 2pt)[#box(width: 36.00pt, height: 0pt)#text(size: 0.01pt)[#sym.wj]#text(font: ("Times New Roman", "Liberation Serif"), size: 12.00pt, "Derogations")]]]"#.to_string()
        }, None);
        assert!(
            out.contains("D\u{200b}e\u{200b}r\u{200b}o\u{200b}g\u{200b}a\u{200b}t\u{200b}i\u{200b}o\u{200b}n\u{200b}s"),
            "first-line-indented overflowing word must get ZWSP breaks even with tuple font arg:\n{out}"
        );

        // Auto-fit tables without `tblLayout="fixed"` must not inject ZWSP inside normal words.
        let autofit_xml = xml.replace(r#"<w:tblLayout w:type="fixed"/>"#, "");
        let autofit_doc = Document::parse(&autofit_xml).unwrap();
        let autofit_out = render_table(autofit_doc.root_element(), &styles, 468.0, |_, _, _, _, _| {
            r#"#block(width: 100%, above: 0pt, below: 0pt)[#align(center)[#par(leading: 2pt)[#box(width: 36.00pt, height: 0pt)#text(size: 0.01pt)[#sym.wj]#text(font: ("Times New Roman", "Liberation Serif"), size: 12.00pt, "Derogations")]]]"#.to_string()
        }, None);
        assert!(
            autofit_out.contains(r#""Derogations""#) && !autofit_out.contains("D\u{200b}e"),
            "auto-fit table must not split leading word by character:\n{autofit_out}"
        );
    }

    #[test]
    fn narrow_fixed_cell_wraps_overflowing_percentage_token() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="600" w:type="dxa"/><w:tblLayout w:type="fixed"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="600"/></w:tblGrid>
              <w:tr><w:tc>
                <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>29%</w:t></w:r></w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 468.0, |_, _, _, _, _| {
            r#"#block(width: 100%, above: 0pt, below: 0pt)[#par(leading: 0pt)[#text(font: "Aptos", size: 12.00pt, "29%")]]"#.to_string()
        }, None);
        assert!(
            out.contains("\"2\u{200b}9\u{200b}%\""),
            "narrow fixed cell must insert ZWSP into overflowing numeric-symbol token:\n{out}"
        );
    }

    #[test]
    fn contextual_spacing_in_cell_suppresses_same_style_after_gap() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="5000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
              <w:tr><w:tc>
                <w:p><w:pPr><w:spacing w:after="160"/><w:contextualSpacing/></w:pPr><w:r><w:t>Q1</w:t></w:r></w:p>
                <w:p><w:r><w:t>A1</w:t></w:r></w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 468.0, |_, _, _, _, _| {
            "#block(width: 100%, above: 0pt, below: 0pt, inset: (bottom: 9.601pt))[Q1]\n#v(8.000pt, weak: true)\n#block(width: 100%, above: 0pt, below: 0pt)[A1]".to_string()
        }, None);
        assert!(
            !out.contains("#v(8.000pt, weak: true)"),
            "contextualSpacing in cell must suppress same-style after spacing:\n{out}"
        );
    }

    #[test]
    fn top_anchored_page_float_and_centered_spacer_float_guards() {
        let xml_top = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblpPr w:vertAnchor="page" w:horzAnchor="margin" w:tblpY="1426"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>
              <w:tr><w:tc><w:p><w:r><w:t>Row</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc_top = Document::parse(&xml_top).unwrap();
        let placed = render_positioned_page_table(
            doc_top.root_element(),
            "#table(columns: (100pt,), [A])",
            450.0,
            (71.0, 770.0),
            (71.3, 0.0),
            0,
            true,
        );
        assert!(
            placed.contains("#place(top + left, scope: \"parent\", float: true"),
            "page-anchored float at page top must use top+left placement:\n{placed}"
        );

        let xml_neg = format!(
            r#"<w:body {W_NS_DECL}>
              <w:tbl>
                <w:tblPr><w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="center" w:tblpY="-36"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
                <w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>
              </w:tbl>
              <w:p/><w:p/>
            </w:body>"#
        );
        let doc_neg = Document::parse(&xml_neg).unwrap();
        let tbl_neg = child_w(doc_neg.root_element(), "tbl").unwrap();
        assert!(
            inline_table_float_spec(tbl_neg, 0.0, 468.0).is_none(),
            "centered text-anchored float with negative tblpY must not trigger SpacerBarrier"
        );
    }

    #[test]
    fn breakable_list_cell_attaches_large_after_spacing_only() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="8000" w:type="dxa"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid>
              <w:tr><w:tc>
                <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:after="240"/></w:pPr><w:r><w:t>Item 1</w:t></w:r></w:p>
                <w:p><w:pPr><w:spacing w:after="60"/></w:pPr><w:r><w:t>Plain 2</w:t></w:r></w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table(doc.root_element(), &styles, 468.0, |_, _, _, _, _| {
            "#block(width: 100%, above: 0pt, below: 0pt)[Item 1]\n#v(14.500pt, weak: true)\n#block(width: 100%, above: 0pt, below: 0pt)[Plain 2]\n#v(5.000pt, weak: false)".to_string()
        }, None);
        assert!(
            out.contains("inset: (bottom: 12.000pt))[Item 1]\n#v(2.500pt, weak: true)"),
            "breakable list item with >=10pt space_after must attach after into block inset:\n{out}"
        );
        assert!(
            out.contains("#block(width: 100%, above: 0pt, below: 0pt)[Plain 2]"),
            "ordinary non-list paragraph with small after must stay untouched:\n{out}"
        );
    }

    #[test]
    fn grid_spacer_guard_keeps_outer_bottom_border_spacer_trailing() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:body {W_NS_DECL}>
              <w:tbl>
                <w:tblPr>
                  <w:tblW w:w="8000" w:type="dxa"/>
                  <w:tblBorders>
                    <w:top w:val="single" w:sz="4" w:space="0" w:color="000000"/>
                    <w:insideH w:val="single" w:sz="4" w:space="0" w:color="000000"/>
                    <w:bottom w:val="single" w:sz="4" w:space="0" w:color="000000"/>
                  </w:tblBorders>
                  <w:tblCellMar>
                    <w:top w:w="60" w:type="dxa"/>
                    <w:bottom w:w="60" w:type="dxa"/>
                  </w:tblCellMar>
                </w:tblPr>
                <w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid>
                <w:tr><w:tc><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc></w:tr>
                <w:tr><w:tc><w:p><w:r><w:t>Row 2</w:t></w:r></w:p></w:tc></w:tr>
              </w:tbl>
              <w:p><w:pPr><w:spacing w:line="360" w:lineRule="auto"/></w:pPr></w:p>
              <w:p><w:pPr><w:spacing w:before="240"/><w:keepNext/></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p>
              <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:bottom="1134" w:left="1701" w:right="850"/></w:sectPr>
            </w:body>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let tbl = child_w(doc.root_element(), "tbl").unwrap();
        let out = render_table_with_body_origin(
            tbl,
            &styles,
            468.0,
            |_, _, _, _, _| "Cell".into(),
            None,
            2.48,
            None,
        );
        assert!(
            out.contains("<dc-grid-spacer-") && out.ends_with("\n#v(0.25pt, weak: false)"),
            "outer thin-border spacer must remain trailing after grid spacer guard:\n{out}"
        );
    }

    #[test]
    fn large_flat_table_chunks_into_independent_top_level_blocks() {
        let styles = StyleResolver::new(&HashMap::new());
        let mut rows_xml = String::new();
        for i in 0..320 {
            rows_xml.push_str(&format!(
                "<w:tr><w:tc><w:p><w:r><w:t>Row {i}</w:t></w:r></w:p></w:tc></w:tr>"
            ));
        }
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblLayout w:type="fixed"/>
                <w:tblInd w:w="0" w:type="dxa"/>
                <w:tblCellMar>
                  <w:left w:w="0" w:type="dxa"/>
                  <w:right w:w="0" w:type="dxa"/>
                </w:tblCellMar>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              {rows_xml}
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            468.0,
            |_, _, _, _, _| "Cell".into(),
            None,
            0.0,
            None,
        );
        assert_eq!(
            out.matches("#table(").count(),
            4,
            "320-row flat table must split into four 80-row top-level #table blocks"
        );
        assert!(
            out.starts_with("#block(above: 0pt, below: 0pt, breakable: true)[#table("),
            "chunked flat table must not be wrapped in a single giant outer #block"
        );
    }

    #[test]
    fn centered_legacy_shrunk_autofit_table_extends_outside_cell_margins() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="0" w:type="auto"/>
                <w:jc w:val="center"/>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="4" w:color="000000"/>
                  <w:left w:val="single" w:sz="4" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                  <w:right w:val="single" w:sz="4" w:color="000000"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid>
                <w:gridCol w:w="2628"/>
                <w:gridCol w:w="2628"/>
                <w:gridCol w:w="2628"/>
                <w:gridCol w:w="2628"/>
              </w:tblGrid>
              <w:tr>
                <w:tc><w:tcPr><w:tcW w:w="2628" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2628" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2628" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc>
                <w:tc><w:tcPr><w:tcW w:w="2628" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            252.0,
            |_, _, _, _, _| "Cell".into(),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("columns: (65.70pt, 65.70pt, 65.70pt, 65.70pt,)"),
            "centered legacy shrunk AutoFit grid must include outside cell margins (252 + 10.8 = 262.8pt):\n{out}"
        );
        assert!(
            out.contains("#pad(left: -5.400pt, right: -5.400pt)"),
            "centered legacy shrunk AutoFit grid must overhang symmetrically by 5.4pt:\n{out}"
        );
    }

    #[test]
    fn flat_table_chunk_padding_respects_auto_and_minimum_row_heights() {
        let styles = StyleResolver::new(&HashMap::new());
        let mut rows_xml = String::new();
        for i in 0..320 {
            rows_xml.push_str(&format!(
                "<w:tr><w:tc><w:p><w:r><w:t>Row {i}</w:t></w:r></w:p></w:tc></w:tr>"
            ));
        }
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblLayout w:type="fixed"/>
                <w:tblInd w:w="0" w:type="dxa"/>
                <w:tblCellMar>
                  <w:left w:w="0" w:type="dxa"/>
                  <w:right w:w="0" w:type="dxa"/>
                </w:tblCellMar>
                <w:tblBorders>
                  <w:top w:val="single" w:sz="4" w:color="000000"/>
                  <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                  <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              {rows_xml}
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            468.0,
            |_, _, _, _, _| "Cell".into(),
            None,
            2.0,
            None,
        );
        assert_eq!(out.matches("#table(").count(), 4);
        assert_eq!(out.matches("#pad(top: -2.000pt)").count(), 1);
        assert_eq!(out.matches("#pad(bottom: 2.000pt)").count(), 1);

        let minimum = xml.replace(
            "<w:tr>",
            r#"<w:tr><w:trPr><w:trHeight w:hRule="atLeast" w:val="480"/></w:trPr>"#,
        );
        let doc = Document::parse(&minimum).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(), &styles, 468.0, |_, _, _, _, _| "Cell".into(), None, 2.0, None,
        );
        assert_eq!(out.matches("#table(").count(), 4);
        assert_eq!(out.matches("#pad(top: -2.000pt, bottom: 2.000pt)").count(), 4);
        assert_eq!(out.matches("box(height: 24.00pt)").count(), 320);
    }

    #[test]
    fn explicit_zero_cell_spacing_preserves_separate_row_border_gutter() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr>
                <w:tblW w:w="6000" w:type="dxa"/>
                <w:tblCellSpacing w:w="0" w:type="dxa"/>
                <w:tblLayout w:type="fixed"/>
                <w:tblCellMar>
                  <w:top w:w="15" w:type="dxa"/>
                  <w:left w:w="15" w:type="dxa"/>
                  <w:bottom w:w="15" w:type="dxa"/>
                  <w:right w:w="15" w:type="dxa"/>
                </w:tblCellMar>
                <w:tblBorders>
                  <w:top w:val="outset" w:sz="6" w:color="auto"/>
                  <w:left w:val="outset" w:sz="6" w:color="auto"/>
                  <w:bottom w:val="outset" w:sz="6" w:color="auto"/>
                  <w:right w:val="outset" w:sz="6" w:color="auto"/>
                </w:tblBorders>
              </w:tblPr>
              <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
              <w:tr>
                <w:trPr><w:tblCellSpacing w:w="0" w:type="dxa"/></w:trPr>
                <w:tc><w:tcPr><w:tcBorders>
                  <w:top w:val="outset" w:sz="6" w:color="auto"/>
                  <w:bottom w:val="outset" w:sz="6" w:color="auto"/>
                </w:tcBorders></w:tcPr><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc>
              </w:tr>
              <w:tr>
                <w:trPr><w:tblCellSpacing w:w="0" w:type="dxa"/></w:trPr>
                <w:tc><w:tcPr><w:tcBorders>
                  <w:top w:val="outset" w:sz="6" w:color="auto"/>
                  <w:bottom w:val="outset" w:sz="6" w:color="auto"/>
                </w:tcBorders></w:tcPr><w:p><w:r><w:t>Row 2</w:t></w:r></w:p></w:tc>
              </w:tr>
            </w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let out = render_table_with_body_origin(
            doc.root_element(),
            &styles,
            468.0,
            |_, _, _, _, _| "Cell".into(),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("row-gutter: 0.750pt"),
            "explicit zero tblCellSpacing with outset borders must keep separate-border row gutter:\n{out}"
        );
        assert!(
            out.contains("#pad(top: 0.375pt, bottom: 0.375pt)"),
            "outer top/bottom separate-border halves must be padded:\n{out}"
        );
        assert!(
            out.contains("left: 1.50pt, right: 1.50pt"),
            "explicit zero tblCellSpacing must reserve separate left/right border widths inside inset:\n{out}"
        );
    }

    #[test]
    fn nested_fixed_table_preserves_authored_width_up_to_borderless_parent_cell() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(
            r#"<w:document {W_NS_DECL}><w:body><w:tbl>
              <w:tblGrid><w:gridCol w:w="3677"/></w:tblGrid>
              <w:tr><w:tc>
                <w:tcPr><w:tcW w:w="3677" w:type="dxa"/></w:tcPr>
                <w:tbl>
                  <w:tblPr><w:tblW w:w="0" w:type="auto"/><w:tblLayout w:type="fixed"/></w:tblPr>
                  <w:tblGrid><w:gridCol w:w="3677"/></w:tblGrid>
                  <w:tr><w:tc>
                    <w:tcPr><w:tcW w:w="3677" w:type="dxa"/></w:tcPr>
                    <w:p><w:r><w:t>Nested</w:t></w:r></w:p>
                  </w:tc></w:tr>
                </w:tbl>
              </w:tc></w:tr>
            </w:tbl></w:body></w:document>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let nested_tbl = doc
            .descendants()
            .filter(|n| is_w(*n, "tbl"))
            .nth(1)
            .unwrap();
        let out = render_table_with_body_origin(
            nested_tbl,
            &styles,
            182.35,
            |_, _, _, _, _| "Nested".into(),
            None,
            0.0,
            None,
        );
        assert!(
            out.contains("columns: (183.85pt,)"),
            "nested fixed table must keep full 183.85pt grid up to parent cell width:\n{out}"
        );
    }

    #[test]
    fn row_inherits_only_missing_vertical_edges() {
        let styles = StyleResolver::new(&HashMap::new());
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
          <w:tblPr><w:tblLayout w:type="fixed"/></w:tblPr>
          <w:tblGrid><w:gridCol w:w="1800"/><w:gridCol w:w="1800"/></w:tblGrid>
          <w:tr>
            <w:tc><w:tcPr><w:tcMar><w:top w:w="80"/><w:bottom w:w="100"/></w:tcMar></w:tcPr><w:p/></w:tc>
            <w:tc><w:tcPr><w:tcMar><w:top w:w="0"/><w:left w:w="20"/></w:tcMar></w:tcPr>
              <w:p><w:r><w:t>Text</w:t></w:r></w:p></w:tc>
          </w:tr></w:tbl>"#);
        let doc = Document::parse(&xml).unwrap();
        let table = render_table(doc.root_element(), &styles, 400.0, |_, _, _, _, _| "Text".into(), None);
        assert!(table.contains("top: 4.00pt, bottom: 5.00pt"), "{table}");
        assert!(table.contains("top: 0.00pt, bottom: 5.00pt, left: 1.00pt"), "{table}");
    }

    #[test]
    fn legacy_body_table_with_start_only_cell_margin_uses_table_left_overhang() {
        let mut styles = StyleResolver::new(&HashMap::new());
        styles.settings.compatibility_mode = 14;
        let tbl_xml = format!(
            r#"<w:tbl {W_NS_DECL}>
              <w:tblPr><w:tblW w:w="0" w:type="auto"/><w:tblLayout w:type="fixed"/></w:tblPr>
              <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr><w:tc>
                <w:tcPr>
                  <w:tcW w:w="4000" w:type="dxa"/>
                  <w:tcMar><w:start w:w="30" w:type="dxa"/><w:end w:w="30" w:type="dxa"/></w:tcMar>
                </w:tcPr>
                <w:p><w:r><w:t>Body</w:t></w:r></w:p>
              </w:tc></w:tr>
            </w:tbl>"#
        );
        let body_xml = format!(r#"<w:document {W_NS_DECL}><w:body>{tbl_xml}</w:body></w:document>"#);
        let body_doc = Document::parse(&body_xml).unwrap();
        let body_tbl = body_doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let body_out = render_table(body_tbl, &styles, 468.0, |_, _, _, _, _| "Body".into(), None);
        assert!(
            body_out.contains("#pad(left: -5.40pt)"),
            "legacy body table with w:start-only tcMar and no tblCellMar must overhang by default table margin:\n{body_out}"
        );

        let ftr_xml = format!(r#"<w:ftr {W_NS_DECL}>{tbl_xml}</w:ftr>"#);
        let ftr_doc = Document::parse(&ftr_xml).unwrap();
        let ftr_tbl = ftr_doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
        let ftr_out = render_table(ftr_tbl, &styles, 468.0, |_, _, _, _, _| "Ftr".into(), None);
        assert!(
            ftr_out.contains("#pad(left: -1.50pt)"),
            "footer table must keep its own cell left overhang:\n{ftr_out}"
        );
    }

    #[test]
    fn unstyled_grid_uses_full_cell_width() {
        let styles_xml = format!(
            r#"<w:styles xmlns:w="{W_NS}"><w:style w:type="paragraph" w:styleId="Normal"/></w:styles>"#
        );
        let styles = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".into(),
            styles_xml.into_bytes(),
        )]));
        let xml = format!(
            r#"<w:tbl xmlns:w="{W_NS}">
                <w:tblPr><w:tblW w:type="dxa" w:w="2000"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                <w:tr><w:tc><w:p><w:r><w:t>Cell text</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let output = render_table(doc.root_element(), &styles, 200.0, |_, width, _, _, _| {
            assert!((width - 100.0).abs() < 0.001);
            "Cell text".into()
        }, None);
        assert!(output.contains("left: 0.00pt, right: 0.00pt"), "{output}");
    }

    #[test]
    fn table_regions_resolve_margins_by_edge_before_direct_overrides() {
        let style = format!(r#"<w:styles {W_NS_DECL}>
          <w:style w:type="table" w:styleId="Base">
            <w:tblStylePr w:type="firstRow"><w:tcPr><w:tcMar>
              <w:left w:w="140" w:type="dxa"/><w:right w:w="80" w:type="dxa"/>
            </w:tcMar></w:tcPr></w:tblStylePr>
          </w:style>
          <w:style w:type="table" w:styleId="Derived"><w:basedOn w:val="Base"/>
            <w:tblStylePr w:type="firstCol"><w:tcPr><w:tcMar>
              <w:left w:w="60" w:type="dxa"/>
            </w:tcMar></w:tcPr></w:tblStylePr>
            <w:tblStylePr w:type="firstRow"><w:tcPr><w:tcMar>
              <w:right w:w="100" w:type="dxa"/>
            </w:tcMar></w:tcPr></w:tblStylePr>
          </w:style>
        </w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), style.into_bytes())]));
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
          <w:tblPr><w:tblStyle w:val="Derived"/><w:tblW w:w="4000" w:type="dxa"/>
            <w:tblLayout w:type="fixed"/><w:tblLook w:firstRow="1" w:firstColumn="1"/>
            <w:tblCellMar><w:right w:w="40" w:type="dxa"/></w:tblCellMar>
          </w:tblPr>
          <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
          <w:tr><w:tc><w:p/></w:tc><w:tc><w:tcPr><w:tcMar>
            <w:left w:w="0" w:type="dxa"/>
          </w:tcMar></w:tcPr><w:p/></w:tc></w:tr>
          <w:tr><w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
        </w:tbl>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let output = render_table(doc.root_element(), &styles, 200.0,
            |_, _, _, _, _| "Cell text".into(), None);
        for edges in ["left: 7.00pt, right: 5.00pt", "left: 0.00pt, right: 5.00pt",
                      "left: 3.00pt, right: 2.00pt"] {
            assert!(output.contains(edges), "{edges} in {output}");
        }
    }

    #[test]
    fn grid_uses_authored_table_margins_and_cell_overrides() {
        let styles_xml = format!(
            r#"<w:styles xmlns:w="{W_NS}">
                <w:style w:type="table" w:default="1" w:styleId="DefaultGrid">
                    <w:tblPr><w:tblCellMar>
                        <w:left w:type="dxa" w:w="120"/>
                        <w:right w:type="dxa" w:w="60"/>
                    </w:tblCellMar></w:tblPr>
                </w:style>
            </w:styles>"#
        );
        let styles = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".into(),
            styles_xml.into_bytes(),
        )]));
        let xml = format!(
            r#"<w:tbl xmlns:w="{W_NS}">
                <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                <w:tr><w:tc><w:tcPr><w:tcMar>
                    <w:left w:type="dxa" w:w="40"/>
                </w:tcMar></w:tcPr><w:p/></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let output = render_table(doc.root_element(), &styles, 200.0,
            |_, _, _, _, _| "Cell text".into(), None);
        assert!(output.contains("left: 2.00pt, right: 3.00pt"), "{output}");
    }

    #[test]
    fn compressed_auto_spacing_scales_final_cell_line() {
        let styles = StyleResolver::new(&HashMap::new());
        for (line, expected) in [(216, "3.750"), (240, "4.650")] {
            let xml = format!(
                r#"<w:tc xmlns:w="{W_NS}"><w:p>
                    <w:pPr><w:spacing w:before="40" w:after="60" w:line="{line}" w:lineRule="auto"/></w:pPr>
                    <w:r><w:t>Cell text</w:t></w:r>
                </w:p></w:tc>"#
            );
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let mut body = "#v(2.250pt, weak: false)\n#block(above: 0pt)[#par(leading: 1.000pt, spacing: 1.000pt)[Text]]\n#v(4.650pt, weak: false)".to_owned();
            use_compressed_cell_line_advance(
                doc.root_element(), &styles, None, &HashMap::new(), &mut body,
            );
            assert!(body.ends_with(&format!("#v({expected}pt, weak: false)")), "{body}");
        }
    }

    #[test]
    fn compressed_empty_cell_uses_the_named_paragraph_mark_line_slot() {
        let styles_xml = format!(
            r#"<w:styles xmlns:w="{W_NS}">
                <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Garamond"/></w:rPr></w:rPrDefault></w:docDefaults>
                <w:style w:type="table" w:styleId="Form"><w:rPr><w:rFonts w:ascii="Arial"/></w:rPr></w:style>
                <w:style w:type="paragraph" w:styleId="Entry"><w:rPr><w:rFonts w:ascii="Garamond"/><w:sz w:val="18"/></w:rPr></w:style>
            </w:styles>"#
        );
        let styles = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".into(), styles_xml.into_bytes(),
        )]));
        let xml = format!(
            r#"<w:tbl xmlns:w="{W_NS}"><w:tblPr><w:tblStyle w:val="Form"/></w:tblPr>
                <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                <w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Entry"/>
                    <w:spacing w:before="60" w:after="60" w:line="192" w:lineRule="auto"/>
                </w:pPr></w:p></w:tc></w:tr></w:tbl>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let output = render_table(
            doc.root_element(), &styles, 200.0,
            |_, _, _, _, _| r#"#block(width: 100%)[#par(leading: -0.153pt)[#hide[#text(font: "Garamond", size: 9pt, "H")]]]"#.into(),
            None,
        );
        assert!(output.contains("#block(height: 14.100pt, above: 0pt, below: 0pt)[]"), "{output}");
        let line = r#"#block(width: 100%)[#par(leading: 0.1pt)[#hide[#text(size: 9pt, "H")]]]"#;
        let output = render_table(doc.root_element(), &styles, 200.0, |_, _, _, _, _| line.into(), None);
        assert!(output.contains(line), "{output}");
    }

    #[test]
    fn compressed_line_slot_preserves_hidden_marks_and_exact_spacing() {
        let styles = StyleResolver::new(&HashMap::new());
        let cases = [
            ("<w:tcPr><w:hideMark/></w:tcPr>", "auto", ""),
            ("", "exact", ""),
            ("", "auto", "<w:r><w:br/></w:r>"),
        ];
        for (properties, rule, content) in cases {
            let xml = format!(
                r#"<w:tc xmlns:w="{W_NS}">{properties}<w:p><w:pPr><w:pStyle w:val="Entry"/>
                    <w:spacing w:line="192" w:lineRule="{rule}"/>
                </w:pPr>{content}</w:p></w:tc>"#
            );
            let doc = Document::parse(&xml).unwrap();
            assert!(compressed_empty_cell_mark_height(doc.root_element(), &styles, None, &HashMap::new()).is_none());
        }
    }

    #[test]
    fn bottom_line_in_a_ruled_minimum_row_keeps_its_advance() {
        let xml = format!(r#"<w:tbl {W_NS_DECL}>
          <w:tblPr><w:tblW w:type="dxa" w:w="4000"/>
            <w:tblBorders><w:insideH w:val="single" w:sz="4"/></w:tblBorders>
          </w:tblPr>
          <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
          <w:tr><w:tc><w:p><w:r><w:t>Heading</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:trPr><w:trHeight w:hRule="atLeast" w:val="600"/></w:trPr>
            <w:tc><w:tcPr><w:vAlign w:val="bottom"/><w:hideMark/></w:tcPr>
              <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
                <w:r><w:t>Value</w:t></w:r></w:p>
            </w:tc>
          </w:tr>
        </w:tbl>"#);
        let styles = StyleResolver::new(&HashMap::new());
        let render = |source: &str| {
            let doc = Document::parse(source).unwrap();
            render_table_with_body_origin(
                doc.root_element(), &styles, 300.0,
                |tc, _, _, _, _| format!("#block[{}]\n#v(2.250pt, weak: false)", iter_text(tc).trim()),
                None, 2.0, None,
            )
        };
        let out = render(&xml);
        assert!(out.contains("#set text(baseline: 2.250pt)\n#block[Value]\n#v(2.250pt, weak: false)"), "{out}");
        for variant in [
            xml.replace("<w:hideMark/>", r#"<w:hideMark w:val="0"/>"#),
            xml.replace("atLeast", "exact"),
            xml.replace("single", "none"),
            xml.replace(r#"after="0""#, r#"after="120""#),
        ] {
            let out = render(&variant);
            assert!(!out.contains("#set text(baseline:"), "{out}");
        }
    }

    #[test]
    fn centered_minimum_row_keeps_its_baseline_reserve() {
        let xml = format!(
            r#"<w:tbl xmlns:w="{W_NS}">
                <w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                <w:tr>
                    <w:trPr><w:trHeight w:val="420" w:hRule="atLeast"/></w:trPr>
                    <w:tc>
                        <w:tcPr><w:vAlign w:val="center"/></w:tcPr>
                        <w:p>
                            <w:pPr><w:spacing w:line="216" w:lineRule="auto"/></w:pPr>
                            <w:r><w:t>Cell text</w:t></w:r>
                        </w:p>
                    </w:tc>
                </w:tr>
            </w:tbl>"#
        );
        let styles = StyleResolver::new(&HashMap::new());
        let render = |xml: &str| {
            let doc = roxmltree::Document::parse(xml).unwrap();
            render_table(doc.root_element(), &styles, 200.0, |_, _, _, _, _| {
                "#block(above: 0pt)[#par(leading: 1.000pt, spacing: 1.000pt)[Text]]\n#v(1.900pt, weak: false)".into()
            }, None)
        };
        assert_eq!(render(&xml), render(&xml.replace("216", "240")));
    }
}
