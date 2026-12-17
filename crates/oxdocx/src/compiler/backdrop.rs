//! Page backgrounds and absolute furniture behind the Word text flow.
use super::{
    DocxToTypstCompiler, FieldState, PictureCrop, RPr, SectCfg, attr_ns, attr_w, child_ns,
    child_w, desc_ns, get_font_metrics, is_ns, is_w, parse_css_len_pt, resolve_zip_target,
    typst_str,
};
use crate::smartart::drawing;
use crate::xml_util::{
    A_NS, C_NS, DGM_NS, MC_NS, O_NS, PIC_NS, R_NS, V_NS, W_NS, WP_NS, WPC_NS, WPG_NS, WPS_NS,
    alternate_content_branch, drawing_percentage, in_selected_alternate_content, iter_text,
};
use roxmltree::Node;
use std::collections::HashMap;
use std::fmt::Write;
use std::io::Cursor;

pub(super) mod page_borders;
mod wordart;

const EMU: f64 = 12_700.0;
const LABEL: &str = "<dc-backdrop>";

#[derive(Clone, Copy, Default)]
pub(super) struct Page {
    width: f64,
    height: f64,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
    header: f64,
    footer: f64,
    columns: usize,
    gap: f64,
}

impl Page {
    pub(super) fn new(section: &SectCfg) -> Self {
        Self {
            width: section.width_pt,
            height: section.height_pt,
            left: section.margin_left,
            right: section.margin_right,
            top: section.margin_top,
            bottom: section.margin_bottom,
            header: section.header_dist,
            footer: section.footer_dist,
            columns: section.cols_num,
            gap: section.cols_space,
        }
    }

    fn column_width(self) -> f64 {
        let columns = self.columns.max(1) as f64;
        ((self.width - self.left - self.right - (columns - 1.0) * self.gap) / columns).max(1.0)
    }

    fn text_width(self) -> f64 {
        self.width - self.left - self.right
    }

    fn text_height(self) -> f64 {
        self.height - self.top - self.bottom
    }

    pub(super) fn header_dist(self) -> f64 {
        self.header
    }

    pub(super) fn with_top(mut self, top: f64) -> Self {
        self.top = top;
        self
    }
}

#[derive(Clone, Copy)]
enum Reference {
    Fixed,
    Column,
    Cell,
    Character,
    Paragraph,
}

#[derive(Clone, Copy)]
struct Axis {
    position: f64,
    reference: Reference,
}

fn relative(value: &str, range: f64, extent: f64) -> f64 {
    match value {
        "center" => (range - extent) * 0.5,
        "right" | "bottom" | "outside" => range - extent,
        _ => 0.0,
    }
}

fn placement(node: Node, page: Page, horizontal: bool, extent: f64, cell_width: Option<f64>) -> Option<Axis> {
    let reference = node.attribute("relativeFrom")?;
    let (start, length, mode) = if horizontal {
        match reference {
            "page" => (0.0, page.width, Reference::Fixed),
            "margin" => match cell_width {
                Some(width) => (0.0, width, Reference::Cell),
                None => (page.left, page.text_width(), Reference::Fixed),
            },
            "leftMargin" | "insideMargin" => (0.0, page.left, Reference::Fixed),
            "rightMargin" | "outsideMargin" => {
                (page.width - page.right, page.right, Reference::Fixed)
            }
            "column" => match cell_width {
                Some(width) => (0.0, width, Reference::Cell),
                None => (page.left, page.column_width(), Reference::Column),
            },
            "character" => (0.0, 0.0, Reference::Character),
            _ => return None,
        }
    } else {
        match reference {
            "page" => (0.0, page.height, Reference::Fixed),
            "margin" => {
                if cell_width.is_some() && extent < page.text_height() * 0.8 {
                    // ECMA-376 / MS-OI29500 (`layoutInCell="1"`): a non-full-page anchor
                    // with `positionV relativeFrom="margin"` inside a table cell positions
                    // relative to the cell's vertical box, not the page bottom margin.
                    (0.0, extent, Reference::Paragraph)
                } else {
                    (page.top, page.text_height(), Reference::Fixed)
                }
            }
            "topMargin" | "insideMargin" => (0.0, page.top, Reference::Fixed),
            "bottomMargin" | "outsideMargin" => {
                (page.height - page.bottom, page.bottom, Reference::Fixed)
            }
            "paragraph" | "line" => (0.0, 0.0, Reference::Paragraph),
            _ => return None,
        }
    };
    let offset = if let Some(align) = child_ns(node, WP_NS, "align").and_then(|n| n.text()) {
        relative(align.trim(), length, extent)
    } else {
        child_ns(node, WP_NS, "posOffset")
            .and_then(|n| n.text())?
            .trim()
            .parse::<f64>()
            .ok()?
            / EMU
    };
    offset.is_finite().then_some(Axis {
        position: start + offset,
        reference: mode,
    })
}

struct Anchor {
    width: f64,
    height: f64,
    x: Axis,
    y: Axis,
    z: i64,
}

impl Anchor {
    fn new(node: Node, page: Page, cell_width: Option<f64>) -> Option<Self> {
        let ext = child_ns(node, WP_NS, "extent")?;
        let width = ext.attribute("cx")?.parse::<f64>().ok()? / EMU;
        let height = ext.attribute("cy")?.parse::<f64>().ok()? / EMU;
        let (w, h) = if cell_width.is_none() {
            super::drawing_layout::relative_art_extent(
                node,
                (width, height),
                (page.width, page.height),
                (page.text_width(), page.text_height()),
            )
        } else {
            (width, height)
        };
        if !(0.0 < w && w <= 14_400.0 && 0.0 < h && h <= 14_400.0) {
            return None;
        }
        let (x, y) = if matches!(node.attribute("simplePos"), Some("1" | "true")) {
            let simple = child_ns(node, WP_NS, "simplePos")?;
            let absolute = |axis| {
                Some(Axis {
                    position: simple.attribute(axis)?.parse::<i64>().ok()? as f64 / EMU,
                    reference: Reference::Fixed,
                })
            };
            (absolute("x")?, absolute("y")?)
        } else {
            (
                placement(child_ns(node, WP_NS, "positionH")?, page, true, w, cell_width)?,
                placement(child_ns(node, WP_NS, "positionV")?, page, false, h, cell_width)?,
            )
        };
        let z = node
            .attribute("relativeHeight")
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        Some(Self {
            width: w,
            height: h,
            x,
            y,
            z,
        })
    }

    fn resolve_footer_line(
        &mut self,
        page: Page,
        root: Node,
        node: Node,
        styles: &crate::styles::StyleResolver,
    ) {
        // An unwrapped picture can extend above the paragraph without
        // changing the line that anchors it. Keep the signed displacement.
        if !matches!(self.y.reference, Reference::Paragraph)
            || (self.y.position < 0.0 && child_ns(node, WP_NS, "wrapNone").is_none())
        {
            return;
        }
        if let Some(height) = anchor_only_footer_line_height(root, node, styles) {
            self.y.position += page.height - page.footer - height;
            self.y.reference = Reference::Fixed;
        }
    }

    fn furniture(&self, page: Page, footer: bool, art: &str) -> String {
        let y = match self.y.reference {
            Reference::Paragraph if footer => {
                // Full-page / upward-offset footer backdrops anchor relative to
                // the footer paragraph top near the bottom margin rather than
                // subtracting the object's own full-page height.
                if self.y.position < 0.0 && self.height > 200.0 {
                    self.y.position + page.height - page.footer - 12.6
                } else {
                    self.y.position + page.height - page.footer - self.height
                }
            }
            Reference::Paragraph => self.y.position + page.header,
            _ => self.y.position,
        };
        format!(
            "#place(top + left, dx: {:.4}pt, dy: {y:.4}pt)[{art}]",
            self.x.position
        )
    }

    fn marker(&self, page: Page, run: &RPr, art: String, origin: Option<String>) -> String {
        let ascent =
            get_font_metrics(Some(&run.font), run.bold, run.italic).win_ascent_ratio * run.size_pt;
        let x = match self.x.reference {
            Reference::Column if page.columns > 1 => "1",
            Reference::Cell | Reference::Character => "2",
            _ => "0",
        };
        let origin = origin.map_or_else(String::new, |label| format!("origin: {label}, "));
        format!(
            "/*BACKDROP*/#metadata((z: {}, x: {:.4}pt, y: {:.4}pt, xr: {x}, yr: {}, \
             left: {:.4}pt, top: {:.4}pt, stride: {:.4}pt, cols: {}, ascent: {ascent:.4}pt, \
             {origin}art: [{art}])){LABEL}",
            self.z,
            self.x.position,
            self.y.position,
            matches!(self.y.reference, Reference::Paragraph),
            page.left,
            page.top,
            page.column_width() + page.gap,
            page.columns.max(1)
        )
    }
}

/// Zeroes the `ascent` field on backdrop metadata markers placed directly at
/// the top edge of a fixed-height empty block (no text baseline present).
pub(super) fn zero_ascent(marks: &str) -> String {
    if !marks.contains("ascent: ") {
        return marks.to_string();
    }
    let mut out = String::with_capacity(marks.len());
    let mut rest = marks;
    while let Some(pos) = rest.find("ascent: ") {
        out.push_str(&rest[..pos]);
        out.push_str("ascent: 0.0000pt");
        let after = &rest[pos + "ascent: ".len()..];
        if let Some(end) = after.find("pt") {
            rest = &after[end + 2..];
        } else {
            rest = after;
            break;
        }
    }
    out.push_str(rest);
    out
}

fn behind(node: Node) -> bool {
    is_ns(node, WP_NS, "anchor")
        && matches!(node.attribute("behindDoc"), Some("1" | "true"))
        && child_ns(node, WP_NS, "wrapNone").is_some()
}

fn is_hf_background(node: Node, page: Page) -> bool {
    if !is_ns(node, WP_NS, "anchor")
        || matches!(node.attribute("behindDoc"), Some("1" | "true"))
        || matches!(node.attribute("hidden"), Some("1" | "true"))
        || child_ns(node, WP_NS, "wrapNone").is_none()
        || !in_selected_alternate_content(node)
        || node.ancestors().any(|a| is_w(a, "tbl"))
    {
        return false;
    }
    let Some(anch) = Anchor::new(node, page, None) else {
        return false;
    };
    (anch.height > 200.0 || is_running_header_band(node, &anch, page))
        && drawing::graphic(node).is_some_and(drawing::has_backdrop_shape)
}

fn is_running_header_band(node: Node, anchor: &Anchor, page: Page) -> bool {
    let root = node.document().root_element();
    if !is_w(root, "hdr")
        || !root.children().find(|child| is_w(*child, "p") || is_w(*child, "tbl"))
            .is_some_and(|first| node.ancestors().find(|child| is_w(*child, "p")) == Some(first)
                && super::drawing_layout::is_anchor_only_paragraph(first))
    {
        return false;
    }
    if !matches!(anchor.x.reference, Reference::Fixed | Reference::Column)
        || root.descendants().any(|other| {
            other != node
                && (is_ns(other, WP_NS, "anchor") || is_w(other, "pict") || is_w(other, "tbl")
                    || (is_w(other, "p") && !super::drawing_layout::is_anchor_only_paragraph(other)))
                && in_selected_alternate_content(other)
        })
    {
        return false;
    }
    let y = if matches!(anchor.y.reference, Reference::Paragraph) {
        if child_ns(node, WP_NS, "positionV").and_then(|pos| pos.attribute("relativeFrom"))
            != Some("paragraph")
        {
            return false;
        }
        page.header + anchor.y.position
    } else {
        anchor.y.position
    };
    // A band across the text width and inside the top margin belongs to the
    // running story's page layer. It cannot cover body text in that layer.
    anchor.x.position <= page.left
        && anchor.x.position + anchor.width >= page.width - page.right
        && y + anchor.height > 0.0
        && y + anchor.height <= page.top
}

fn is_page_furniture_rule(node: Node, page: Page) -> bool {
    if !is_ns(node, WP_NS, "anchor")
        || matches!(node.attribute("hidden"), Some("1" | "true"))
        || child_ns(node, WP_NS, "wrapSquare").is_none()
        || !in_selected_alternate_content(node)
        || node.ancestors().any(|node| is_w(node, "tc") || is_w(node, "txbxContent"))
        || !["positionH", "positionV"].iter().all(|axis| {
            child_ns(node, WP_NS, axis).and_then(|pos| pos.attribute("relativeFrom")) == Some("page")
        })
    {
        return false;
    }
    let Some(anchor) = Anchor::new(node, page, None) else {
        return false;
    };
    if anchor.height > 2.0
        || anchor.width <= anchor.height
        || (anchor.y.position + anchor.height > page.top
            && anchor.y.position < page.height - page.bottom)
    {
        return false;
    }
    let Some(graphic) = drawing::graphic(node) else {
        return false;
    };
    let mut shapes = graphic.descendants().filter(|node| is_ns(*node, WPS_NS, "wsp"));
    let Some(shape) = shapes.next() else {
        return false;
    };
    if shapes.next().is_some() || desc_ns(graphic, W_NS, "txbxContent").is_some() {
        return false;
    }
    let Some(props) = child_ns(shape, WPS_NS, "spPr") else {
        return false;
    };
    let preset = child_ns(props, A_NS, "prstGeom").and_then(|geom| geom.attribute("prst"));
    let custom = child_ns(props, A_NS, "custGeom")
        .and_then(|geom| child_ns(geom, A_NS, "pathLst"))
        .and_then(|paths| paths.first_element_child())
        .is_some_and(|path| {
            let mut commands = path.children().filter(Node::is_element);
            commands.next().is_some_and(|node| is_ns(node, A_NS, "moveTo"))
                && commands.next().is_some_and(|node| is_ns(node, A_NS, "lnTo"))
                && commands.next().is_none()
                && path.next_sibling_element().is_none()
        });
    (custom || matches!(preset, Some("line" | "lineInv" | "straightConnector1")))
        && child_ns(props, A_NS, "ln").is_some_and(|line| child_ns(line, A_NS, "noFill").is_none())
}

pub(super) fn is_furniture_backdrop(node: Node, page: Page) -> bool {
    if is_hf_background(node, page) || is_page_furniture_rule(node, page) {
        return true;
    }
    if !behind(node) {
        return false;
    }
    let Some(graphic) = drawing::graphic(node) else {
        return false;
    };
    Anchor::new(node, page, None).is_some()
        && (drawing::has_backdrop_shape(graphic)
            || desc_ns(graphic, A_NS, "prstTxWarp")
                .is_some_and(|n| n.attribute("prst") == Some("textPlain")))
}

/// The drawings in a picture-only header paragraph share a column origin.
pub(super) fn header_anchors(
    compiler: &mut DocxToTypstCompiler,
    paragraph: Node,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    use super::is_w;
    let page = compiler.backdrop_page;
    let mut drawings = Vec::new();
    for run in paragraph.children().filter(|node| node.is_element() && !is_w(*node, "pPr")) {
        if !is_w(run, "r") {
            return None;
        }
        for element in run.children().filter(|node| node.is_element() && !is_w(*node, "rPr")) {
            let drawing = if is_ns(element, MC_NS, "AlternateContent") {
                let choice = alternate_content_branch(element)?;
                let mut elements = choice.children().filter(Node::is_element);
                let drawing = elements.next()?;
                if elements.next().is_some() {
                    return None;
                }
                drawing
            } else {
                element
            };
            if !is_w(drawing, "drawing") {
                return None;
            }
            let anchor = child_ns(drawing, WP_NS, "anchor")?;
            if matches!(anchor.attribute("behindDoc"), Some("1" | "true"))
                || matches!(anchor.attribute("hidden"), Some("1" | "true"))
                || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
                || !matches!(
                    child_ns(anchor, WP_NS, "positionH")?.attribute("relativeFrom"),
                    Some("column" | "margin")
                )
                || child_ns(anchor, WP_NS, "positionV")?.attribute("relativeFrom") != Some("paragraph")
            {
                return None;
            }
            let graphic = drawing::graphic(anchor).filter(|node| drawing::has_backdrop_shape(*node))?;
            drawings.push((Anchor::new(anchor, page, None)?, graphic));
        }
    }
    if drawings.len() < 2 {
        return None;
    }
    drawings.sort_by_key(|(anchor, _)| anchor.z);
    let mut overlays = String::new();
    for (anchor, graphic) in drawings {
        let art = art(compiler, graphic, &anchor, part, rels)?;
        let x = anchor.x.position - page.left;
        let y = anchor.y.position;
        let _ = write!(overlays, "#place(top + left, dx: {x:.3}pt, dy: {y:.3}pt)[{art}]");
    }
    Some(overlays)
}

fn behind_page_wrap_through(node: Node) -> bool {
    child_ns(node, WP_NS, "wrapThrough").is_some()
        && super::drawing_layout::body_page_anchored_behind_box(node)
        && desc_ns(node, W_NS, "txbxContent").is_none()
}

fn body_graphic<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    if !(behind(node) || behind_page_wrap_through(node)) {
        return None;
    }
    let graphic = drawing::graphic(node).filter(|n| drawing::has_backdrop_shape(*n))?;
    // Keep the existing paragraph placement for converted thin vector rules.
    let h = child_ns(node, WP_NS, "extent")?
        .attribute("cy")?
        .parse::<f64>()
        .ok()?
        / EMU;
    let relative = child_ns(node, WP_NS, "positionH").and_then(|n| n.attribute("relativeFrom"));
    let vector_rule = drawing::is_group(graphic)
        && h <= 4.0
        && matches!(relative, Some("column" | "margin"))
        && desc_ns(graphic, A_NS, "blip").is_none();
    (!vector_rule).then_some(graphic)
}

pub(super) fn has_body_anchors(body: Node) -> bool {
    body.descendants()
        .any(|node| {
            (body_graphic(node).is_some()
                || vml_page_textbox(node).is_some()
                || vml_page_picture(node).is_some_and(|(anchor, _)| anchor.z < 0))
                && in_selected_alternate_content(node)
        })
}

pub(super) fn paper_color(root: Node) -> Option<String> {
    let hex = attr_w(child_w(root, "background")?, "color")?;
    if hex.len() != 6
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        || hex.eq_ignore_ascii_case("FFFFFF")
    {
        return None;
    }
    Some(format!("fill: rgb(\"#{hex}\")"))
}

pub(super) fn body_layer(existing: String) -> String {
    let old = if existing == "none" {
        String::new()
    } else {
        format!("#({existing})")
    };
    format!(
        r#"[
{old}
#context {{
  let p = here().page()
  let overlays = query({LABEL}).filter(m => m.location().page() == p)
  for marker in overlays.sorted(key: m => m.value.z) {{
    let item = marker.value
    let pos = marker.location().position()
    let col = calc.clamp(calc.floor((pos.x - item.left) / item.stride), 0, item.cols - 1)
    let cell = item.at("origin", default: none)
    let x = item.x + if item.xr == 1 {{ col * item.stride }} else if item.xr == 2 {{
      let labels = if cell == none {{ () }} else {{ query(cell).filter(m => m.location().page() == p) }}
      if labels.len() == 0 {{ pos.x }} else {{ labels.first().location().position().x }}
    }} else {{ 0pt }}
    let y = item.y + if item.yr {{ calc.max(item.top, pos.y - item.ascent) }} else {{ 0pt }}
    place(top + left, dx: x, dy: y, item.art)
  }}
}}
]"#
    )
}

fn art(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    anchor: &Anchor,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    let filled = group_with_inherited_solid_fills(node, &compiler.styles.theme.colors);
    let normalized = filled
        .as_deref()
        .and_then(|xml| roxmltree::Document::parse(xml).ok());
    let node = normalized
        .as_ref()
        .and_then(|doc| doc.root_element().first_element_child())
        .unwrap_or(node);
    let svg = drawing::render_backdrop(
        node,
        part,
        rels,
        &compiler.parts,
        &compiler.styles.theme,
        anchor.width,
        anchor.height,
    )?;
    compiler.image_counter += 1;
    let path = format!("media/backdrop_{}.svg", compiler.image_counter);
    compiler
        .virtual_files
        .insert(path.clone(), svg.into_bytes());
    Some(format!(
        "#image(\"{path}\", width: {:.3}pt, height: {:.3}pt)",
        anchor.width, anchor.height
    ))
}

fn write_scoped_namespaces(out: &mut String, node: Node) -> std::fmt::Result {
    for namespace in node.namespaces() {
        out.push_str(" xmlns");
        if let Some(prefix) = namespace.name() {
            out.push(':');
            out.push_str(prefix);
        }
        write!(out, "=\"{}\"", crate::revisions::escape_xml(namespace.uri()))?;
    }
    Ok(())
}

fn inherited_solid_fill<'a, 'input>(fill: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    let mut group = fill.parent()?.parent()?.parent()?;
    while drawing::is_group(group) {
        let props = group.children().find(|n| n.is_element() && n.tag_name().name() == "grpSpPr")?;
        if let Some(solid) = child_ns(props, A_NS, "solidFill") {
            return Some(solid);
        }
        child_ns(props, A_NS, "grpFill")?;
        group = group.parent()?;
    }
    None
}

fn group_with_inherited_solid_fills(
    group: Node,
    colors: &HashMap<String, String>,
) -> Option<String> {
    if !drawing::is_group(group) {
        return None;
    }
    let source = group.document().input_text();
    let range = group.range();
    let mut from = range.start;
    let mut normalized = String::new();
    for fill in group.descendants().filter(|n| {
        is_ns(*n, A_NS, "grpFill") && n.parent().is_some_and(|p| p.tag_name().name() == "spPr")
    }) {
        let Some((color, alpha)) = inherited_solid_fill(fill)
            .and_then(|solid| crate::xml_util::resolve_drawing_color_rgba(solid, colors))
        else {
            continue;
        };
        let span = fill.range();
        normalized.push_str(source.get(from..span.start)?);
        write!(
            normalized,
            r#"<solidFill xmlns="{A_NS}"><srgbClr val="{}"><alpha val="{:.0}"/></srgbClr></solidFill>"#,
            color.strip_prefix('#')?,
            alpha * 100_000.0,
        ).ok()?;
        from = span.end;
    }
    if normalized.is_empty() {
        return None;
    }
    normalized.push_str(source.get(from..range.end)?);
    let mut wrapped = "<source".to_string();
    write_scoped_namespaces(&mut wrapped, group).ok()?;
    wrapped.push('>');
    wrapped.push_str(&normalized);
    wrapped.push_str("</source>");
    Some(wrapped)
}

pub(super) fn cell_origin_label(para: Node) -> String {
    format!("<dc-cell-origin-{}>", para.id().get())
}

fn inline_group_with_inherited_line_paint(
    group: Node,
    extent: Node,
    colors: &HashMap<String, String>,
) -> Option<String> {
    let source = group.document().input_text();
    let range = group.range();
    let mut from = range.start;
    let mut normalized = String::new();
    for shape in group.descendants().filter(|shape| {
        is_ns(*shape, WPS_NS, "wsp") && shape.parent().is_some_and(drawing::is_group)
    }) {
        let Some(props) = child_ns(shape, WPS_NS, "spPr") else {
            continue;
        };
        let preset = child_ns(props, A_NS, "prstGeom").and_then(|n| n.attribute("prst"));
        if !matches!(preset, Some("line" | "lineInv" | "straightConnector1")) {
            continue;
        }
        let Some(line) = child_ns(props, A_NS, "ln") else {
            continue;
        };
        if ["noFill", "solidFill", "gradFill", "pattFill"]
            .iter()
            .any(|name| child_ns(line, A_NS, name).is_some())
        {
            continue;
        }
        let brush = child_ns(shape, WPS_NS, "style")
            .and_then(|style| child_ns(style, A_NS, "lnRef"))
            .filter(|reference| {
                reference.attribute("idx").and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n > 0)
            });
        let Some(((color, alpha), first)) = brush
            .and_then(|reference| crate::xml_util::resolve_drawing_color_rgba(reference, colors))
            .zip(line.first_element_child())
        else {
            continue;
        };
        let start = first.range().start;
        normalized.push_str(source.get(from..start)?);
        write!(
            normalized,
            r#"<solidFill xmlns="{A_NS}"><srgbClr val="{}"><alpha val="{:.0}"/></srgbClr></solidFill>"#,
            color.strip_prefix('#')?,
            alpha * 100_000.0,
        ).ok()?;
        from = start;
    }
    if normalized.is_empty() {
        return None;
    }
    normalized.push_str(source.get(from..range.end)?);

    let cx = extent.attribute("cx")?.parse::<i64>().ok()?;
    let cy = extent.attribute("cy")?.parse::<i64>().ok()?;
    let mut inline = format!(
        r#"<drawing xmlns="{W_NS}"><inline xmlns="{WP_NS}"><extent cx="{cx}" cy="{cy}"/>
        <graphic xmlns="{A_NS}"><graphicData><source"#
    );
    write_scoped_namespaces(&mut inline, group).ok()?;
    inline.push('>');
    inline.push_str(&normalized);
    inline.push_str("</source></graphicData></graphic></inline></drawing>");
    Some(inline)
}

fn body_group_with_inherited_line_paint(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
    run: &RPr,
    paragraph: &super::PPr,
) -> Option<String> {
    use super::drawing_layout::body_paragraph_wrap_none;
    if compiler.cur_cols_num != 1
        || behind(node)
        || child_ns(node, WP_NS, "wrapNone").is_none()
        || child_ns(node, WP_NS, "positionV").and_then(|p| p.attribute("relativeFrom")) != Some("paragraph")
    {
        return None;
    }
    let group = drawing::graphic(node).filter(|group| is_ns(*group, WPG_NS, "wgp"))?;
    let extent = child_ns(node, WP_NS, "extent")?;
    let page = compiler.backdrop_page;
    let width = extent.attribute("cx")?.parse::<f64>().ok()? / EMU;
    let height = extent.attribute("cy")?.parse::<f64>().ok()? / EMU;
    if !(2.0..=page.width * 2.0).contains(&width) || !(1.0..=page.height * 2.0).contains(&height) {
        return None;
    }

    // A local line can specify arrowheads or a dash and inherit its brush
    // from the theme. Let the group renderer lay out the original layers
    // with that brush, then place them using the original paragraph anchor.
    let inline = inline_group_with_inherited_line_paint(group, extent, &compiler.styles.theme.colors)?;
    let source = roxmltree::Document::parse(&inline).ok()?;
    let content_width = page.column_width();
    let mirror = compiler.styles.settings.mirror_margins;
    body_paragraph_wrap_none(node, "", width, content_width, page.left, page.width, mirror)?;
    let art = compiler.render_drawing(
        source.root_element(), paragraph, content_width, page.text_height(), part, rels,
        false, false, false, run, &mut Vec::new(),
    );
    if art.is_empty() {
        return None;
    }
    body_paragraph_wrap_none(node, &art, width, content_width, page.left, page.width, mirror)
}

fn cell_textbox_group_space_before(group: Node, carrier: Node, paragraph: &super::PPr) -> f64 {
    if drawing::is_group(group)
        && carrier.prev_sibling_element().is_some_and(|node| is_w(node, "tbl"))
    {
        paragraph.space_before_pt.max(0.0)
    } else {
        0.0
    }
}

// Unwrapped pictures keep their DrawingML extent even in a narrow table column.
// A zero-sized placement allows the authored image to overhang the cell
// without imposing its width on the table grid.
fn oversized_cell_picture(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
    cell_width: f64,
) -> Option<String> {
    if matches!(node.attribute("hidden"), Some("1" | "true"))
        || matches!(node.attribute("layoutInCell"), Some("0" | "false"))
        || child_ns(node, WP_NS, "wrapNone").is_none()
    {
        return None;
    }
    let position_v = child_ns(node, WP_NS, "positionV")?;
    if !matches!(position_v.attribute("relativeFrom"), Some("paragraph" | "line")) {
        return None;
    }
    let picture = drawing::graphic(node).filter(|shape| is_ns(*shape, PIC_NS, "pic"))?;
    let anchor = Anchor::new(node, compiler.backdrop_page, Some(cell_width))?;
    if anchor.width <= cell_width || !matches!(anchor.x.reference, Reference::Cell) {
        return None;
    }
    let art = art(compiler, picture, &anchor, part, rels)?;
    let z = super::drawing_layout::anchor_z_prefix(node);
    let ascent = crate::tables::CELL_FLOAT_ASCENT;
    Some(format!(
        "/*PARA_FLOAT*/{z}#place(top + left, dx: {:.3}pt, dy: {:.3}pt{ascent})[{art}]",
        anchor.x.position, anchor.y.position,
    ))
}

fn body_cell_column_drawing(
    compiler: &mut DocxToTypstCompiler,
    anchor: Node,
    part: &str,
    rels: &HashMap<String, String>,
    run: &RPr,
    paragraph: &super::PPr,
    cell_width: f64,
) -> Option<String> {
    if behind(anchor)
        || matches!(anchor.attribute("hidden"), Some("1" | "true"))
        || matches!(anchor.attribute("layoutInCell"), Some("0" | "false" | "off"))
        || matches!(anchor.attribute("simplePos"), Some("1" | "true"))
        || child_ns(anchor, WP_NS, "wrapNone").is_none()
        || paragraph.bidi
        || !matches!(paragraph.align.as_str(), "left" | "start" | "both" | "")
    {
        return None;
    }
    let carrier = anchor.ancestors().find(|n| is_w(*n, "p"))?;
    if !carrier.parent().is_some_and(|n| is_w(n, "tc")) {
        return None;
    }
    let shape = drawing::graphic(anchor)?;
    let picture = is_ns(shape, PIC_NS, "pic");
    let group_space_before = if picture {
        if !super::drawing_layout::anchor_precedes_paragraph_content(carrier, anchor)
            || paragraph.num_id.is_some_and(|id| id > 0)
        {
            return None;
        }
        0.0
    } else {
        desc_ns(shape, W_NS, "txbxContent")?;
        if !super::drawing_layout::is_anchor_only_paragraph(carrier) {
            return None;
        }
        let space = cell_textbox_group_space_before(shape, carrier, paragraph);
        if space <= 0.05 && !is_ns(shape, WPS_NS, "wsp") {
            return None;
        }
        space
    };
    let x = child_ns(anchor, WP_NS, "positionH")?;
    let y = child_ns(anchor, WP_NS, "positionV")?;
    if x.attribute("relativeFrom") != Some("column")
        || y.attribute("relativeFrom") != Some("paragraph")
    {
        return None;
    }
    let authored_x = child_ns(x, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?
        as f64 / EMU;
    let width = child_ns(anchor, WP_NS, "extent")?.attribute("cx")?.parse::<f64>().ok()? / EMU;
    let indent = paragraph.ind_left_pt + paragraph.ind_first_pt - paragraph.ind_hanging_pt;
    if (indent <= 0.05 && group_space_before <= 0.05) || width <= 0.0 || !width.is_finite()
        || picture && (authored_x < 0.0 || authored_x + width > cell_width)
    {
        return None;
    }
    let authored_y = child_ns(y, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()?
        as f64 / EMU;

    // Detach the art from the inline fallback's baseline and first-line indent.
    // The paragraph float starts at the cell text edge and the paragraph top.
    let drawing = anchor.parent().filter(|node| is_w(*node, "drawing"))?;
    let mut xml = "<source".to_string();
    write_scoped_namespaces(&mut xml, drawing).ok()?;
    xml.push('>');
    xml.push_str(drawing.document().input_text().get(drawing.range())?);
    xml.push_str("</source>");
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let source = doc.root_element().first_element_child()?;
    let art = compiler.render_drawing(
        source, paragraph, cell_width, compiler.backdrop_page.text_height(), part, rels,
        true, false, false, run, &mut Vec::new(),
    );
    if group_space_before > 0.05 {
        // The nested grid ends at the paragraph's reference line. Keep the
        // paragraph's leading space in flow and lift only the floating group.
        let placement = art
            .strip_prefix("#box(width: 0pt, height: 0pt)[")?
            .strip_suffix(']')?;
        return Some(format!(
            "#box(width: 0pt, height: 0pt)[#place(top + left, dy: -{group_space_before:.3}pt)[{placement}]]"
        ));
    }
    let (_, shape) = art
        .strip_prefix("#box(width: 0pt, height: 0pt)[#place(top + left, ")?
        .strip_suffix("]]")?
        .split_once(")[")?;
    let z = super::drawing_layout::anchor_z_prefix(anchor);
    let ascent = crate::tables::CELL_FLOAT_ASCENT;
    Some(format!(
        "/*PARA_FLOAT*/{z}#place(top + left, dx: {authored_x:.3}pt, dy: {authored_y:.3}pt{ascent})[{shape}]"
    ))
}

/// A wrapped picture and a textbox in consecutive cell paragraphs can leave
/// no room for a line between them. Reserve the textbox's remaining band on
/// the blank picture paragraph, after the text above the two floats.
fn cell_wrap_band(picture: Node, page: Page, width: f64, line_width: f64) -> Option<(Anchor, f64)> {
    use super::drawing_layout::{is_anchor_only_paragraph, rectangular_wrap_clearance};

    let para = picture.ancestors().find(|node| is_w(*node, "p"))?;
    let cell = para.parent().filter(|node| is_w(*node, "tc"))?;
    let previous = para.prev_sibling_element().filter(|node| is_w(*node, "p"))?;
    if !is_anchor_only_paragraph(para) || is_anchor_only_paragraph(previous) {
        return None;
    }
    let frame = |node: Node| {
        if matches!(node.attribute("layoutInCell"), Some("0" | "false" | "off"))
            || matches!(node.attribute("behindDoc"), Some("1" | "true" | "on"))
            || matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
            || matches!(node.attribute("simplePos"), Some("1" | "true" | "on"))
            || child_ns(node, WP_NS, "positionH")?.attribute("relativeFrom") != Some("column")
            || child_ns(node, WP_NS, "positionV")?.attribute("relativeFrom") != Some("page")
        {
            return None;
        }
        let wrap = child_ns(node, WP_NS, "wrapThrough").or_else(|| child_ns(node, WP_NS, "wrapTight"))?;
        if wrap.attribute("wrapText") != Some("bothSides")
            || child_ns(wrap, WP_NS, "wrapPolygon")?.attribute("edited").is_some_and(|v| !matches!(v, "0" | "false" | "off"))
        {
            return None;
        }
        let frame = Anchor::new(node, page, Some(width))?;
        let clearance = |dist, edge| rectangular_wrap_clearance(node, wrap, dist, edge);
        let x = frame.x.position;
        let y = frame.y.position;
        let bounds = [
            x - clearance("distL", "l"),
            x + frame.width + clearance("distR", "r"),
            y - clearance("distT", "t"),
            y + frame.height + clearance("distB", "b"),
        ];
        Some((frame, bounds))
    };
    let (picture, [left, middle, top, bottom]) = frame(picture)?;
    let textbox = previous.descendants().find(|&node| {
        is_ns(node, WP_NS, "anchor")
            && in_selected_alternate_content(node)
            && drawing::graphic(node).is_some_and(|shape| {
                is_ns(shape, WPS_NS, "wsp") && desc_ns(shape, W_NS, "txbxContent").is_some()
            })
    })?;
    let (_, [start, right, tb_top, tb_bottom]) = frame(textbox)?;
    if left > line_width || start - middle > line_width || width - right > line_width
        || top >= tb_bottom || tb_top >= bottom || right <= middle
    {
        return None;
    }
    let end = tb_bottom.max(bottom);
    let row_height = cell.parent()
        .and_then(|row| child_w(row, "trPr"))
        .and_then(|props| child_w(props, "trHeight"));
    if row_height.is_some_and(|height| {
        attr_w(height, "hRule") == Some("exact")
            || attr_w(height, "val").and_then(|val| val.parse::<f64>().ok())
                .is_some_and(|twips| twips / 20.0 >= end)
    }) {
        return None;
    }
    Some((picture, end))
}

fn cell_wrapped_picture_clearance(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
    paragraph: &super::PPr,
    width: f64,
) -> Option<String> {
    let picture = drawing::graphic(node).filter(|&graphic| is_ns(graphic, PIC_NS, "pic"))?;
    let blip = child_ns(child_ns(picture, PIC_NS, "blipFill")?, A_NS, "blip")?;
    if paragraph.bidi
        || desc_ns(picture, A_NS, "srcRect").is_some_and(|rect| PictureCrop::insets(rect) != Some([0; 4]))
        || desc_ns(picture, A_NS, "xfrm").is_some_and(|transform| {
            ["rot", "flipH", "flipV"].into_iter().any(|key| {
                !matches!(transform.attribute(key), None | Some("0" | "false"))
            })
        })
    {
        return None;
    }
    let mark = paragraph.p_mark_rpr.as_ref().unwrap_or(&paragraph.rpr);
    let (anchor, end) = cell_wrap_band(node, compiler.backdrop_page, width, mark.size_pt)?;
    let part_path = resolve_zip_target(part, rels.get(attr_ns(blip, R_NS, "embed")?)?);
    let path = compiler.extract_image_with_crop(&part_path, None)?;
    let artwork = format!("#image(\"{path}\", width: {:.2}pt, height: {:.2}pt)", anchor.width, anchor.height);
    let placed = compiler.cell_page_anchor_place(node, anchor.x.position, anchor.y.position, &artwork)?;
    let cell = node.ancestors().find(|n| is_w(*n, "tc"))?.id().get();
    let top = compiler.hf_margin_top;
    Some(format!(
        "{placed}#box(width: 0pt, baseline: 100%)[#context {{ \
         let p = here().position(); let cs = query(<dc-cell-top-{cell}>); \
         let y = if cs.len() > 0 and cs.first().location().page() == p.page \
         {{ cs.first().location().position().y }} else {{ {top:.2}pt }}; \
         box(height: calc.max(0pt, y + {end:.3}pt - p.y)) }}]"
    ))
}

fn floating_table_continuation_cell<'a, 'input>(
    node: Node<'a, 'input>,
) -> Option<(Node<'a, 'input>, Node<'a, 'input>, f64)> {
    let cell = node.ancestors().find(|ancestor| is_w(*ancestor, "tc"))?;
    let row = cell.parent().filter(|parent| is_w(*parent, "tr"))?;
    let table = row.parent().filter(|parent| is_w(*parent, "tbl"))?;
    let props = child_w(table, "tblPr")?;
    let position = child_w(props, "tblpPr")?;
    let first_cell = child_w(child_w(table, "tr")?, "tc")?;
    let cell_props = child_w(cell, "tcPr")?;
    if first_cell == cell
        || attr_w(position, "vertAnchor") != Some("page")
        || table.ancestors().skip(1).any(|ancestor| is_w(ancestor, "tc"))
        || child_w(props, "tblStyle").is_some()
        || child_w(props, "tblCellSpacing").is_some()
        || child_w(cell_props, "tcBorders").is_some()
        || child_w(cell_props, "tcMar").is_some()
        || child_w(cell_props, "vAlign").is_some_and(|align| attr_w(align, "val") != Some("top"))
        || child_w(props, "tblCellMar").and_then(|margins| child_w(margins, "top")).is_some()
    {
        return None;
    }
    let border = child_w(child_w(props, "tblBorders")?, "top")?;
    if attr_w(border, "val") != Some("single") {
        return None;
    }
    let thickness = attr_w(border, "sz")?.parse::<u16>().ok()? as f64 / 8.0;
    Some((first_cell, cell, thickness))
}

/// Keep the anchor line of a wrapped vertical rule at its cell-relative offset.
pub(super) fn continuation_cell_vertical_rule(
    node: Node,
    art: &str,
    line_height: f64,
    top: f64,
) -> Option<String> {
    if matches!(node.attribute("layoutInCell"), Some("0" | "false" | "off"))
        || matches!(node.attribute("behindDoc"), Some("1" | "true" | "on"))
        || matches!(node.attribute("simplePos"), Some("1" | "true" | "on"))
        || matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
        || child_ns(node, WP_NS, "wrapThrough").is_none()
        || !node.ancestors().find(|p| is_w(*p, "p"))
            .is_some_and(super::drawing_layout::is_anchor_only_paragraph)
    {
        return None;
    }
    let (first, cell, border) = floating_table_continuation_cell(node)?;
    let offset = |axis, origin| {
        let pos = child_ns(node, WP_NS, axis)?;
        (pos.attribute("relativeFrom") == Some(origin)).then_some(())?;
        Some(child_ns(pos, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()? as f64 / EMU)
    };
    let x = offset("positionH", "column")?;
    let y = offset("positionV", "page")?;
    let first = first.id().get();
    let cell = cell.id().get();
    Some(format!(
        "#box(width: 0pt, baseline: 100%)[#context {{ let p = here().position(); \
         let cs = query(<dc-cell-top-{cell}>); let ts = query(<dc-cell-top-{first}>); \
         let on-page = cs.len() > 0 and cs.first().location().page() == p.page; \
         let continuation = ts.len() > 0 and ts.first().location().page() < p.page; \
         let cy = if on-page {{ cs.first().location().position().y }} else {{ {top:.3}pt }}; \
         let cx = if cs.len() > 0 {{ cs.first().location().position().x }} else {{ p.x }}; \
         let origin = if continuation and (not on-page or calc.abs(cy - {top:.3}pt) <= {border:.3}pt) \
             {{ {top:.3}pt + {border:.3}pt }} else {{ cy }}; \
         let dy = origin + {y:.3}pt - p.y; \
         let advance = if dy > 0pt and dy <= 10 * {line_height:.3}pt {{ dy }} else {{ 0pt }}; \
         box(height: advance + {line_height:.3}pt)[#place(top + left, dx: cx + {x:.3}pt - p.x, dy: dy)[{art}]] }}]"
    ))
}

/// A rectangular tight wrap at the start of a floating cell can leave text
/// room on the right. Resolve the exclusion from the same origin as the art.
fn opening_cell_picture_exclusion(
    node: Node,
    cell_width: f64,
    (x, y): (f64, f64),
    (width, height): (f64, f64),
) -> Option<(u32, f64, f64, f64)> {
    let para = node.ancestors().find(|ancestor| is_w(*ancestor, "p"))?;
    let cell = para.parent().filter(|parent| is_w(*parent, "tc"))?;
    let row = cell.parent().filter(|parent| is_w(*parent, "tr"))?;
    let table = row.parent().filter(|parent| is_w(*parent, "tbl"))?;
    let position = child_w(child_w(table, "tblPr")?, "tblpPr")?;
    if attr_w(position, "vertAnchor") != Some("page")
        || child_w(table, "tr") != Some(row)
        || child_w(row, "tc") != Some(cell)
        || cell.next_sibling_element().is_some()
        || child_w(cell, "p") != Some(para)
        || !super::drawing_layout::is_anchor_only_paragraph(para)
        || para.descendants().filter(|&drawing| {
            is_ns(drawing, WP_NS, "anchor") && in_selected_alternate_content(drawing)
        }).count() != 1
        || table.ancestors().skip(1).any(|ancestor| is_w(ancestor, "tc"))
    {
        return None;
    }

    let wrap = child_ns(node, WP_NS, "wrapTight")?;
    let [left, top, right, bottom] = super::drawing_layout::rectangular_picture_contour(wrap)?;
    let distance = |name| {
        wrap.attribute(name)
            .or_else(|| node.attribute(name))
            .and_then(|value| value.parse::<u32>().ok())
            .map_or(0.0, |value| f64::from(value) / EMU)
    };
    let inset = x + right * width + distance("distR");
    if !matches!(wrap.attribute("wrapText"), Some("bothSides" | "right" | "largest"))
        || x + left * width - distance("distL") > 0.0
        || inset <= 0.0
        || cell_width - inset < 72.0
    {
        return None;
    }
    let start = y + top * height - distance("distT");
    let end = y + bottom * height + distance("distB");
    Some((cell.id().get(), start, end, inset))
}

/// A wrapped picture in a page-positioned table uses the cell text edge.
/// On a continuation page the first row starts at the page's text margin.
fn cell_page_wrapped_picture(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
    cell_width: Option<f64>,
) -> Option<String> {
    if matches!(node.attribute("layoutInCell"), Some("0" | "false" | "off"))
        || matches!(node.attribute("simplePos"), Some("1" | "true" | "on"))
        || matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
        || !["wrapSquare", "wrapTight", "wrapThrough"]
            .iter().any(|name| child_ns(node, WP_NS, name).is_some())
    {
        return None;
    }
    let offset = |axis, origin| {
        let pos = child_ns(node, WP_NS, axis)?;
        (pos.attribute("relativeFrom") == Some(origin)).then_some(())?;
        Some(child_ns(pos, WP_NS, "posOffset")?.text()?.trim().parse::<i64>().ok()? as f64 / EMU)
    };
    let x = offset("positionH", "column")?;
    let y = offset("positionV", "page")?;
    let extent = child_ns(node, WP_NS, "extent")?;
    let width = extent.attribute("cx")?.parse::<u64>().ok()? as f64 / EMU;
    let height = extent.attribute("cy")?.parse::<u64>().ok()? as f64 / EMU;
    if width == 0.0 || height == 0.0 {
        return None;
    }
    let continuation = floating_table_continuation_cell(node);
    let opening = cell_width
        .filter(|_| continuation.is_none())
        .and_then(|width_in_cell| {
            opening_cell_picture_exclusion(node, width_in_cell, (x, y), (width, height))
        });
    if continuation.is_none() && opening.is_none() {
        return None;
    }
    let pic = drawing::graphic(node).filter(|picture| is_ns(*picture, PIC_NS, "pic"))?;
    if desc_ns(pic, A_NS, "xfrm").is_some_and(|transform| {
        ["rot", "flipH", "flipV"].iter().any(|key| transform.attribute(*key).is_some())
    }) || desc_ns(pic, A_NS, "srcRect").is_some_and(|rect| PictureCrop::insets(rect) != Some([0; 4])) {
        return None;
    }
    let blip = child_ns(child_ns(pic, PIC_NS, "blipFill")?, A_NS, "blip")?;
    let target = resolve_zip_target(part, rels.get(attr_ns(blip, R_NS, "embed")?)?);
    if !matches!(
        image::guess_format(compiler.parts.get(&target)?).ok()?,
        image::ImageFormat::Png | image::ImageFormat::Jpeg
    ) {
        return None;
    }
    let path = compiler.extract_image_with_crop(&target, None)?;
    let art = format!("#image(\"{path}\", width: {width:.2}pt, height: {height:.2}pt)");
    if let Some((cell, start, end, inset)) = opening {
        let placed = compiler.cell_page_anchor_place(node, x, y, &art)?;
        return Some(format!(
            r#"/*PARA_FLOAT*/#context {{
                let p = here().position();
                let origins = query(<dc-cell-top-{cell}>);
                if origins.len() > 0 and origins.first().location().page() == p.page {{
                    let dy = origins.first().location().position().y - p.y;
                    let coord = v => str(calc.round((dy + v) / 1pt, digits: 3)).replace("\u{{2212}}", "-");
                    metadata("dc-float-excl:L:" + coord({start:.3}pt) + ":" + coord({end:.3}pt) + ":{inset:.3}:0")
                }}
            }}
            #place(left)[{placed}]"#
        ));
    }
    let (first, cell, border) = continuation?;
    Some(place_cell_continuation_picture(
        &art, first.id().get(), cell.id().get(), (x, y), compiler.hf_margin_top, border,
    ))
}

fn place_cell_continuation_picture(
    art: &str,
    first: u32,
    cell: u32,
    (x, y): (f64, f64),
    top: f64,
    border: f64,
) -> String {
    format!(
        "#box(width: 0pt, height: 0pt)[#context {{ let p = here().position(); \
         let cs = query(<dc-cell-top-{cell}>); let ts = query(<dc-cell-top-{first}>); \
         let visible = cs.len() > 0 and cs.first().location().page() == p.page; \
         let cx = if cs.len() > 0 {{ cs.first().location().position().x }} else {{ p.x }}; \
         let cy = if visible {{ cs.first().location().position().y }} else {{ {top:.2}pt }}; \
         let page-top = if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}; \
         let page-top = if type(page-top) == relative {{ page-top.length }} else {{ page-top }}; \
         let continuation = ts.len() > 0 and ts.first().location().page() < p.page; \
         let origin = if continuation and (not visible or calc.abs(cy - page-top) <= {border:.3}pt) \
         {{ {top:.3}pt + {border:.3}pt }} else {{ cy }}; \
         place(top + left, dx: cx + {x:.2}pt - p.x, dy: origin + {y:.2}pt - p.y)[{art}] }}]"
    )
}

/// A page-wide background attached to the opening table starts at the
/// cell's content edge. An inline picture or vertical centering can move
/// the first baseline far below that edge without moving the background.
fn opening_cell_backdrop_y(node: Node, anchor: &Anchor, page: Page) -> Option<f64> {
    if !matches!(anchor.x.reference, Reference::Cell)
        || !matches!(anchor.y.reference, Reference::Paragraph)
        || anchor.width < page.text_width()
        || anchor.y.position >= 0.0
        || !behind(node)
        || child_ns(node, WP_NS, "positionH")?.attribute("relativeFrom")? != "column"
        || child_ns(node, WP_NS, "positionV")?.attribute("relativeFrom")? != "paragraph"
    {
        return None;
    }
    let para = node.ancestors().find(|n| is_w(*n, "p"))?;
    let cell = para.parent().filter(|n| is_w(*n, "tc"))?;
    let row = cell.parent().filter(|n| is_w(*n, "tr"))?;
    let table = row.parent().filter(|n| is_w(*n, "tbl"))?;
    let body = table.parent().filter(|n| is_w(*n, "body"))?;
    let props = child_w(table, "tblPr");
    if body.first_element_child()? != table || child_w(table, "tr")? != row
        || child_w(row, "tc")? != cell
        || cell.children().find(|n| is_w(*n, "p") || is_w(*n, "tbl"))? != para
        || !super::drawing_layout::anchor_precedes_paragraph_content(para, node)
        || props.is_some_and(|p| child_w(p, "tblpPr").is_some() || child_w(p, "tblCellSpacing").is_some())
    {
        return None;
    }
    let top = |parent, name| child_w(child_w(parent, name)?, "top");
    let edge = |cell_name, table_name| {
        child_w(cell, "tcPr").and_then(|p| top(p, cell_name))
            .or_else(|| props.and_then(|p| top(p, table_name)))
    };
    let padding = edge("tcMar", "tblCellMar")
        .and_then(|n| attr_w(n, "w")?.parse::<u32>().ok()).unwrap_or(0) as f64 / 20.0;
    let border = edge("tcBorders", "tblBorders")
        .filter(|n| !matches!(attr_w(*n, "val"), None | Some("none" | "nil")))
        .and_then(|n| attr_w(n, "sz")?.parse::<u16>().ok()).unwrap_or(0) as f64 / 8.0;
    let y = page.top + padding + border + anchor.y.position;
    // A collapsed border straddles the cell edge. Test against the start
    // of its stroke, allowing one twip for conversion of drawing units.
    (y - border / 2.0 <= 0.05 && y + anchor.height > page.top).then_some(y)
}

pub(super) fn body_marker(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
    run: &RPr,
    paragraph: &super::PPr,
    cell_width: Option<f64>,
) -> Option<String> {
    let page = compiler.backdrop_page;
    let Some(drawing) = body_graphic(node) else {
        if let Some(width) = cell_width {
            return cell_wrapped_picture_clearance(compiler, node, part, rels, paragraph, width)
                .or_else(|| cell_page_wrapped_picture(
                    compiler, node, part, rels, (!paragraph.bidi).then_some(width),
                ))
                .or_else(|| body_cell_column_drawing(compiler, node, part, rels, run, paragraph, width))
                .or_else(|| oversized_cell_picture(compiler, node, part, rels, width));
        }
        if part == "word/document.xml" {
            if compiler.cur_cols_num == 1 && !paragraph.bidi
                && let Some(rule) = body_anchored_horizontal_rule(compiler, node, paragraph)
            {
                return Some(rule);
            }
            if let Some(group) = body_group_with_inherited_line_paint(
                compiler, node, part, rels, run, paragraph,
            ) {
                return Some(group);
            }
            if let Some(rule) = body_page_margin_grouped_rule(compiler, node) {
                return Some(rule);
            }
            if let Some(shape) = body_multicolumn_page_shape(compiler, node, part, rels) {
                return Some(shape);
            }
            if cell_width.is_none()
                && let Some(picture) = isolated_page_picture(compiler, node, part, rels)
            {
                return Some(picture);
            }
            return top_bottom_cover_picture(compiler, node, part, rels)
                .or_else(|| compact_margin_square_picture(compiler, node, part, rels))
                .or_else(|| stretched_wrapped_picture(compiler, node, part, rels, paragraph))
                .or_else(|| body_paragraph_picture_anchor(compiler, node, part, rels, paragraph));
        }
        return None;
    };
    let layout_in_cell = !matches!(node.attribute("layoutInCell"), Some("0" | "false" | "off"));
    let local_width = cell_width.filter(|_| layout_in_cell);
    let mut anch = Anchor::new(node, page, local_width)?;
    // A column-relative anchor in a table uses the cell's text origin.
    // Preserve the existing page-relative furniture path for its own axes.
    if cell_width.is_some()
        && !matches!(anch.x.reference, Reference::Cell)
        && (!(matches!(anch.x.reference, Reference::Fixed)
            && matches!(anch.y.reference, Reference::Fixed))
            || (!matches!(node.attribute("layoutInCell"), Some("0" | "false"))
                && (anch.width < page.text_width() * 0.9
                    || anch.height < page.text_height() * 0.8)))
    {
        return None;
    }
    let mut origin = None;
    if matches!(anch.x.reference, Reference::Cell) {
        if !paragraph.bidi && matches!(paragraph.align.as_str(), "center" | "right" | "end") {
            origin = node.ancestors().find(|para| is_w(*para, "p")).map(cell_origin_label);
        }
        if !paragraph.bidi && matches!(paragraph.align.as_str(), "left" | "start" | "both" | "") {
            // The marker is on the first text line, past the paragraph indent.
            anch.x.position -= (paragraph.ind_left_pt + paragraph.ind_first_pt
                - paragraph.ind_hanging_pt).max(0.0);
        }
        if let Some(y) = opening_cell_backdrop_y(node, &anch, page) {
            anch.y = Axis { reference: Reference::Fixed, position: y };
        } else if matches!(anch.y.reference, Reference::Paragraph) {
            anch.y.position -= paragraph.space_before_pt;
        }
    }
    Some(anch.marker(page, run, art(compiler, drawing, &anch, part, rels)?, origin))
}


/// In a multicolumn section a paragraph-relative shape can still be aligned
/// horizontally to the sheet or its margins. Its width may span several columns.
fn body_multicolumn_page_shape(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    use super::drawing_layout::body_paragraph_wrap_none;

    if compiler.cur_cols_num <= 1
        || matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
        || !matches!(child_ns(node, WP_NS, "positionH")?.attribute("relativeFrom"), Some("page" | "margin"))
        || child_ns(node, WP_NS, "positionV")?.attribute("relativeFrom") != Some("paragraph")
        || child_ns(node, WP_NS, "wrapNone").is_none()
    {
        return None;
    }
    let graphic = drawing::graphic(node).filter(|&graphic| {
        is_ns(graphic, WPS_NS, "wsp")
            && desc_ns(graphic, W_NS, "txbxContent").is_none()
            && drawing::has_backdrop_shape(graphic)
    })?;
    let page = compiler.backdrop_page;
    let frame = Anchor::new(node, page, None)?;
    let mirror = compiler.styles.settings.mirror_margins;
    let place = |art| {
        body_paragraph_wrap_none(node, art, frame.width, page.column_width(), page.left, page.width, mirror)
    };
    place("")?;
    place(&art(compiler, graphic, &frame, part, rels)?)
}

fn body_page_margin_grouped_rule(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
) -> Option<String> {
    if compiler.cur_cols_num != 1
        || matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
        || matches!(node.attribute("simplePos"), Some("1" | "true" | "on"))
        || !["positionH", "positionV"].into_iter().all(|axis| {
            child_ns(node, WP_NS, axis).and_then(|pos| pos.attribute("relativeFrom")) == Some("page")
        })
    {
        return None;
    }
    let wrap = child_ns(node, WP_NS, "wrapSquare")?;
    let page = compiler.backdrop_page;
    let anchor = Anchor::new(node, page, None)?;
    let wrap_clearance = |distance, effect| {
        let emu = |n: Node, name| n.attribute(name)?.parse::<u32>().ok();
        let gap = emu(wrap, distance).or_else(|| emu(node, distance)).unwrap_or(0);
        let effect = child_ns(wrap, WP_NS, "effectExtent")
            .or_else(|| child_ns(node, WP_NS, "effectExtent"))
            .and_then(|n| emu(n, effect))
            .unwrap_or(0);
        (f64::from(gap) + f64::from(effect)) / EMU
    };
    if anchor.y.position + anchor.height + wrap_clearance("distB", "b") > page.top
        && anchor.y.position - wrap_clearance("distT", "t") < page.height - page.bottom
    {
        return None;
    }
    let group = drawing::graphic(node).filter(|n| is_ns(*n, WPG_NS, "wgp"))?;
    let (path, svg, art) = grouped_rule_image(compiler, group, &anchor)?;
    let placed = compiler.page_aligned_anchor_float(
        node, anchor.width, anchor.height, page.text_width(), &art,
    )?;
    compiler.image_counter += 1;
    compiler.virtual_files.insert(path, svg.into_bytes());
    Some(placed)
}

fn grouped_rule_image(
    compiler: &DocxToTypstCompiler,
    group: Node,
    anchor: &Anchor,
) -> Option<(String, String, String)> {
    let (svg, padding) = drawing::render_grouped_rules(
        group, &compiler.styles.theme, anchor.width, anchor.height, &compiler.parts,
    )?;
    let path = format!("media/wpg_{}.svg", compiler.image_counter + 1);
    let width = anchor.width + 2.0 * padding;
    let height = anchor.height + 2.0 * padding;
    let art = format!(
        "#place(top + left, dx: -{padding:.3}pt, dy: -{padding:.3}pt)[\
         #image(\"{path}\", width: {width:.3}pt, height: {height:.3}pt, fit: \"stretch\")]"
    );
    Some((path, svg, art))
}

fn running_page_grouped_rule(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    footer: bool,
) -> Option<(i64, String)> {
    if !is_ns(node, WP_NS, "anchor")
        || matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
        || !super::drawing_layout::page_relative_running_picture(node)
        || child_ns(node, WP_NS, "wrapSquare").is_none()
        || node.ancestors().any(|parent| is_w(parent, "tc") || is_w(parent, "txbxContent"))
        || desc_ns(node, W_NS, "txbxContent").is_some()
    {
        return None;
    }
    let group = drawing::graphic(node).filter(|n| is_ns(*n, WPG_NS, "wgp"))?;
    let page = compiler.backdrop_page;
    let anchor = Anchor::new(node, page, None)?;
    let (path, svg, art) = grouped_rule_image(compiler, group, &anchor)?;
    compiler.image_counter += 1;
    compiler.virtual_files.insert(path, svg.into_bytes());
    Some((anchor.z, anchor.furniture(page, footer, &art)))
}
/// Handles thin body-level anchored horizontal rules (`wps:wsp` without text)
/// before the inline line fallback can either:
/// 1) collapse an anchor paragraph's line height for `wp:wrapTopAndBottom`, or
/// 2) displace a margin/column-anchored `wp:wrapNone` rule inside a centered or
///    right-aligned paragraph.
fn body_anchored_horizontal_rule(
    compiler: &mut DocxToTypstCompiler,
    anc: Node,
    paragraph: &super::PPr,
) -> Option<String> {
    if matches!(anc.attribute("simplePos"), Some("1" | "true"))
        || matches!(anc.attribute("hidden"), Some("1" | "true"))
    {
        return None;
    }
    let para = anc.ancestors().find(|n| is_w(*n, "p"))?;
    if !para.parent().is_some_and(|b| is_w(b, "body")) {
        return None;
    }
    if desc_ns(anc, WPG_NS, "wgp").is_some() {
        return None;
    }
    let wsp = desc_ns(anc, WPS_NS, "wsp")?;
    if desc_ns(wsp, W_NS, "txbxContent").is_some() {
        return None;
    }
    let ext = child_ns(anc, WP_NS, "extent")?;
    let w_pt = ext.attribute("cx")?.parse::<f64>().ok()? / EMU;
    let h_pt = ext.attribute("cy")?.parse::<f64>().ok()? / EMU;
    let page = compiler.backdrop_page;
    let col_w = page.text_width();
    if w_pt < col_w * 0.5 || w_pt > page.width + 72.0 {
        return None;
    }
    let top_bottom = child_ns(anc, WP_NS, "wrapTopAndBottom");
    let is_wn = child_ns(anc, WP_NS, "wrapNone").is_some();
    let sp_pr = child_ns(wsp, WPS_NS, "spPr");
    let prst = sp_pr
        .and_then(|s| child_ns(s, A_NS, "prstGeom"))
        .and_then(|g| g.attribute("prst"))
        .unwrap_or("");
    let centered_or_right = matches!(paragraph.align.as_str(), "center" | "right" | "end");
    let take_tb = top_bottom.filter(|_| h_pt < 2.0);
    let take_wn = is_wn
        && centered_or_right
        && h_pt < 4.0
        && (prst.contains("line") || prst.contains("Connector"));
    if take_tb.is_none() && !take_wn {
        return None;
    }

    let pos_v = child_ns(anc, WP_NS, "positionV")?;
    if pos_v.attribute("relativeFrom") != Some("paragraph") {
        return None;
    }
    let dy = if let Some(off) = child_ns(pos_v, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        off as f64 / EMU
    } else if matches!(
        child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim),
        Some("top")
    ) {
        0.0
    } else {
        return None;
    };
    if !(-36.0..=72.0).contains(&dy) {
        return None;
    }

    let pos_h = child_ns(anc, WP_NS, "positionH")?;
    let rel_h = pos_h.attribute("relativeFrom")?;
    let (origin_x, ref_w) = match rel_h {
        "column" | "margin" => (0.0, col_w),
        "page" => (-page.left, page.width),
        _ => return None,
    };
    let dx = if let Some(off) = child_ns(pos_h, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        origin_x + off as f64 / EMU
    } else {
        match child_ns(pos_h, WP_NS, "align")?.text()?.trim() {
            "left" => origin_x,
            "center" => origin_x + (ref_w - w_pt) * 0.5,
            "right" => origin_x + ref_w - w_pt,
            _ => return None,
        }
    };

    let ln = sp_pr.and_then(|s| child_ns(s, A_NS, "ln"));
    if ln.is_some_and(|l| child_ns(l, A_NS, "noFill").is_some()) {
        return None;
    }
    let colors = &compiler.styles.theme.colors;
    let stroke_color = ln
        .and_then(|l| child_ns(l, A_NS, "solidFill"))
        .and_then(|sf| crate::xml_util::resolve_drawing_color(sf, colors))
        .or_else(|| {
            child_ns(wsp, WPS_NS, "style")
                .and_then(|st| child_ns(st, A_NS, "lnRef"))
                .and_then(|lr| crate::xml_util::resolve_drawing_color(lr, colors))
        })?;
    let sw = ln
        .and_then(|l| l.attribute("w"))
        .and_then(|v| v.parse::<f64>().ok())
        .map_or(0.75, |emu| emu / EMU)
        .max(0.5);
    let dash = ln
        .and_then(|l| child_ns(l, A_NS, "prstDash"))
        .and_then(|d| d.attribute("val"))
        .and_then(|v| match v {
            "dash" | "sysDash" | "lgDash" => Some("dashed"),
            "dot" | "sysDot" => Some("dotted"),
            "dashDot" | "lgDashDot" => Some("dash-dotted"),
            _ => None,
        });
    let stroke_expr = if let Some(d) = dash {
        format!("(paint: rgb(\"{stroke_color}\"), thickness: {sw:.2}pt, dash: \"{d}\")")
    } else {
        format!("{sw:.2}pt + rgb(\"{stroke_color}\")")
    };
    let len = w_pt.min(col_w.max(w_pt)).max(2.0);
    let line_expr = format!("#line(length: {len:.2}pt, stroke: {stroke_expr})");
    if let Some(wrap) = take_tb {
        let has_non_ws_text = para.descendants().any(|n| {
            is_w(n, "t")
                && !n.ancestors().any(|a| is_w(a, "txbxContent"))
                && n.text().is_some_and(|t| !t.trim().is_empty())
        });
        // An anchor-only / whitespace-only paragraph already contributes its own
        // paragraph-mark line height; emitting a top/bottom exclusion band inside
        // the first line (`dy <= 12pt`) would push the empty mark down below the
        // rule and double-count vertical space. Emit `dc-float-excl:TB` only when
        // the paragraph has real text or the rule sits below the first line.
        if has_non_ws_text || dy > 12.0 {
            use super::drawing_layout::rectangular_wrap_clearance;
            let top = rectangular_wrap_clearance(anc, wrap, "distT", "t");
            let bottom = rectangular_wrap_clearance(anc, wrap, "distB", "b");
            let start = (dy - top).max(0.0);
            let end = (dy + h_pt.max(sw) + bottom + 1.5).max(start + 1.0);
            compiler.has_float_exclusions = true;
            Some(format!(
                "/*PARA_FLOAT*/#metadata(\"dc-float-excl:TB:{start:.3}:{end:.3}:0.000:0.000\")\n\
                 #place(left, dx: {dx:.2}pt, dy: {dy:.2}pt)[{line_expr}]"
            ))
        } else {
            Some(format!(
                "/*PARA_FLOAT*/#place(left, dx: {dx:.2}pt, dy: {dy:.2}pt)[{line_expr}]"
            ))
        }
    } else {
        Some(format!(
            "/*PARA_FLOAT*/#place(left, dx: {dx:.2}pt, dy: {dy:.2}pt)[{line_expr}]"
        ))
    }
}

fn page_picture_carrier_items<'a, 'input>(
    para: Node<'a, 'input>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    para.children().filter(|item| is_w(*item, "r")).flat_map(|run| {
        run.children().filter(|item| {
            item.is_element() && !is_w(*item, "rPr") && !is_w(*item, "lastRenderedPageBreak")
        })
    })
}

fn isolated_page_picture_frame<'a, 'input>(
    node: Node<'a, 'input>, page: Page,
) -> Option<(Node<'a, 'input>, Anchor, f64)> {
    if matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
        || !["wrapSquare", "wrapTight", "wrapThrough", "wrapTopAndBottom"]
            .iter().any(|tag| child_ns(node, WP_NS, tag).is_some())
    {
        return None;
    }
    let is_page_break = |element: Node| {
        is_w(element, "br") && attr_w(element, "type") == Some("page")
    };
    let para = node.ancestors().find(|element| is_w(*element, "p"))?;
    if !para.parent().is_some_and(|element| is_w(element, "body")) {
        return None;
    }
    let drawing = node.parent()?;
    let mut items = page_picture_carrier_items(para);
    let first = items.next()?;
    let starts_page = if is_page_break(first) {
        items.next() == Some(drawing)
    } else {
        first == drawing && para.prev_sibling_element().is_some_and(|prev| {
            is_w(prev, "p") && page_picture_carrier_items(prev).last().is_some_and(is_page_break)
        })
    };
    if !starts_page || !items.next().is_some_and(is_page_break) || items.next().is_some() {
        return None;
    }

    let picture = drawing::graphic(node).filter(|element| is_ns(*element, PIC_NS, "pic"))?;
    let transform = child_ns(child_ns(picture, PIC_NS, "spPr")?, A_NS, "xfrm")?;
    let rotation = transform.attribute("rot")?.parse::<i64>().ok()?.rem_euclid(21_600_000);
    if !matches!(rotation, 5_400_000 | 16_200_000)
        || ["flipH", "flipV"].iter().any(|axis| {
            matches!(transform.attribute(*axis), Some("1" | "true" | "on"))
        })
    {
        return None;
    }
    let mut frame = Anchor::new(node, page, None)?;
    if !matches!(frame.x.reference, Reference::Fixed | Reference::Column)
        || frame.height < page.text_width() * 0.9
        || frame.width < page.text_height() * 0.75
    {
        return None;
    }
    frame.x.position += (frame.width - frame.height) * 0.5;
    frame.y.position += (frame.height - frame.width) * 0.5;
    if matches!(frame.y.reference, Reference::Paragraph) {
        if child_ns(node, WP_NS, "positionV")?.attribute("relativeFrom") != Some("paragraph") {
            return None;
        }
        frame.y.position += page.top;
    }
    Some((picture, frame, rotation as f64 / 60_000.0))
}

fn isolated_page_picture(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    if compiler.cur_cols_num != 1 || compiler.styles.settings.mirror_margins {
        return None;
    }
    let (picture, frame, rotation) = isolated_page_picture_frame(node, compiler.backdrop_page)?;
    let blip = desc_ns(picture, A_NS, "blip")?;
    let target = resolve_zip_target(part, rels.get(attr_ns(blip, R_NS, "embed")?)?);
    let kind = image::guess_format(compiler.parts.get(&target)?).ok()?;
    if !matches!(kind, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        return None;
    }
    let path = compiler.extract_image_with_crop(&target, None)?;
    let art = if let Some(crop) = PictureCrop::stretched_source(blip) {
        crop.stretched_frame(&path, frame.width, frame.height)?
    } else {
        format!(
            "#image(\"{path}\", width: {:.2}pt, height: {:.2}pt, fit: \"stretch\")",
            frame.width, frame.height,
        )
    };
    // The two hard breaks determine the page. Paint from its authored origin
    // without adding a flow box that can consume a second page.
    Some(format!(
        "#place(left)[#context {{ let p = here().position(); place(top + left, \
         dx: {:.3}pt - p.x, dy: {:.3}pt - p.y)[#rotate({rotation:.2}deg, reflow: true)[{art}]] }}]",
        frame.x.position, frame.y.position,
    ))
}

fn top_bottom_cover_anchor<'a>(node: Node<'a, '_>, page: Page) -> Option<(Anchor, &'a str)> {
    // With no bottom margin, the cover can extend beyond the sheet while its
    // inline copy remains in the first line. Pages with a reserved bottom
    // margin retain their paragraph-relative placement.
    if page.bottom != 0.0
        || child_ns(node, WP_NS, "wrapTopAndBottom").is_none()
        || child_ns(node, WP_NS, "positionH")?.attribute("relativeFrom") != Some("margin")
        || child_ns(node, WP_NS, "positionV")?.attribute("relativeFrom") != Some("paragraph")
        || matches!(node.attribute("simplePos"), Some("1" | "true" | "on"))
        || matches!(node.attribute("hidden"), Some("1" | "true" | "on"))
        || matches!(node.attribute("behindDoc"), Some("1" | "true" | "on"))
        || matches!(node.attribute("allowOverlap"), Some("0" | "false" | "off"))
    {
        return None;
    }
    let anchor = Anchor::new(node, page, None)?;
    if anchor.x.position.abs() > 0.1
        || anchor.y.position >= 0.0
        || (anchor.width - page.width).abs() > 0.5
        || (anchor.height - page.height).abs() > 0.5
    {
        return None;
    }
    let picture = drawing::graphic(node).filter(|element| is_ns(*element, PIC_NS, "pic"))?;
    let fill = child_ns(picture, PIC_NS, "blipFill")?;
    let blip = child_ns(fill, A_NS, "blip")?;
    if PictureCrop::stretched_source(blip).is_some()
        || desc_ns(picture, A_NS, "xfrm").is_some_and(|transform| {
            !matches!(transform.attribute("rot"), None | Some("0"))
                || ["flipH", "flipV"].into_iter().any(|axis| {
                    matches!(transform.attribute(axis), Some("1" | "true" | "on"))
                })
        })
    {
        return None;
    }
    let relationship = attr_ns(blip, R_NS, "embed")?;
    let paragraph = node.ancestors().find(|element| is_w(*element, "p"))?;
    if !paragraph.parent().is_some_and(|element| is_w(element, "body"))
        || paragraph.prev_sibling_element().is_some()
        || paragraph.descendants().any(|element| {
            is_w(element, "t") && in_selected_alternate_content(element)
                && element.text().is_some_and(|text| !text.trim().is_empty())
        })
    {
        return None;
    }
    let backdrop = paragraph.descendants().take_while(|element| *element != node).find(|&element| {
        is_ns(element, WP_NS, "inline") && in_selected_alternate_content(element)
    })?;
    let inline_blip = desc_ns(backdrop, A_NS, "blip")?;
    let inline_extent = child_ns(backdrop, WP_NS, "extent")?;
    let size = |axis| inline_extent.attribute(axis)?.parse::<u32>().ok().map(|value| value as f64 / EMU);
    (attr_ns(inline_blip, R_NS, "embed") == Some(relationship)
        && size("cx")? >= page.text_width() * 0.95
        && size("cy")? >= page.text_height() * 0.9)
        .then_some((anchor, relationship))
}

fn top_bottom_cover_picture(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    if compiler.cur_cols_num != 1 || compiler.styles.settings.mirror_margins {
        return None;
    }
    let page = compiler.backdrop_page;
    let (anchor, relationship) = top_bottom_cover_anchor(node, page)?;
    let target = resolve_zip_target(part, rels.get(relationship)?);
    let kind = image::guess_format(compiler.parts.get(&target)?).ok()?;
    if !matches!(kind, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        return None;
    }
    let path = compiler.extract_image_with_crop(&target, None)?;
    // The inline copy establishes the line and page. Place the wrapped cover
    // above it from the printable top, while keeping its full authored extent.
    Some(format!(
        "#box(width: 0pt, height: 0pt)[#context {{ let p = here().position(); \
         place(top + left, dx: {:.3}pt - p.x, dy: {:.3}pt - p.y)[\
         #image(\"{path}\", width: {:.2}pt, height: {:.2}pt)] }}]",
        anchor.x.position, page.top, anchor.width, anchor.height,
    ))
}

/// Preserve the DrawingML stretch fill when a compact, margin-relative
/// wrapped picture is placed as an overlay without a local exclusion band.
fn compact_margin_square_picture(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    if compiler.cur_cols_num != 1 || compiler.styles.settings.mirror_margins
        || matches!(node.attribute("simplePos"), Some("1" | "true"))
        || matches!(node.attribute("hidden"), Some("1" | "true"))
    {
        return None;
    }
    let page = compiler.backdrop_page;
    let anchor = Anchor::new(node, page, None)?;
    if !super::drawing_layout::compact_margin_square_wrap(
        node, (anchor.width, anchor.height), page.column_width(), page.top,
    ) {
        return None;
    }
    let pic = drawing::graphic(node)
        .filter(|pic| is_ns(*pic, PIC_NS, "pic"))?;
    let fill = pic.children().find(|child| child.is_element() && child.tag_name().name() == "blipFill")?;
    let blip = child_ns(fill, A_NS, "blip")?;
    let stretch = child_ns(fill, A_NS, "stretch")?;
    if child_ns(fill, A_NS, "srcRect").is_some_and(|rect| PictureCrop::insets(rect) != Some([0; 4]))
        || child_ns(stretch, A_NS, "fillRect").is_some_and(|rect| PictureCrop::insets(rect) != Some([0; 4]))
        || desc_ns(pic, A_NS, "xfrm").is_some_and(|xf| {
            !matches!(xf.attribute("rot"), None | Some("0"))
                || ["flipH", "flipV"].into_iter().any(|axis| matches!(xf.attribute(axis), Some("1" | "true")))
        })
    {
        return None;
    }
    let rid = attr_ns(blip, R_NS, "embed")?;
    let target = resolve_zip_target(part, rels.get(rid)?);
    let format = image::guess_format(compiler.parts.get(&target)?).ok()?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        return None;
    }
    let path = compiler.extract_image_with_crop(&target, None)?;
    let image = format!(
        "#image(\"{path}\", width: {:.2}pt, height: {:.2}pt, fit: \"stretch\")",
        anchor.width, anchor.height,
    );
    compiler.page_aligned_anchor_float(node, anchor.width, anchor.height, page.text_width(), &image)
}

/// Paint a rectangular picture inside its authored drawing frame and use
/// the same frame to resolve the drawing's wrap geometry.
fn stretched_wrapped_picture(
    compiler: &mut DocxToTypstCompiler,
    anchor: Node,
    part: &str,
    rels: &HashMap<String, String>,
    paragraph: &super::PPr,
) -> Option<String> {
    let square_wrap = child_ns(anchor, WP_NS, "wrapSquare").is_some();
    let tight_rectangle = child_ns(anchor, WP_NS, "wrapTight")
        .and_then(super::drawing_layout::rectangular_picture_contour).is_some();
    if compiler.cur_cols_num != 1
        || paragraph.bidi
        || !anchor.ancestors().find(|node| is_w(*node, "p"))
            .and_then(|para| para.parent()).is_some_and(|body| is_w(body, "body"))
        || !(square_wrap || tight_rectangle)
        || (square_wrap && !matches!(anchor.attribute("behindDoc"), None | Some("0" | "false" | "off")))
        || matches!(anchor.attribute("hidden"), Some("1" | "true" | "on"))
        || child_ns(anchor, WP_NS, "positionV")?.attribute("relativeFrom") != Some("paragraph")
        || anchor.children().any(|node| {
            node.is_element()
                && matches!(node.tag_name().name(), "sizeRelH" | "sizeRelV")
                && node.first_element_child().and_then(|percent| percent.text())
                    .and_then(drawing_percentage)
                    .is_some_and(|percent| percent > 0.0)
        })
    {
        return None;
    }
    let picture = drawing::graphic(anchor).filter(|node| is_ns(*node, PIC_NS, "pic"))?;
    let props = child_ns(picture, PIC_NS, "spPr")?;
    if child_ns(props, A_NS, "prstGeom")?.attribute("prst") != Some("rect")
        || child_ns(props, A_NS, "xfrm").is_some_and(|transform| {
            !matches!(transform.attribute("rot"), None | Some("0"))
                || ["flipH", "flipV"].into_iter()
                    .any(|axis| matches!(transform.attribute(axis), Some("1" | "true" | "on")))
        })
    {
        return None;
    }
    let fill = child_ns(picture, PIC_NS, "blipFill")?;
    let blip = child_ns(fill, A_NS, "blip")?;
    let stretch = child_ns(fill, A_NS, "stretch")?;
    if child_ns(stretch, A_NS, "fillRect").is_some_and(|rect| PictureCrop::insets(rect) != Some([0; 4])) {
        return None;
    }
    let crop = PictureCrop::stretched_source(blip);
    if !square_wrap && crop.is_none() {
        return None;
    }
    if crop.is_none()
        && child_ns(fill, A_NS, "srcRect").is_some_and(|rect| PictureCrop::insets(rect) != Some([0; 4]))
    {
        return None;
    }
    let target = resolve_zip_target(part, rels.get(attr_ns(blip, R_NS, "embed")?)?);
    let bytes = compiler.parts.get(&target)?;
    let kind = image::guess_format(bytes).ok()?;
    if !matches!(kind, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        return None;
    }
    let page = compiler.backdrop_page;
    let frame = Anchor::new(anchor, page, None)?;
    if crop.is_none() {
        let (width, height) = image::ImageReader::with_format(Cursor::new(bytes), kind)
            .into_dimensions().ok()?;
        // A default Typst cover fit crops an authored non-proportional stretch.
        // Leave proportional frames on their existing rendering path.
        let error = (f64::from(width) * frame.height - f64::from(height) * frame.width).abs();
        if error <= f64::from(width.max(height)) * 0.05 {
            return None;
        }
    }
    let wrap = super::drawing_layout::column_side_wrap(
        anchor,
        page.column_width(),
        page.text_height(),
        page.left,
        page.width,
        compiler.styles.settings.compatibility_mode >= 14,
    )?;
    let path = compiler.extract_image_with_crop(&target, None)?;
    let art = if let Some(crop) = crop {
        crop.stretched_frame(&path, frame.width, frame.height)?
    } else {
        format!(
            "#image(\"{path}\", width: {:.2}pt, height: {:.2}pt, fit: \"stretch\")",
            frame.width, frame.height,
        )
    };
    compiler.has_float_exclusions = true;
    Some(wrap.placement(&art))
}

/// Resolves paragraph-anchored raster pictures against the declared origin.
/// A column-relative offset excludes the paragraph's left indent even
/// in a one-column section.
fn body_paragraph_picture_anchor(
    compiler: &mut DocxToTypstCompiler,
    anc: Node,
    part: &str,
    rels: &HashMap<String, String>,
    paragraph: &super::PPr,
) -> Option<String> {
    let single_column = compiler.cur_cols_num == 1;
    let aligned_away_from_column = paragraph.bidi
        || matches!(paragraph.align.as_str(), "center" | "right" | "end");
    if (single_column && !aligned_away_from_column && paragraph.ind_left_pt.abs() <= 0.01)
        || matches!(anc.attribute("simplePos"), Some("1" | "true"))
        || matches!(anc.attribute("hidden"), Some("1" | "true"))
    {
        return None;
    }
    let is_wrap_none = child_ns(anc, WP_NS, "wrapNone").is_some();
    let is_behind = matches!(anc.attribute("behindDoc"), Some("1" | "true"));
    let is_behind_side_wrap = is_behind
        && (child_ns(anc, WP_NS, "wrapTight").is_some()
            || child_ns(anc, WP_NS, "wrapSquare").is_some()
            || child_ns(anc, WP_NS, "wrapThrough").is_some());
    // `behindDoc="1" + wrapNone` raster pictures are already placed in the
    // page `<dc-backdrop>` layer with explicit margin vs column reference modes.
    if (is_wrap_none && is_behind) || !(is_wrap_none || is_behind_side_wrap) {
        return None;
    }
    if desc_ns(anc, W_NS, "txbxContent").is_some()
        || desc_ns(anc, WPG_NS, "wgp").is_some()
        || desc_ns(anc, WPC_NS, "wpc").is_some()
        || desc_ns(anc, DGM_NS, "relIds").is_some()
        || desc_ns(anc, C_NS, "chart").is_some()
    {
        return None;
    }
    let blip = desc_ns(anc, A_NS, "blip")?;
    let pos_v = child_ns(anc, WP_NS, "positionV")?;
    if pos_v.attribute("relativeFrom") != Some("paragraph") {
        return None;
    }
    let dy_pt = if let Some(off) = child_ns(pos_v, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        off as f64 / EMU
    } else if matches!(
        child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()).map(str::trim),
        Some("top")
    ) {
        0.0
    } else {
        return None;
    };
    let pos_h = child_ns(anc, WP_NS, "positionH")?;
    let rel_h = pos_h.attribute("relativeFrom")?;
    let use_column_origin = rel_h == "column"
        && is_wrap_none
        && ((single_column && aligned_away_from_column)
            || (!paragraph.bidi
                && matches!(paragraph.align.as_str(), "" | "left" | "start" | "both")
                && paragraph.ind_first_pt == 0.0
                && paragraph.ind_hanging_pt == 0.0
                && (paragraph.ind_left_pt.abs() > 0.01 || child_ns(pos_h, WP_NS, "align").is_some())));
    let mut leading_picture = false;
    if single_column {
        let para = anc.ancestors().find(|node| is_w(*node, "p"))?;
        let anchor_only = super::drawing_layout::is_anchor_only_paragraph(para);
        // The inline marker for a leading picture is on the first line, even
        // when the paragraph also contains text. Its x position can follow
        // alignment or direction, while the column origin stays on the left.
        leading_picture = aligned_away_from_column && !anchor_only
            && super::drawing_layout::anchor_precedes_paragraph_content(para, anc);
        if !use_column_origin
            || !para.parent().is_some_and(|node| is_w(node, "body"))
            || !(anchor_only || leading_picture)
            || desc_ns(anc, A_NS, "srcRect").is_some_and(|rect| {
                !leading_picture || PictureCrop::insets(rect) != Some([0; 4])
            })
            || child_ns(pos_h, WP_NS, "posOffset").is_none()
        {
            return None;
        }
    }
    if is_wrap_none {
        if !matches!(rel_h, "margin" | "page") && !use_column_origin {
            return None;
        }
    } else if rel_h != "margin" {
        return None;
    }
    let transform = desc_ns(anc, A_NS, "xfrm");
    let rot_60k = transform.and_then(|xf| xf.attribute("rot"))
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let rot_deg = (rot_60k as f64 / 60_000.0).rem_euclid(360.0);
    if (rot_deg > 1.0 && rot_deg < 359.0)
        || (single_column && (rot_deg != 0.0 || transform.is_some_and(|xf| {
            ["flipH", "flipV"].into_iter().any(|axis| {
                matches!(xf.attribute(axis), Some("1" | "true"))
            })
        })))
    {
        return None;
    }
    let ext = child_ns(anc, WP_NS, "extent")?;
    let mut w_pt = ext.attribute("cx")?.parse::<f64>().ok()? / EMU;
    let mut h_pt = ext.attribute("cy")?.parse::<f64>().ok()? / EMU;
    if !(w_pt > 0.0 && h_pt > 0.0) {
        return None;
    }
    let page = compiler.backdrop_page;
    let col_w = page.column_width();
    if is_behind_side_wrap && w_pt > col_w * 0.80 {
        return None;
    }
    // Preserve full-page background need-tag flow handled downstream.
    if w_pt >= compiler.cur_page_w * 0.95 && h_pt >= compiler.hf_page_height * 0.95 {
        return None;
    }
    let max_h = compiler.hf_page_height * 1.15;
    if h_pt > max_h {
        let scale = max_h / h_pt;
        w_pt *= scale;
        h_pt *= scale;
    }
    let rid = attr_ns(blip, R_NS, "embed").or_else(|| attr_ns(blip, R_NS, "link"))?;
    let target = rels.get(rid)?;
    let zip_target = resolve_zip_target(part, target);
    let source_format = compiler
        .parts
        .get(&zip_target)
        .and_then(|bytes| image::guess_format(bytes).ok());
    if single_column
        && !matches!(source_format, Some(image::ImageFormat::Png | image::ImageFormat::Jpeg))
    {
        return None;
    }
    let crop = if source_format == Some(image::ImageFormat::Tiff) {
        PictureCrop::stretched_source(blip)
    } else {
        None
    };
    let local_rel = compiler.extract_image_with_crop(&zip_target, crop)?;
    let stretch_to_extent = leading_picture
        && blip.parent().and_then(|fill| child_ns(fill, A_NS, "stretch"))
            .is_some_and(|stretch| {
                child_ns(stretch, A_NS, "fillRect")
                    .is_none_or(|rect| PictureCrop::insets(rect) == Some([0; 4]))
            });
    let fit = if crop.is_some() || stretch_to_extent {
        ", fit: \"stretch\""
    } else {
        ""
    };
    let default_img = format!(
        "#image(\"{local_rel}\", width: {w_pt:.2}pt, height: {h_pt:.2}pt{fit})"
    );
    let cropped_anchor = if is_wrap_none
        && crop.is_none()
        && matches!(
            source_format,
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
        ) {
        PictureCrop::stretched_source(blip)
            .and_then(|rect| rect.stretched_frame(&local_rel, w_pt, h_pt))
    } else {
        None
    };
    let img_call = cropped_anchor.as_deref().unwrap_or(&default_img);
    let mut dy_eff = dy_pt;
    if single_column || cropped_anchor.is_some() {
        // The inline box starts at the baseline, while Word measures the
        // drawing's vertical offset from the top of the paragraph line.
        let mark = paragraph.p_mark_rpr.as_ref().unwrap_or(&paragraph.rpr);
        let fm = get_font_metrics(Some(&mark.font), mark.bold, mark.italic);
        dy_eff -= fm.win_ascent_ratio * mark.size_pt;
    }
    super::drawing_layout::paragraph_picture_place(
        anc,
        img_call,
        w_pt,
        page.left,
        page.right,
        page.width,
        col_w,
        single_column && aligned_away_from_column,
        compiler.styles.settings.mirror_margins,
        paragraph.ind_left_pt,
        dy_eff,
    )
}

fn style_map(style: &str) -> HashMap<&str, &str> {
    style
        .split(';')
        .filter_map(|piece| piece.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect()
}

fn vml_page_textbox<'a, 'input>(shape: Node<'a, 'input>) -> Option<(Anchor, Node<'a, 'input>)> {
    if !(is_ns(shape, V_NS, "shape") || is_ns(shape, V_NS, "rect"))
        || !shape.parent().is_some_and(|parent| is_w(parent, "pict"))
    {
        return None;
    }
    let textbox = child_ns(shape, V_NS, "textbox")?;
    let anchor = vml_absolute_page_anchor(&style_map(shape.attribute("style")?))?;
    (anchor.z < 0).then_some((anchor, textbox))
}

fn vml_absolute_page_anchor(style: &HashMap<&str, &str>) -> Option<Anchor> {
    if style.get("position").copied() != Some("absolute")
        || style.get("mso-position-horizontal-relative").copied() != Some("page")
        || style.get("mso-position-vertical-relative").copied() != Some("page")
    {
        return None;
    }
    let z = style.get("z-index").and_then(|value| value.parse::<i64>().ok()).unwrap_or(0);
    let width = parse_css_len_pt(style.get("width").copied())?;
    let height = parse_css_len_pt(style.get("height").copied())?;
    if !(0.0 < width && width <= 14_400.0 && 0.0 < height && height <= 14_400.0) {
        return None;
    }
    let axis = |margin, fallback| {
        let raw = style.get(margin).or_else(|| style.get(fallback)).copied().unwrap_or("0");
        let position = signed_css_len_pt(Some(raw))?;
        (position.abs() <= 14_400.0).then_some(Axis { position, reference: Reference::Fixed })
    };
    Some(Anchor {
        width,
        height,
        x: axis("margin-left", "left")?,
        y: axis("margin-top", "top")?,
        z,
    })
}

fn vml_page_picture<'a, 'input>(shape: Node<'a, 'input>) -> Option<(Anchor, Node<'a, 'input>)> {
    const VML_WORD: &str = "urn:schemas-microsoft-com:office:word";
    if !(is_ns(shape, V_NS, "shape") || is_ns(shape, V_NS, "rect"))
        || !shape.parent().is_some_and(|parent| is_w(parent, "pict"))
        || shape.ancestors().any(|node| is_w(node, "tc") || is_w(node, "txbxContent"))
        || child_ns(shape, V_NS, "textbox").is_some()
        || child_ns(shape, VML_WORD, "wrap").is_some_and(|wrap| wrap.attribute("type") != Some("none"))
    {
        return None;
    }
    let image = child_ns(shape, V_NS, "imagedata")?;
    let style = style_map(shape.attribute("style")?);
    if ["mso-position-horizontal", "mso-position-vertical"].into_iter().any(|key| {
        !matches!(style.get(key).copied(), None | Some("absolute"))
    }) || matches!(style.get("visibility").copied(), Some("hidden"))
    {
        return None;
    }
    Some((vml_absolute_page_anchor(&style)?, image))
}

fn signed_css_len_pt(raw: Option<&str>) -> Option<f64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let negative = trimmed.starts_with('-');
    let unsigned = trimmed.trim_start_matches(['+', '-']).trim();
    let value = parse_css_len_pt(Some(unsigned))?;
    value.is_finite().then_some(if negative { -value } else { value })
}

fn vml_absolute_offset(offset: f64, percent: Option<&str>, reference_span: Option<f64>) -> f64 {
    if offset != 0.0 {
        return offset;
    }
    reference_span
        .zip(percent.and_then(|value| value.parse::<i32>().ok()))
        .map_or(0.0, |(span, tenths)| span * f64::from(tenths) / 1000.0)
}

fn vml_color_resolved(
    raw: Option<&str>,
    theme_colors: &HashMap<String, String>,
) -> Option<String> {
    let tok = raw?.split_ascii_whitespace().next()?.trim();
    if tok.is_empty() {
        return None;
    }
    match tok.to_ascii_lowercase().as_str() {
        "window" | "infobk" | "buttonface" => return Some("#FFFFFF".to_string()),
        "windowtext" | "infotext" | "buttontext" => return Some("#000000".to_string()),
        _ => {}
    }
    DocxToTypstCompiler::parse_vml_color(Some(tok), Some(theme_colors))
}

fn vml_stroke_expr(shape: Node, theme_colors: &HashMap<String, String>) -> String {
    let stroke_el = child_ns(shape, V_NS, "stroke");
    let stroked = !matches!(
        shape
            .attribute("stroked")
            .or_else(|| stroke_el.and_then(|s| s.attribute("on")))
            .unwrap_or("t")
            .to_ascii_lowercase()
            .as_str(),
        "f" | "false" | "0"
    );
    if !stroked {
        return "none".to_string();
    }
    let sw = parse_css_len_pt(
        shape
            .attribute("strokeweight")
            .or_else(|| stroke_el.and_then(|s| s.attribute("weight"))),
    )
    .filter(|v| *v > 0.0)
    .unwrap_or(0.75)
    .clamp(0.2, 8.0);
    let sc = vml_color_resolved(
        shape
            .attribute("strokecolor")
            .or_else(|| stroke_el.and_then(|s| s.attribute("color"))),
        theme_colors,
    )
    .unwrap_or_else(|| "#000000".to_string());
    let dash_raw = stroke_el
        .and_then(|s| s.attribute("dashstyle"))
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("solid"));
    if let Some(dash) = dash_raw {
        let arr = match dash.to_ascii_lowercase().as_str() {
            "dash" | "shortdash" => format!("({:.2}pt, {:.2}pt)", 4.0 * sw, 3.0 * sw),
            "longdash" => format!("({:.2}pt, {:.2}pt)", 8.0 * sw, 3.0 * sw),
            "dot" | "shortdot" => format!("({:.2}pt, {:.2}pt)", sw.max(0.75), 2.0 * sw),
            "dashdot" | "shortdashdot" => {
                format!("({:.2}pt, {:.2}pt, {:.2}pt, {:.2}pt)", 4.0 * sw, 2.0 * sw, sw.max(0.75), 2.0 * sw)
            }
            "longdashdot" => {
                format!("({:.2}pt, {:.2}pt, {:.2}pt, {:.2}pt)", 8.0 * sw, 2.0 * sw, sw.max(0.75), 2.0 * sw)
            }
            "longdashdotdot" => format!(
                "({:.2}pt, {:.2}pt, {:.2}pt, {:.2}pt, {:.2}pt, {:.2}pt)",
                8.0 * sw,
                2.0 * sw,
                sw.max(0.75),
                2.0 * sw,
                sw.max(0.75),
                2.0 * sw
            ),
            _ => format!("({:.2}pt, {:.2}pt)", 4.0 * sw, 3.0 * sw),
        };
        format!("(paint: rgb(\"{sc}\"), thickness: {sw:.2}pt, dash: (array: {arr}))")
    } else {
        format!("{sw:.2}pt + rgb(\"{sc}\")")
    }
}

fn vml_shape_spt<'a>(shape: Node<'a, 'a>) -> Option<&'a str> {
    attr_ns(shape, O_NS, "spt").or_else(|| {
        shape.attribute("type").and_then(|t| {
            t.trim_start_matches('#')
                .rsplit("_t")
                .next()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        })
    })
}

fn vml_z_prefix(style: &HashMap<&str, &str>) -> (i64, String) {
    let z = style
        .get("z-index")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let rank: u8 = if z < 0 { 0 } else { 1 };
    (z, format!("/*Z:{rank}:{z}*/"))
}

fn vml_pair_pt(raw: &str) -> Option<(f64, f64)> {
    let (xs, ys) = raw.split_once(',')?;
    Some((signed_css_len_pt(Some(xs))?, signed_css_len_pt(Some(ys))?))
}

fn vml_positioned_line_or_connector(
    compiler: &DocxToTypstCompiler,
    shape: Node,
) -> Option<String> {
    if !shape.parent().is_some_and(|parent| is_w(parent, "pict")) {
        return None;
    }
    if desc_ns(shape, W_NS, "txbxContent").is_some() || child_ns(shape, V_NS, "imagedata").is_some()
    {
        return None;
    }
    let style = style_map(shape.attribute("style")?);
    if !style
        .get("position")
        .is_some_and(|v| v.eq_ignore_ascii_case("absolute"))
    {
        return None;
    }
    let is_line = is_ns(shape, V_NS, "line");
    let is_straight_conn = is_ns(shape, V_NS, "shape")
        && (vml_shape_spt(shape) == Some("32")
            || attr_ns(shape, O_NS, "connectortype") == Some("straight"));
    if !is_line && !is_straight_conn {
        return None;
    }

    let (x0, y0, x1, y1) = if is_line {
        let (fx, fy) = vml_pair_pt(shape.attribute("from")?)?;
        let (tx, ty) = vml_pair_pt(shape.attribute("to")?)?;
        let ox = signed_css_len_pt(style.get("margin-left").or_else(|| style.get("left")).copied())
            .unwrap_or(0.0);
        let oy = signed_css_len_pt(style.get("margin-top").or_else(|| style.get("top")).copied())
            .unwrap_or(0.0);
        (ox + fx, oy + fy, ox + tx, oy + ty)
    } else {
        let w = parse_css_len_pt(style.get("width").copied()).unwrap_or(0.0);
        let h = parse_css_len_pt(style.get("height").copied()).unwrap_or(0.0);
        // Only take thin connectors (w < 2pt or h < 2pt) that the standard shape path drops.
        if (w >= 2.0 && h >= 2.0) || w.hypot(h) < 2.0 {
            return None;
        }
        let ox = signed_css_len_pt(style.get("margin-left").or_else(|| style.get("left")).copied())
            .unwrap_or(0.0);
        let oy = signed_css_len_pt(style.get("margin-top").or_else(|| style.get("top")).copied())
            .unwrap_or(0.0);
        let flip = style.get("flip").copied().unwrap_or("");
        let (mut ax, mut bx) = (ox, ox + w);
        let (mut ay, mut by) = (oy, oy + h);
        if flip.contains('x') {
            std::mem::swap(&mut ax, &mut bx);
        }
        if flip.contains('y') {
            std::mem::swap(&mut ay, &mut by);
        }
        (ax, ay, bx, by)
    };
    if (x1 - x0).hypot(y1 - y0) < 0.5 {
        return None;
    }

    let stroke = vml_stroke_expr(shape, &compiler.styles.theme.colors);
    if stroke == "none" {
        return None;
    }
    let (_, z_prefix) = vml_z_prefix(&style);
    let h_page = style
        .get("mso-position-horizontal-relative")
        .is_some_and(|v| v.eq_ignore_ascii_case("page"));
    let v_page = style
        .get("mso-position-vertical-relative")
        .is_some_and(|v| v.eq_ignore_ascii_case("page"));
    let line_cmd = format!(
        "#line(start: ({x0:.2}pt, {y0:.2}pt), end: ({x1:.2}pt, {y1:.2}pt), stroke: {stroke})"
    );
    if h_page || v_page {
        let dx_expr = if h_page { "-p.x" } else { "0pt" };
        let dy_expr = if v_page { "-p.y" } else { "0pt" };
        Some(format!(
            "/*PARA_FLOAT*/{z_prefix}#place(top + left)[#context {{ let p = here().position(); \
             place(top + left, dx: {dx_expr}, dy: {dy_expr})[{line_cmd}] }}]"
        ))
    } else {
        Some(format!(
            "/*PARA_FLOAT*/{z_prefix}#place(left, dx: 0pt, dy: 0pt)[{line_cmd}]"
        ))
    }
}

fn callout_t62_curve(
    w: f64,
    h: f64,
    adj_raw: Option<&str>,
    fill: &str,
    stroke: &str,
) -> String {
    let mut adj = [ -2000.0_f64, 10800.0_f64 ];
    if let Some(raw) = adj_raw {
        for (slot, part) in adj.iter_mut().zip(raw.split(',')) {
            if let Ok(v) = part.trim().parse::<f64>() {
                *slot = v;
            }
        }
    }
    let tip_x = (adj[0] / 21_600.0) * w;
    let tip_y = (adj[1] / 21_600.0) * h;
    // Only draw a callout wedge when the tip extends outside the rectangle.
    let outside = tip_x < -0.5 || tip_x > w + 0.5 || tip_y < -0.5 || tip_y > h + 0.5;
    let r = (w.min(h) * 0.1667).clamp(0.0, w.min(h) * 0.4);
    if !outside {
        return format!(
            "#rect(width: {w:.2}pt, height: {h:.2}pt, radius: {r:.2}pt, fill: {fill}, stroke: {stroke})"
        );
    }
    let k = r * 0.55228475;
    // Pick the nearest side to attach the triangular pointer.
    let dx_c = (tip_x - w * 0.5) / w.max(1.0);
    let dy_c = (tip_y - h * 0.5) / h.max(1.0);
    let side = if dx_c.abs() >= dy_c.abs() {
        if dx_c < 0.0 { 0 } else { 2 } // 0: left, 2: right
    } else if dy_c < 0.0 {
        1 // top
    } else {
        3 // bottom
    };
    let mut segs: Vec<String> = Vec::with_capacity(14);
    segs.push(format!("curve.move(({r:.2}pt, 0pt))"));
    // Top edge: (r, 0) -> (w - r, 0)
    if side == 1 {
        let a = (w * 0.35).clamp(r, w - r);
        let b = (w * 0.55).clamp(a, w - r);
        segs.push(format!("curve.line(({a:.2}pt, 0pt))"));
        segs.push(format!("curve.line(({tip_x:.2}pt, {tip_y:.2}pt))"));
        segs.push(format!("curve.line(({b:.2}pt, 0pt))"));
    }
    segs.push(format!("curve.line(({:.2}pt, 0pt))", w - r));
    segs.push(format!(
        "curve.cubic(({:.2}pt, 0pt), ({w:.2}pt, {:.2}pt), ({w:.2}pt, {r:.2}pt))",
        w - r + k,
        r - k
    ));
    // Right edge: (w, r) -> (w, h - r)
    if side == 2 {
        let a = (h * 0.30).clamp(r, h - r);
        let b = (h * 0.65).clamp(a, h - r);
        segs.push(format!("curve.line(({w:.2}pt, {a:.2}pt))"));
        segs.push(format!("curve.line(({tip_x:.2}pt, {tip_y:.2}pt))"));
        segs.push(format!("curve.line(({w:.2}pt, {b:.2}pt))"));
    }
    segs.push(format!("curve.line(({w:.2}pt, {:.2}pt))", h - r));
    segs.push(format!(
        "curve.cubic(({w:.2}pt, {:.2}pt), ({:.2}pt, {h:.2}pt), ({:.2}pt, {h:.2}pt))",
        h - r + k,
        w - r + k,
        w - r
    ));
    // Bottom edge: (w - r, h) -> (r, h)
    if side == 3 {
        let b = (w * 0.60).clamp(r, w - r);
        let a = (w * 0.35).clamp(r, b);
        segs.push(format!("curve.line(({b:.2}pt, {h:.2}pt))"));
        segs.push(format!("curve.line(({tip_x:.2}pt, {tip_y:.2}pt))"));
        segs.push(format!("curve.line(({a:.2}pt, {h:.2}pt))"));
    }
    segs.push(format!("curve.line(({r:.2}pt, {h:.2}pt))"));
    segs.push(format!(
        "curve.cubic(({:.2}pt, {h:.2}pt), (0pt, {:.2}pt), (0pt, {:.2}pt))",
        r - k,
        h - r + k,
        h - r
    ));
    // Left edge: (0, h - r) -> (0, r)
    if side == 0 {
        let b = (h * 0.70).clamp(r, h - r);
        let a = (h * 0.32).clamp(r, b);
        segs.push(format!("curve.line((0pt, {b:.2}pt))"));
        segs.push(format!("curve.line(({tip_x:.2}pt, {tip_y:.2}pt))"));
        segs.push(format!("curve.line((0pt, {a:.2}pt))"));
    }
    segs.push(format!("curve.line((0pt, {r:.2}pt))"));
    segs.push(format!(
        "curve.cubic((0pt, {:.2}pt), ({:.2}pt, 0pt), ({r:.2}pt, 0pt))",
        r - k,
        r - k
    ));
    segs.push("curve.close()".to_string());
    format!("#curve(fill: {fill}, stroke: {stroke}, {})", segs.join(", "))
}

fn double_wave_t188_curve(
    w: f64,
    h: f64,
    adj_raw: Option<&str>,
    fill: &str,
    stroke: &str,
) -> String {
    let amp_frac = adj_raw
        .and_then(|s| s.split(',').next())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map_or(1404.0 / 21_600.0, |v| (v / 21_600.0).clamp(0.02, 0.2));
    let amp = amp_frac * h;
    let y_top = amp;
    let y_bot = h - amp;
    // Two sinusoidal wave cycles along top and bottom edges.
    format!(
        "#curve(fill: {fill}, stroke: {stroke}, \
         curve.move((0pt, {y_top:.2}pt)), \
         curve.cubic(({:.2}pt, {:.2}pt), ({:.2}pt, {:.2}pt), ({:.2}pt, {y_top:.2}pt)), \
         curve.cubic(({:.2}pt, {:.2}pt), ({:.2}pt, {:.2}pt), ({w:.2}pt, {y_top:.2}pt)), \
         curve.line(({w:.2}pt, {y_bot:.2}pt)), \
         curve.cubic(({:.2}pt, {:.2}pt), ({:.2}pt, {:.2}pt), ({:.2}pt, {y_bot:.2}pt)), \
         curve.cubic(({:.2}pt, {:.2}pt), ({:.2}pt, {:.2}pt), (0pt, {y_bot:.2}pt)), \
         curve.close())",
        w * 0.1667, y_top - 2.0 * amp,
        w * 0.3333, y_top + 2.0 * amp,
        w * 0.5,
        w * 0.6667, y_top - 2.0 * amp,
        w * 0.8333, y_top + 2.0 * amp,
        w * 0.8333, y_bot + 2.0 * amp,
        w * 0.6667, y_bot - 2.0 * amp,
        w * 0.5,
        w * 0.3333, y_bot + 2.0 * amp,
        w * 0.1667, y_bot - 2.0 * amp,
    )
}

fn vml_positioned_textbox_float(
    compiler: &mut DocxToTypstCompiler,
    shape: Node,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    let lt = shape.tag_name().name();
    if !(is_ns(shape, V_NS, "shape")
        || is_ns(shape, V_NS, "rect")
        || is_ns(shape, V_NS, "roundrect")
        || is_ns(shape, V_NS, "oval"))
        || !shape.parent().is_some_and(|parent| is_w(parent, "pict"))
    {
        return None;
    }
    if child_ns(shape, V_NS, "imagedata").is_some() {
        return None;
    }
    let textbox = child_ns(shape, V_NS, "textbox")?;
    let txbx_content = child_w(textbox, "txbxContent")?;
    let style = style_map(shape.attribute("style")?);
    if !style
        .get("position")
        .is_some_and(|v| v.eq_ignore_ascii_case("absolute"))
    {
        return None;
    }
    let width = parse_css_len_pt(style.get("width").copied())?;
    let height = parse_css_len_pt(style.get("height").copied())?;
    if !(width > 0.5 && width <= 14_400.0 && height > 0.5 && height <= 14_400.0) {
        return None;
    }

    let filled = !matches!(
        shape
            .attribute("filled")
            .unwrap_or("t")
            .to_ascii_lowercase()
            .as_str(),
        "f" | "false" | "0"
    );
    let fill_expr = if filled {
        let fc = vml_color_resolved(shape.attribute("fillcolor"), &compiler.styles.theme.colors)
            .unwrap_or_else(|| "#FFFFFF".to_string());
        format!("rgb(\"{fc}\")")
    } else {
        "none".to_string()
    };
    let stroke_expr = vml_stroke_expr(shape, &compiler.styles.theme.colors);

    let children: Vec<_> = txbx_content
        .children()
        .filter(|n| is_w(*n, "p") || is_w(*n, "tbl") || is_w(*n, "sdt"))
        .collect();
    let (in_l, in_t, in_r, in_b) = DocxToTypstCompiler::parse_vml_textbox_inset(Some(textbox));
    let inner_w = (width - in_l - in_r).max(1.0);
    let inner_h = (height - in_t - in_b).max(1.0);
    let mut fields = FieldState::default();
    let code = if children.is_empty() {
        String::new()
    } else {
        compiler.render_block_list(
            &children,
            inner_w,
            inner_h,
            part,
            rels,
            None,
            None,
            false,
            false,
            true,
            false,
            false,
            &mut fields,
            None,
        )
    };
    let has_visible_bg = fill_expr != "none" || stroke_expr != "none";
    if code.trim().is_empty() && !has_visible_bg {
        return None;
    }

    let bg_expr = if !has_visible_bg {
        String::new()
    } else if lt == "roundrect" {
        let arc = DocxToTypstCompiler::parse_vml_arcsize(shape.attribute("arcsize"));
        let rad = (arc * width.min(height)).clamp(0.0, width.min(height) * 0.5);
        format!(
            "#rect(width: {width:.2}pt, height: {height:.2}pt, radius: {rad:.2}pt, \
             fill: {fill_expr}, stroke: {stroke_expr})"
        )
    } else if lt == "oval" {
        format!(
            "#ellipse(width: {width:.2}pt, height: {height:.2}pt, \
             fill: {fill_expr}, stroke: {stroke_expr})"
        )
    } else if lt == "shape" && vml_shape_spt(shape) == Some("62") {
        callout_t62_curve(width, height, shape.attribute("adj"), &fill_expr, &stroke_expr)
    } else if lt == "shape" && vml_shape_spt(shape) == Some("188") {
        double_wave_t188_curve(width, height, shape.attribute("adj"), &fill_expr, &stroke_expr)
    } else {
        format!(
            "#rect(width: {width:.2}pt, height: {height:.2}pt, \
             fill: {fill_expr}, stroke: {stroke_expr})"
        )
    };

    let aligned_code = match style.get("v-text-anchor").copied().unwrap_or("") {
        "middle" => format!("#align(horizon)[{code}]"),
        "bottom" => format!("#align(bottom)[{code}]"),
        _ => code,
    };
    let text_layer = if aligned_code.trim().is_empty() {
        String::new()
    } else {
        format!(
            "#place(top + left)[#block(width: {width:.2}pt, height: {height:.2}pt, clip: true, \
             above: 0pt, below: 0pt, inset: (left: {in_l:.2}pt, top: {in_t:.2}pt, \
             right: {in_r:.2}pt, bottom: {in_b:.2}pt))[{aligned_code}]]"
        )
    };
    let mut art = if bg_expr.is_empty() {
        format!(
            "#block(width: {width:.2}pt, height: {height:.2}pt, clip: true, \
             above: 0pt, below: 0pt, inset: (left: {in_l:.2}pt, top: {in_t:.2}pt, \
             right: {in_r:.2}pt, bottom: {in_b:.2}pt))[{aligned_code}]"
        )
    } else {
        format!(
            "#box(width: {width:.2}pt, height: {height:.2}pt)[\
             #place(top + left)[{bg_expr}]{text_layer}]"
        )
    };
    let rot = DocxToTypstCompiler::parse_vml_rotation_deg(style.get("rotation").copied());
    if rot.abs() > 0.1 {
        art = format!("#rotate({rot:.2}deg, origin: center)[{art}]");
    }

    let wrap_node = shape
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "wrap");
    let h_rel = style
        .get("mso-position-horizontal-relative")
        .copied()
        .or_else(|| wrap_node.and_then(|w| w.attribute("anchorx")))
        .unwrap_or("column");
    let v_rel = style
        .get("mso-position-vertical-relative")
        .copied()
        .or_else(|| wrap_node.and_then(|w| w.attribute("anchory")))
        .unwrap_or("paragraph");

    let page = compiler.backdrop_page;
    let x_raw = signed_css_len_pt(
        style
            .get("margin-left")
            .or_else(|| style.get("left"))
            .copied(),
    )
    .unwrap_or(0.0);
    let y_raw = signed_css_len_pt(
        style
            .get("margin-top")
            .or_else(|| style.get("top"))
            .copied(),
    )
    .unwrap_or(0.0);
    let h_align = style.get("mso-position-horizontal").copied().unwrap_or("");
    let v_align = style.get("mso-position-vertical").copied().unwrap_or("");

    let in_table = shape.ancestors().any(|n| is_w(n, "tbl"));
    let h_is_page = h_rel.eq_ignore_ascii_case("page");
    let h_is_margin = h_rel.eq_ignore_ascii_case("margin");
    let v_is_page = v_rel.eq_ignore_ascii_case("page");
    let v_is_margin = v_rel.eq_ignore_ascii_case("margin");
    let h_span = if h_is_page { page.width } else { page.text_width() };
    let v_span = if v_is_page { page.height } else { page.text_height() };
    let x_pos = if matches!(h_align, "left" | "center" | "right" | "inside" | "outside") {
        relative(h_align, h_span, width)
    } else {
        vml_absolute_offset(
            x_raw, style.get("mso-left-percent").copied(),
            (h_is_page || h_is_margin).then_some(h_span),
        )
    };
    let y_pos = if (v_is_page || v_is_margin)
        && matches!(v_align, "top" | "center" | "bottom" | "inside" | "outside")
    {
        relative(v_align, v_span, height)
    } else {
        vml_absolute_offset(
            y_raw, style.get("mso-top-percent").copied(),
            (v_is_page || v_is_margin).then_some(v_span),
        )
    };

    let (_, z_prefix) = vml_z_prefix(&style);
    let h_on_page = h_is_page || (h_is_margin && !in_table);
    let placed = if h_on_page || v_is_page || v_is_margin {
        let dx_expr = if h_is_page {
            format!("{x_pos:.2}pt - p.x")
        } else if h_on_page {
            format!("(if type(page.margin) == dictionary {{ page.margin.left }} else {{ page.margin }}).length + {x_pos:.2}pt - p.x")
        } else {
            format!("{x_pos:.2}pt")
        };
        let dy_expr = if v_is_page {
            format!("{y_pos:.2}pt - p.y")
        } else if v_is_margin {
            format!("{:.2}pt - p.y", page.top + y_pos)
        } else {
            format!("{y_pos:.2}pt")
        };
        format!(
            "#place(top + left)[#context {{ let p = here().position(); \
             place(top + left, dx: {dx_expr}, dy: {dy_expr})[{art}] }}]"
        )
    } else {
        format!("#place(left, dx: {x_pos:.2}pt, dy: {y_pos:.2}pt)[{art}]")
    };

    // Full-width square / top-and-bottom wrapped VML box positioned below the
    // anchor paragraph's first line reserves vertical clearance for following blocks.
    let full_width_wrap = !in_table
        && !h_is_page
        && !v_is_page
        && !v_is_margin
        && super::vml_textbox::reserves_vertical_band(wrap_node, width, page.text_width())
        && y_pos >= 10.0;
    if full_width_wrap {
        let dist_b = parse_css_len_pt(style.get("mso-wrap-distance-bottom").copied())
            .unwrap_or(0.0)
            .max(0.0);
        let reserve_h = y_pos + height + dist_b;
        let avail_w = page.text_width().max(72.0);
        Some(format!(
            "/*PARA_FLOAT*/{z_prefix}{placed}\n\
             #show: rest => {{ rest; context {{ let _h = measure(width: {avail_w:.2}pt, rest).height; \
             let _extra = {reserve_h:.2}pt - _h; if _extra > 0pt {{ v(_extra, weak: false) }} }} }}"
        ))
    } else {
        Some(format!("/*PARA_FLOAT*/{z_prefix}{placed}"))
    }
}

fn vml_inline_horizontal_rule(
    compiler: &DocxToTypstCompiler,
    shape: Node,
) -> Option<String> {
    if !(is_ns(shape, V_NS, "rect") || is_ns(shape, V_NS, "shape"))
        || !shape.parent().is_some_and(|parent| is_w(parent, "pict"))
    {
        return None;
    }
    if !attr_ns(shape, O_NS, "hr")
        .is_some_and(|v| v.eq_ignore_ascii_case("t") || v.eq_ignore_ascii_case("true") || v == "1")
    {
        return None;
    }
    let style = style_map(shape.attribute("style").unwrap_or(""));
    if style
        .get("position")
        .is_some_and(|v| v.eq_ignore_ascii_case("absolute"))
    {
        return None;
    }
    let w_pt = parse_css_len_pt(style.get("width").copied()).unwrap_or(0.0);
    let h_pt = parse_css_len_pt(style.get("height").copied())
        .filter(|h| *h > 0.0)
        .unwrap_or(1.5)
        .clamp(0.5, 36.0);
    let width_expr = if w_pt > 0.5 {
        format!("{w_pt:.2}pt")
    } else if let Some(pct) = attr_ns(shape, O_NS, "hrpct")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|&p| p > 0.0 && p <= 1000.0)
    {
        format!("{:.2}%", pct / 10.0)
    } else {
        "100%".to_string()
    };
    let fill_color = vml_color_resolved(shape.attribute("fillcolor"), &compiler.styles.theme.colors)
        .unwrap_or_else(|| "#A0A0A0".to_string());
    let is_std = attr_ns(shape, O_NS, "hrstd")
        .is_some_and(|v| v.eq_ignore_ascii_case("t") || v.eq_ignore_ascii_case("true"));
    let stroked_off = matches!(
        shape.attribute("stroked").unwrap_or("").to_ascii_lowercase().as_str(),
        "f" | "false" | "0"
    );
    let stroke_expr = if is_std || stroked_off || shape.attribute("strokecolor").is_none() {
        "none".to_string()
    } else {
        vml_stroke_expr(shape, &compiler.styles.theme.colors)
    };
    let rect = format!(
        "#rect(width: {width_expr}, height: {h_pt:.2}pt, fill: rgb(\"{fill_color}\"), stroke: {stroke_expr})"
    );
    let has_para_text = shape
        .ancestors()
        .find(|n| is_w(*n, "p"))
        .is_some_and(|p| {
            p.descendants().any(|n| {
                is_w(n, "t") && n.text().is_some_and(|t| !t.trim().is_empty())
            })
        });
    if has_para_text {
        return None;
    }
    let h_align = match attr_ns(shape, O_NS, "hralign")
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "left" => "left",
        "right" => "right",
        _ => "center",
    };
    Some(format!(
        "/*PARA_FLOAT*/#place(horizon + {h_align}, dy: 2.25pt)[{rect}]"
    ))
}

fn vml_hf_line(
    compiler: &DocxToTypstCompiler,
    shape: Node,
    page: Page,
    footer: bool,
) -> Option<(i64, String)> {
    if !shape.parent().is_some_and(|parent| is_w(parent, "pict"))
        || !in_selected_alternate_content(shape)
        || desc_ns(shape, W_NS, "txbxContent").is_some()
        || child_ns(shape, V_NS, "imagedata").is_some()
        || child_ns(shape, V_NS, "textpath").is_some()
    {
        return None;
    }
    let style = style_map(shape.attribute("style")?);
    if !style
        .get("position")
        .is_some_and(|v| v.eq_ignore_ascii_case("absolute"))
    {
        return None;
    }
    let is_line = is_ns(shape, V_NS, "line");
    let is_thin_conn = is_ns(shape, V_NS, "shape")
        && (vml_shape_spt(shape) == Some("32")
            || attr_ns(shape, O_NS, "connectortype") == Some("straight"));
    if !is_line && !is_thin_conn {
        return None;
    }
    let wrap_node = shape
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "wrap");
    let h_rel = style
        .get("mso-position-horizontal-relative")
        .copied()
        .or_else(|| wrap_node.and_then(|w| w.attribute("anchorx")))
        .unwrap_or("margin");
    let v_rel = style
        .get("mso-position-vertical-relative")
        .copied()
        .or_else(|| wrap_node.and_then(|w| w.attribute("anchory")))
        .unwrap_or("paragraph");
    let base_x = if h_rel.eq_ignore_ascii_case("page") {
        0.0
    } else {
        page.left
    };
    let base_y = if v_rel.eq_ignore_ascii_case("page") {
        0.0
    } else if v_rel.eq_ignore_ascii_case("margin") {
        page.top
    } else if footer {
        page.height - page.footer
    } else {
        page.header
    };

    let (x0, y0, x1, y1) = if is_line {
        let (fx, fy) = vml_pair_pt(shape.attribute("from")?)?;
        let (tx, ty) = vml_pair_pt(shape.attribute("to")?)?;
        let ox = signed_css_len_pt(style.get("margin-left").or_else(|| style.get("left")).copied())
            .unwrap_or(0.0);
        let oy = signed_css_len_pt(style.get("margin-top").or_else(|| style.get("top")).copied())
            .unwrap_or(0.0);
        (base_x + ox + fx, base_y + oy + fy, base_x + ox + tx, base_y + oy + ty)
    } else {
        let w = parse_css_len_pt(style.get("width").copied()).unwrap_or(0.0);
        let h = parse_css_len_pt(style.get("height").copied()).unwrap_or(0.0);
        if (w >= 2.0 && h >= 2.0) || w.hypot(h) < 2.0 {
            return None;
        }
        let ox = signed_css_len_pt(style.get("margin-left").or_else(|| style.get("left")).copied())
            .unwrap_or(0.0);
        let oy = signed_css_len_pt(style.get("margin-top").or_else(|| style.get("top")).copied())
            .unwrap_or(0.0);
        let flip = style.get("flip").copied().unwrap_or("");
        let (mut ax, mut bx) = (base_x + ox, base_x + ox + w);
        let (mut ay, mut by) = (base_y + oy, base_y + oy + h);
        if flip.contains('x') {
            std::mem::swap(&mut ax, &mut bx);
        }
        if flip.contains('y') {
            std::mem::swap(&mut ay, &mut by);
        }
        (ax, ay, bx, by)
    };
    if (x1 - x0).hypot(y1 - y0) < 0.5 {
        return None;
    }
    let stroke = vml_stroke_expr(shape, &compiler.styles.theme.colors);
    if stroke == "none" {
        return None;
    }
    let (z, _) = vml_z_prefix(&style);
    Some((
        z,
        format!(
            "#place(top + left)[#line(start: ({x0:.2}pt, {y0:.2}pt), end: ({x1:.2}pt, {y1:.2}pt), stroke: {stroke})]"
        ),
    ))
}

/// Ink is saved as a DrawingML content part with a picture in the fallback
/// branch. The picture carries the ink pixels, and the choice carries wrap.
fn vml_ink_fallback_anchor<'a, 'input>(shape: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    const INK: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingInk";
    let fallback = shape.ancestors().find(|node| is_ns(*node, MC_NS, "Fallback"))?;
    if !in_selected_alternate_content(shape) {
        return None;
    }
    let alternate = fallback.parent()?;
    alternate.children().filter(|node| is_ns(*node, MC_NS, "Choice")).find_map(|choice| {
        if !choice.attribute("Requires")?.split_ascii_whitespace()
            .any(|prefix| choice.lookup_namespace_uri(Some(prefix)) == Some(INK))
        {
            return None;
        }
        choice.descendants().find(|&node| {
            is_ns(node, WP_NS, "anchor") && child_ns(node, WP_NS, "wrapNone").is_some()
                && desc_ns(node, "http://schemas.microsoft.com/office/word/2010/wordml", "contentPart").is_some()
        })
    })
}

fn vml_ink_fallback(
    compiler: &mut DocxToTypstCompiler,
    shape: Node,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<String> {
    let image = child_ns(shape, V_NS, "imagedata")?;
    let anchor = vml_ink_fallback_anchor(shape)?;
    let style = style_map(shape.attribute("style")?);
    let size = |key| parse_css_len_pt(style.get(key).copied()).filter(|v| v.is_finite() && *v > 0.0);
    let (width, height) = (size("width")?, size("height")?);
    let page = compiler.backdrop_page;
    let mirror_margins = compiler.styles.settings.mirror_margins;
    let place = |art: &str| super::drawing_layout::body_paragraph_wrap_none(
        anchor, art, width, page.column_width(), page.left, page.width, mirror_margins,
    );
    place("")?;
    let target = resolve_zip_target(part, rels.get(attr_ns(image, R_NS, "id")?)?);
    let path = compiler.extract_image_with_crop(&target, None)?;
    place(&format!("#image(\"{path}\", width: {width:.3}pt, height: {height:.3}pt)"))
}

fn vml_page_picture_marker(
    compiler: &mut DocxToTypstCompiler,
    shape: Node,
    part: &str,
    rels: &HashMap<String, String>,
    run: &RPr,
) -> Option<String> {
    let (anchor, image) = vml_page_picture(shape)?;
    let id = attr_ns(image, R_NS, "id").or_else(|| attr_ns(image, O_NS, "relid"))?;
    let target = resolve_zip_target(part, rels.get(id)?);
    let path = compiler.extract_image(&target)?;
    let art = if let Some(crop) = PictureCrop::from_vml(image) {
        crop.stretched_frame(&path, anchor.width, anchor.height)?
    } else {
        format!(
            "#image(\"{path}\", width: {:.4}pt, height: {:.4}pt, fit: \"stretch\")",
            anchor.width, anchor.height,
        )
    };
    if anchor.z < 0 {
        return Some(anchor.marker(compiler.backdrop_page, run, art, None));
    }
    Some(format!(
        "#box(width: 0pt, height: 0pt)[#context {{ let p = here().position(); \
         place(top + left, dx: {:.4}pt - p.x, dy: {:.4}pt - p.y)[{art}] }}]",
        anchor.x.position, anchor.y.position,
    ))
}

pub(super) fn vml_textbox_marker(
    compiler: &mut DocxToTypstCompiler,
    shape: Node,
    part: &str,
    rels: &HashMap<String, String>,
    paragraph: &super::PPr,
) -> Option<String> {
    if let Some((anchor, textbox)) = vml_page_textbox(shape) {
        let children: Vec<_> = child_w(textbox, "txbxContent")?
            .children()
            .filter(|n| is_w(*n, "p") || is_w(*n, "tbl") || is_w(*n, "sdt"))
            .collect();
        if children.is_empty() {
            return None;
        }
        let mut insets = [7.2, 3.6, 7.2, 3.6];
        if let Some(inset) = textbox.attribute("inset") {
            for (slot, value) in insets.iter_mut().zip(inset.split(',')) {
                if let Some(value) = parse_css_len_pt(Some(value)) {
                    *slot = value;
                }
            }
        }
        let [left, top, right, bottom] = insets;
        let width = (anchor.width - left - right).max(1.0);
        let height = (anchor.height - top - bottom).max(1.0);
        let mut fields = FieldState::default();
        let code = compiler.render_block_list(
            &children, width, height, part, rels,
            None, None, false, false, true, false, false, &mut fields, None,
        );
        if code.trim().is_empty() {
            return None;
        }
        let art = format!(
            "#block(width: {:.4}pt, height: {:.4}pt, clip: true, above: 0pt, below: 0pt)[\n\
             #pad(left: {left:.4}pt, top: {top:.4}pt, right: {right:.4}pt, bottom: {bottom:.4}pt)[{code}]]",
            anchor.width, anchor.height,
        );
        let run = paragraph.p_mark_rpr.as_ref().unwrap_or(&paragraph.rpr);
        return Some(anchor.marker(compiler.backdrop_page, run, art, None));
    }
    if !in_selected_alternate_content(shape) {
        return None;
    }
    if let Some(hr) = vml_inline_horizontal_rule(compiler, shape) {
        return Some(hr);
    }
    if let Some(line) = vml_positioned_line_or_connector(compiler, shape) {
        return Some(line);
    }
    let run = paragraph.p_mark_rpr.as_ref().unwrap_or(&paragraph.rpr);
    vml_ink_fallback(compiler, shape, part, rels)
        .or_else(|| vml_page_picture_marker(compiler, shape, part, rels, run))
        .or_else(|| vml_positioned_textbox_float(compiler, shape, part, rels))
}

fn opacity(value: &str) -> Option<f64> {
    let (raw, denom) = if let Some(percent) = value.strip_suffix('%') {
        (percent, 100.0)
    } else if let Some(fixed) = value.strip_suffix('f') {
        (fixed, 65_536.0)
    } else {
        (value, 1.0)
    };
    let alpha = raw.parse::<f64>().ok()? / denom;
    alpha.is_finite().then(|| alpha.clamp(0.0, 1.0))
}

fn hex_color(color: &str) -> Option<&str> {
    let token = color.split_ascii_whitespace().next()?;
    if let Some(hex) = token.strip_prefix('#') {
        return (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex);
    }
    if token.len() == 6 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(token);
    }
    // Standard VML/HTML1 named colors (e.g. Word's built-in `fillcolor="silver"` watermark).
    let named = match token.to_ascii_lowercase().as_str() {
        "black" => "000000",
        "silver" => "C0C0C0",
        "gray" | "grey" => "808080",
        "white" => "FFFFFF",
        "maroon" => "800000",
        "red" => "FF0000",
        "purple" => "800080",
        "fuchsia" | "magenta" => "FF00FF",
        "green" => "008000",
        "lime" => "00FF00",
        "olive" => "808000",
        "yellow" => "FFFF00",
        "navy" => "000080",
        "blue" => "0000FF",
        "teal" => "008080",
        "aqua" | "cyan" => "00FFFF",
        _ => return None,
    };
    Some(named)
}

struct TextMark<'a> {
    text: &'a str,
    family: &'a str,
    color: &'a str,
    alpha: f64,
    angle: f64,
    width: f64,
    height: f64,
    center_h: bool,
    center_v: bool,
}

impl TextMark<'_> {
    fn outlined(&self, compiler: &mut DocxToTypstCompiler, x: f64, y: f64) -> String {
        let Self {
            text,
            family,
            color,
            alpha,
            angle,
            width,
            height,
            center_h,
            center_v,
        } = *self;
        let Some((svg, dx_center, dy_center)) =
            wordart::svg(text, family, color, alpha, width, height, angle)
        else {
            return self.placed(x, y);
        };
        let x = if center_h { x + dx_center } else { x };
        let y = if center_v { y + dy_center } else { y };
        compiler.image_counter += 1;
        let name = format!("media/backdrop_{}.svg", compiler.image_counter);
        compiler
            .virtual_files
            .insert(name.clone(), svg.into_bytes());
        format!(
            r#"#place(top + left, dx: {x:.4}pt, dy: {y:.4}pt)[#box(width: {width:.4}pt, height: {height:.4}pt)[#rotate({angle:.4}deg, origin: center + horizon, image("{name}", width: {width:.4}pt, height: {height:.4}pt))]]"#
        )
    }

    fn placed(&self, x: f64, y: f64) -> String {
        let (font, weight) = if let Some(family) = self.family.strip_suffix(" Light") {
            (family, 200)
        } else {
            (self.family, 400)
        };
        let font = typst_str(font);
        let text = typst_str(self.text);
        let alpha = (self.alpha * 255.0).round() as u8;
        let Self {
            color,
            angle,
            width,
            height,
            ..
        } = self;
        format!(
            r##"#place(top + left, dx: {x:.4}pt, dy: {y:.4}pt)[
#box(width: {width:.4}pt, height: {height:.4}pt)[#align(center + horizon)[#context {{
    let glyphs = text(font: ({font}, "Liberation Sans"), weight: {weight}, size: 64pt,
        top-edge: "bounds", bottom-edge: "bounds", fill: rgb("#{color}{alpha:02X}"), {text})
    let ink = measure(glyphs)
    if ink.width > 0pt and ink.height > 0pt {{
        rotate({angle:.4}deg, origin: center + horizon, scale(
            x: {width:.4}pt / ink.width * 100%, y: {height:.4}pt / ink.height * 100%,
            origin: center + horizon, glyphs))
    }}
}}]]]"##
        )
    }
}

fn vml_watermark<'a>(node: Node<'a, '_>, page: Page) -> Option<(i64, TextMark<'a>, f64, f64)> {
    let path = child_ns(node, V_NS, "textpath")?;
    let text = path.attribute("string")?;
    if text.trim().is_empty() {
        return None;
    }
    let style = style_map(node.attribute("style")?);
    if style.get("position").copied() != Some("absolute") {
        return None;
    }
    let z = style
        .get("z-index")
        .and_then(|n| n.parse::<i64>().ok())
        .unwrap_or(0);
    if z >= 0
        && !node
            .attribute("id")
            .is_some_and(|id| id.starts_with("PowerPlusWaterMarkObject"))
    {
        return None;
    }
    let length = |name| parse_css_len_pt(style.get(name).copied()).filter(|x| x.is_finite());
    let width = length("width")?;
    let height = length("height")?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let font_style = style_map(path.attribute("style").unwrap_or(""));
    let family = font_style
        .get("font-family")
        .copied()
        .unwrap_or("Liberation Sans")
        .trim_matches(['"', '\'']);
    let color = node
        .attribute("fillcolor")
        .and_then(hex_color)
        .unwrap_or("808080");
    let alpha = child_ns(node, V_NS, "fill")
        .and_then(|n| n.attribute("opacity"))
        .and_then(opacity)
        .unwrap_or(1.0);
    let angle = style
        .get("rotation")
        .and_then(|n| n.trim_end_matches("deg").parse::<f64>().ok())
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
        .rem_euclid(360.0);
    let (x0, xspan) = if style.get("mso-position-horizontal-relative").copied() == Some("page") {
        (0.0, page.width)
    } else {
        (page.left, page.text_width())
    };
    let (y0, yspan) = if style.get("mso-position-vertical-relative").copied() == Some("page") {
        (0.0, page.height)
    } else {
        (page.top, page.text_height())
    };
    let pos = |key| style.get(key).copied().unwrap_or("");
    let x = x0
        + length("margin-left").unwrap_or(0.0)
        + relative(pos("mso-position-horizontal"), xspan, width);
    let y = y0
        + length("margin-top").unwrap_or(0.0)
        + relative(pos("mso-position-vertical"), yspan, height);
    let mark = TextMark {
        text,
        family,
        color,
        alpha,
        angle,
        width,
        height,
        center_h: pos("mso-position-horizontal") == "center",
        center_v: pos("mso-position-vertical") == "center",
    };
    Some((z, mark, x, y))
}

pub(super) fn vml_fixed_fraction(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    let (raw, denom) = if let Some(percent) = trimmed.strip_suffix('%') {
        (percent, 100.0)
    } else if let Some(fixed) = trimmed.strip_suffix(['f', 'F']) {
        (fixed, 65_536.0)
    } else {
        (trimmed, 1.0)
    };
    let parsed = raw.parse::<f64>().ok()? / denom;
    parsed.is_finite().then_some(parsed)
}

fn apply_vml_washout(raw: &[u8], gain: f64, blacklevel: f64) -> Option<Vec<u8>> {
    let mut img = image::load_from_memory(raw).ok()?.to_rgba8();
    let washout = gain < 1.0 && blacklevel > 0.0;
    for px in img.pixels_mut() {
        for ch in 0..3 {
            let v = f64::from(px[ch]) / 255.0;
            let out = if washout {
                ((v + blacklevel) * gain + (1.0 - gain)).clamp(0.0, 1.0)
            } else {
                ((v - 0.5) * gain + 0.5 + blacklevel).clamp(0.0, 1.0)
            };
            px[ch] = (out * 255.0).round() as u8;
        }
    }
    let mut encoded = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut encoded), image::ImageFormat::Png)
        .ok()?;
    Some(encoded)
}

fn vml_picture_watermark(
    compiler: &mut DocxToTypstCompiler,
    node: Node,
    page: Page,
    part: &str,
    rels: &HashMap<String, String>,
) -> Option<(i64, String)> {
    let imdata = child_ns(node, V_NS, "imagedata")?;
    let style = style_map(node.attribute("style")?);
    if style.get("position").copied() != Some("absolute") {
        return None;
    }
    let z = style
        .get("z-index")
        .and_then(|n| n.parse::<i64>().ok())
        .unwrap_or(0);
    let is_watermark_id = node
        .attribute("id")
        .is_some_and(|id| id.starts_with("WordPictureWatermark"));
    if z >= 0 && !is_watermark_id {
        return None;
    }
    let signed_length = |name| {
        let raw = style.get(name).copied()?;
        let value = parse_css_len_pt(Some(raw.trim_start_matches(['+', '-'])))
            .filter(|x| x.is_finite())?;
        Some(if raw.starts_with('-') { -value } else { value })
    };
    let width = signed_length("width").filter(|w| *w > 0.0 && *w <= 14_400.0)?;
    let height = signed_length("height").filter(|h| *h > 0.0 && *h <= 14_400.0)?;
    let rid = attr_ns(imdata, R_NS, "id").or_else(|| attr_ns(imdata, O_NS, "relid"))?;
    let target = rels.get(rid)?;
    let zip_target = resolve_zip_target(part, target);

    let gain = imdata
        .attribute("gain")
        .and_then(vml_fixed_fraction)
        .unwrap_or(1.0);
    let blacklevel = imdata
        .attribute("blacklevel")
        .and_then(vml_fixed_fraction)
        .unwrap_or(0.0);
    let needs_tone = (gain - 1.0).abs() > 1e-4 || blacklevel.abs() > 1e-4;
    let rel = if needs_tone {
        let raw = compiler.parts.get(&zip_target)?;
        if let Some(png) = apply_vml_washout(raw, gain, blacklevel) {
            compiler.image_counter += 1;
            let path = format!("media/vml_wm_{}.png", compiler.image_counter);
            compiler.virtual_files.insert(path.clone(), png);
            path
        } else {
            compiler.extract_image(&zip_target)?
        }
    } else {
        compiler.extract_image(&zip_target)?
    };

    let wrap = node
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "wrap");
    let h_rel = style
        .get("mso-position-horizontal-relative")
        .copied()
        .or_else(|| wrap.and_then(|w| w.attribute("anchorx")))
        .unwrap_or("margin");
    let v_rel = style
        .get("mso-position-vertical-relative")
        .copied()
        .or_else(|| wrap.and_then(|w| w.attribute("anchory")))
        .unwrap_or("margin");
    let (x0, xspan) = if h_rel == "page" {
        (0.0, page.width)
    } else {
        (page.left, page.text_width())
    };
    let (y0, yspan) = if v_rel == "page" {
        (0.0, page.height)
    } else {
        (page.top, page.text_height())
    };
    let pos = |key| style.get(key).copied().unwrap_or("");
    let x = x0
        + signed_length("margin-left").unwrap_or(0.0)
        + relative(pos("mso-position-horizontal"), xspan, width);
    let y = y0
        + signed_length("margin-top").unwrap_or(0.0)
        + relative(pos("mso-position-vertical"), yspan, height);
    let placed = format!(
        "#place(top + left, dx: {x:.4}pt, dy: {y:.4}pt)[#image(\"{rel}\", width: {width:.4}pt, height: {height:.4}pt, fit: \"stretch\")]"
    );
    Some((z, placed))
}

fn modern_watermark(
    compiler: &mut DocxToTypstCompiler,
    graphic: Node,
    anchor: &Anchor,
    page: Page,
    footer: bool,
) -> Option<String> {
    let warp = desc_ns(graphic, A_NS, "prstTxWarp")?;
    if warp.attribute("prst") != Some("textPlain") {
        return None;
    }
    let box_text = desc_ns(graphic, W_NS, "txbxContent")?;
    let text = iter_text(box_text);
    if text.trim().is_empty() {
        return None;
    }
    let style = desc_ns(box_text, W_NS, "rFonts");
    let family = style
        .and_then(|n| attr_w(n, "ascii"))
        .unwrap_or("Liberation Sans");
    let angle = desc_ns(graphic, A_NS, "xfrm")
        .and_then(|n| n.attribute("rot"))
        .and_then(|v| v.parse::<i32>().ok())
        .map_or(0.0, |v| f64::from(v) / 60_000.0);
    let c = desc_ns(graphic, A_NS, "solidFill").and_then(|n| child_ns(n, A_NS, "srgbClr"));
    let color = c
        .and_then(|n| n.attribute("val"))
        .and_then(hex_color)
        .unwrap_or("808080");
    let alpha = c
        .and_then(|n| child_ns(n, A_NS, "alpha"))
        .and_then(|n| n.attribute("val"))
        .and_then(|v| v.parse::<i32>().ok())
        .map_or(1.0, |v| (f64::from(v) / 100_000.0).clamp(0.0, 1.0));
    let mark = TextMark {
        text: &text,
        family,
        color,
        alpha,
        angle,
        width: anchor.width,
        height: anchor.height,
        center_h: false,
        center_v: false,
    };
    Some(anchor.furniture(page, footer, &mark.outlined(compiler, 0.0, 0.0)))
}

fn alternate_branch<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    node.ancestors()
        .find(|n| is_ns(*n, MC_NS, "Choice") || is_ns(*n, MC_NS, "Fallback"))
        .and_then(|n| n.parent())
}

fn anchor_only_footer_line_height(
    root: Node,
    anchor: Node,
    styles: &crate::styles::StyleResolver,
) -> Option<f64> {
    // A wrapping-free picture does not determine the height of this footer.
    // Its paragraph mark still supplies one line above the footer edge.
    let paragraph = root.first_element_child()?;
    if !is_w(paragraph, "p")
        || paragraph.next_sibling_element().is_some()
        || !anchor.ancestors().any(|node| node == paragraph)
        || !super::drawing_layout::is_anchor_only_paragraph(paragraph)
    {
        return None;
    }
    let props = styles.resolve_paragraph(paragraph, None, None);
    let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
    let (_, height) = crate::metrics::compute_typst_leading(
        Some(&mark.font),
        mark.size_pt,
        props.line_val,
        props.line_rule.as_deref(),
        mark.bold,
        mark.italic,
    );
    Some(height + props.space_after_pt)
}

pub(super) fn furniture(
    compiler: &mut DocxToTypstCompiler,
    root: Node,
    part: &str,
    rels: &HashMap<String, String>,
    footer: bool,
) -> String {
    let page = compiler.backdrop_page;
    let mut entries = Vec::new();
    let mut modern = Vec::new();
    for node in root.descendants().filter(|n| {
        is_ns(*n, WP_NS, "anchor") && in_selected_alternate_content(*n)
    }) {
        // A page-anchored rule in a running story can cross the body's margin
        // without becoming an inline object in the header or footer.
        if let Some(entry) = running_page_grouped_rule(compiler, node, footer) {
            if let Some(alt) = alternate_branch(node) {
                modern.push(alt);
            }
            entries.push(entry);
            continue;
        }
        if !(behind(node) || is_hf_background(node, page) || is_page_furniture_rule(node, page)) {
            continue;
        }
        let Some(mut anch) = Anchor::new(node, page, None) else {
            continue;
        };
        let Some(graphic) = drawing::graphic(node) else {
            continue;
        };
        if footer && is_ns(graphic, PIC_NS, "pic") {
            anch.resolve_footer_line(page, root, node, &compiler.styles);
        }
        let mark = is_ns(graphic, WPS_NS, "wsp")
            .then(|| modern_watermark(compiler, graphic, &anch, page, footer))
            .flatten();
        let overlay = mark.or_else(|| {
            if !drawing::has_backdrop_shape(graphic) && !is_page_furniture_rule(node, page) {
                return None;
            }
            let image = art(compiler, graphic, &anch, part, rels)?;
            let running_picture = !footer
                && behind(node)
                && anch.width >= page.text_width()
                && anch.height >= page.text_height() * 0.9
                && is_ns(graphic, PIC_NS, "pic")
                && !matches!(node.attribute("simplePos"), Some("1" | "true"))
                && child_ns(node, WP_NS, "positionV").is_some_and(|position| {
                    position.attribute("relativeFrom") == Some("margin")
                        && child_ns(position, WP_NS, "posOffset").is_some()
                });
            if running_picture {
                // A header can push the text margin down. A margin-relative
                // background picture follows that margin on the laid-out page.
                Some(format!(
                    "#context {{ let delta = calc.max(0pt, (if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}).length - {:.4}pt); \
                     place(top + left, dx: {:.4}pt, dy: {:.4}pt + delta)[{image}] }}",
                    page.top, anch.x.position, anch.y.position,
                ))
            } else {
                Some(anch.furniture(page, footer, &image))
            }
        });
        if let Some(overlay) = overlay {
            if let Some(alt) = alternate_branch(node) {
                modern.push(alt);
            }
            entries.push((anch.z, overlay));
        }
    }
    for shape in root
        .descendants()
        .filter(|n| is_ns(*n, V_NS, "shape") || is_ns(*n, V_NS, "line"))
    {
        if alternate_branch(shape).is_some_and(|n| modern.contains(&n)) {
            continue;
        }
        if is_ns(shape, V_NS, "shape") {
            if let Some((z, mark, x, y)) = vml_watermark(shape, page) {
                entries.push((z, mark.outlined(compiler, x, y)));
                continue;
            } else if let Some((z, placed)) = vml_picture_watermark(compiler, shape, page, part, rels) {
                entries.push((z, placed));
                continue;
            }
        }
        if let Some((z, placed)) = vml_hf_line(compiler, shape, page, footer) {
            entries.push((z, placed));
        }
    }
    entries.sort_by_key(|(z, _)| *z);
    let mut result = String::new();
    for (_, entry) in entries {
        let _ = writeln!(result, "{entry}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn running_header_band_has_the_same_origin_for_page_and_paragraph_anchors() {
        let page = Page {
            width: 400.0, height: 500.0, left: 40.0, right: 40.0,
            top: 72.0, header: 30.0, ..Page::default()
        };
        let xml = format!(
            r#"<w:hdr xmlns:w="{W_NS}" xmlns:a="{A_NS}" xmlns:wp="{WP_NS}" xmlns:wps="{WPS_NS}">
              <w:p><w:r><w:drawing><wp:anchor behindDoc="0">
                <wp:positionH relativeFrom="column"><wp:posOffset>-508000</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>-381000</wp:posOffset></wp:positionV>
                <wp:extent cx="5080000" cy="635000"/><wp:wrapNone/>
                <a:graphic><a:graphicData><wps:wsp><wps:spPr>
                  <a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="003366"/></a:solidFill>
                </wps:spPr></wps:wsp></a:graphicData></a:graphic>
              </wp:anchor></w:drawing></w:r></w:p>
            </w:hdr>"#,
        );
        let page_anchor = xml.replace(r#"relativeFrom="paragraph"><wp:posOffset>-381000"#,
                                      r#"relativeFrom="page"><wp:posOffset>0"#);
        for xml in [&xml, &page_anchor] {
            let doc = Document::parse(xml).unwrap();
            let node = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
            assert!(is_furniture_backdrop(node, page));
            let anchor = Anchor::new(node, page, None).unwrap();
            let overlay = anchor.furniture(page, false, "BAND");
            assert!(overlay.contains("dx: 0.0000pt, dy: 0.0000pt"));
        }

        for xml in [
            xml.replace("635000", "1016000"),
            xml.replace("<w:p><w:r>", "<w:p/><w:p><w:r>"),
            xml.replace("5080000", "1270000"),
            xml.replace("</w:hdr>", "<w:p><w:r><w:t>Header text</w:t></w:r></w:p></w:hdr>"),
        ] {
            let doc = Document::parse(&xml).unwrap();
            let node = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
            assert!(!is_furniture_backdrop(node, page));
        }
    }

    #[test]
    fn quarter_turn_picture_resolves_against_the_sheet_between_hard_breaks() {
        let xml = format!(
            r#"<w:body xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
                xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
                <w:p><w:r><w:br w:type="page"/><w:lastRenderedPageBreak/><w:drawing><wp:anchor>
                    <wp:positionH relativeFrom="margin"><wp:posOffset>1270000</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>-1270000</wp:posOffset></wp:positionV>
                    <wp:extent cx="6985000" cy="9525000"/>
                    <wp:wrapTight/>
                    <a:graphic><a:graphicData><pic:pic><pic:spPr>
                        <a:xfrm rot="16200000"/>
                    </pic:spPr></pic:pic></a:graphicData></a:graphic>
                </wp:anchor></w:drawing><w:br w:type="page"/></w:r></w:p>
            </w:body>"#,
        );
        let page = Page {
            width: 850.0, height: 650.0, left: 50.0, right: 50.0,
            top: 50.0, bottom: 50.0, ..Page::default()
        };
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        let (_, frame, rotation) = isolated_page_picture_frame(anchor, page).unwrap();
        assert_eq!((frame.x.position, frame.y.position, rotation), (50.0, 50.0, 270.0));

        let soft = xml.replacen("<w:br w:type=\"page\"/>", "", 1);
        let doc = roxmltree::Document::parse(&soft).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        assert!(isolated_page_picture_frame(anchor, page).is_none());
    }

    #[test]
    fn group_fill_preserves_inherited_color_and_alpha() {
        let xml = format!(
            r#"<wpg:wgp xmlns:wpg="{WPG_NS}" xmlns:wps="{WPS_NS}" xmlns:a="{A_NS}">
                <wpg:grpSpPr><a:solidFill><a:srgbClr val="123456">
                    <a:alpha val="65000"/>
                </a:srgbClr></a:solidFill></wpg:grpSpPr>
                <wps:wsp><wps:spPr><a:grpFill/></wps:spPr></wps:wsp>
                <wpg:grpSp><wpg:grpSpPr><a:grpFill/></wpg:grpSpPr>
                    <wps:wsp><wps:spPr><a:grpFill/></wps:spPr></wps:wsp>
                    <wps:wsp><wps:spPr><a:noFill/></wps:spPr></wps:wsp>
                </wpg:grpSp>
            </wpg:wgp>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let normalized = group_with_inherited_solid_fills(doc.root_element(), &HashMap::new())
            .unwrap();
        let doc = Document::parse(&normalized).unwrap();
        let colors: Vec<_> = doc.descendants()
            .filter(|n| is_ns(*n, WPS_NS, "wsp"))
            .map(|shape| {
                let props = child_ns(shape, WPS_NS, "spPr").unwrap();
                child_ns(props, A_NS, "solidFill").and_then(|solid| {
                    crate::xml_util::resolve_drawing_color_rgba(solid, &HashMap::new())
                })
            })
            .collect();
        assert_eq!(
            colors,
            vec![Some(("#123456".to_string(), 0.65)), Some(("#123456".to_string(), 0.65)), None]
        );
    }

    #[test]
    fn cover_overlay_requires_a_page_sized_anchor_and_the_same_inline_picture() {
        let xml = format!(r#"<w:body xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
              xmlns:r="{R_NS}" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
            <w:p><w:r><w:drawing><wp:inline>
              <wp:extent cx="6604000" cy="9525000"/>
              <a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="cover"/>
              </pic:blipFill></pic:pic></a:graphicData></a:graphic>
            </wp:inline></w:drawing></w:r>
            <w:r><w:drawing><wp:anchor>
              <wp:extent cx="7620000" cy="10668000"/>
              <wp:positionH relativeFrom="margin"><wp:posOffset>-508000</wp:posOffset></wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:posOffset>-508000</wp:posOffset></wp:positionV>
              <wp:wrapTopAndBottom/>
              <a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="cover"/>
              </pic:blipFill></pic:pic></a:graphicData></a:graphic>
            </wp:anchor></w:drawing></w:r></w:p>
          </w:body>"#);
        let page = Page { width: 600.0, height: 840.0, left: 40.0, right: 40.0,
                          top: 40.0, ..Page::default() };
        let inset = Page { bottom: 40.0, ..page };
        let other = xml.replacen(r#"embed="cover""#, r#"embed="other""#, 1);
        for (xml, page, expected) in [(&xml, page, true), (&xml, inset, false), (&other, page, false)] {
            let tree = roxmltree::Document::parse(xml).unwrap();
            let node = desc_ns(tree.root_element(), WP_NS, "anchor").unwrap();
            assert_eq!(top_bottom_cover_anchor(node, page).is_some(), expected);
        }
    }

    #[test]
    fn cell_textbox_group_uses_anchor_before_spacing_after_nested_table() {
        let xml = format!(
            r#"<w:tc xmlns:w="{W_NS}" xmlns:wpg="{WPG_NS}">
                <w:tbl/><w:p/><w:p/><wpg:wgp/>
            </w:tc>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let cell = doc.root_element();
        let group = child_ns(cell, WPG_NS, "wgp").unwrap();
        let styles = crate::styles::StyleResolver::new(&HashMap::new());
        let first = child_w(cell, "p").unwrap();
        let second = first.next_sibling_element().unwrap();
        let mut paragraph = styles.resolve_paragraph(first, None, None);
        paragraph.space_before_pt = 8.0;
        assert_eq!(cell_textbox_group_space_before(group, first, &paragraph), 8.0);
        assert_eq!(cell_textbox_group_space_before(group, second, &paragraph), 0.0);
    }

    #[test]
    fn grouped_connector_inherits_paint_alongside_local_arrowheads() {
        let xml = format!(
            r#"<root xmlns:wpg="{WPG_NS}" xmlns:wps="{WPS_NS}" xmlns:a="{A_NS}" xmlns:wp="{WP_NS}">
                <wp:extent cx="1270000" cy="1270000"/>
                <wpg:wgp>
                    <wps:wsp>
                        <wps:spPr><a:prstGeom prst="straightConnector1"/>
                            <a:ln><a:tailEnd type="triangle"/></a:ln>
                        </wps:spPr>
                        <wps:style><a:lnRef idx="1"><a:schemeClr val="accent1"/></a:lnRef></wps:style>
                    </wps:wsp>
                    <wps:wsp>
                        <wps:spPr><a:prstGeom prst="straightConnector1"/>
                            <a:ln><a:noFill/><a:tailEnd type="triangle"/></a:ln>
                        </wps:spPr>
                        <wps:style><a:lnRef idx="1"><a:schemeClr val="accent1"/></a:lnRef></wps:style>
                    </wps:wsp>
                </wpg:wgp>
            </root>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();
        let group = child_ns(root, WPG_NS, "wgp").unwrap();
        let extent = child_ns(root, WP_NS, "extent").unwrap();
        let colors = HashMap::from([("accent1".to_string(), "#4472C4".to_string())]);
        let inline = inline_group_with_inherited_line_paint(group, extent, &colors).unwrap();
        let normalized = Document::parse(&inline).unwrap();
        let lines: Vec<_> = normalized.descendants().filter(|node| is_ns(*node, A_NS, "ln")).collect();
        let brush = child_ns(lines[0], A_NS, "solidFill").unwrap();
        let color = child_ns(brush, A_NS, "srgbClr").unwrap();
        assert_eq!(color.attribute("val"), Some("4472C4"));
        assert!(child_ns(lines[0], A_NS, "tailEnd").is_some());
        assert!(child_ns(lines[1], A_NS, "noFill").is_some());
        assert!(child_ns(lines[1], A_NS, "solidFill").is_none());
    }

    #[test]
    fn square_wrap_keeps_the_frame_while_stretching_the_source_crop() {
        let xml = format!(
            r#"<w:document xmlns:w="{W_NS}" xmlns:a="{A_NS}" xmlns:wp="{WP_NS}"
                   xmlns:r="{R_NS}" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
                   xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing">
              <w:body><w:p><w:r><w:drawing><wp:anchor>
                <wp:positionH relativeFrom="column"><wp:posOffset>4419600</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>254000</wp:posOffset></wp:positionV>
                <wp:extent cx="1524000" cy="1270000"/><wp:wrapSquare wrapText="left"/>
                <a:graphic><a:graphicData><pic:pic>
                  <pic:blipFill><a:blip r:embed="photo"/>
                    <a:srcRect l="20000" t="10000"/><a:stretch><a:fillRect/></a:stretch>
                  </pic:blipFill>
                  <pic:spPr><a:prstGeom prst="rect"/></pic:spPr>
                </pic:pic></a:graphicData></a:graphic>
                <wp14:sizeRelH relativeFrom="page"><wp14:pctWidth>0</wp14:pctWidth></wp14:sizeRelH>
                <wp14:sizeRelV relativeFrom="page"><wp14:pctHeight>0</wp14:pctHeight></wp14:sizeRelV>
              </wp:anchor></w:drawing></w:r></w:p>
              <w:p><w:r><w:t>Text beside the drawing.</w:t></w:r></w:p>
              <w:sectPr><w:pgSz w:w="12240" w:h="15840"/>
                <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
              </w:sectPr></w:body>
            </w:document>"#
        );
        let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="photo" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image"
                        Target="media/photo.png"/>
        </Relationships>"#;
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(5, 4)
            .write_to(&mut png, image::ImageFormat::Png).unwrap();
        let build = |xml: &str| {
            let mut buffer = Vec::new();
            let mut zip = zip::ZipWriter::new(Cursor::new(&mut buffer));
            for (path, data) in [
                ("word/document.xml", xml.as_bytes()),
                ("word/_rels/document.xml.rels", rels.as_slice()),
                ("word/media/photo.png", png.get_ref().as_slice()),
            ] {
                zip.start_file(path, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut zip, data).unwrap();
            }
            zip.finish().unwrap();
            DocxToTypstCompiler::from_docx_bytes(&buffer).unwrap().build_typst().unwrap()
        };
        let typst = build(&xml);
        assert!(typst.contains("dc-float-excl:R:20.000:120.000:120.000:"));
        assert!(typst.contains("width: 120.00pt, height: 100.00pt, clip: true"));
        assert!(typst.contains("width: 150.0000pt, height: 111.1111pt, fit: \"stretch\""));

        let typst = build(&xml.replace(r#"<a:srcRect l="20000" t="10000"/>"#, "<a:srcRect/>"));
        assert!(typst.contains("dc-float-excl:R:20.000:120.000:120.000:"));
        assert!(typst.contains("width: 120.00pt, height: 100.00pt, fit: \"stretch\""));
    }

    #[test]
    fn multicolumn_shape_alignment_uses_the_physical_page_width() {
        let xml = format!(r#"<w:document xmlns:w="{W_NS}" xmlns:a="{A_NS}" xmlns:wp="{WP_NS}"
                   xmlns:wps="{WPS_NS}">
          <w:body><w:p><w:r><w:drawing><wp:anchor>
            <wp:positionH relativeFrom="page"><wp:align>right</wp:align></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>254000</wp:posOffset></wp:positionV>
            <wp:extent cx="7950200" cy="1270000"/><wp:wrapNone/>
            <a:graphic><a:graphicData><wps:wsp><wps:spPr>
              <a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="123456"/></a:solidFill>
            </wps:spPr></wps:wsp></a:graphicData></a:graphic>
          </wp:anchor></w:drawing></w:r></w:p>
          <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:cols w:num="2"/></w:sectPr></w:body>
        </w:document>"#);
        let mut buffer = Vec::new();
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut buffer));
        zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, xml.as_bytes()).unwrap();
        zip.finish().unwrap();
        let typst = DocxToTypstCompiler::from_docx_bytes(&buffer)
            .unwrap().build_typst().unwrap();
        assert!(typst.contains("dx: -14.000pt - _p.x"), "{typst}");
        assert!(typst.contains("width: 626.000pt, height: 100.000pt"), "{typst}");
    }

    #[test]
    fn vml_page_pictures_render_on_the_authored_layer() {
        let xml = format!(r#"<w:document xmlns:w="{W_NS}" xmlns:v="{V_NS}" xmlns:o="{O_NS}"
                   xmlns:w10="urn:schemas-microsoft-com:office:word">
          <w:body><w:p><w:r><w:pict>
            <v:shape style="position:absolute;mso-position-horizontal-relative:page;
              mso-position-vertical-relative:page;left:8pt;top:24pt;width:80pt;height:60pt;z-index:-3">
              <v:imagedata o:relid="picture" cropleft="25%"/><w10:wrap type="none"/>
            </v:shape>
          </w:pict></w:r></w:p></w:body>
        </w:document>"#);
        let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="picture" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image"
                        Target="media/picture.png"/>
        </Relationships>"#;
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(5, 4)
            .write_to(&mut png, image::ImageFormat::Png).unwrap();
        let build = |xml: &str| {
            let mut buffer = Vec::new();
            let mut zip = zip::ZipWriter::new(Cursor::new(&mut buffer));
            for (path, data) in [
                ("word/document.xml", xml.as_bytes()),
                ("word/_rels/document.xml.rels", rels.as_slice()),
                ("word/media/picture.png", png.get_ref().as_slice()),
            ] {
                zip.start_file(path, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut zip, data).unwrap();
            }
            zip.finish().unwrap();
            DocxToTypstCompiler::from_docx_bytes(&buffer).unwrap().build_typst().unwrap()
        };
        let behind = build(&xml);
        assert!(behind.contains("metadata((z: -3, x: 8.0000pt, y: 24.0000pt"));
        assert!(behind.contains("width: 106.6667pt, height: 60.0000pt, fit: \"stretch\""));
        let foreground = build(&xml.replace("z-index:-3", "z-index:3"));
        assert!(foreground.contains("dx: 8.0000pt - p.x, dy: 24.0000pt - p.y"));
        assert!(foreground.contains("width: 106.6667pt, height: 60.0000pt, fit: \"stretch\""));
    }

    #[test]
    fn anchor_only_footer_uses_the_authored_paragraph_line_box() {
        let xml = format!(
            r#"<w:ftr xmlns:w="{W_NS}" xmlns:wp="{WP_NS}">
               <w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact" w:after="20"/></w:pPr>
               <w:r><w:drawing><wp:anchor/></w:drawing></w:r></w:p>
               </w:ftr>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();
        let anchor = desc_ns(root, WP_NS, "anchor").unwrap();
        let styles = crate::styles::StyleResolver::new(&HashMap::new());
        assert_eq!(anchor_only_footer_line_height(root, anchor, &styles), Some(13.0));
    }

    #[test]
    fn negative_footer_picture_offset_uses_the_line_instead_of_the_image_height() {
        let page = Page {
            width: 612.0, height: 792.0, left: 72.0, right: 72.0,
            top: 54.0, bottom: 54.0, header: 36.0, footer: 36.0, columns: 1, gap: 0.0,
        };
        let styles = crate::styles::StyleResolver::new(&HashMap::new());
        for (reference, expected) in [("paragraph", 723.0), ("page", -20.0)] {
            let xml = format!(
                r#"<w:ftr xmlns:w="{W_NS}" xmlns:wp="{WP_NS}"><w:p>
                <w:pPr><w:spacing w:line="240" w:lineRule="exact" w:after="20"/></w:pPr>
                <w:r><w:drawing><wp:anchor>
                <wp:positionH relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="{reference}"><wp:posOffset>-254000</wp:posOffset></wp:positionV>
                <wp:extent cx="1270000" cy="1270000"/><wp:wrapNone/>
                </wp:anchor></w:drawing></w:r></w:p></w:ftr>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let root = doc.root_element();
            let node = desc_ns(root, WP_NS, "anchor").unwrap();
            let mut anchor = Anchor::new(node, page, None).unwrap();
            anchor.resolve_footer_line(page, root, node, &styles);
            assert_eq!(anchor.y.position, expected);
        }
    }

    #[test]
    fn page_relative_vml_textbox_preserves_signed_offsets_and_stack_order() {
        let xml = format!(
            r#"<w:pict xmlns:w="{W_NS}" xmlns:v="{V_NS}"><v:shape style="position:absolute;
              mso-position-horizontal-relative:page; mso-position-vertical-relative:page;
              margin-left:-0.5in; top:24pt; width:4in; height:90pt; z-index:-12">
              <v:textbox inset="0,0,0,0"><w:txbxContent/></v:textbox>
            </v:shape></w:pict>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let shape = doc.root_element().first_element_child().unwrap();
        let (anchor, textbox) = vml_page_textbox(shape).unwrap();
        assert_eq!((anchor.x.position, anchor.y.position, anchor.z), (-36.0, 24.0, -12));
        assert_eq!((anchor.width, anchor.height), (288.0, 90.0));
        assert_eq!(textbox.attribute("inset"), Some("0,0,0,0"));
    }

    #[test]
    fn page_positioned_table_continuation_uses_its_direct_top_border() {
        let xml = format!(
            r#"<w:tbl xmlns:w="{W_NS}" xmlns:wp="{WP_NS}">
                <w:tblPr><w:tblpPr w:vertAnchor="page" w:tblpY="1000"/>
                  <w:tblBorders><w:top w:val="single" w:sz="8"/></w:tblBorders>
                </w:tblPr>
                <w:tr><w:tc><w:tcPr/><w:p/></w:tc></w:tr>
                <w:tr><w:tc><w:tcPr/><w:p><w:r><w:drawing><wp:anchor/>
                </w:drawing></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let table = doc.root_element();
        let anchor = desc_ns(table, WP_NS, "anchor").unwrap();
        let (first, current, top_border) = floating_table_continuation_cell(anchor).unwrap();
        assert_eq!(first, child_w(child_w(table, "tr").unwrap(), "tc").unwrap());
        assert_ne!(first, current);
        assert_eq!(top_border, 1.0);

        let inline = xml.replace("w:vertAnchor=\"page\"", "w:vertAnchor=\"text\"");
        let doc = roxmltree::Document::parse(&inline).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        assert!(floating_table_continuation_cell(anchor).is_none());
    }

    #[test]
    fn continuation_cell_origin_skips_cells_with_custom_top_insets() {
        let xml = format!(
            r#"<w:tbl xmlns:w="{W_NS}" xmlns:wp="{WP_NS}">
                <w:tblPr><w:tblpPr w:vertAnchor="page" w:tblpY="1000"/>
                  <w:tblBorders><w:top w:val="single" w:sz="8"/></w:tblBorders>
                </w:tblPr>
                <w:tr><w:tc><w:tcPr/><w:p/></w:tc></w:tr>
                <w:tr><w:tc><w:tcPr><w:tcMar><w:top w:w="40" w:type="dxa"/></w:tcMar>
                </w:tcPr><w:p><w:r><w:drawing><wp:anchor/></w:drawing></w:r></w:p></w:tc></w:tr>
            </w:tbl>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let anchor = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
        assert!(floating_table_continuation_cell(anchor).is_none());
    }

    #[test]
    fn continuation_picture_resolves_absolute_margin_from_typst_page_style() {
        let placement = place_cell_continuation_picture(
            "#rect(width: 10pt, height: 10pt)", 1, 2, (0.0, 4.0), 55.0, 0.5,
        );
        let typst = format!(
            "#set page(margin: (top: 57pt, bottom: 20pt, left: 20pt, right: 20pt))\n\
             #metadata(none)<dc-cell-top-1>\n#pagebreak()\n\
             #metadata(none)<dc-cell-top-2>\n{placement}"
        );
        let rendered = crate::world::SharedTypstEnv::init()
            .compile_to_document(typst, HashMap::new(), &[], 15, 0.0)
            .expect("a continuation picture with a point margin must render");
        assert_eq!(rendered.pages().len(), 2);
    }

    #[test]
    fn opening_cell_background_ignores_centered_inline_baseline() {
        let page = Page {
            width: 600.0, left: 36.0, right: 36.0, top: 36.0, ..Page::default()
        };
        let xml = format!(
            r#"<w:body xmlns:w="{W_NS}" xmlns:wp="{WP_NS}"><w:tbl><w:tr><w:tc>
              <w:tcPr><w:vAlign w:val="center"/><w:vMerge w:val="restart"/>
                <w:tcMar><w:top w:w="40"/></w:tcMar>
                <w:tcBorders><w:top w:val="single" w:sz="8"/></w:tcBorders>
              </w:tcPr><w:p><w:r><w:drawing><wp:anchor behindDoc="1" layoutInCell="1">
                <wp:positionH relativeFrom="column"><wp:posOffset>-457200</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>-495300</wp:posOffset></wp:positionV>
                <wp:extent cx="7620000" cy="2540000"/><wp:wrapNone/>
              </wp:anchor></w:drawing><w:drawing><wp:inline><wp:extent cx="1270000" cy="1270000"/>
              </wp:inline></w:drawing></w:r></w:p></w:tc></w:tr></w:tbl></w:body>"#,
        );
        let resolve = |xml: &str| {
            let doc = Document::parse(xml).unwrap();
            let node = desc_ns(doc.root_element(), WP_NS, "anchor").unwrap();
            let anchor = Anchor::new(node, page, Some(100.0)).unwrap();
            opening_cell_backdrop_y(node, &anchor, page)
        };
        assert_eq!(resolve(&xml), Some(0.0));
        // A 1pt border reaches the page edge with the origin 0.5pt inside.
        assert_eq!(resolve(&xml.replace("-495300", "-488950")), Some(0.5));
        assert_eq!(resolve(&xml.replace("-495300", "-482600")), None);
        assert_eq!(resolve(&xml.replace("<w:tbl>", "<w:tbl><w:tr><w:tc><w:p/></w:tc></w:tr>")), None);
        assert_eq!(resolve(&xml.replace("7620000", "1270000")), None);
        assert_eq!(resolve(&xml.replace("-495300", "-127000")), None);
    }

    #[test]
    fn column_relative_anchor_uses_the_cell_text_rectangle() {
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}" behindDoc="1" layoutInCell="1" relativeHeight="2">
              <wp:positionH relativeFrom="column"><wp:align>right</wp:align></wp:positionH>
              <wp:positionV relativeFrom="paragraph"><wp:posOffset>25400</wp:posOffset></wp:positionV>
              <wp:extent cx="254000" cy="381000"/><wp:wrapNone/>
            </wp:anchor>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let page = Page { width: 600.0, left: 72.0, ..Page::default() };
        let anchor = Anchor::new(doc.root_element(), page, Some(100.0)).unwrap();
        assert!(matches!(anchor.x.reference, Reference::Cell));
        assert_eq!(anchor.x.position, 80.0);
        assert!(matches!(anchor.y.reference, Reference::Paragraph));
        assert_eq!(anchor.y.position, 2.0);
    }

    #[test]
    fn uses_physical_page_and_text_relative_origins() {
        let page = Page {
            width: 612.0,
            height: 792.0,
            left: 72.0,
            right: 72.0,
            top: 48.0,
            bottom: 24.0,
            columns: 2,
            gap: 18.0,
            ..Page::default()
        };
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}" behindDoc="1" relativeHeight="4">
            <wp:positionH relativeFrom="column"><wp:align>center</wp:align></wp:positionH>
            <wp:positionV relativeFrom="margin"><wp:posOffset>-12700</wp:posOffset></wp:positionV>
            <wp:extent cx="1270000" cy="2540000"/><wp:wrapNone/></wp:anchor>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let anchor = Anchor::new(doc.root_element(), page, None).unwrap();
        assert_eq!(anchor.x.position, 134.5);
        assert_eq!(anchor.y.position, 47.0);
        assert!(matches!(anchor.x.reference, Reference::Column));
        assert!(matches!(anchor.y.reference, Reference::Fixed));
    }

    #[test]
    fn retains_vml_watermark_text_rotation_and_alpha() {
        let xml = format!(
            r##"<v:shape xmlns:v="{V_NS}" fillcolor="#548dd4"
            style="position:absolute; width:400pt; height:40pt; rotation:315; z-index:-1;
            mso-position-horizontal:center; mso-position-vertical:center">
            <v:fill opacity="32768f"/><v:textpath style="font-family:DejaVu Sans Light" string="DRAFT"/>
            </v:shape>"##
        );
        let doc = Document::parse(&xml).unwrap();
        let page = Page {
            width: 600.0,
            height: 800.0,
            ..Page::default()
        };
        let (z, mark, x, y) = vml_watermark(doc.root_element(), page).unwrap();
        let code = mark.placed(x, y);
        assert_eq!(z, -1);
        assert!(code.contains("100.0000pt, dy: 380.0000pt"));
        assert!(code.contains("#548dd480"));
        assert!(code.contains("rotate(315.0000deg"));
        assert!(code.contains("\"DRAFT\""));
    }

    #[test]
    fn large_non_behind_hf_wrap_none_shape_routes_to_furniture_backdrop() {
        let xml = format!(
            r#"<w:hdr xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
              <w:p><w:r><w:drawing>
                <wp:anchor behindDoc="0" relativeHeight="4096">
                  <wp:positionH relativeFrom="column"><wp:posOffset>-399473</wp:posOffset></wp:positionH>
                  <wp:positionV relativeFrom="paragraph"><wp:posOffset>-6982882</wp:posOffset></wp:positionV>
                  <wp:extent cx="10776857" cy="7633607"/>
                  <wp:wrapNone/>
                  <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
                    <wps:wsp><wps:spPr><a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="FCE3FF"/></a:solidFill></wps:spPr></wps:wsp>
                  </a:graphicData></a:graphic>
                </wp:anchor>
              </w:drawing></w:r></w:p>
            </w:hdr>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let anchor_node = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        let page = Page {
            width: 841.9,
            height: 595.3,
            left: 28.35,
            right: 28.35,
            top: 28.35,
            bottom: 0.0,
            header: 35.45,
            footer: 35.45,
            columns: 1,
            gap: 0.0,
        };
        assert!(is_furniture_backdrop(anchor_node, page));
        let anch = Anchor::new(anchor_node, page, None).unwrap();
        let placed = anch.furniture(page, true, "ART");
        // Footer upward-offset full-page backdrop anchors near bottom margin (-549.83 + 595.3 - 35.45 - 12.6 ≈ -2.58pt)
        assert!(placed.contains("dy: -2."), "unexpected footer placement: {placed}");
    }

    #[test]
    fn page_anchored_footer_rule_uses_physical_coordinates() {
        let page = Page {
            width: 612.0,
            height: 792.0,
            left: 72.0,
            right: 72.0,
            top: 54.0,
            bottom: 54.0,
            header: 36.0,
            footer: 36.0,
            columns: 1,
            gap: 0.0,
        };
        let xml = format!(
            r#"<w:ftr xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
                      xmlns:wpg="{WPG_NS}" xmlns:wps="{WPS_NS}">
                 <w:p><w:r><w:drawing>
                   <wp:anchor>
                     <wp:positionH relativeFrom="page"><wp:posOffset>914400</wp:posOffset></wp:positionH>
                     <wp:positionV relativeFrom="page"><wp:posOffset>9525000</wp:posOffset></wp:positionV>
                     <wp:extent cx="5842000" cy="6350"/><wp:wrapSquare wrapText="bothSides"/>
                     <a:graphic><a:graphicData><wpg:wgp><wps:wsp><wps:spPr>
                       <a:custGeom><a:pathLst><a:path w="100">
                         <a:moveTo><a:pt x="0" y="0"/></a:moveTo><a:lnTo><a:pt x="100" y="0"/></a:lnTo>
                       </a:path></a:pathLst></a:custGeom>
                       <a:ln w="6350"><a:solidFill><a:srgbClr val="303030"/></a:solidFill></a:ln>
                     </wps:spPr></wps:wsp></wpg:wgp></a:graphicData></a:graphic>
                   </wp:anchor>
                 </w:drawing></w:r></w:p>
               </w:ftr>"#,
        );
        for (offset, expected) in [("9525000", true), ("6350000", false)] {
            let xml = xml.replace("9525000", offset);
            let doc = Document::parse(&xml).unwrap();
            let node = doc.descendants().find(|node| is_ns(*node, WP_NS, "anchor")).unwrap();
            assert_eq!(is_furniture_backdrop(node, page), expected);
            if expected {
                let anchor = Anchor::new(node, page, None).unwrap();
                let placed = anchor.furniture(page, true, "[rule]");
                assert!(placed.contains("dx: 72.0000pt, dy: 750.0000pt"), "{placed}");
            }
        }
    }

    #[test]
    fn footer_group_keeps_inherited_stroke_at_the_page_anchor() {
        let xml = format!(
            r#"<w:ftr xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}"
                      xmlns:wpg="{WPG_NS}" xmlns:wps="{WPS_NS}">
              <w:p><w:r><w:drawing><wp:anchor relativeHeight="42">
                <wp:positionH relativeFrom="page"><wp:posOffset>914400</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="page"><wp:posOffset>9144000</wp:posOffset></wp:positionV>
                <wp:extent cx="5080000" cy="6350"/><wp:wrapSquare wrapText="bothSides"/>
                <a:graphic><a:graphicData><wpg:wgp>
                  <wpg:grpSpPr><a:xfrm><a:chOff x="0" y="0"/>
                    <a:chExt cx="5080000" cy="6350"/>
                  </a:xfrm></wpg:grpSpPr>
                  <wps:wsp><wps:spPr>
                    <a:xfrm><a:off x="0" y="0"/><a:ext cx="5080000" cy="0"/></a:xfrm>
                    <a:custGeom><a:pathLst><a:path w="5080000">
                      <a:moveTo><a:pt x="0" y="0"/></a:moveTo>
                      <a:lnTo><a:pt x="5080000" y="0"/></a:lnTo>
                    </a:path></a:pathLst></a:custGeom>
                    <a:ln w="6350"/>
                  </wps:spPr><wps:style><a:lnRef idx="1">
                    <a:srgbClr val="303030"/>
                  </a:lnRef></wps:style></wps:wsp>
                </wpg:wgp></a:graphicData></a:graphic>
              </wp:anchor></w:drawing></w:r></w:p>
            </w:ftr>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let body = format!(r#"<w:document xmlns:w="{W_NS}"><w:body><w:p/></w:body></w:document>"#);
        let mut bytes = Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut bytes);
        zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, body.as_bytes()).unwrap();
        zip.finish().unwrap();
        let mut compiler = DocxToTypstCompiler::from_docx_bytes(bytes.get_ref()).unwrap();
        compiler.backdrop_page = Page {
            width: 612.0, height: 792.0, top: 54.0, bottom: 36.0, ..Page::default()
        };
        let placed = furniture(&mut compiler, doc.root_element(), "word/footer1.xml", &HashMap::new(), true);
        assert!(placed.contains("dx: 72.0000pt, dy: 720.0000pt"), "{placed}");
        assert!(placed.contains("dy: -0.500pt"), "{placed}");
        let svg = compiler.virtual_files.values().find_map(|data| std::str::from_utf8(data).ok())
            .expect("grouped rule SVG");
        assert!(svg.contains(r#"viewBox="-0.50 -0.50 401.00 1.50""#), "{svg}");
        assert!(svg.contains(r##"stroke="#303030""##), "{svg}");
        assert!(svg.contains(r#"stroke-width="0.5000""#), "{svg}");
    }

    #[test]
    fn margin_relative_anchor_in_cell_uses_cell_origin() {
        let page = Page {
            width: 612.0,
            height: 792.0,
            left: 40.5,
            right: 27.0,
            top: 36.0,
            bottom: 72.0,
            header: 36.0,
            footer: 36.0,
            columns: 1,
            gap: 0.0,
        };
        let xml = format!(
            r#"<wp:anchor xmlns:wp="{WP_NS}" behindDoc="1" layoutInCell="1">
            <wp:positionH relativeFrom="margin"><wp:posOffset>-2477770</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="margin"><wp:align>bottom</wp:align></wp:positionV>
            <wp:extent cx="1839600" cy="1144800"/><wp:wrapNone/></wp:anchor>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let anchor = Anchor::new(doc.root_element(), page, Some(397.35)).unwrap();
        assert!(matches!(anchor.x.reference, Reference::Cell));
        assert!((anchor.x.position + 195.1).abs() < 0.05);
        // Non-full-page vertical margin alignment inside a layoutInCell="1" cell
        // stays anchored to the cell paragraph rather than dropping to page bottom.
        assert!(matches!(anchor.y.reference, Reference::Paragraph));
        assert!(anchor.y.position.abs() < 0.01);
    }

    #[test]
    fn vml_washout_matches_word_gain_and_blacklevel() {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([245, 87, 39, 255]));
        let mut raw = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        let gain = vml_fixed_fraction("19661f").unwrap();
        let blacklevel = vml_fixed_fraction("22938f").unwrap();
        let out = apply_vml_washout(&raw, gain, blacklevel).unwrap();
        let decoded = image::load_from_memory(&out).unwrap().to_rgba8();
        let px = decoded.get_pixel(0, 0).0;
        assert_eq!(px[0], 255);
        assert!((i16::from(px[1]) - 231).abs() <= 2, "unexpected green washout: {}", px[1]);
        assert!((i16::from(px[2]) - 217).abs() <= 2, "unexpected blue washout: {}", px[2]);
        assert_eq!(px[3], 255);
    }

    #[test]
    fn body_graphic_extracts_page_anchored_behind_wrap_through_vector_overlay() {
        let xml = format!(
            r#"<w:document xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
  <w:body>
    <w:p><w:r><w:drawing>
      <wp:anchor behindDoc="1" relativeHeight="251658240">
        <wp:positionH relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionH>
        <wp:positionV relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionV>
        <wp:extent cx="7556500" cy="10693400"/>
        <wp:wrapThrough wrapText="bothSides"/>
        <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
          <wps:wsp><wps:spPr><a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="E6F0FA"/></a:solidFill></wps:spPr></wps:wsp>
        </a:graphicData></a:graphic>
      </wp:anchor>
    </w:drawing></w:r></w:p>
  </w:body>
</w:document>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let anchor = doc.descendants().find(|n| is_ns(*n, WP_NS, "anchor")).unwrap();
        assert!(body_graphic(anchor).is_some());
    }

    #[test]
    fn vml_percentage_position_falls_back_only_for_a_zero_length() {
        assert_eq!(vml_absolute_offset(0.0, Some("250"), Some(480.0)), 120.0);
        assert_eq!(vml_absolute_offset(-12.0, Some("250"), Some(480.0)), -12.0);
        assert_eq!(vml_absolute_offset(0.0, Some("250"), None), 0.0);
        assert_eq!(vml_absolute_offset(0.0, Some("-125"), Some(480.0)), -60.0);
        assert_eq!(vml_absolute_offset(0.0, Some("invalid"), Some(480.0)), 0.0);
    }

    #[test]
    fn vml_watermark_resolves_named_colors_and_centers_rotated_outline() {
        let xml = format!(
            r##"<v:shape xmlns:v="{V_NS}" fillcolor="silver"
            style="position:absolute; width:412.4pt; height:247.45pt; rotation:315; z-index:-1;
            mso-position-horizontal:center; mso-position-horizontal-relative:margin;
            mso-position-vertical:center; mso-position-vertical-relative:margin">
            <v:fill opacity=".5"/><v:textpath style="font-family:&quot;Calibri&quot;;font-size:1pt" string="DRAFT"/>
            </v:shape>"##
        );
        let doc = Document::parse(&xml).unwrap();
        let page = Page {
            width: 612.0,
            height: 792.0,
            left: 72.0,
            right: 72.0,
            top: 72.0,
            bottom: 72.0,
            ..Page::default()
        };
        let (_, mark, _, _) = vml_watermark(doc.root_element(), page).unwrap();
        assert_eq!(mark.color, "C0C0C0");
        assert!((mark.alpha - 0.5).abs() < 1e-6);
        assert!(mark.center_v);
        assert_eq!(hex_color("silver [3204]"), Some("C0C0C0"));
        assert_eq!(hex_color("#5b9bd5 [3204]"), Some("5b9bd5"));
        if let Some((svg, dx_center, dy_center)) =
            wordart::svg("DRAFT", "Calibri", "C0C0C0", 0.5, 412.4, 247.45, 315.0)
        {
            assert!(svg.contains(r##"fill="#C0C0C0""##));
            assert!(svg.contains(r#"opacity="0.500000""#));
            let max_dx = if crate::metrics::has_exact_font("Calibri") { 0.5 } else { 2.0 };
            assert!(
                dx_center.abs() < max_dx,
                "non-overhanging rotated watermark should not shift horizontally, got {dx_center}"
            );
            assert!(
                dy_center > 5.0 && dy_center < 30.0,
                "expected positive rotated vertical centering shift, got {dy_center}"
            );
        }
        if let Some((_, dx_overhang, dy_overhang)) = wordart::svg(
            "VERSION PROVISOIRE",
            "Calibri",
            "C0C0C0",
            0.5,
            412.4,
            247.45,
            315.0,
        ) {
            assert!(
                dx_overhang > 2.5 && dx_overhang < 7.0,
                "overhanging rotated watermark must expand horizontal centering span, got {dx_overhang}"
            );
            let min_dy = if crate::metrics::has_exact_font("Calibri") { 15.0 } else { 10.0 };
            assert!(
                dy_overhang > min_dy && dy_overhang < 20.0,
                "expected outline-based vertical centering shift, got {dy_overhang}"
            );
        }
        // Zero-line-gap font (e.g. DejaVu Sans Light) must keep baseline at upm - winDescent
        // rather than clamping near 0.92 * height, and diagonal centering must use actual outline points.
        if let Some((svg, dx_center, dy_center)) = wordart::svg(
            "CustomWatermark",
            "DejaVu Sans Light",
            "548dd4",
            0.5,
            599.9,
            36.35,
            315.0,
        ) {
            assert!(svg.contains(r##"fill="#548dd4""##));
            assert!(dx_center.abs() < 0.5, "got {dx_center}");
            assert!(
                dy_center > 1.5 && dy_center < 6.0,
                "expected positive outline centering for thin rotated watermark, got {dy_center}"
            );
            // Baseline translate Y must be ~27.78pt (ratio ~0.764), not ~33.44pt (0.92).
            let ty_marker = "translate(0.00000 ";
            let start = svg.find(ty_marker).expect("expected translate transform") + ty_marker.len();
            let end = svg[start..].find(')').unwrap() + start;
            let ty: f64 = svg[start..end].parse().unwrap();
            assert!(
                ty > 25.0 && ty < 30.5,
                "expected baseline Y near 27.8pt, got {ty}"
            );
        }
    }

    #[test]
    fn body_picture_anchor_uses_the_declared_horizontal_origin() {
        // Minimal valid 1x1 RGB PNG.
        let mut png_bytes = Vec::new();
        let img = image::RgbImage::from_pixel(1, 1, image::Rgb([32, 64, 128]));
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let doc_xml = format!(
            r#"<w:document xmlns:w="{W_NS}" xmlns:r="{R_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <w:body>
                <w:p><w:r><w:t>First column text</w:t><w:br w:type="column"/></w:r></w:p>
                <w:p>
                  <w:r><w:drawing>
                    <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
                      <wp:simplePos x="0" y="0"/>
                      <wp:positionH relativeFrom="margin"><wp:posOffset>3606800</wp:posOffset></wp:positionH>
                      <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
                      <wp:extent cx="1270000" cy="635000"/>
                      <wp:wrapNone/>
                      <wp:docPr id="1" name="Picture 1"/>
                      <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
                        <pic:pic>
                          <pic:nvPicPr><pic:cNvPr id="1" name="p.png"/><pic:cNvPicPr/></pic:nvPicPr>
                          <pic:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
                          <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="635000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
                        </pic:pic>
                      </a:graphicData></a:graphic>
                    </wp:anchor>
                  </w:drawing></w:r>
                  <w:r><w:t>Second column text</w:t></w:r>
                </w:p>
                <w:sectPr>
                  <w:pgSz w:w="11906" w:h="16838"/>
                  <w:pgMar w:top="1080" w:right="1080" w:bottom="1080" w:left="1080" w:header="720" w:footer="720" w:gutter="0"/>
                  <w:cols w:num="2" w:space="425"/>
                </w:sectPr>
              </w:body>
            </w:document>"#
        );
        let rels_xml = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>
        </Relationships>"#;

        let single_column = doc_xml
            .replace(r#"<w:br w:type="column"/>"#, "")
            .replace(r#"w:num="2""#, r#"w:num="1""#)
            .replace(r#"relativeFrom="margin""#, r#"relativeFrom="column""#)
            .replace(
                "<w:r><w:drawing>",
                r#"<w:pPr><w:ind w:left="360"/></w:pPr><w:r><w:drawing>"#,
            )
            .replace("<w:r><w:t>Second column text</w:t></w:r>", "");
        let cell_picture = single_column
            .replace(
                "<w:p><w:r><w:t>First column text</w:t></w:r></w:p>",
                r#"<w:tbl><w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid><w:tr><w:tc>"#,
            )
            .replace("3606800", "254000")
            .replace(
                "</w:p>
                <w:sectPr>",
                "<w:r><w:t>Indented paragraph</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:sectPr>",
            );
        let narrow_cell_picture = cell_picture.replace(r#"w:w="8000""#, r#"w:w="900""#);
        let right_aligned = single_column.replace(
            r#"<w:ind w:left="360"/>"#,
            r#"<w:jc w:val="right"/>"#,
        );
        let centered_rtl = right_aligned
            .replace(r#"<w:jc w:val="right"/>"#, r#"<w:bidi/><w:jc w:val="center"/>"#)
            .replace("<a:stretch>", "<a:srcRect/><a:stretch>")
            .replace("</w:drawing></w:r>", "</w:drawing></w:r><w:r><w:t>Caption</w:t></w:r>");
        let text_before_picture = centered_rtl
            .replace("</w:pPr><w:r><w:drawing>", "</w:pPr><w:r><w:t>Caption</w:t></w:r><w:r><w:drawing>");
        let compact_wrapped = single_column
            .replace(r#"relativeFrom="column""#, r#"relativeFrom="margin""#)
            .replace(r#"relativeFrom="paragraph""#, r#"relativeFrom="margin""#)
            .replace("<wp:wrapNone/>", r#"<wp:wrapSquare wrapText="bothSides"/>"#);
        // The absolute origin is 54pt of page margin plus 284pt of offset.
        // The left-aligned inline marker already includes its 18pt indent.
        for (xml, expected, use_stretch) in [
            (doc_xml, "dx: 338.000pt - p.x, dy: 10.00pt", false),
            (single_column, "dx: 266.00pt, dy:", false),
            (cell_picture, "dx: 20.000pt, dy: 10.000pt - ", false),
            (narrow_cell_picture, "width: 100.000pt, height: 50.000pt", false),
            (right_aligned, "dx: 338.000pt - p.x, dy:", false),
            (centered_rtl, "dx: 338.000pt - p.x, dy:", true),
            (text_before_picture, "dx: 284.00pt, dy: 10.00pt", false),
            (compact_wrapped, "dx: 338.000pt - p.x, dy: 64.000pt - p.y", true),
        ] {
            let mut buf = Vec::new();
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            for (path, content) in [
                ("word/document.xml", xml.as_bytes()),
                ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
                ("word/media/image1.png", png_bytes.as_slice()),
            ] {
                zip.start_file(path, opts).unwrap();
                std::io::Write::write_all(&mut zip, content).unwrap();
            }
            zip.finish().unwrap();

            let typst = DocxToTypstCompiler::from_docx_bytes(&buf)
                .unwrap()
                .build_typst()
                .unwrap();
            assert!(typst.contains(expected), "missing {expected} in:\n{typst}");
            assert_eq!(typst.contains("width: 100.00pt, height: 50.00pt, fit: \"stretch\""), use_stretch);
        }
    }

    #[test]
    fn standalone_absolute_vml_textboxes_lines_and_thin_connectors_float_without_flow_shift() {
        let doc_xml = format!(
            r##"<w:document xmlns:w="{W_NS}" xmlns:v="{V_NS}" xmlns:o="{O_NS}" xmlns:w10="urn:schemas-microsoft-com:office:word">
              <w:body>
                <w:p>
                  <w:r><w:pict>
                    <v:roundrect style="position:absolute;margin-left:40pt;margin-top:6pt;width:120pt;height:34pt;z-index:251664384;v-text-anchor:middle"
                                 fillcolor="#d9d9d9" strokeweight="2.25pt" arcsize="10923f">
                      <v:textbox inset="2mm,,2mm"><w:txbxContent><w:p><w:r><w:t>Phase One</w:t></w:r></w:p></w:txbxContent></v:textbox>
                    </v:roundrect>
                  </w:pict></w:r>
                  <w:r><w:pict>
                    <v:line style="position:absolute;z-index:251663360" from="32.65pt,8.6pt" to="32.65pt,275.05pt">
                      <v:stroke dashstyle="dash"/>
                    </v:line>
                  </w:pict></w:r>
                  <w:r><w:pict>
                    <v:shape type="#_x0000_t32" style="position:absolute;margin-left:8pt;margin-top:16pt;width:460pt;height:0;z-index:251659264"
                             o:connectortype="straight" strokeweight="1.5pt"/>
                  </w:pict></w:r>
                </w:p>
                <w:p>
                  <w:r><w:pict>
                    <v:shape type="#_x0000_t202" style="position:absolute;margin-left:5pt;margin-top:20pt;width:460pt;height:80pt;z-index:251658240;mso-wrap-distance-bottom:4pt">
                      <v:textbox><w:txbxContent><w:p/></w:txbxContent></v:textbox>
                      <w10:wrap type="square"/>
                    </v:shape>
                  </w:pict></w:r>
                  <w:r><w:t>Explanation prompt</w:t></w:r>
                </w:p>
                <w:sectPr>
                  <w:pgSz w:w="12240" w:h="15840"/>
                  <w:pgMar w:top="1440" w:right="1080" w:bottom="1440" w:left="1080"/>
                </w:sectPr>
              </w:body>
            </w:document>"##
        );
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            zip.start_file("word/document.xml", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let typst = DocxToTypstCompiler::from_docx_bytes(&buf)
            .unwrap()
            .build_typst()
            .unwrap();
        assert!(
            typst.contains("dx: 40.00pt, dy: 6.00pt")
                && typst.contains("fill: rgb(\"#D9D9D9\")")
                && typst.contains("#align(horizon)"),
            "standalone absolute VML roundrect textbox must render floated with fill and vertical centering:\n{typst}"
        );
        assert!(
            typst.contains("start: (32.65pt, 8.60pt), end: (32.65pt, 275.05pt)")
                && typst.contains("dash: (array: (3.00pt, 2.25pt))"),
            "standalone dashed v:line must render with exact coordinates and dash pattern:\n{typst}"
        );
        assert!(
            typst.contains("start: (8.00pt, 16.00pt), end: (468.00pt, 16.00pt)")
                && typst.contains("1.50pt + rgb(\"#000000\")"),
            "thin straight VML connector (height:0) must render as placed line:\n{typst}"
        );
        assert!(
            typst.contains("dx: 5.00pt, dy: 20.00pt")
                && typst.contains("104.00pt - _h"),
            "full-width square-wrapped VML textbox must float and reserve vertical clearance:\n{typst}"
        );
        // Connector (z=251659264) must appear before dashed line (z=251663360) and roundrect (z=251664384).
        let pos_conn = typst.find("end: (468.00pt, 16.00pt)").unwrap();
        let pos_dash = typst.find("end: (32.65pt, 275.05pt)").unwrap();
        let pos_box = typst.find("dx: 40.00pt, dy: 6.00pt").unwrap();
        assert!(
            pos_conn < pos_dash && pos_dash < pos_box,
            "floats inside the same paragraph must sort by VML z-index"
        );
    }

    #[test]
    fn inline_vml_horizontal_rule_and_hf_thin_connector_render_expected_primitives() {
        let doc_xml = format!(
            r##"<w:document xmlns:w="{W_NS}" xmlns:v="{V_NS}" xmlns:o="{O_NS}" xmlns:r="{R_NS}" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
              <w:body>
                <w:p>
                  <w:r><w:pict>
                    <v:rect style="width:0;height:1.5pt" o:hralign="center" o:hrstd="t" o:hr="t" fillcolor="#a0a0a0" stroked="f"/>
                  </w:pict></w:r>
                </w:p>
                <w:p>
                  <w:r><mc:AlternateContent><mc:Choice Requires="wps"/><mc:Fallback><w:pict>
                    <v:rect style="width:0;height:1.5pt" o:hralign="center" o:hrstd="t" o:hr="t" fillcolor="#a0a0a0" stroked="f"/>
                  </w:pict></mc:Fallback></mc:AlternateContent></w:r>
                </w:p>
                <w:sectPr>
                  <w:headerReference w:type="default" r:id="rId1"/>
                  <w:pgSz w:w="11907" w:h="16839"/>
                  <w:pgMar w:top="2700" w:right="1440" w:bottom="1440" w:left="2160" w:header="706" w:footer="288"/>
                </w:sectPr>
              </w:body>
            </w:document>"##
        );
        let rels_xml = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
        </Relationships>"#;
        let hdr_xml = format!(
            r##"<w:hdr xmlns:w="{W_NS}" xmlns:v="{V_NS}" xmlns:o="{O_NS}">
              <w:p><w:r><w:pict>
                <v:shape type="#_x0000_t32" style="position:absolute;margin-left:-105.75pt;margin-top:86.95pt;width:591.75pt;height:.75pt;flip:y;z-index:251660288" o:connectortype="straight"/>
              </w:pict></w:r></w:p>
            </w:hdr>"##
        );
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("word/document.xml", opts).unwrap();
            std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
            zip.start_file("word/_rels/document.xml.rels", opts).unwrap();
            std::io::Write::write_all(&mut zip, rels_xml.as_bytes()).unwrap();
            zip.start_file("word/header1.xml", opts).unwrap();
            std::io::Write::write_all(&mut zip, hdr_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let typst = DocxToTypstCompiler::from_docx_bytes(&buf)
            .unwrap()
            .build_typst()
            .unwrap();
        assert!(
            typst.contains("#place(horizon + center, dy: 2.25pt)[#rect(width: 100%, height: 1.50pt, fill: rgb(\"#A0A0A0\"), stroke: none)]")
                && typst.contains("#hide[#text(")
                && !typst.contains("/*PARA_FLOAT*/"),
            "inline o:hr='t' must float aligned to baseline without leaking raw float markers:\n{typst}"
        );
        assert!(
            typst.contains("start: (2.25pt, 123.00pt), end: (594.00pt, 122.25pt)"),
            "header thin VML connector must place at margin_left + offset and header_dist + offset with parsed fractional height and flip:y:\n{typst}"
        );
    }

    #[test]
    fn body_anchored_horizontal_rule_handles_tb_and_centered_wrap_none() {
        let doc_xml = format!(
            r##"<w:document xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
              <w:body>
                <w:p>
                  <w:r><w:t> </w:t></w:r>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>40894</wp:posOffset></wp:positionV>
                    <wp:extent cx="6223000" cy="1270"/>
                    <wp:wrapTopAndBottom/>
                    <a:graphic><a:graphicData uri="{WPS_NS}"><wps:wsp>
                      <wps:spPr><a:prstGeom prst="line"/><a:ln w="12700"><a:solidFill><a:srgbClr val="3C79B7"/></a:solidFill></a:ln></wps:spPr>
                    </wps:wsp></a:graphicData></a:graphic>
                  </wp:anchor></w:drawing></w:r>
                </w:p>
                <w:p>
                  <w:r><w:t>Vol. 2, Issue 12</w:t></w:r>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="2" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>266700</wp:posOffset></wp:positionV>
                    <wp:extent cx="6223000" cy="1270"/>
                    <wp:wrapTopAndBottom/>
                    <a:graphic><a:graphicData uri="{WPS_NS}"><wps:wsp>
                      <wps:spPr><a:prstGeom prst="line"/><a:ln w="12700"><a:solidFill><a:srgbClr val="3C79B7"/></a:solidFill></a:ln></wps:spPr>
                    </wps:wsp></a:graphicData></a:graphic>
                  </wp:anchor></w:drawing></w:r>
                </w:p>
                <w:p>
                  <w:pPr><w:jc w:val="center"/></w:pPr>
                  <w:r><w:t>Centered Title</w:t></w:r>
                  <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="3" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
                    <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>127000</wp:posOffset></wp:positionV>
                    <wp:extent cx="5080000" cy="0"/>
                    <wp:wrapNone/>
                    <a:graphic><a:graphicData uri="{WPS_NS}"><wps:wsp>
                      <wps:spPr><a:prstGeom prst="straightConnector1"/><a:ln w="19050"><a:solidFill><a:srgbClr val="004488"/></a:solidFill></a:ln></wps:spPr>
                    </wps:wsp></a:graphicData></a:graphic>
                  </wp:anchor></w:drawing></w:r>
                </w:p>
                <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
              </w:body>
            </w:document>"##
        );
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("word/document.xml", opts).unwrap();
            std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let typst = DocxToTypstCompiler::from_docx_bytes(&buf)
            .unwrap()
            .build_typst()
            .unwrap();
        // 1) Empty anchor paragraph with dy=3.22pt must float without emitting a TB exclusion band.
        assert!(
            typst.contains("#place(left, dx: 0.00pt, dy: 3.22pt)[#line(length: 490.00pt"),
            "anchor-only wrapTopAndBottom rule must float without collapsing anchor height:\n{typst}"
        );
        assert!(
            !typst.contains("dc-float-excl:TB:3.22"),
            "anchor-only wrapTopAndBottom rule inside first line must not emit TB exclusion:\n{typst}"
        );
        // 2) Text paragraph with dy=21pt must emit TB exclusion + placed line.
        assert!(
            typst.contains("dc-float-excl:TB:21.000:")
                && typst.contains("#place(left, dx: 0.00pt, dy: 21.00pt)[#line(length: 490.00pt"),
            "text-anchored wrapTopAndBottom rule must emit TB exclusion:\n{typst}"
        );
        // 3) Centered wrapNone connector must float at column left rather than shifting with #align(center).
        assert!(
            typst.contains("#place(left, dx: 0.00pt, dy: 10.00pt)[#line(length: 400.00pt, stroke: 1.50pt + rgb(\"#004488\"))]"),
            "centered wrapNone rule must float anchored to left:\n{typst}"
        );
    }

    #[test]
    fn adjoining_wrapped_cell_floats_reserve_the_taller_band() {
        let xml = format!(
            r#"<w:tr xmlns:w="{W_NS}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
  <w:trPr><w:trHeight w:val="1000"/></w:trPr>
  <w:tc>
    <w:p><w:r><w:t>Instructions</w:t><w:drawing><wp:anchor distB="12700">
      <wp:positionH relativeFrom="column"><wp:posOffset>1270000</wp:posOffset></wp:positionH>
      <wp:positionV relativeFrom="page"><wp:posOffset>1016000</wp:posOffset></wp:positionV>
      <wp:extent cx="5080000" cy="1270000"/>
      <wp:wrapThrough wrapText="bothSides"><wp:wrapPolygon edited="0"/></wp:wrapThrough>
      <a:graphic><a:graphicData><wps:wsp><wps:txbx><w:txbxContent/></wps:txbx></wps:wsp></a:graphicData></a:graphic>
    </wp:anchor></w:drawing></w:r></w:p>
    <w:p><w:r><w:drawing><wp:anchor distR="127000">
      <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
      <wp:positionV relativeFrom="page"><wp:posOffset>1143000</wp:posOffset></wp:positionV>
      <wp:extent cx="1143000" cy="635000"/>
      <wp:wrapThrough wrapText="bothSides"><wp:wrapPolygon edited="0"/></wp:wrapThrough>
    </wp:anchor></w:drawing></w:r></w:p>
  </w:tc>
</w:tr>"#
        );
        let band = |source: &str, width| {
            let doc = Document::parse(source).unwrap();
            let picture = doc.descendants().filter(|&node| is_ns(node, WP_NS, "anchor")).last().unwrap();
            cell_wrap_band(picture, Page::default(), width, 10.0).map(|(_, end)| end)
        };
        assert_eq!(band(&xml, 500.0), Some(181.0));
        assert_eq!(band(&xml, 520.0), None);
        assert_eq!(band(&xml.replace("1000", "4000"), 500.0), None);
    }

    #[test]
    fn ink_picture_uses_non_wrapping_choice_anchor() {
        let xml = format!(
            r#"<mc:AlternateContent xmlns:mc="{MC_NS}" xmlns:v="{V_NS}" xmlns:wp="{WP_NS}"
                   xmlns:ink="http://schemas.microsoft.com/office/word/2010/wordprocessingInk"
                   xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <mc:Choice Requires="ink"><wp:anchor><wp:wrapNone/><w14:contentPart/></wp:anchor></mc:Choice>
  <mc:Fallback><v:shape><v:imagedata/></v:shape></mc:Fallback>
</mc:AlternateContent>"#
        );
        let has_anchor = |source: &str| {
            let doc = Document::parse(source).unwrap();
            let shape = desc_ns(doc.root_element(), V_NS, "shape").unwrap();
            vml_ink_fallback_anchor(shape).is_some()
        };
        assert!(has_anchor(&xml));
        assert!(!has_anchor(&xml.replace("wrapNone", "wrapSquare")));
        assert!(!has_anchor(&xml.replace(r#"Requires="ink""#, r#"Requires="wp""#)));
    }

    #[test]
    fn vml_textbox_marker_respects_selected_alternate_content() {
        let doc_xml = format!(
            r##"<w:document xmlns:w="{W_NS}" xmlns:v="{V_NS}" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
              <w:body>
                <w:p>
                  <w:r><mc:AlternateContent>
                    <mc:Choice Requires="unsupportedFeature"><w:t>SkipMe</w:t></mc:Choice>
                    <mc:Fallback><w:pict>
                      <v:shape style="position:absolute;margin-left:10pt;margin-top:20pt;width:120pt;height:40pt;z-index:10" fillcolor="#eeeeee" stroked="f">
                        <v:textbox><w:txbxContent><w:p><w:r><w:t>FallbackBox</w:t></w:r></w:p></w:txbxContent></v:textbox>
                      </v:shape>
                    </w:pict></mc:Fallback>
                  </mc:AlternateContent></w:r>
                </w:p>
                <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
              </w:body>
            </w:document>"##
        );
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("word/document.xml", opts).unwrap();
            std::io::Write::write_all(&mut zip, doc_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let typst = DocxToTypstCompiler::from_docx_bytes(&buf)
            .unwrap()
            .build_typst()
            .unwrap();
        assert!(
            typst.contains("FallbackBox") && !typst.contains("SkipMe"),
            "selected mc:Fallback VML textbox must render while unselected Choice is skipped:\n{typst}"
        );
    }
}
