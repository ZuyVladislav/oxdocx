//! SmartArt rendering from the saved Office layout or the diagram data model.

use crate::xml_util::{parse_rels, rels_path_for, resolve_zip_target};
use crate::revisions::escape_xml;
use crate::styles::Theme;
use crate::xml_util::{A_NS, DGM_NS as DGM, R_NS, WP_NS, attr_ns, attr_w, child_ns, child_w, desc_ns, is_ns, is_w, onoff};
use roxmltree::{Document, Node};
use std::collections::{HashMap, VecDeque};
use std::f64::consts::TAU;
use std::fmt::Write;

pub(crate) mod drawing;
mod geometry;
mod marker;
mod model_layout;
mod paint;
mod text;

pub(crate) use marker::inline_image_with_markers;

const DSP: &str = "http://schemas.microsoft.com/office/drawing/2008/diagram";
const EMU: f64 = 12700.0;

fn render(
    drawing: Node,
    part: &str,
    relationships: &HashMap<String, String>,
    parts: &HashMap<String, Vec<u8>>,
    theme: &Theme,
    size: (f64, f64),
    effects: Option<Box2>,
) -> Option<(String, bool)> {
    let (width, height) = size;
    let ids = desc_ns(drawing, DGM, "relIds")?;
    let target = |name| {
        attr_ns(ids, R_NS, name)
            .and_then(|id| relationships.get(id))
            .map(|t| resolve_zip_target(part, t))
    };
    let data_path = target("dm")?;
    let data = document(parts.get(&data_path)?)?;
    let model = data.root_element();
    let saved_path = saved_drawing(model, &data_path, part, relationships, parts);
    let theme_xml = crate::styles::theme_part(parts).and_then(document);
    let format = theme_xml
        .as_ref()
        .and_then(|d| desc_ns(d.root_element(), A_NS, "fmtScheme"));
    let colors = target("cs")
        .and_then(|p| parts.get(&p))
        .and_then(|raw| document(raw));
    let colors_root = colors.as_ref().map(Document::root_element);
    let tx_fill_color = colors_root.and_then(|c| diagram_tx_fill_color(c, theme));
    if let Some(path) = saved_path
        && let Some(drawing) = parts.get(&path).and_then(|b| document(b))
    {
        let rels = parse_rels(parts, &rels_path_for(&path));
        let images = drawing::Images { part: &path, rels: &rels, parts };
        let bg = child_ns(model, DGM, "bg");
        if let Some(svg) = render_saved_with_tx(
            drawing.root_element(),
            theme,
            format,
            size,
            Some(&images),
            tx_fill_color,
            bg,
            effects,
        ) {
            return Some((svg, true));
        }
    }
    let layout = target("lo")
        .and_then(|path| parts.get(&path))
        .and_then(|b| document(b));
    let definition = layout.as_ref().map(Document::root_element);
    let quick_style = target("qs")
        .and_then(|path| parts.get(&path))
        .and_then(|b| document(b));
    let quick_style_root = quick_style.as_ref().map(Document::root_element);
    let rels = parse_rels(parts, &rels_path_for(&data_path));
    let images = drawing::Images { part: &data_path, rels: &rels, parts };
    model_layout::render(
        model,
        definition,
        colors_root,
        quick_style_root,
        theme,
        width,
        height,
        &images,
    )
        .or_else(|| render_model(model, definition, theme, width, height))
        .map(|svg| (svg, false))
}

/// Shapes, chart styles and diagram paints use the same DrawingML color transforms.
pub(crate) fn drawing_color_rgba(
    fill: Node,
    colors: &HashMap<String, String>,
) -> Option<(String, f64)> {
    fill.children()
        .find_map(|node| paint::palette_color(node, colors, None))
        .map(|color| (color.hex(), color.alpha))
}

fn diagram_tx_fill_color(colors_def: Node, theme: &Theme) -> Option<paint::Color> {
    colors_def
        .children()
        .filter(|n| is_ns(*n, DGM, "styleLbl"))
        .find_map(|lbl| {
            let lst = child_ns(lbl, DGM, "txFillClrLst")?;
            paint::color(lst, theme, None)
        })
}

fn document(bytes: &[u8]) -> Option<Document<'_>> {
    Document::parse(std::str::from_utf8(bytes).ok()?).ok()
}

fn is_drawing_path(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with("drawing") && name.ends_with(".xml"))
}

fn saved_drawing(
    model: Node,
    data: &str,
    part: &str,
    relationships: &HashMap<String, String>,
    parts: &HashMap<String, Vec<u8>>,
) -> Option<String> {
    if let Some(id) = desc_ns(model, DSP, "dataModelExt")
        .and_then(|n| n.attribute("relId").or_else(|| attr_ns(n, R_NS, "id")))
    {
        let rels = parse_rels(parts, &rels_path_for(data));
        if let Some(path) = rels
            .get(id)
            .map(|t| resolve_zip_target(data, t))
            .or_else(|| relationships.get(id).map(|t| resolve_zip_target(part, t)))
        {
            if parts.contains_key(&path) {
                return Some(path);
            }
        }
    }
    // Some writers put the cache next to dataN.xml and relate it from document.xml.
    let (directory, name) = data.rsplit_once('/')?;
    let expected = format!("{directory}/drawing{}", name.strip_prefix("data")?);
    relationships
        .values()
        .filter(|t| is_drawing_path(t))
        .map(|t| resolve_zip_target(part, t))
        .find(|p| p == &expected && parts.contains_key(p))
        .or_else(|| parts.contains_key(&expected).then_some(expected))
}

#[derive(Clone, Copy)]
struct Box2 {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Box2 {
    fn center(self) -> (f64, f64) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

fn svg(width: f64, height: f64, viewport: Box2, contents: impl std::fmt::Display) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.2}pt" height="{height:.2}pt" viewBox="{:.2} {:.2} {:.2} {:.2}">{contents}</svg>"#,
        viewport.x, viewport.y, viewport.w, viewport.h
    )
}

fn number(node: Node, key: &str) -> Option<f64> {
    node.attribute(key)?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn pair(node: Node, ns: &str, name: &str, x: &str, y: &str) -> Option<(f64, f64)> {
    let n = child_ns(node, ns, name)?;
    Some((number(n, x)?, number(n, y)?))
}

fn bounds(xfrm: Node, offset: &str, extent: &str) -> Option<Box2> {
    let (x, y) = pair(xfrm, A_NS, offset, "x", "y").unwrap_or((0.0, 0.0));
    let (w, h) = pair(xfrm, A_NS, extent, "cx", "cy")?;
    (w >= 0.0 && h >= 0.0).then_some(Box2 {
        x: x / EMU,
        y: y / EMU,
        w: w / EMU,
        h: h / EMU,
    })
}

fn adjustment(node: Node, name: &str) -> Option<f64> {
    let list = child_ns(node, A_NS, "avLst")?;
    list.children()
        .filter(|n| is_ns(*n, A_NS, "gd"))
        .find(|n| n.attribute("name") == Some(name))?
        .attribute("fmla")?
        .strip_prefix("val ")?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn rotation_values(node: Node) -> (f64, i32, i32) {
    let rot = number(node, "rot").unwrap_or(0.0) / 60_000.0;
    let flip = |a| {
        if matches!(node.attribute(a), Some("1" | "true")) {
            -1
        } else {
            1
        }
    };
    (rot, flip("flipH"), flip("flipV"))
}

fn rotation(node: Node, b: Box2) -> String {
    let (cx, cy) = b.center();
    let (rot, h, v) = rotation_values(node);
    if rot == 0.0 && h == 1 && v == 1 {
        String::new()
    } else {
        format!(
            "translate({cx:.4} {cy:.4}) rotate({rot:.4}) scale({h} {v}) translate({:.4} {:.4})",
            -cx, -cy
        )
    }
}

/// DrawingML freeform paths are shared by cached diagrams and Word groups.
pub(crate) fn custom_group_shape(
    geometry: Node,
    transform: Node,
    (x, y, w, h): (f64, f64, f64, f64),
    fill: Option<&str>,
    stroke: Option<&str>,
    stroke_width: f64,
    dash: &str,
) -> Option<String> {
    let frame = Box2 { x, y, w, h };
    let solid = |color: Option<&str>| {
        color
            .and_then(paint::Color::from_hex)
            .map_or(paint::Fill::None, paint::Fill::Solid)
    };
    let base_fill = solid(fill);
    let properties = geometry.parent_element();
    let local_line = properties.and_then(|sp| child_ns(sp, A_NS, "ln"));
    // DrawingML stores line width in physical EMUs, independently of the
    // custom path's coordinate system and the group's child extent.
    let width = local_line
        .and_then(|line| number(line, "w"))
        .filter(|width| (0.0..=20_116_800.0).contains(width))
        .map_or(stroke_width, |width| width / EMU);
    let mut outline = paint::Outline {
        fill: solid(stroke),
        width,
        extra: dash.to_owned(),
    };
    let style = properties
        .and_then(|sp| sp.parent_element())
        .and_then(|shape| child_ns(shape, crate::xml_util::WPS_NS, "style"));
    let fill = if properties.is_some_and(|sp| paint::paint_child(sp).is_none())
        && style
            .and_then(|s| child_ns(s, A_NS, "fillRef"))
            .and_then(|reference| reference.attribute("idx"))
            .is_some_and(|index| matches!(index, "0" | "1000"))
    {
        paint::Fill::None
    } else {
        base_fill
    };
    // A line element can override the width and join while inheriting its
    // paint. The caller has already resolved explicit colors against the
    // theme. Recover literal style colors when the local line has no paint.
    if stroke.is_none()
        && let Some(local) = local_line
        && paint::paint_child(local).is_none()
        && number(local, "w").is_none_or(|width| width > 0.0)
        && let Some(reference) = style.and_then(|s| child_ns(s, A_NS, "lnRef"))
        && reference
            .attribute("idx")
            .and_then(|index| index.parse::<u32>().ok())
            .is_some_and(|index| index > 0 && index != 1000)
        && let Some((hex, alpha)) =
            crate::xml_util::resolve_drawing_color_rgba(reference, &HashMap::new())
        && let Some(mut color) = paint::Color::from_hex(&hex)
    {
        color.alpha = alpha;
        outline.fill = paint::Fill::Solid(color);
    }
    let mut path = String::new();
    if !geometry::custom(&mut path, geometry, frame, &fill, &outline) {
        return None;
    }
    let rotate = rotation(transform, frame);
    Some(if rotate.is_empty() {
        path
    } else {
        format!(r#"<g transform="{rotate}">{path}</g>"#)
    })
}

fn accent(theme: &Theme, i: usize) -> &str {
    const DEFAULTS: [&str; 6] = [
        "#16658A", "#18776A", "#8556A1", "#CC6A32", "#266098", "#507645",
    ];
    theme
        .colors
        .get(&format!("accent{}", i % 6 + 1))
        .map_or(DEFAULTS[i % 6], String::as_str)
}

fn drawing_text(node: Node) -> String {
    node.descendants()
        .filter(|n| is_ns(*n, A_NS, "p"))
        .map(|p| {
            p.descendants()
                .filter_map(|n| {
                    if is_ns(n, A_NS, "t") {
                        n.text()
                    } else if is_ns(n, A_NS, "br") {
                        Some("\n")
                    } else {
                        None
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone)]
struct TextStyle {
    size: f64,
    color: String,
    align: &'static str,
    anchor: &'static str,
    font: String,
    bold: bool,
    italic: bool,
}

impl TextStyle {
    fn fallback(fill: &str, size: f64) -> Self {
        Self {
            size,
            color: text_color(fill).to_owned(),
            align: "middle",
            anchor: "center",
            font: "Calibri, Arial, sans-serif".to_owned(),
            bold: false,
            italic: false,
        }
    }
}

fn text_color(fill: &str) -> &'static str {
    let rgb = fill
        .strip_prefix('#')
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .unwrap_or(0xFFFFFF);
    let light = 0.2126 * f64::from((rgb >> 16) & 255)
        + 0.7152 * f64::from((rgb >> 8) & 255)
        + 0.0722 * f64::from(rgb & 255);
    if light > 150.0 { "#142536" } else { "#FFFFFF" }
}

fn inset(b: Box2, body: Option<Node>) -> Box2 {
    let padding = |n, default| body.and_then(|p| number(p, n)).map_or(default, |v| v / EMU);
    let l = padding("lIns", 3.8).clamp(0.0, b.w * 0.16);
    let r = padding("rIns", 3.8).clamp(0.0, b.w * 0.16);
    let t = padding("tIns", 2.4).clamp(0.0, b.h * 0.16);
    let bottom = padding("bIns", 2.4).clamp(0.0, b.h * 0.16);
    Box2 {
        x: b.x + l,
        y: b.y + t,
        w: b.w - l - r,
        h: b.h - t - bottom,
    }
}

fn model_label_advance(text: &str, size: f64, style: &TextStyle) -> f64 {
    let family = style.font.split(',').next().unwrap_or(&style.font).trim();
    crate::metrics::furniture_glyph_widths(text, family, style.bold, style.italic, size)
        .map_or_else(|| size * 0.56 * text.chars().count() as f64, |w| w.iter().sum())
}

fn wrap_model_label(text: &str, width: f64, size: f64, style: &TextStyle) -> Vec<String> {
    let advance = |text: &str| model_label_advance(text, size, style);
    let mut lines = Vec::new();
    for paragraph in text.trim().split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && advance(&line) + advance(" ") + advance(word) > width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            if word.is_ascii() && advance(word) > width {
                for ch in word.chars() {
                    let previous_len = line.len();
                    line.push(ch);
                    if previous_len > 0 && advance(&line) > width {
                        line.truncate(previous_len);
                        lines.push(std::mem::take(&mut line));
                        line.push(ch);
                    }
                }
            } else {
                line.push_str(word);
            }
        }
        lines.push(line);
    }
    lines
}

fn label(svg: &mut String, b: Box2, text: &str, style: &TextStyle) {
    if text.trim().is_empty() || b.w < 2.0 || b.h < 2.0 {
        return;
    }
    let mut size = style.size.min(b.h * 0.88).max(2.0);
    let lines = loop {
        let lines = wrap_model_label(text, b.w, size, style);
        let fits = lines.iter().all(|line| model_label_advance(line, size, style) <= b.w);
        if (fits && lines.len() as f64 * 1.19 * size <= b.h) || size <= 3.0 {
            break lines;
        }
        size *= 0.91;
    };
    let n = lines
        .len()
        .min((b.h / (size * 1.19)).floor().max(1.0) as usize);
    let used = n as f64 * size * 1.19;
    let start = match style.anchor {
        "top" => b.y,
        "bottom" => b.y + b.h - used,
        _ => b.y + (b.h - used) * 0.5,
    };
    let x = match style.align {
        "start" => b.x,
        "end" => b.x + b.w,
        _ => b.center().0,
    };
    let weight = if style.bold { "bold" } else { "normal" };
    let italic_attr = if style.italic {
        r#" font-style="italic""#
    } else {
        ""
    };
    let font_stack = crate::wmf::svg_font_family_stack(&style.font);
    for (i, text) in lines.iter().take(n).enumerate() {
        let y = start + (0.91 + i as f64 * 1.19) * size;
        let rest = if i + 1 == n && n < lines.len() {
            "…"
        } else {
            ""
        };
        let _ = write!(
            svg,
            r#"<text x="{x:.4}" y="{y:.4}" text-anchor="{}" font-size="{size:.3}" fill="{}" font-family="{font_stack}" font-weight="{weight}"{italic_attr}>{}{rest}</text>"#,
            style.align,
            style.color,
            escape_xml(text)
        );
    }
}

fn rect(svg: &mut String, b: Box2, radius: f64, paint: &str) {
    let Box2 { x, y, w, h } = b;
    let _ = write!(
        svg,
        r#"<rect x="{x:.4}" y="{y:.4}" width="{w:.4}" height="{h:.4}" rx="{radius:.4}" {paint}/>"#
    );
}

fn polygon(svg: &mut String, points: &[(f64, f64)], paint: &str) {
    let mut value = String::new();
    for (x, y) in points {
        let _ = write!(value, "{x:.4},{y:.4} ");
    }
    let _ = write!(svg, r#"<polygon points="{}" {paint}/>"#, value.trim_end());
}

fn arrow(svg: &mut String, a: (f64, f64), b: (f64, f64), width: f64, fill: &str) {
    let len = (a.0 - b.0).hypot(a.1 - b.1);
    if len < 0.05 {
        return;
    }
    let d = (width.max(0.55) * 5.0).min(len * 0.35);
    let (ux, uy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
    let end = (b.0 - ux * d, b.1 - uy * d);
    let _ = write!(
        svg,
        r#"<path d="M {:.4} {:.4} L {:.4} {:.4}" fill="none" stroke="{fill}" stroke-width="{width:.4}"/>"#,
        a.0, a.1, end.0, end.1
    );
    polygon(
        svg,
        &[
            b,
            (end.0 - uy * d * 0.48, end.1 + ux * d * 0.48),
            (end.0 + uy * d * 0.48, end.1 - ux * d * 0.48),
        ],
        &format!(r#"fill="{fill}""#),
    );
}

fn line_end_scale(val: Option<&str>) -> f64 {
    match val {
        Some("sm") => 0.7,
        Some("lg") => 1.45,
        _ => 1.0,
    }
}

/// Renders a DrawingML `<a:headEnd>` or `<a:tailEnd>` marker at `tip` pointing from `prev` to `tip`,
/// returning the shaft pullback distance along `(tip - prev)`.
fn draw_line_marker(
    svg: &mut String,
    prev: (f64, f64),
    tip: (f64, f64),
    end: Node,
    stroke_w: f64,
    fill_attr: &str,
    stroke_css: &str,
) -> f64 {
    let Some(kind) = end.attribute("type").filter(|&t| t != "none") else {
        return 0.0;
    };
    let dx = tip.0 - prev.0;
    let dy = tip.1 - prev.1;
    let seg_len = dx.hypot(dy);
    if seg_len < 1e-4 {
        return 0.0;
    }
    let (ux, uy) = (dx / seg_len, dy / seg_len);
    let base = (stroke_w.max(0.75) * 4.2).clamp(3.0, 22.0);
    let len = (base * line_end_scale(end.attribute("len"))).min(seg_len * 0.48);
    let half_w = (base * 0.45 * line_end_scale(end.attribute("w"))).min(seg_len * 0.42);
    let bx = tip.0 - ux * len;
    let by = tip.1 - uy * len;
    let px = -uy * half_w;
    let py = ux * half_w;
    match kind {
        "triangle" => {
            polygon(svg, &[tip, (bx + px, by + py), (bx - px, by - py)], fill_attr);
            len * 0.85
        }
        "stealth" => {
            let notch = (tip.0 - ux * len * 0.65, tip.1 - uy * len * 0.65);
            polygon(
                svg,
                &[tip, (bx + px, by + py), notch, (bx - px, by - py)],
                fill_attr,
            );
            len * 0.62
        }
        "arrow" => {
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {:.4} L {:.4} {:.4} L {:.4} {:.4}" fill="none" stroke="{stroke_css}" stroke-width="{stroke_w:.4}" stroke-linecap="round" stroke-linejoin="round"/>"#,
                bx + px,
                by + py,
                tip.0,
                tip.1,
                bx - px,
                by - py
            );
            stroke_w * 0.4
        }
        "diamond" => {
            let mid = (tip.0 - ux * len * 0.5, tip.1 - uy * len * 0.5);
            let back = (tip.0 - ux * len, tip.1 - uy * len);
            polygon(
                svg,
                &[tip, (mid.0 + px, mid.1 + py), back, (mid.0 - px, mid.1 - py)],
                fill_attr,
            );
            len * 0.5
        }
        "oval" => {
            let r = (half_w.max(len * 0.35)).max(stroke_w);
            let _ = write!(
                svg,
                r#"<circle cx="{:.4}" cy="{:.4}" r="{r:.4}" {fill_attr}/>"#,
                tip.0, tip.1
            );
            0.0
        }
        _ => 0.0,
    }
}

fn star_points(b: Box2, geometry: Node) -> Option<Vec<(f64, f64)>> {
    let Box2 { x, y, w, h } = b;
    let (n_pts, default_adj): (usize, f64) = match geometry.attribute("prst")? {
        "star4" => (4, 12_500.0),
        "star5" => (5, 19_098.0),
        "star6" => (6, 28_868.0),
        "star7" => (7, 34_601.0),
        "star8" => (8, 37_500.0),
        "star10" => (10, 42_533.0),
        "star12" => (12, 37_500.0),
        "star16" => (16, 37_500.0),
        "star24" => (24, 37_500.0),
        "star32" => (32, 37_500.0),
        _ => return None,
    };
    let adj = adjustment(geometry, "adj")
        .unwrap_or(default_adj)
        .clamp(0.0, 50_000.0);
    let inner_ratio = (adj / 50_000.0).clamp(0.05, 0.99);
    let mut unit_pts = Vec::with_capacity(n_pts * 2);
    let step = TAU / (n_pts * 2) as f64;
    for k in 0..(n_pts * 2) {
        let ang = -std::f64::consts::FRAC_PI_2 + step * k as f64;
        let r = if k % 2 == 0 { 1.0 } else { inner_ratio };
        unit_pts.push((ang.cos() * r, ang.sin() * r));
    }
    let (mut min_ux, mut max_ux) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_uy, mut max_uy) = (f64::INFINITY, f64::NEG_INFINITY);
    for &(ux, uy) in &unit_pts {
        min_ux = min_ux.min(ux);
        max_ux = max_ux.max(ux);
        min_uy = min_uy.min(uy);
        max_uy = max_uy.max(uy);
    }
    let span_ux = (max_ux - min_ux).max(1e-6);
    let span_uy = (max_uy - min_uy).max(1e-6);
    Some(unit_pts
        .into_iter()
        .map(|(ux, uy)| {
            (
                x + (ux - min_ux) / span_ux * w,
                y + (uy - min_uy) / span_uy * h,
            )
        })
        .collect())
}

fn arrow_points(b: Box2, geometry: Node) -> Option<Vec<(f64, f64)>> {
    let mode = match geometry.attribute("prst")? {
        mode @ ("rightArrow" | "notchedRightArrow" | "leftArrow" | "upArrow" | "downArrow"
        | "leftRightArrow" | "upDownArrow") => mode,
        _ => return None,
    };
    let Box2 { x, y, w, h } = b;
    let vertical = matches!(mode, "upArrow" | "downArrow" | "upDownArrow");
    let both = matches!(mode, "leftRightArrow" | "upDownArrow");
    let (length, height) = if vertical { (h, w) } else { (w, h) };
    let adj = |n| adjustment(geometry, n).unwrap_or(50_000.0) / 100_000.0;
    let cut = (adj("adj2") * w.min(h)).clamp(0.0, if both { length * 0.5 } else { length });
    let top = height * (1.0 - adj("adj1").clamp(0.0, 1.0)) * 0.5;
    let base = if both { cut } else { 0.0 };
    let head = length - cut;
    let mut points = vec![
        (base, top),
        (head, top),
        (head, 0.0),
        (length, height * 0.5),
        (head, height),
        (head, height - top),
        (base, height - top),
    ];
    if both {
        points.extend([(base, height), (0.0, height * 0.5), (base, 0.0)]);
    } else if mode == "notchedRightArrow" {
        points.push((cut * adj("adj1").clamp(0.0, 1.0), height * 0.5));
    }
    for (px, py) in &mut points {
        (*px, *py) = match mode {
            "leftArrow" => (length - *px, *py),
            "upArrow" => (*py, length - *px),
            "downArrow" | "upDownArrow" => (*py, *px),
            _ => (*px, *py),
        };
        *px += x;
        *py += y;
    }
    Some(points)
}

fn preset(
    svg: &mut String,
    b: Box2,
    geom: Option<Node>,
    paint: &str,
    outline: &paint::Outline,
    ln: Option<Node>,
) {
    if let Some(points) = geom.and_then(|geometry| star_points(b, geometry)) {
        polygon(svg, &points, paint);
        return;
    }
    if let Some(points) = geom.and_then(|geometry| arrow_points(b, geometry)) {
        polygon(svg, &points, paint);
        return;
    }
    let mode = geom.and_then(|n| n.attribute("prst")).unwrap_or("rect");
    let Box2 { x, y, w, h } = b;
    let (cx, cy) = b.center();
    let (xr, yb) = (x + w, y + h);
    match mode {
        "ellipse" => {
            let _ = write!(
                svg,
                r#"<ellipse cx="{cx:.4}" cy="{cy:.4}" rx="{:.4}" ry="{:.4}" {paint}/>"#,
                w * 0.5,
                h * 0.5
            );
        }
        "roundRect" | "flowChartAlternateProcess" => {
            let r = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(16667.0)
                .clamp(0.0, 50_000.0);
            rect(svg, b, w.min(h) * r / 100_000.0, paint);
        }
        "round1Rect" | "round2SameRect" | "round2DiagRect" => {
            let ss = w.min(h);
            let max_r = (w * 0.5).min(h * 0.5);
            let adj_r = |name, def: f64| {
                (ss * geom
                    .and_then(|n| adjustment(n, name))
                    .unwrap_or(def)
                    .clamp(0.0, 50_000.0)
                    / 100_000.0)
                    .min(max_r)
            };
            let (tl, tr, br, bl) = match mode {
                "round1Rect" => (0.0, adj_r("adj", 16667.0), 0.0, 0.0),
                "round2SameRect" => {
                    let top = adj_r("adj1", 16667.0);
                    let bot = adj_r("adj2", 0.0);
                    (top, top, bot, bot)
                }
                _ => {
                    let d1 = adj_r("adj1", 16667.0);
                    let d2 = adj_r("adj2", 0.0);
                    (d1, d2, d1, d2)
                }
            };
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {:.4} H {:.4} A {tr:.4} {tr:.4} 0 0 1 {:.4} {:.4} V {:.4} A {br:.4} {br:.4} 0 0 1 {:.4} {:.4} H {:.4} A {bl:.4} {bl:.4} 0 0 1 {:.4} {:.4} V {:.4} A {tl:.4} {tl:.4} 0 0 1 {:.4} {:.4} Z" {paint}/>"#,
                x + tl,
                y,
                xr - tr,
                xr,
                y + tr,
                yb - br,
                xr - br,
                yb,
                x + bl,
                x,
                yb - bl,
                y + tl,
                x + tl,
                y,
            );
        }
        "pie" => {
            let rx = w * 0.5;
            let ry = h * 0.5;
            let st_deg = geom.and_then(|n| adjustment(n, "adj1")).unwrap_or(0.0) / 60_000.0;
            let en_deg = geom
                .and_then(|n| adjustment(n, "adj2"))
                .unwrap_or(16_200_000.0)
                / 60_000.0;
            let sw = (en_deg - st_deg).rem_euclid(360.0);
            if sw < 1e-3 || sw > 359.999 {
                let _ = write!(
                    svg,
                    r#"<ellipse cx="{cx:.4}" cy="{cy:.4}" rx="{rx:.4}" ry="{ry:.4}" {paint}/>"#
                );
            } else {
                let a0 = st_deg.to_radians();
                let a1 = (st_deg + sw).to_radians();
                let (dx0, dy0) = geometry::ellipse_point((rx, ry), a0);
                let (dx1, dy1) = geometry::ellipse_point((rx, ry), a1);
                let (x0, y0) = (cx + dx0, cy + dy0);
                let (x1, y1) = (cx + dx1, cy + dy1);
                let large = u8::from(sw > 180.0);
                let _ = write!(
                    svg,
                    r#"<path d="M {cx:.4} {cy:.4} L {x0:.4} {y0:.4} A {rx:.4} {ry:.4} 0 {large} 1 {x1:.4} {y1:.4} Z" {paint}/>"#
                );
            }
        }
        "pieWedge" => {
            let _ = write!(
                svg,
                r#"<path d="M {xr:.4} {yb:.4} L {x:.4} {yb:.4} A {w:.4} {h:.4} 0 0 1 {xr:.4} {y:.4} Z" {paint}/>"#
            );
        }
        "donut" => {
            let rx = w * 0.5;
            let ry = h * 0.5;
            let thick = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(25_000.0)
                .clamp(0.0, 50_000.0);
            let dr = w.min(h) * thick / 100_000.0;
            let irx = (rx - dr).max(0.0);
            let iry = (ry - dr).max(0.0);
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {cy:.4} A {rx:.4} {ry:.4} 0 1 0 {:.4} {cy:.4} A {rx:.4} {ry:.4} 0 1 0 {:.4} {cy:.4} Z M {:.4} {cy:.4} A {irx:.4} {iry:.4} 0 1 1 {:.4} {cy:.4} A {irx:.4} {iry:.4} 0 1 1 {:.4} {cy:.4} Z" fill-rule="evenodd" {paint}/>"#,
                cx - rx,
                cx + rx,
                cx - rx,
                cx - irx,
                cx + irx,
                cx - irx,
            );
        }
        "blockArc" => {
            let rx = w * 0.5;
            let ry = h * 0.5;
            let st_deg = geom
                .and_then(|n| adjustment(n, "adj1"))
                .unwrap_or(10_800_000.0)
                / 60_000.0;
            let en_deg = geom.and_then(|n| adjustment(n, "adj2")).unwrap_or(0.0) / 60_000.0;
            let thick = geom
                .and_then(|n| adjustment(n, "adj3"))
                .unwrap_or(25_000.0)
                .clamp(0.0, 50_000.0);
            let dr = (w.min(h) * thick / 100_000.0).min(rx.min(ry));
            let irx = (rx - dr).max(0.0);
            let iry = (ry - dr).max(0.0);
            let sw = (en_deg - st_deg).rem_euclid(360.0);
            if sw < 1e-3 || sw > 359.999 {
                let _ = write!(
                    svg,
                    r#"<path d="M {:.4} {cy:.4} A {rx:.4} {ry:.4} 0 1 0 {:.4} {cy:.4} A {rx:.4} {ry:.4} 0 1 0 {:.4} {cy:.4} Z M {:.4} {cy:.4} A {irx:.4} {iry:.4} 0 1 1 {:.4} {cy:.4} A {irx:.4} {iry:.4} 0 1 1 {:.4} {cy:.4} Z" fill-rule="evenodd" {paint}/>"#,
                    cx - rx,
                    cx + rx,
                    cx - rx,
                    cx - irx,
                    cx + irx,
                    cx - irx,
                );
            } else {
                let a0 = st_deg.to_radians();
                let a1 = (st_deg + sw).to_radians();
                let large = u8::from(sw > 180.0);
                let point_at = |radii, angle| {
                    let (dx, dy) = geometry::ellipse_point(radii, angle);
                    (cx + dx, cy + dy)
                };
                let (ox0, oy0) = point_at((rx, ry), a0);
                let (ox1, oy1) = point_at((rx, ry), a1);
                let (ix1, iy1) = point_at((irx, iry), a1);
                let (ix0, iy0) = point_at((irx, iry), a0);
                let _ = write!(
                    svg,
                    r#"<path d="M {ox0:.4} {oy0:.4} A {rx:.4} {ry:.4} 0 {large} 1 {ox1:.4} {oy1:.4} L {ix1:.4} {iy1:.4} A {irx:.4} {iry:.4} 0 {large} 0 {ix0:.4} {iy0:.4} Z" {paint}/>"#
                );
            }
        }
        "circularArrow" => {
            // ECMA-376 §20.1.9.18 circularArrow:
            // adj1 = толщина тела, adj2 = угол головки, adj3 = угол основания головки (enAng),
            // adj4 = начальный угол хвоста дуги (stAng), adj5 = выступ крыла стрелки.
            let ss = w.min(h);
            let rx = w * 0.5;
            let ry = h * 0.5;
            let wing = geom
                .and_then(|n| adjustment(n, "adj5"))
                .unwrap_or(12_500.0)
                .clamp(0.0, 25_000.0);
            let thickness = geom
                .and_then(|n| adjustment(n, "adj1"))
                .unwrap_or(12_500.0)
                .clamp(0.0, 2.0 * wing);
            let wing = ss * wing / 100_000.0;
            let th = ss * thickness / 100_000.0;
            let angle = |key, default| {
                geom.and_then(|n| adjustment(n, key)).unwrap_or(default) * TAU / 21_600_000.0
            };
            let start = angle("adj4", 10_800_000.0).clamp(0.0, TAU - 1e-7);
            let end = angle("adj3", 20_457_681.0).clamp(1e-7, TAU - 1e-7);
            let centerline = (rx - wing, ry - wing);
            let (orx, ory) = (centerline.0 + th * 0.5, centerline.1 + th * 0.5);
            let (irx, iry) = ((orx - th).max(0.0), (ory - th).max(0.0));
            let head = geometry::ellipse_point(centerline, end);
            let max_sweep = (irx.min(iry) / head.0.hypot(head.1)).clamp(0.0, 1.0).acos();
            let tip_angle = end + angle("adj2", 1_142_319.0).clamp(0.0, max_sweep);
            let (sin, cos) = tip_angle.sin_cos();
            let along_head = |distance| (head.0 + cos * distance, head.1 + sin * distance);
            // Intersect the base of the arrowhead with each shaft ellipse.
            // In unit ellipse coordinates the intersection is a quadratic.
            let intersect = |rx: f64, ry: f64| {
                if rx <= 1e-8 || ry <= 1e-8 {
                    return 0.0;
                }
                let (vx, vy) = (cos / rx, sin / ry);
                let (hx, hy) = (head.0 / rx, head.1 / ry);
                let a = vx * vx + vy * vy;
                let b = vx * hx + vy * hy;
                let c = hx * hx + hy * hy - 1.0;
                ((b * b - a * c).max(0.0).sqrt() - b) / a
            };
            let outer = intersect(orx, ory);
            let inner = intersect(irx, iry);
            let on_canvas = |(x, y)| (cx + x, cy + y);
            let outer_join = along_head(outer);
            let inner_join = if irx > 1e-8 && iry > 1e-8 {
                along_head(inner)
            } else {
                (0.0, 0.0)
            };
            let o0 = on_canvas(geometry::ellipse_point((orx, ory), start));
            let o1 = on_canvas(outer_join);
            let i1 = on_canvas(inner_join);
            let i0 = on_canvas(geometry::ellipse_point((irx, iry), start));
            let tip = on_canvas(geometry::ellipse_point(centerline, tip_angle));
            let (wo, wi) = if outer - inner > 2.0 * wing {
                (o1, i1)
            } else {
                (on_canvas(along_head(wing)), on_canvas(along_head(-wing)))
            };
            let large_arc = |(x, y): (f64, f64)| {
                u8::from((y.atan2(x) - start).rem_euclid(TAU) > TAU * 0.5)
            };
            let outer_large = large_arc(outer_join);
            let inner_large = large_arc(inner_join);
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {:.4} A {orx:.4} {ory:.4} 0 {outer_large} 1 {:.4} {:.4} L {:.4} {:.4} L {:.4} {:.4} L {:.4} {:.4} L {:.4} {:.4} A {irx:.4} {iry:.4} 0 {inner_large} 0 {:.4} {:.4} Z" {paint}/>"#,
                o0.0, o0.1, o1.0, o1.1, wo.0, wo.1, tip.0, tip.1, wi.0, wi.1, i1.0, i1.1, i0.0, i0.1
            );
        }
        "diamond" | "flowChartDecision" => {
            polygon(svg, &[(cx, y), (xr, cy), (cx, yb), (x, cy)], paint)
        }
        "triangle" => {
            let tip = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(50_000.0)
                .clamp(0.0, 100_000.0);
            polygon(svg, &[(x + w * tip / 100_000.0, y), (xr, yb), (x, yb)], paint);
        }
        "rtTriangle" => polygon(svg, &[(x, y), (xr, yb), (x, yb)], paint),
        "parallelogram" | "flowChartInputOutput" | "flowChartData" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(25_000.0)
                .clamp(0.0, 100_000.0);
            let cut = (w.min(h) * adj / 100_000.0).clamp(0.0, w);
            polygon(svg, &[(x + cut, y), (xr, y), (xr - cut, yb), (x, yb)], paint);
        }
        "trapezoid" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(25_000.0)
                .clamp(0.0, 50_000.0);
            let cut = (w.min(h) * adj / 100_000.0).clamp(0.0, w * 0.5);
            polygon(svg, &[(x + cut, y), (xr - cut, y), (xr, yb), (x, yb)], paint);
        }
        "pentagon" => {
            let pts: Vec<(f64, f64)> = (0..5)
                .map(|i| {
                    let a = -std::f64::consts::FRAC_PI_2 + TAU * f64::from(i) / 5.0;
                    (cx + w * 0.5 * a.cos(), cy + h * 0.5 * a.sin())
                })
                .collect();
            polygon(svg, &pts, paint);
        }
        "octagon" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(29_289.0)
                .clamp(0.0, 50_000.0);
            let cut = (w.min(h) * adj / 100_000.0).min(w * 0.5).min(h * 0.5);
            polygon(
                svg,
                &[
                    (x + cut, y),
                    (xr - cut, y),
                    (xr, y + cut),
                    (xr, yb - cut),
                    (xr - cut, yb),
                    (x + cut, yb),
                    (x, yb - cut),
                    (x, y + cut),
                ],
                paint,
            );
        }
        "plaque" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(16_667.0)
                .clamp(0.0, 50_000.0);
            let r = (w.min(h) * adj / 100_000.0).min(w * 0.5).min(h * 0.5);
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {y:.4} H {:.4} A {r:.4} {r:.4} 0 0 0 {xr:.4} {:.4} V {:.4} A {r:.4} {r:.4} 0 0 0 {:.4} {yb:.4} H {:.4} A {r:.4} {r:.4} 0 0 0 {x:.4} {:.4} V {:.4} A {r:.4} {r:.4} 0 0 0 {:.4} {y:.4} Z" {paint}/>"#,
                x + r,
                xr - r,
                y + r,
                yb - r,
                xr - r,
                x + r,
                yb - r,
                y + r,
                x + r,
            );
        }
        "snip1Rect" | "snip2SameRect" | "snip2DiagRect" => {
            let ss = w.min(h);
            let max_c = (w * 0.5).min(h * 0.5);
            let cut_v = |name, def: f64| {
                (ss * geom
                    .and_then(|n| adjustment(n, name))
                    .unwrap_or(def)
                    .clamp(0.0, 50_000.0)
                    / 100_000.0)
                    .min(max_c)
            };
            let (tl, tr, br, bl) = match mode {
                "snip1Rect" => (0.0, cut_v("adj", 16_667.0), 0.0, 0.0),
                "snip2SameRect" => {
                    let top = cut_v("adj1", 16_667.0);
                    let bot = cut_v("adj2", 0.0);
                    (top, top, bot, bot)
                }
                _ => {
                    let d1 = cut_v("adj1", 16_667.0);
                    let d2 = cut_v("adj2", 0.0);
                    (d1, d2, d1, d2)
                }
            };
            polygon(
                svg,
                &[
                    (x + tl, y),
                    (xr - tr, y),
                    (xr, y + tr),
                    (xr, yb - br),
                    (xr - br, yb),
                    (x + bl, yb),
                    (x, yb - bl),
                    (x, y + tl),
                ],
                paint,
            );
        }
        "snipRoundRect" => {
            let ss = w.min(h);
            let max_c = (w * 0.5).min(h * 0.5);
            let r = (ss
                * geom
                    .and_then(|n| adjustment(n, "adj1"))
                    .unwrap_or(16_667.0)
                    .clamp(0.0, 50_000.0)
                / 100_000.0)
                .min(max_c);
            let c = (ss
                * geom
                    .and_then(|n| adjustment(n, "adj2"))
                    .unwrap_or(16_667.0)
                    .clamp(0.0, 50_000.0)
                / 100_000.0)
                .min(max_c);
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {y:.4} H {:.4} L {xr:.4} {:.4} V {yb:.4} H {x:.4} V {:.4} A {r:.4} {r:.4} 0 0 1 {:.4} {y:.4} Z" {paint}/>"#,
                x + r,
                xr - c,
                y + c,
                y + r,
                x + r,
            );
        }
        "plus" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(25_000.0)
                .clamp(0.0, 50_000.0);
            let d = (w.min(h) * adj / 100_000.0).min(w * 0.5).min(h * 0.5);
            polygon(
                svg,
                &[
                    (x + d, y),
                    (xr - d, y),
                    (xr - d, y + d),
                    (xr, y + d),
                    (xr, yb - d),
                    (xr - d, yb - d),
                    (xr - d, yb),
                    (x + d, yb),
                    (x + d, yb - d),
                    (x, yb - d),
                    (x, y + d),
                    (x + d, y + d),
                ],
                paint,
            );
        }
        "foldedCorner" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(16_667.0)
                .clamp(0.0, 50_000.0);
            let d = (w.min(h) * adj / 100_000.0).min(w * 0.5).min(h * 0.5);
            polygon(
                svg,
                &[(x, y), (xr, y), (xr, yb - d), (xr - d, yb), (x, yb)],
                paint,
            );
            let stroke = outline.svg();
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {yb:.4} L {:.4} {:.4} L {xr:.4} {:.4}" fill="none" {stroke}/>"#,
                xr - d,
                xr - d * 0.8,
                yb - d * 0.8,
                yb - d
            );
        }
        "flowChartOffpageConnector" => {
            polygon(
                svg,
                &[(x, y), (xr, y), (xr, y + h * 0.8), (cx, yb), (x, y + h * 0.8)],
                paint,
            );
        }
        "flowChartTerminator" => {
            let r = (h * 0.5).min(w * 0.5);
            rect(svg, b, r, paint);
        }
        "flowChartManualInput" => {
            polygon(svg, &[(x, y + h * 0.2), (xr, y), (xr, yb), (x, yb)], paint);
        }
        "flowChartPreparation" => {
            let cut = (w * 0.2).min(h * 0.5);
            polygon(
                svg,
                &[
                    (x + cut, y),
                    (xr - cut, y),
                    (xr, cy),
                    (xr - cut, yb),
                    (x + cut, yb),
                    (x, cy),
                ],
                paint,
            );
        }
        "flowChartDelay" => {
            let r = (h * 0.5).min(w * 0.5);
            let _ = write!(
                svg,
                r#"<path d="M {x:.4} {y:.4} H {:.4} A {r:.4} {r:.4} 0 0 1 {:.4} {yb:.4} H {x:.4} Z" {paint}/>"#,
                xr - r,
                xr - r,
            );
        }
        "flowChartDocument" => {
            let wave = h * 0.14;
            let _ = write!(
                svg,
                r#"<path d="M {x:.4} {y:.4} H {xr:.4} V {:.4} C {:.4} {:.4} {:.4} {:.4} {x:.4} {:.4} Z" {paint}/>"#,
                yb - wave,
                x + w * 0.65,
                yb - wave * 2.1,
                x + w * 0.35,
                yb + wave * 0.7,
                yb - wave * 0.5,
            );
        }
        "wedgeRectCallout" | "wedgeRoundRectCallout" => {
            let adj1 = geom.and_then(|n| adjustment(n, "adj1")).unwrap_or(-20_833.0) / 100_000.0;
            let adj2 = geom.and_then(|n| adjustment(n, "adj2")).unwrap_or(62_500.0) / 100_000.0;
            let tip_x = cx + w * adj1;
            let tip_y = cy + h * adj2;
            let r = if mode == "wedgeRoundRectCallout" {
                let adj3 = geom
                    .and_then(|n| adjustment(n, "adj3"))
                    .unwrap_or(16_667.0)
                    .clamp(0.0, 50_000.0);
                (w.min(h) * adj3 / 100_000.0).min(w * 0.25).min(h * 0.25)
            } else {
                0.0
            };
            // Attach wedge tail to whichever side the tip lies outside.
            let tail_span_x = (w * 0.16).min((w - 2.0 * r).max(2.0) * 0.5);
            let tail_span_y = (h * 0.16).min((h - 2.0 * r).max(2.0) * 0.5);
            let rel_x = (tip_x - cx) / w.max(1.0);
            let rel_y = (tip_y - cy) / h.max(1.0);
            let mut d = String::new();
            let _ = write!(d, "M {:.4} {y:.4} ", x + r);
            if rel_y < -0.5 && rel_y.abs() >= rel_x.abs() {
                let a = (cx - tail_span_x * 0.5).clamp(x + r, xr - r);
                let b_pt = (cx + tail_span_x * 0.5).clamp(x + r, xr - r);
                let _ = write!(d, "H {a:.4} L {tip_x:.4} {tip_y:.4} L {b_pt:.4} {y:.4} ");
            }
            let _ = write!(d, "H {:.4} ", xr - r);
            if r > 0.0 {
                let _ = write!(d, "A {r:.4} {r:.4} 0 0 1 {xr:.4} {:.4} ", y + r);
            }
            if rel_x > 0.5 && rel_x.abs() > rel_y.abs() {
                let a = (cy - tail_span_y * 0.5).clamp(y + r, yb - r);
                let b_pt = (cy + tail_span_y * 0.5).clamp(y + r, yb - r);
                let _ = write!(d, "V {a:.4} L {tip_x:.4} {tip_y:.4} L {xr:.4} {b_pt:.4} ");
            }
            let _ = write!(d, "V {:.4} ", yb - r);
            if r > 0.0 {
                let _ = write!(d, "A {r:.4} {r:.4} 0 0 1 {:.4} {yb:.4} ", xr - r);
            }
            if rel_y >= -0.5 && !(rel_x.abs() > 0.5 && rel_x.abs() > rel_y.abs()) {
                let tx_base = tip_x.clamp(x + r + tail_span_x, xr - r - tail_span_x);
                let a = (tx_base + tail_span_x * 0.5).clamp(x + r, xr - r);
                let b_pt = (tx_base - tail_span_x * 0.5).clamp(x + r, xr - r);
                let _ = write!(d, "H {a:.4} L {tip_x:.4} {tip_y:.4} L {b_pt:.4} {yb:.4} ");
            }
            let _ = write!(d, "H {:.4} ", x + r);
            if r > 0.0 {
                let _ = write!(d, "A {r:.4} {r:.4} 0 0 1 {x:.4} {:.4} ", yb - r);
            }
            if rel_x < -0.5 && rel_x.abs() > rel_y.abs() {
                let a = (cy + tail_span_y * 0.5).clamp(y + r, yb - r);
                let b_pt = (cy - tail_span_y * 0.5).clamp(y + r, yb - r);
                let _ = write!(d, "V {a:.4} L {tip_x:.4} {tip_y:.4} L {x:.4} {b_pt:.4} ");
            }
            let _ = write!(d, "V {:.4} ", y + r);
            if r > 0.0 {
                let _ = write!(d, "A {r:.4} {r:.4} 0 0 1 {:.4} {y:.4} ", x + r);
            }
            d.push('Z');
            let _ = write!(svg, r#"<path d="{d}" {paint}/>"#);
        }
        "wedgeEllipseCallout" => {
            let adj1 = geom.and_then(|n| adjustment(n, "adj1")).unwrap_or(-20_833.0) / 100_000.0;
            let adj2 = geom.and_then(|n| adjustment(n, "adj2")).unwrap_or(62_500.0) / 100_000.0;
            let tip_x = cx + w * adj1;
            let tip_y = cy + h * adj2;
            let rx = w * 0.5;
            let ry = h * 0.5;
            let ang = (tip_y - cy).atan2(tip_x - cx);
            let spread = 0.22;
            let p1 = geometry::ellipse_point((rx, ry), ang - spread);
            let p2 = geometry::ellipse_point((rx, ry), ang + spread);
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {:.4} A {rx:.4} {ry:.4} 0 1 0 {:.4} {:.4} L {tip_x:.4} {tip_y:.4} Z" {paint}/>"#,
                cx + p1.0,
                cy + p1.1,
                cx + p2.0,
                cy + p2.1,
            );
        }
        "bracketPair" => {
            let r = (w.min(h)
                * geom
                    .and_then(|n| adjustment(n, "adj"))
                    .unwrap_or(16_667.0)
                    .clamp(0.0, 50_000.0)
                / 100_000.0)
                .min(w * 0.5)
                .min(h * 0.5);
            let stroke = outline.svg();
            let _ = write!(
                svg,
                r#"<path d="M {:.4} {yb:.4} A {r:.4} {r:.4} 0 0 1 {x:.4} {:.4} V {:.4} A {r:.4} {r:.4} 0 0 1 {:.4} {y:.4} M {:.4} {y:.4} A {r:.4} {r:.4} 0 0 1 {xr:.4} {:.4} V {:.4} A {r:.4} {r:.4} 0 0 1 {:.4} {yb:.4}" fill="none" {stroke}/>"#,
                x + r,
                yb - r,
                y + r,
                x + r,
                xr - r,
                y + r,
                yb - r,
                xr - r,
            );
        }
        "leftBracket" | "rightBracket" => {
            let r = (w.min(h)
                * geom
                    .and_then(|n| adjustment(n, "adj"))
                    .unwrap_or(8_333.0)
                    .clamp(0.0, 50_000.0)
                / 100_000.0)
                .min(h * 0.5);
            let stroke = outline.svg();
            if mode == "leftBracket" {
                let _ = write!(
                    svg,
                    r#"<path d="M {xr:.4} {yb:.4} A {w:.4} {r:.4} 0 0 1 {x:.4} {:.4} V {:.4} A {w:.4} {r:.4} 0 0 1 {xr:.4} {y:.4}" fill="none" {stroke}/>"#,
                    yb - r,
                    y + r,
                );
            } else {
                let _ = write!(
                    svg,
                    r#"<path d="M {x:.4} {y:.4} A {w:.4} {r:.4} 0 0 1 {xr:.4} {:.4} V {:.4} A {w:.4} {r:.4} 0 0 1 {x:.4} {yb:.4}" fill="none" {stroke}/>"#,
                    y + r,
                    yb - r,
                );
            }
        }
        "leftBrace" | "rightBrace" | "bracePair" => {
            let r = (w.min(h)
                * geom
                    .and_then(|n| adjustment(n, "adj1").or_else(|| adjustment(n, "adj")))
                    .unwrap_or(8_333.0)
                    .clamp(0.0, 25_000.0)
                / 100_000.0)
                .min(h * 0.25);
            let stroke = outline.svg();
            let draw_one = |out: &mut String, lx: f64, rx_e: f64, is_left: bool| {
                let mid_x = (lx + rx_e) * 0.5;
                let rx_a = ((rx_e - lx).abs() * 0.5).max(0.5);
                if is_left {
                    let _ = write!(
                        out,
                        r#"<path d="M {rx_e:.4} {y:.4} A {rx_a:.4} {r:.4} 0 0 0 {mid_x:.4} {:.4} V {:.4} A {rx_a:.4} {r:.4} 0 0 1 {lx:.4} {cy:.4} A {rx_a:.4} {r:.4} 0 0 1 {mid_x:.4} {:.4} V {:.4} A {rx_a:.4} {r:.4} 0 0 0 {rx_e:.4} {yb:.4}" fill="none" {stroke}/>"#,
                        y + r,
                        cy - r,
                        cy + r,
                        yb - r,
                    );
                } else {
                    let _ = write!(
                        out,
                        r#"<path d="M {lx:.4} {y:.4} A {rx_a:.4} {r:.4} 0 0 1 {mid_x:.4} {:.4} V {:.4} A {rx_a:.4} {r:.4} 0 0 0 {rx_e:.4} {cy:.4} A {rx_a:.4} {r:.4} 0 0 0 {mid_x:.4} {:.4} V {:.4} A {rx_a:.4} {r:.4} 0 0 1 {lx:.4} {yb:.4}" fill="none" {stroke}/>"#,
                        y + r,
                        cy - r,
                        cy + r,
                        yb - r,
                    );
                }
            };
            match mode {
                "leftBrace" => draw_one(svg, x, xr, true),
                "rightBrace" => draw_one(svg, x, xr, false),
                _ => {
                    let wing = (r * 2.0).min(w * 0.35);
                    draw_one(svg, x, x + wing, true);
                    draw_one(svg, xr - wing, xr, false);
                }
            }
        }
        "can" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(25_000.0)
                .clamp(0.0, 50_000.0);
            let ry = (w.min(h) * adj / 100_000.0 * 0.5).min(h * 0.25);
            let rx = w * 0.5;
            let _ = write!(
                svg,
                r#"<path d="M {x:.4} {:.4} A {rx:.4} {ry:.4} 0 0 1 {xr:.4} {:.4} V {:.4} A {rx:.4} {ry:.4} 0 0 1 {x:.4} {:.4} Z" {paint}/>"#,
                y + ry,
                y + ry,
                yb - ry,
                yb - ry,
            );
            let stroke = outline.svg();
            let _ = write!(
                svg,
                r#"<path d="M {x:.4} {:.4} A {rx:.4} {ry:.4} 0 0 0 {xr:.4} {:.4}" fill="none" {stroke}/>"#,
                y + ry,
                y + ry,
            );
        }
        "cube" => {
            let adj = geom
                .and_then(|n| adjustment(n, "adj"))
                .unwrap_or(25_000.0)
                .clamp(0.0, 50_000.0);
            let d = (w.min(h) * adj / 100_000.0).min(w * 0.5).min(h * 0.5);
            polygon(
                svg,
                &[(x, y + d), (x + d, y), (xr, y), (xr, yb - d), (xr - d, yb), (x, yb)],
                paint,
            );
            let stroke = outline.svg();
            let _ = write!(
                svg,
                r#"<path d="M {x:.4} {:.4} H {:.4} V {yb:.4} M {:.4} {:.4} L {xr:.4} {y:.4}" fill="none" {stroke}/>"#,
                y + d,
                xr - d,
                xr - d,
                y + d,
            );
        }
        "hexagon" => {
            let adj = geom.and_then(|n| adjustment(n, "adj")).unwrap_or(25_000.0);
            let cut = (w.min(h) * adj / 100_000.0).clamp(0.0, w / 2.0);
            let vf = geom.and_then(|n| adjustment(n, "vf")).unwrap_or(115_470.0);
            let rise = h * 0.5 * vf / 100_000.0 * (TAU / 6.0).sin();
            polygon(
                svg,
                &[
                    (x, cy),
                    (x + cut, cy - rise),
                    (xr - cut, cy - rise),
                    (xr, cy),
                    (xr - cut, cy + rise),
                    (x + cut, cy + rise),
                ],
                paint,
            );
        }
        "chevron" | "homePlate" => {
            let adj = geom.and_then(|n| adjustment(n, "adj")).unwrap_or(50_000.0);
            let cut = (w.min(h) * adj / 100_000.0).clamp(0.0, w);
            let mut points = vec![(x, y), (xr - cut, y), (xr, cy), (xr - cut, yb), (x, yb)];
            if mode == "chevron" {
                points.push((x + cut, cy));
            }
            polygon(svg, &points, paint);
        }
        n if n == "line" || n == "lineInv" || n.contains("Connector") => {
            let (from, to) = if matches!(n, "line" | "lineInv" | "straightConnector1")
                && h <= 1.0
                && w > 4.0
            {
                ((x, cy), (xr, cy))
            } else if matches!(n, "line" | "lineInv" | "straightConnector1")
                && w <= 1.0
                && h > 4.0
            {
                if n == "lineInv" {
                    ((cx, yb), (cx, y))
                } else {
                    ((cx, y), (cx, yb))
                }
            } else if n == "lineInv" {
                ((x, yb), (xr, y))
            } else {
                ((x, y), (xr, yb))
            };
            let adj = |key| geom.and_then(|g| adjustment(g, key)).unwrap_or(50_000.0) / 100_000.0;
            let x1 = x + w * adj("adj1");
            let y1 = y + h * adj("adj2");
            let x2 = x + w * adj("adj3");
            let head_end = ln.and_then(|l| child_ns(l, A_NS, "headEnd"));
            let tail_end = ln.and_then(|l| child_ns(l, A_NS, "tailEnd"));
            let has_stroke = !matches!(outline.fill, paint::Fill::None) && outline.width > 0.0;
            let stroke_css = outline.fill.css();
            let marker_fill = outline.fill.attr("fill");
            let stroke = outline.svg();

            if n.starts_with("curved") {
                let mut markers = String::new();
                if has_stroke {
                    if let Some(he) = head_end {
                        let _ = draw_line_marker(&mut markers, (x1, y), (x, y), he, outline.width, &marker_fill, &stroke_css);
                    }
                    if let Some(te) = tail_end {
                        let _ = draw_line_marker(&mut markers, (x1, yb), (xr, yb), te, outline.width, &marker_fill, &stroke_css);
                    }
                }
                let _ = write!(
                    svg,
                    r#"<path d="M {x:.4} {y:.4} C {x1:.4} {y:.4} {x1:.4} {yb:.4} {xr:.4} {yb:.4}" fill="none" {stroke}/>{markers}"#
                );
                return;
            }

            let mut pts: Vec<(f64, f64)> = match n {
                "bentConnector2" => vec![(x, y), (xr, y), (xr, yb)],
                "bentConnector3" => vec![(x, y), (x1, y), (x1, yb), (xr, yb)],
                "bentConnector4" => vec![(x, y), (x1, y), (x1, y1), (xr, y1), (xr, yb)],
                "bentConnector5" => vec![(x, y), (x1, y), (x1, y1), (x2, y1), (x2, yb), (xr, yb)],
                _ => vec![from, to],
            };
            // Deduplicate consecutive identical points so marker tangents remain well-defined.
            pts.dedup_by(|a, b| (a.0 - b.0).hypot(a.1 - b.1) < 1e-4);
            if pts.len() < 2 {
                pts = vec![from, to];
            }
            let mut markers = String::new();
            if has_stroke && pts.len() >= 2 {
                if let Some(he) = head_end {
                    let p0 = pts[0];
                    let p1 = pts[1];
                    let pull = draw_line_marker(&mut markers, p1, p0, he, outline.width, &marker_fill, &stroke_css);
                    let seg = (p1.0 - p0.0).hypot(p1.1 - p0.1);
                    if pull > 0.0 && seg > 1e-4 {
                        let t = (pull / seg).min(0.45);
                        pts[0] = (p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t);
                    }
                }
                if let Some(te) = tail_end {
                    let last = pts.len() - 1;
                    let p_prev = pts[last - 1];
                    let p_tip = pts[last];
                    let pull = draw_line_marker(&mut markers, p_prev, p_tip, te, outline.width, &marker_fill, &stroke_css);
                    let seg = (p_tip.0 - p_prev.0).hypot(p_tip.1 - p_prev.1);
                    if pull > 0.0 && seg > 1e-4 {
                        let t = (pull / seg).min(0.45);
                        pts[last] = (p_tip.0 - (p_tip.0 - p_prev.0) * t, p_tip.1 - (p_tip.1 - p_prev.1) * t);
                    }
                }
            }
            let mut d = String::new();
            for (idx, &(px, py)) in pts.iter().enumerate() {
                let op = if idx == 0 { 'M' } else { 'L' };
                let _ = write!(d, "{op} {px:.4} {py:.4} ");
            }
            let _ = write!(svg, r#"<path d="{}" fill="none" {stroke}/>{markers}"#, d.trim_end());
        }
        _ => rect(svg, b, 0.0, paint),
    }
}

pub(crate) struct RenderedDiagram {
    pub svg: String,
    pub width: f64,
    pub height: f64,
    pub saved: bool,
}

fn inline_effect_viewport(drawing: Node, width: f64, height: f64) -> Option<Box2> {
    if !is_ns(drawing, WP_NS, "inline") {
        return None;
    }
    let effects = child_ns(drawing, WP_NS, "effectExtent")?;
    let extent = |side| number(effects, side).unwrap_or(0.0).max(0.0) / EMU;
    let (left, top, right, bottom) = (extent("l"), extent("t"), extent("r"), extent("b"));
    let viewport = Box2 {
        x: -left,
        y: -top,
        w: width + left + right,
        h: height + top + bottom,
    };
    (left + top + right + bottom > 0.0 && viewport.w.is_finite() && viewport.h.is_finite())
        .then_some(viewport)
}

fn expand_model_canvas(
    image: &str,
    width: f64,
    height: f64,
    viewport: Box2,
) -> Option<(String, f64, f64)> {
    let original = Box2 { x: 0.0, y: 0.0, w: width, h: height };
    let empty = svg(width, height, original, "");
    let contents = image
        .strip_prefix(empty.strip_suffix("</svg>")?)?
        .strip_suffix("</svg>")?;
    Some((svg(viewport.w, viewport.h, viewport, contents), viewport.w, viewport.h))
}

pub(crate) fn render_fitted(
    drawing: Node,
    part: &str,
    relationships: &HashMap<String, String>,
    parts: &HashMap<String, Vec<u8>>,
    theme: &Theme,
    size: (f64, f64),
    limits: (f64, f64),
) -> Option<RenderedDiagram> {
    let (available_width, available_height) = limits;
    let (width, height) = size;
    let w = if width.is_finite() && width > 2.0 {
        width
    } else {
        340.0
    };
    let h = if height.is_finite() && height > 2.0 {
        height
    } else {
        145.0
    };
    let effects = inline_effect_viewport(drawing, w, h);
    // A saved diagram uses its authored size in a table cell. Keep its
    // original footprint when adding effect extents would exceed the cell.
    let saved_effects = effects.filter(|extent| {
        extent.w <= available_width || !drawing.ancestors().any(|node| is_w(node, "tc"))
    });
    let (svg, saved) = render(drawing, part, relationships, parts, theme, (w, h), saved_effects)?;
    let effects = if saved { saved_effects } else { effects };
    let (mut svg, w, h) = match effects {
        Some(viewport) if saved => (svg, viewport.w, viewport.h),
        Some(viewport) => expand_model_canvas(&svg, w, h, viewport).unwrap_or((svg, w, h)),
        None => (svg, w, h),
    };
    if saved && !svg.contains("<image ") && standalone_body_inline(drawing) {
        svg = svg.replacen("<svg ", r#"<svg data-align-inline-baseline="1" "#, 1);
    }
    let scale = if saved {
        1.0
    } else {
        1.0_f64
            .min(available_width / w)
            .min((available_height - 8.0).max(50.0) / h)
    };
    Some(RenderedDiagram {
        svg,
        width: w * scale,
        height: h * scale,
        saved,
    })
}

fn standalone_body_inline(drawing: Node) -> bool {
    if !is_ns(drawing, WP_NS, "inline") {
        return false;
    }
    let Some(paragraph) = drawing
        .ancestors()
        .find(|node| is_w(*node, "p"))
        .filter(|p| {
            let mut cur = p.parent();
            while let Some(parent) = cur {
                if is_w(parent, "body") {
                    return true;
                }
                if is_w(parent, "sdtContent")
                    || is_w(parent, "sdt")
                    || is_w(parent, "customXml")
                    || is_w(parent, "ins")
                    || is_w(parent, "moveTo")
                {
                    cur = parent.parent();
                } else {
                    return false;
                }
            }
            false
        })
    else {
        return false;
    };
    let props = child_w(paragraph, "pPr");
    if !onoff(props.and_then(|p| child_w(p, "snapToGrid")), true)
        || props.and_then(|p| child_w(p, "spacing"))
            .and_then(|spacing| attr_w(spacing, "lineRule")) == Some("exact")
    {
        return false;
    }

    // Section properties end the section. Use the next boundary for the
    // paragraph's column layout, including a boundary on the paragraph itself.
    let section = paragraph.next_siblings().find_map(|node| {
        if is_w(node, "sectPr") {
            Some(node)
        } else {
            child_w(node, "pPr").and_then(|p| child_w(p, "sectPr"))
        }
    });
    if section
        .and_then(|s| child_w(s, "cols"))
        .and_then(|cols| attr_w(cols, "num"))
        .and_then(|num| num.parse::<u16>().ok())
        .is_some_and(|num| num > 1)
    {
        return false;
    }

    !paragraph.descendants().any(|node| {
        is_ns(node, WP_NS, "anchor")
            || is_ns(node, WP_NS, "inline") && node != drawing
            || is_w(node, "t") && node.text().is_some_and(|text| !text.trim().is_empty())
    })
}

pub(crate) fn place_saved_anchor(
    anc: Node,
    image: &str,
    (dx, dy): (f64, f64),
    in_table: bool,
    line_ascent: f64,
) -> String {
    let relative_from =
        |position| child_ns(anc, WP_NS, position).and_then(|node| node.attribute("relativeFrom"));
    let horizontal = relative_from("positionH");
    let vertical = relative_from("positionV");
    // A placed block is measured from Typst's baseline. Word stores the
    // offset from the top of the line for line- and paragraph-relative anchors.
    let dy = if matches!(vertical, Some("paragraph" | "line")) {
        child_ns(anc, WP_NS, "positionV")
            .and_then(|node| child_ns(node, WP_NS, "posOffset"))
            .and_then(|node| node.text())
            .and_then(|value| value.trim().parse::<f64>().ok())
            .map_or(dy, |offset| offset / EMU - line_ascent)
    } else {
        dy
    };
    let page_x = if horizontal == Some("page") {
        " - p.x"
    } else {
        ""
    };
    let page_y = if vertical == Some("page") {
        " - p.y"
    } else {
        ""
    };
    let placed = if page_x.is_empty() && page_y.is_empty() {
        format!("#place(top + left, dx: {dx:.4}pt, dy: {dy:.4}pt)[{image}]")
    } else {
        format!(
            "#context {{ let p = here().position(); place(top + left, dx: {dx:.4}pt{page_x}, dy: {dy:.4}pt{page_y})[{image}] }}"
        )
    };
    let prepend = if !in_table && matches!(horizontal, Some("column" | "margin")) {
        "/*PREPEND*/"
    } else {
        ""
    };
    format!("{prepend}#box(width: 0pt, height: 0pt)[{placed}]")
}

pub(crate) fn caption_offset_below_inline(anchor: Node) -> Option<(f64, f64)> {
    let wrap = child_ns(anchor, WP_NS, "wrapSquare")?;
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        return None;
    }
    let paragraph = anchor.ancestors().find(|node| is_w(*node, "p"))?;
    let relative_offset = |name, relative| {
        let position = child_ns(anchor, WP_NS, name)?;
        (position.attribute("relativeFrom")? == relative).then_some(())?;
        let text = child_ns(position, WP_NS, "posOffset")?.text()?;
        text.trim().parse::<f64>().ok().filter(|v| v.is_finite())
    };
    let x = relative_offset("positionH", "column")?;
    let y = relative_offset("positionV", "paragraph")?;

    // This paragraph uses a single inline drawing as its line box. Text,
    // additional drawings and explicit breaks can change its baseline.
    let inline = paragraph
        .children()
        .filter(|node| is_w(*node, "r"))
        .flat_map(|run| run.children().filter(|node| is_w(*node, "drawing")))
        .find_map(|node| child_ns(node, WP_NS, "inline"))?;
    desc_ns(inline, DGM, "relIds")?;
    if paragraph.descendants().any(|node| {
        if !node.is_element() || node.ancestors().find(|n| is_w(*n, "p")) != Some(paragraph) {
            return false;
        }
        let other_run_content = node.parent().is_some_and(|parent| is_w(parent, "r"))
            && match node.tag_name().name() {
                "rPr" | "drawing" | "AlternateContent" | "lastRenderedPageBreak" => false,
                "t" => node.text().is_some_and(|text| !text.trim().is_empty()),
                _ => true,
            };
        other_run_content
            || matches!(node.tag_name().name(), "oMath" | "oMathPara")
            || (is_ns(node, WP_NS, "inline") && node != inline)
            || (is_ns(node, WP_NS, "anchor") && node != anchor)
    }) {
        return None;
    }

    let height = number(child_ns(inline, WP_NS, "extent")?, "cy")?;
    let distance_top = number(wrap, "distT")
        .or_else(|| number(anchor, "distT"))
        .unwrap_or(0.0);
    let effect_top = child_ns(anchor, WP_NS, "effectExtent")
        .and_then(|extent| number(extent, "t"))
        .unwrap_or(0.0);
    // A square wrap beginning below the inline diagram cannot displace that line.
    // The zero-height Typst box uses the baseline at the bottom of the diagram.
    (height > 0.0 && y - distance_top - effect_top >= height)
        .then_some((x / EMU, (y - height) / EMU))
}

fn saved_shape<'a, 'input>(
    svg: &mut String,
    shape: Node<'a, 'input>,
    theme: &Theme,
    styles: &mut paint::Styles<'a, 'input>,
    images: Option<&drawing::Images<'_>>,
    tx_fill_color: Option<paint::Color>,
) {
    let Some(sp) = child_ns(shape, DSP, "spPr") else {
        return;
    };
    let Some(xfrm) = child_ns(sp, A_NS, "xfrm") else {
        return;
    };
    let Some(b) = bounds(xfrm, "off", "ext") else {
        return;
    };
    let style = child_ns(shape, DSP, "style");
    let reference = |name| style.and_then(|s| child_ns(s, A_NS, name));
    let ln = child_ns(sp, A_NS, "ln");
    let outline = styles.outline(ln, reference("lnRef"), b, xfrm);
    let transform = rotation(xfrm, b);
    if !transform.is_empty() {
        let _ = write!(svg, r#"<g transform="{transform}">"#);
    }
    let mut solid_bg = None;
    let geometry = images
        .and_then(|images| {
            let fill = child_ns(sp, A_NS, "blipFill").or_else(|| child_ns(shape, DSP, "blipFill"))?;
            drawing::picture_geometry(styles, sp, fill, b, &outline, images)
        })
        .unwrap_or_else(|| {
            let mut geometry = String::new();
            let fill = styles.fill(sp, reference("fillRef"), b, xfrm);
            if let paint::Fill::Solid(c) = fill {
                solid_bg = Some(c);
            }
            drawing::outline_geometry(&mut geometry, sp, b, &fill, &outline);
            geometry
        });
    styles.effects(
        svg,
        sp,
        reference("effectRef"),
        b,
        xfrm,
        outline.width,
        &geometry,
    );

    let text_xfrm = child_ns(shape, DSP, "txXfrm");
    if let Some(tx_xfrm) = text_xfrm {
        // MS-ODRAWXML: dsp:txXfrm задает прямоугольник текста в координатах
        // родительской группы (spTree/grpSp), а его поворот складывается с поворотом
        // фигуры вокруг центра text_box. Поэтому закрываем <g> фигуры до текста.
        if !transform.is_empty() {
            svg.push_str("</g>");
        }
        let text_box = bounds(tx_xfrm, "off", "ext").unwrap_or(b);
        let (shape_rot, _, _) = rotation_values(xfrm);
        let (tx_rot, th, tv) = rotation_values(tx_xfrm);
        let net_rot = (shape_rot + tx_rot).rem_euclid(360.0);
        let net_rot = if net_rot < 1e-4 || (360.0 - net_rot) < 1e-4 {
            0.0
        } else {
            net_rot
        };
        let text_transform = if net_rot == 0.0 && th == 1 && tv == 1 {
            String::new()
        } else {
            let (cx, cy) = text_box.center();
            format!(
                "translate({cx:.4} {cy:.4}) rotate({net_rot:.4}) scale({th} {tv}) translate({:.4} {:.4})",
                -cx, -cy
            )
        };
        if !text_transform.is_empty() {
            let _ = write!(svg, r#"<g transform="{text_transform}">"#);
        }
        if let Some(body) = child_ns(shape, DSP, "txBody") {
            text::render(
                svg,
                body,
                text_box,
                reference("fontRef"),
                theme,
                solid_bg,
                tx_fill_color,
            );
        }
        if !text_transform.is_empty() {
            svg.push_str("</g>");
        }
    } else {
        if let Some(body) = child_ns(shape, DSP, "txBody") {
            text::render(
                svg,
                body,
                b,
                reference("fontRef"),
                theme,
                solid_bg,
                tx_fill_color,
            );
        }
        if !transform.is_empty() {
            svg.push_str("</g>");
        }
    }
}

fn group_transform(group: Node) -> Option<(Box2, Box2, String)> {
    let xfrm = child_ns(group, DSP, "grpSpPr").and_then(|n| child_ns(n, A_NS, "xfrm"))?;
    let dst = bounds(xfrm, "off", "ext")?;
    let src = if child_ns(xfrm, A_NS, "chExt").is_some() {
        bounds(xfrm, "chOff", "chExt")?
    } else {
        // An omitted child extent leaves geometry at its authored scale.
        let (x, y) = pair(xfrm, A_NS, "chOff", "x", "y").unwrap_or_default();
        Box2 { x: x / EMU, y: y / EMU, ..dst }
    };
    (src.w > 0.0 && src.h > 0.0 && dst.w > 0.0 && dst.h > 0.0)
        .then(|| (src, dst, rotation(xfrm, dst)))
}

fn saved_drawable(node: Node) -> bool {
    node.tag_name().namespace() == Some(DSP)
        && matches!(node.tag_name().name(), "sp" | "cxnSp" | "pic")
}

fn draw_tree<'a, 'input>(
    svg: &mut String,
    tree: Node<'a, 'input>,
    theme: &Theme,
    styles: &mut paint::Styles<'a, 'input>,
    images: Option<&drawing::Images<'_>>,
    tx_fill_color: Option<paint::Color>,
) {
    let transform = group_transform(tree);
    if let Some((src, dst, r)) = &transform {
        let _ = write!(
            svg,
            r#"<g transform="{r} translate({:.4} {:.4}) scale({:.8} {:.8}) translate({:.4} {:.4})">"#,
            dst.x,
            dst.y,
            dst.w / src.w,
            dst.h / src.h,
            -src.x,
            -src.y
        );
    }
    for node in tree.children() {
        if saved_drawable(node) {
            saved_shape(svg, node, theme, styles, images, tx_fill_color);
        } else if is_ns(node, DSP, "grpSp") {
            draw_tree(svg, node, theme, styles, images, tx_fill_color);
        }
    }
    if transform.is_some() {
        svg.push_str("</g>");
    }
}

#[cfg(test)]
fn render_saved<'a, 'input>(
    drawing: Node<'a, 'input>,
    theme: &'a Theme,
    format: Option<Node<'a, 'input>>,
    width: f64,
    height: f64,
    images: Option<&drawing::Images<'_>>,
) -> Option<String> {
    render_saved_with_tx(drawing, theme, format, (width, height), images, None, None, None)
}

#[allow(clippy::too_many_arguments)]
fn render_saved_with_tx<'a, 'input>(
    drawing: Node<'a, 'input>,
    theme: &'a Theme,
    format: Option<Node<'a, 'input>>,
    size: (f64, f64),
    images: Option<&drawing::Images<'_>>,
    tx_fill_color: Option<paint::Color>,
    bg: Option<Node<'a, 'input>>,
    effects: Option<Box2>,
) -> Option<String> {
    let (width, height) = size;
    let tree = child_ns(drawing, DSP, "spTree")?;
    let mut contents = String::new();
    let mut styles = paint::Styles::new(theme, format);
    draw_tree(&mut contents, tree, theme, &mut styles, images, tx_fill_color);
    if !contents.contains('<') || !tree.descendants().any(saved_drawable) {
        return None;
    }
    let viewport = group_transform(tree)
        .map(|(_, frame, _)| frame)
        .unwrap_or(Box2 {
            x: 0.0,
            y: 0.0,
            w: width,
            h: height,
        });
    if let Some(bg_node) = bg {
        let bg_fill = styles.background(bg_node, viewport);
        if !matches!(bg_fill, paint::Fill::None) {
            let bg_rect = format!(
                r#"<rect x="{:.4}" y="{:.4}" width="{:.4}" height="{:.4}" {}/>"#,
                viewport.x,
                viewport.y,
                viewport.w,
                viewport.h,
                bg_fill.attr("fill")
            );
            contents.insert_str(0, &bg_rect);
        }
    }
    if !styles.defs.is_empty() {
        contents = format!("<defs>{}</defs>{contents}", styles.defs);
    }
    let stretch = (viewport.w * height - viewport.h * width).abs() > width * height * 0.001;
    let (width, height, viewport) = if let Some(effect_box) = effects {
        // The effect extents are measured in inline frame coordinates.
        let sx = viewport.w / width;
        let sy = viewport.h / height;
        let bounds = Box2 {
            x: viewport.x + effect_box.x * sx,
            y: viewport.y + effect_box.y * sy,
            w: effect_box.w * sx,
            h: effect_box.h * sy,
        };
        (effect_box.w, effect_box.h, bounds)
    } else {
        (width, height, viewport)
    };
    let image = svg(width, height, viewport, contents);
    if stretch {
        // A saved root transform describes the coordinate system of the
        // drawing. Map both axes to the inline or anchor frame.
        return Some(image.replacen(" viewBox=", r#" preserveAspectRatio="none" viewBox="#, 1));
    }
    Some(image)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Layout {
    List,
    Process,
    Cycle,
    Hierarchy,
}

struct Diagram {
    labels: Vec<String>,
    edges: Vec<(usize, usize)>,
}

impl Diagram {
    fn parse(model: Node) -> Option<Self> {
        let mut nodes = HashMap::new();
        let mut labels = Vec::new();
        for point in child_ns(model, DGM, "ptLst")?
            .children()
            .filter(|n| is_ns(*n, DGM, "pt"))
        {
            if !matches!(point.attribute("type").unwrap_or("node"), "node" | "asst") {
                continue;
            }
            let Some(id) = point.attribute("modelId") else {
                continue;
            };
            if nodes.contains_key(id) {
                continue;
            }
            let text = child_ns(point, DGM, "t")
                .map(drawing_text)
                .unwrap_or_default();
            nodes.insert(id, labels.len());
            labels.push(text);
        }
        if labels.is_empty() {
            return None;
        }
        let mut edges: Vec<_> = child_ns(model, DGM, "cxnLst")
            .into_iter()
            .flat_map(|l| l.children())
            .filter(|n| {
                is_ns(*n, DGM, "cxn")
                    && matches!(n.attribute("type").unwrap_or("parOf"), "parOf" | "unknown")
            })
            .filter_map(|n| {
                Some((
                    *nodes.get(n.attribute("srcId")?)?,
                    *nodes.get(n.attribute("destId")?)?,
                    n.attribute("srcOrd")
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or(0),
                ))
            })
            .collect();
        edges.sort_by_key(|&(from, _, order)| (from, order));
        let mut seen = std::collections::HashSet::new();
        let edges = edges
            .into_iter()
            .map(|(a, b, _)| (a, b))
            .filter(|e| seen.insert(*e))
            .collect();
        Some(Self { labels, edges })
    }

    fn levels(&self) -> (Vec<usize>, bool, bool) {
        let n = self.labels.len();
        let mut parents = vec![0; n];
        let mut children = vec![Vec::new(); n];
        for &(a, b) in &self.edges {
            children[a].push(b);
            parents[b] += 1;
        }
        let branches = children.iter().any(|c| c.len() > 1);
        let mut todo: VecDeque<_> = (0..n).filter(|&i| parents[i] == 0).collect();
        let mut level = vec![0; n];
        let mut visited = 0;
        while let Some(i) = todo.pop_front() {
            visited += 1;
            for &child in &children[i] {
                level[child] = level[child].max(level[i] + 1);
                parents[child] -= 1;
                if parents[child] == 0 {
                    todo.push_back(child);
                }
            }
        }
        (level, visited < n, branches)
    }
}

fn layout_hint(node: Node) -> Option<Layout> {
    let id = node
        .attribute("uniqueId")
        .unwrap_or("")
        .to_ascii_lowercase();
    if id.contains("hier")
        || id.contains("orgchart")
        || node.descendants().any(|n| {
            is_ns(n, DGM, "alg") && matches!(n.attribute("type"), Some("hierRoot" | "hierChild"))
        })
    {
        return Some(Layout::Hierarchy);
    }
    if id.contains("cycle")
        || id.contains("circular")
        || node
            .descendants()
            .any(|n| is_ns(n, DGM, "alg") && n.attribute("type") == Some("cycle"))
    {
        return Some(Layout::Cycle);
    }
    if id.contains("process") || id.contains("chevron") || id.contains("arrow") {
        return Some(Layout::Process);
    }
    id.contains("list").then_some(Layout::List)
}

fn grid(count: usize, canvas: Box2, columns: usize) -> Vec<Box2> {
    let columns = columns.clamp(1, count);
    let rows = count.div_ceil(columns);
    let dx = canvas.w / columns as f64;
    let dy = canvas.h / rows as f64;
    let width = dx * 0.81;
    let height = (dy * 0.77).min(62.0);
    (0..count)
        .map(|i| {
            let in_row = (count - i / columns * columns).min(columns);
            let gap = (columns - in_row) as f64 * dx * 0.50;
            Box2 {
                x: canvas.x + gap + (i % columns) as f64 * dx + (dx - width) * 0.5,
                y: canvas.y + (i / columns) as f64 * dy + (dy - height) * 0.5,
                w: width,
                h: height,
            }
        })
        .collect()
}

fn positions(layout: Layout, canvas: Box2, levels: &[usize]) -> Vec<Box2> {
    let n = levels.len();
    match layout {
        Layout::Hierarchy => {
            let rows = levels.iter().max().unwrap_or(&0) + 1;
            let mut positions = vec![canvas; n];
            let height = canvas.h / rows as f64;
            for depth in 0..rows {
                let items: Vec<_> = levels
                    .iter()
                    .enumerate()
                    .filter(|&(_, &d)| d == depth)
                    .map(|(i, _)| i)
                    .collect();
                if items.is_empty() {
                    continue;
                }
                let area = Box2 {
                    y: canvas.y + depth as f64 * height,
                    h: height,
                    ..canvas
                };
                for (node, box_) in items
                    .iter()
                    .copied()
                    .zip(grid(items.len(), area, items.len()))
                {
                    // Use a compact root box even when its level spans the canvas width.
                    let w = box_.w.min(canvas.w * 0.50);
                    positions[node] = Box2 {
                        x: box_.center().0 - w * 0.5,
                        w,
                        ..box_
                    };
                }
            }
            positions
        }
        Layout::Cycle if n >= 3 => {
            let w = (canvas.w * 0.33).min(canvas.w * 1.12 / n as f64);
            let h = (canvas.h * 0.29).min(canvas.h * 1.30 / n as f64);
            let rx = (canvas.w - w) * 0.49;
            let ry = (canvas.h - h) * 0.48;
            let (cx, cy) = canvas.center();
            (0..n)
                .map(|i| {
                    let a = TAU * (i as f64 / n as f64 - 0.25);
                    Box2 {
                        x: cx + rx * a.cos() - w * 0.5,
                        y: cy + ry * a.sin() - h * 0.5,
                        w,
                        h,
                    }
                })
                .collect()
        }
        Layout::List => {
            let cols = (n as f64 * canvas.w / canvas.h * 0.42).sqrt().round() as usize;
            grid(n, canvas, cols)
        }
        Layout::Process | Layout::Cycle => {
            let cols = (canvas.w / 73.0).floor().max(1.0) as usize;
            grid(n, canvas, cols)
        }
    }
}

fn toward(from: Box2, to: Box2) -> (f64, f64) {
    let (x, y) = from.center();
    let (dx, dy) = (to.center().0 - x, to.center().1 - y);
    let norm = (dx.abs() / from.w).max(dy.abs() / from.h);
    if norm == 0.0 {
        (x, y)
    } else {
        (x + 0.5 * dx / norm, y + 0.5 * dy / norm)
    }
}

fn render_model(
    model: Node,
    def: Option<Node>,
    theme: &Theme,
    width: f64,
    height: f64,
) -> Option<String> {
    let diagram = Diagram::parse(model)?;
    let (levels, cycle, branch) = diagram.levels();
    let layout = def.and_then(layout_hint).unwrap_or_else(|| {
        if cycle {
            Layout::Cycle
        } else if branch {
            Layout::Hierarchy
        } else if diagram.edges.is_empty() {
            Layout::List
        } else {
            Layout::Process
        }
    });
    let viewport = Box2 {
        x: 0.0,
        y: 0.0,
        w: width.max(100.0),
        h: height.max(65.0),
    };
    let canvas = Box2 {
        x: 5.0,
        y: 5.0,
        w: viewport.w - 10.0,
        h: viewport.h - 10.0,
    };
    let boxes = positions(layout, canvas, &levels);
    let mut content = String::new();
    if layout != Layout::List {
        let n = boxes.len();
        let links = if diagram.edges.is_empty() {
            let mut links: Vec<_> = (1..n).map(|i| (i - 1, i)).collect();
            if n > 1 && layout == Layout::Cycle {
                links.push((n - 1, 0));
            }
            links
        } else {
            diagram.edges
        };
        for (a, b) in links {
            let from = toward(boxes[a], boxes[b]);
            let to = toward(boxes[b], boxes[a]);
            arrow(&mut content, from, to, 1.05, "#566A80");
        }
    }
    for (i, (b, text)) in boxes.into_iter().zip(&diagram.labels).enumerate() {
        let fill = accent(theme, i);
        rect(
            &mut content,
            b,
            b.h.min(b.w) * 0.12,
            &format!(r#"fill="{fill}""#),
        );
        label(
            &mut content,
            inset(b, None),
            text,
            &TextStyle::fallback(fill, (b.h * 0.28).clamp(7.0, 12.0)),
        );
    }
    Some(svg(width, height, viewport, content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smartart_group_keeps_authored_scale_without_a_child_extent() {
        let xml = format!(
            r#"<dsp:grpSp xmlns:dsp="{DSP}" xmlns:a="{A_NS}">
              <dsp:grpSpPr><a:xfrm>
                <a:off x="25400" y="38100"/>
                <a:ext cx="2540000" cy="1270000"/>
                <a:chOff x="12700" y="50800"/>
              </a:xfrm></dsp:grpSpPr>
            </dsp:grpSp>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let (src, dst, _) = group_transform(doc.root_element()).unwrap();
        assert_eq!((src.x, src.y, dst.x, dst.y), (1.0, 4.0, 2.0, 3.0));
        assert_eq!((src.w, src.h, dst.w, dst.h), (200.0, 100.0, 200.0, 100.0));
    }

    fn data(points: &str, edges: &str) -> String {
        format!(
            r#"<dgm:dataModel xmlns:dgm="{DGM}" xmlns:a="{A_NS}" xmlns:dsp="{DSP}">
          <dgm:ptLst>{points}</dgm:ptLst><dgm:cxnLst>{edges}</dgm:cxnLst></dgm:dataModel>"#
        )
    }

    const NODES: &str = r#"<dgm:pt modelId="root" type="doc"/><dgm:pt modelId="a"><dgm:t><a:p><a:r><a:t>Анализ требований</a:t></a:r></a:p></dgm:t></dgm:pt>
        <dgm:pt modelId="b"><dgm:t><a:p><a:r><a:t>Подготовка решения</a:t></a:r></a:p></dgm:t></dgm:pt>
        <dgm:pt modelId="c"><dgm:t><a:p><a:r><a:t>Проверка</a:t></a:r></a:p></dgm:t></dgm:pt>"#;
    const LINK: &str =
        r#"<dgm:cxn modelId="edge1" type="parOf" srcId="a" destId="b" srcOrd="0" destOrd="0"/>"#;

    fn theme() -> Theme {
        crate::styles::parse_theme(&HashMap::new())
    }

    #[test]
    fn word_freeform_outline_inherits_literal_color_without_a_fill() {
        let wps = crate::xml_util::WPS_NS;
        for (paint, expected) in [
            ("", "stroke=\"#A03020\" stroke-opacity=\"0.500000\""),
            ("<a:noFill/>", "stroke=\"none\""),
        ] {
            let xml = format!(
                r#"<wps:wsp xmlns:wps="{wps}" xmlns:a="{A_NS}">
                    <wps:spPr>
                        <a:xfrm/><a:custGeom><a:pathLst><a:path w="100" h="100">
                            <a:moveTo><a:pt x="0" y="0"/></a:moveTo>
                            <a:lnTo><a:pt x="100" y="100"/></a:lnTo>
                        </a:path></a:pathLst></a:custGeom>
                        <a:ln w="9525">{paint}<a:round/></a:ln>
                    </wps:spPr>
                    <wps:style>
                        <a:fillRef idx="0"><a:srgbClr val="000000"/></a:fillRef>
                        <a:lnRef idx="1"><a:srgbClr val="A03020"><a:alpha val="50000"/></a:srgbClr></a:lnRef>
                    </wps:style>
                </wps:wsp>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let shape = doc.root_element();
            let path = custom_group_shape(
                desc_ns(shape, A_NS, "custGeom").unwrap(),
                desc_ns(shape, A_NS, "xfrm").unwrap(),
                (0.0, 0.0, 10.0, 10.0),
                Some("#000000"),
                None,
                0.75,
                "",
            )
            .unwrap();
            assert!(path.contains(r#"fill="none""#));
            assert!(path.contains(expected));
            assert!(path.contains(r#"stroke-width="0.7500""#));
        }
    }

    #[test]
    fn word_freeform_keeps_explicit_line_width_in_points() {
        for (width, expected) in [(3_175, "0.2500"), (76_200, "6.0000")] {
            let xml = format!(
                r#"<a:spPr xmlns:a="{A_NS}">
                    <a:xfrm/>
                    <a:custGeom><a:pathLst><a:path w="100" h="100" fill="none">
                        <a:moveTo><a:pt x="0" y="0"/></a:moveTo>
                        <a:lnTo><a:pt x="100" y="100"/></a:lnTo>
                    </a:path></a:pathLst></a:custGeom>
                    <a:ln w="{width}"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln>
                </a:spPr>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            let shape = doc.root_element();
            let path = custom_group_shape(
                child_ns(shape, A_NS, "custGeom").unwrap(),
                child_ns(shape, A_NS, "xfrm").unwrap(),
                (0.0, 0.0, 30.0, 12.0),
                None,
                Some("#000000"),
                0.75,
                "",
            )
            .unwrap();
            assert!(path.contains(&format!(r#"stroke-width="{expected}""#)));
        }
    }

    #[test]
    fn fallback_list_reads_semantic_nodes_and_theme() {
        let raw = data(NODES, "");
        let doc = Document::parse(&raw).unwrap();
        let mut colors = theme();
        colors
            .colors
            .insert("accent1".to_owned(), "#24B6AF".to_owned());
        let svg = render_model(doc.root_element(), None, &colors, 265.0, 100.0).unwrap();
        assert_eq!(svg.matches("<rect ").count(), 3);
        assert!(svg.contains("#24B6AF") && svg.contains("Анализ") && svg.contains("требований"));
        assert!(!svg.contains("<polygon"));
    }

    #[test]
    fn fallback_process_draws_a_directed_connection() {
        let raw = data(NODES, LINK);
        let doc = Document::parse(&raw).unwrap();
        let svg = render_model(doc.root_element(), None, &theme(), 360.0, 100.0).unwrap();
        assert!(svg.contains("<polygon") && svg.contains("Проверка"));
    }

    #[test]
    fn model_labels_wrap_inside_narrow_shapes_even_without_word_spaces() {
        let style = TextStyle::fallback("#FFFFFF", 15.0);
        let lines = wrap_model_label("ABCDEFGHIJK", 25.0, 15.0, &style);
        assert!(lines.len() > 1);
        assert_eq!(lines.concat(), "ABCDEFGHIJK");
        let lines = wrap_model_label("First\n\nLast", 100.0, 15.0, &style);
        assert_eq!(lines, ["First", "", "Last"]);
    }

    #[test]
    fn modeled_inline_effect_extents_expand_canvas_without_stretching_shapes() {
        let xml = format!(
            r#"<wp:inline xmlns:wp="{WP_NS}"><wp:effectExtent l="12700" t="25400" r="38100" b="50800"/></wp:inline>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let b = Box2 { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let shape = r#"<ellipse cx="100" cy="50" rx="101" ry="51"/>"#;
        let image = svg(b.w, b.h, b, shape);
        let viewport = inline_effect_viewport(doc.root_element(), b.w, b.h).unwrap();
        let (expanded, width, height) = expand_model_canvas(&image, b.w, b.h, viewport).unwrap();
        assert_eq!((width, height), (204.0, 106.0));
        assert!(expanded.contains(r#"viewBox="-1.00 -2.00 204.00 106.00""#));
        assert!(expanded.contains(shape));
    }

    #[test]
    fn saved_inline_effects_expand_in_root_coordinates() {
        let xml = format!(
            r#"<dsp:drawing xmlns:dsp="{DSP}" xmlns:a="{A_NS}">
              <dsp:spTree>
                <dsp:grpSpPr><a:xfrm>
                  <a:off x="50800" y="101600"/><a:ext cx="1270000" cy="635000"/>
                  <a:chOff x="0" y="0"/><a:chExt cx="1270000" cy="635000"/>
                </a:xfrm></dsp:grpSpPr>
                <dsp:sp><dsp:spPr>
                  <a:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="635000"/></a:xfrm>
                  <a:prstGeom prst="rect"/><a:ln w="25400"><a:solidFill>
                    <a:srgbClr val="000000"/>
                  </a:solidFill></a:ln>
                </dsp:spPr></dsp:sp>
              </dsp:spTree>
            </dsp:drawing>"#,
        );
        let document = Document::parse(&xml).unwrap();
        let canvas = Box2 { x: -1.0, y: -2.0, w: 204.0, h: 66.0 };
        let image = render_saved_with_tx(
            document.root_element(), &theme(), None, (200.0, 60.0), None, None, None, Some(canvas),
        )
        .unwrap();
        assert!(image.contains(r#"width="204.00pt" height="66.00pt""#));
        assert!(image.contains(r#"preserveAspectRatio="none" viewBox="3.50 6.33 102.00 55.00""#));
        assert!(image.contains(r#"width="100.0000" height="50.0000""#));
    }

    #[test]
    fn fallback_detects_cycle_with_three_edges() {
        let raw = data(
            NODES,
            &format!(r#"{LINK}<dgm:cxn srcId="b" destId="c"/><dgm:cxn srcId="c" destId="a"/>"#),
        );
        let doc = Document::parse(&raw).unwrap();
        let diagram = Diagram::parse(doc.root_element()).unwrap();
        assert_eq!(diagram.levels(), (vec![0, 0, 0], true, false));
        let svg = render_model(doc.root_element(), None, &theme(), 260.0, 165.0).unwrap();
        assert_eq!(svg.matches("<polygon").count(), 3);
    }

    #[test]
    fn fallback_hierarchy_assigns_children_to_next_level() {
        let raw = data(
            NODES,
            &format!(r#"{LINK}<dgm:cxn srcId="a" destId="c" srcOrd="1"/>"#),
        );
        let doc = Document::parse(&raw).unwrap();
        let diagram = Diagram::parse(doc.root_element()).unwrap();
        assert_eq!(diagram.levels(), (vec![0, 1, 1], false, true));
    }

    #[test]
    fn process_hint_resolves_sparse_data_model() {
        let xml = format!(
            r#"<dgm:layoutDef xmlns:dgm="{DGM}" uniqueId="urn:microsoft.com/office/officeart/2005/8/layout/basicProcess1"/>"#
        );
        let layout = Document::parse(&xml).unwrap();
        assert_eq!(layout_hint(layout.root_element()), Some(Layout::Process));
    }

    fn saved_shape_xml(paint: &str) -> String {
        format!(
            r#"<dsp:drawing xmlns:dsp="{DSP}" xmlns:a="{A_NS}"><dsp:spTree><dsp:sp modelId="a">
          <dsp:spPr><a:xfrm><a:off x="254000" y="127000"/><a:ext cx="1270000" cy="508000"/></a:xfrm>
          {paint}<a:solidFill><a:srgbClr val="235E90"/></a:solidFill></dsp:spPr>
          <dsp:txBody><a:bodyPr anchor="ctr"/><a:p><a:pPr algn="ctr"/><a:r>
          <a:rPr sz="1250"/><a:t>Cached label</a:t></a:r></a:p></dsp:txBody></dsp:sp></dsp:spTree></dsp:drawing>"#
        )
    }

    #[test]
    fn saved_shapes_keep_emu_geometry_and_text() {
        let raw = saved_shape_xml(r#"<a:prstGeom prst="roundRect"><a:avLst/></a:prstGeom>"#);
        let cached = Document::parse(&raw).unwrap();
        let svg = render_saved(cached.root_element(), &theme(), None, 200.0, 90.0, None).unwrap();
        assert!(svg.contains(r#"<rect x="20.0000" y="10.0000" width="100.0000" height="40.0000""#));
        assert!(svg.contains("Cached label") && svg.contains("#235E90"));
    }

    #[test]
    fn saved_picture_relationships_use_the_drawing_part_and_preserve_crop() {
        let shape = r#"<dsp:blipFill><a:blip r:embed="picture"/>
            <a:srcRect l="25000"/><a:stretch><a:fillRect/></a:stretch></dsp:blipFill>"#;
        let raw = saved_shape_xml(r#"<a:prstGeom prst="ellipse"/>"#)
            .replace("<dsp:drawing ", &format!(r#"<dsp:drawing xmlns:r="{R_NS}" "#))
            .replace("<dsp:sp modelId", "<dsp:pic modelId")
            .replace("</dsp:sp>", &format!("{shape}</dsp:pic>"));
        let cached = Document::parse(&raw).unwrap();
        let part = "word/diagrams/drawing9.xml";
        let relationship = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="picture" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image"
              Target="../media/grid.png"/></Relationships>"#;
        let parts = HashMap::from([
            (rels_path_for(part), relationship.to_vec()),
            ("word/media/grid.png".to_owned(), b"\x89PNG\r\n\x1a\n".to_vec()),
        ]);
        let rels = parse_rels(&parts, &rels_path_for(part));
        let images = drawing::Images { part, rels: &rels, parts: &parts };
        let result = render_saved(cached.root_element(), &theme(), None, 200.0, 90.0, Some(&images)).unwrap();
        assert!(result.contains("<clipPath") && result.contains("<ellipse"));
        assert!(result.contains(r#"<image x="-33.3333" y="-0.0000" width="133.3333""#));
        assert!(result.contains("data:image/png;base64,"));
    }

    #[test]
    fn model_picture_list_maps_presentation_node_to_logical_parent() {
        let points = format!(r#"<dgm:pt modelId="root" type="doc">
            <dgm:prSet loTypeId="urn:microsoft.com/office/officeart/2005/8/layout/hList2"/></dgm:pt>
            <dgm:pt modelId="folder"><dgm:t><a:p><a:r><a:t>Parent label</a:t></a:r></a:p></dgm:t></dgm:pt>
            <dgm:pt modelId="thumb" type="pres"><dgm:prSet presAssocID="folder"/>
              <dgm:spPr><a:blipFill><a:blip xmlns:r="{R_NS}" r:embed="cover"/></a:blipFill></dgm:spPr>
            </dgm:pt>"#);
        let raw = data(&points, r#"<dgm:cxn srcId="root" destId="folder"/>"#);
        let doc = Document::parse(&raw).unwrap();
        let rels = HashMap::from([("cover".to_owned(), "../media/thumb.png".to_owned())]);
        let parts = HashMap::from([("word/media/thumb.png".to_owned(), b"\x89PNG\r\n\x1a\n".to_vec())]);
        let images = drawing::Images { part: "word/diagrams/data3.xml", rels: &rels, parts: &parts };
        let result = model_layout::render(doc.root_element(), None, None, None, &theme(), 220.0, 110.0, &images).unwrap();
        assert!(result.contains("data:image/png;base64,") && result.contains("rotate(-90"));
        assert!(result.contains("Parent label"));
    }

    #[test]
    fn saved_custom_path_uses_vector_bezier_commands() {
        let raw = saved_shape_xml(
            r#"<a:custGeom><a:pathLst><a:path w="100" h="100">
          <a:moveTo><a:pt x="0" y="0"/></a:moveTo><a:cubicBezTo><a:pt x="25" y="15"/>
          <a:pt x="75" y="75"/><a:pt x="100" y="100"/></a:cubicBezTo><a:close/>
          </a:path></a:pathLst></a:custGeom>"#,
        );
        let cached = Document::parse(&raw).unwrap();
        let svg = render_saved(cached.root_element(), &theme(), None, 200.0, 90.0, None).unwrap();
        assert!(
            svg.contains("M 20.0000 10.0000 C 45.0000 16.0000 95.0000 40.0000 120.0000 50.0000 Z")
        );
    }

    #[test]
    fn cached_text_keeps_inverse_rotation_and_skips_empty_caption() {
        let shape = saved_shape_xml(r#"<a:prstGeom prst="hexagon"/>"#);
        let shape = shape
            .replace("<a:xfrm>", r#"<a:xfrm rot="5400000">"#)
            .replace("sz=\"1250\"", "sz=\"1250\" i=\"1\"")
            .replace(
                "</dsp:txBody></dsp:sp>",
                r#"</dsp:txBody><dsp:txXfrm rot="-5400000"><a:off x="254000" y="127000"/><a:ext cx="1270000" cy="508000"/></dsp:txXfrm></dsp:sp>"#,
            );
        let empty = r#"<dsp:sp modelId="b"><dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="508000" cy="508000"/></a:xfrm><a:noFill/></dsp:spPr>
          <dsp:txBody><a:bodyPr/><a:p/></dsp:txBody></dsp:sp>
          <dsp:sp modelId="b"><dsp:spPr><a:xfrm><a:off x="508000" y="0"/><a:ext cx="254000" cy="254000"/></a:xfrm>
          <a:prstGeom prst="ellipse"/></dsp:spPr></dsp:sp>"#;
        let cache = shape.replace("</dsp:spTree>", &format!("{empty}</dsp:spTree>"));
        let cache = Document::parse(&cache).unwrap();
        let svg = render_saved(cache.root_element(), &theme(), None, 200.0, 90.0, None).unwrap();
        let shape_rot = svg.find("rotate(90.0000)").unwrap();
        let shape_close = svg[shape_rot..].find("</g>").unwrap() + shape_rot;
        let label_pos = svg.find("Cached label").unwrap();
        // Shape rotates +90°, txXfrm cancels it (-90°) so text renders upright outside shape <g>.
        assert!(shape_rot < shape_close && shape_close < label_pos, "{svg}");
        assert!(!svg[shape_close..label_pos].contains("rotate(90"), "{svg}");
        assert!(svg.contains("font-style=\"italic\""));
        assert_eq!(svg.matches("<text ").count(), 1);
    }

    #[test]
    fn offset_tx_xfrm_on_rotated_shape_stays_in_parent_coordinates() {
        // Simulates a 180°-rotated pieWedge whose txXfrm is offset from the shape center
        // and carries rot="10800000" (180° + 180° = 0° upright in parent coords).
        let raw = format!(
            r#"<dsp:drawing xmlns:dsp="{DSP}" xmlns:a="{A_NS}"><dsp:spTree><dsp:sp modelId="p">
          <dsp:spPr><a:xfrm rot="10800000"><a:off x="1270000" y="1270000"/><a:ext cx="1270000" cy="1270000"/></a:xfrm>
          <a:prstGeom prst="pieWedge"><a:avLst/></a:prstGeom>
          <a:solidFill><a:srgbClr val="4472C4"/></a:solidFill></dsp:spPr>
          <dsp:txBody><a:bodyPr anchor="ctr"/><a:p><a:pPr algn="ctr"/><a:r><a:rPr sz="1000"/><a:t>Wedge</a:t></a:r></a:p></dsp:txBody>
          <dsp:txXfrm rot="10800000"><a:off x="1270000" y="1270000"/><a:ext cx="762000" cy="762000"/></dsp:txXfrm>
          </dsp:sp></dsp:spTree></dsp:drawing>"#
        );
        let doc = Document::parse(&raw).unwrap();
        let svg = render_saved(doc.root_element(), &theme(), None, 250.0, 250.0, None).unwrap();
        let shape_rot = svg.find("rotate(180.0000)").unwrap();
        let shape_close = svg[shape_rot..].find("</g>").unwrap() + shape_rot;
        let wedge_pos = svg.find("Wedge").unwrap();
        assert!(shape_close < wedge_pos, "txXfrm text must render outside shape transform: {svg}");
        assert!(!svg[shape_close..wedge_pos].contains("rotate(180"), "180+180 must cancel to upright: {svg}");
    }

    #[test]
    fn gradient_inherits_placeholder_and_keeps_opacity_and_dashes() {
        let cache = saved_shape_xml(r#"<a:prstGeom prst="rect"/>"#)
            .replace(r#"<a:solidFill><a:srgbClr val="235E90"/></a:solidFill>"#,
                     r#"<a:ln w="25400"><a:solidFill><a:srgbClr val="112233"/></a:solidFill><a:prstDash val="dash"/></a:ln>"#)
            .replace("</dsp:spPr>", r#"</dsp:spPr><dsp:style><a:fillRef idx="1"><a:srgbClr val="4472C4"/></a:fillRef><a:effectRef idx="1"/></dsp:style>"#);
        let source = format!(
            r#"<a:fmtScheme xmlns:a="{A_NS}">
            <a:fillStyleLst><a:gradFill><a:gsLst>
                <a:gs pos="0"><a:schemeClr val="phClr"><a:tint val="40000"/><a:alpha val="50000"/></a:schemeClr></a:gs>
                <a:gs pos="100000"><a:srgbClr val="112233"/></a:gs>
            </a:gsLst><a:lin ang="0"/></a:gradFill></a:fillStyleLst>
            <a:effectStyleLst><a:effectStyle><a:effectLst><a:outerShdw blurRad="25400" dist="38100" dir="5400000"><a:srgbClr val="000000"/></a:outerShdw></a:effectLst></a:effectStyle></a:effectStyleLst></a:fmtScheme>"#
        );
        let fmt = Document::parse(&source).unwrap();
        let saved = |cache: &str| {
            let doc = Document::parse(cache).unwrap();
            render_saved(
                doc.root_element(),
                &theme(),
                Some(fmt.root_element()),
                200.0,
                90.0,
                None,
            )
            .unwrap()
        };
        let svg = saved(&cache);
        assert!(svg.contains(r##"stop-color="#CFD5EA" stop-opacity="0.500000""##));
        assert!(svg.contains(r#"stroke-dasharray="8.0000 6.0000""#));
        assert!(svg.contains(r#"stdDeviation="1.0000""#) && svg.contains(r#"dy="3.0000""#));

        let explicit_empty = cache.replace("</dsp:spPr>", "<a:effectLst/></dsp:spPr>");
        assert!(!saved(&explicit_empty).contains("<filter "));
    }

    #[test]
    fn notched_arrow_uses_the_short_side_for_its_head_and_notch() {
        let cache = saved_shape_xml(r#"<a:prstGeom prst="notchedRightArrow"/>"#);
        let cache = Document::parse(&cache).unwrap();
        let svg = render_saved(cache.root_element(), &theme(), None, 200.0, 90.0, None).unwrap();
        assert!(svg.contains("20.0000,20.0000 100.0000,20.0000 100.0000,10.0000"));
        assert!(svg.contains("20.0000,40.0000 30.0000,30.0000"));
    }

    #[test]
    fn square_wrap_caption_does_not_take_the_diagram_line() {
        let word = crate::xml_util::W_NS;
        let xml = format!(
            r#"<w:p xmlns:w="{word}" xmlns:wp="{WP_NS}" xmlns:dgm="{DGM}">
              <w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr>
              <w:r><w:drawing><wp:anchor>
                <wp:positionH relativeFrom="column"><wp:posOffset>-203200</wp:posOffset></wp:positionH>
                <wp:positionV relativeFrom="paragraph"><wp:posOffset>1524000</wp:posOffset></wp:positionV>
                <wp:wrapSquare distT="63500"/>
              </wp:anchor></w:drawing></w:r>
              <w:r><w:drawing><wp:inline>
                <wp:extent cy="1270000"/><dgm:relIds/>
              </wp:inline></w:drawing></w:r>
            </w:p>"#
        );
        let offset = |xml: &str| {
            let doc = Document::parse(xml).unwrap();
            caption_offset_below_inline(desc_ns(doc.root_element(), WP_NS, "anchor").unwrap())
        };
        assert_eq!(offset(&xml), Some((-16.0, 20.0)));
        assert_eq!(offset(&xml.replace("63500", "266700")), None);
        assert_eq!(
            offset(&xml.replace("</w:p>", "<w:r><w:br/></w:r></w:p>")),
            None
        );
    }

    #[test]
    fn saved_layout_wins_when_data_relationship_points_to_nonmatching_filename() {
        let data_xml = data(NODES, LINK).replace("</dgm:dataModel>",
            r#"<dgm:extLst><dgm:ext><dsp:dataModelExt relId="rId9"/></dgm:ext></dgm:extLst></dgm:dataModel>"#);
        let cached = saved_shape_xml(r#"<a:prstGeom prst="ellipse"/>"#);
        let rel_xml = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rId9" Target="drawing9.xml" Type="http://schemas.microsoft.com/office/2007/relationships/diagramDrawing"/></Relationships>"#;
        let parts = HashMap::from([
            ("word/diagrams/data1.xml".to_owned(), data_xml.into_bytes()),
            (
                "word/diagrams/_rels/data1.xml.rels".to_owned(),
                rel_xml.as_bytes().to_vec(),
            ),
            ("word/diagrams/drawing9.xml".to_owned(), cached.into_bytes()),
        ]);
        let xml = format!(
            r#"<w:tc xmlns:w="{}" xmlns:wp="{WP_NS}" xmlns:dgm="{DGM}" xmlns:r="{R_NS}">
                <wp:inline><wp:effectExtent r="38100" b="25400"/><dgm:relIds r:dm="rId1"/></wp:inline>
            </w:tc>"#,
            crate::xml_util::W_NS,
        );
        let doc = Document::parse(&xml).unwrap();
        let inline = child_ns(doc.root_element(), WP_NS, "inline").unwrap();
        let relationships = HashMap::from([("rId1".into(), "diagrams/data1.xml".into())]);
        for (available_width, expected_size) in [(202.0, (200.0, 90.0)), (250.0, (203.0, 92.0))] {
            let diagram = render_fitted(
                inline,
                "word/document.xml",
                &relationships,
                &parts,
                &theme(),
                (200.0, 90.0),
                (available_width, 200.0),
            )
            .unwrap();
            assert!(diagram.saved);
            assert_eq!((diagram.width, diagram.height), expected_size);
            assert!(diagram.svg.contains("<ellipse") && diagram.svg.contains("Cached label"));
            assert!(!diagram.svg.contains("Подготовка"));
        }
    }

    #[test]
    fn arc_pie_circular_arrow_and_round2same_presets_emit_vector_paths() {
        for geom in [
            r#"<a:prstGeom prst="blockArc"><a:avLst><a:gd name="adj1" fmla="val 16509444"/><a:gd name="adj2" fmla="val 5088054"/><a:gd name="adj3" fmla="val 5240"/></a:avLst></a:prstGeom>"#,
            r#"<a:prstGeom prst="pie"><a:avLst><a:gd name="adj1" fmla="val 16200000"/><a:gd name="adj2" fmla="val 1800000"/></a:avLst></a:prstGeom>"#,
            r#"<a:prstGeom prst="pieWedge"><a:avLst/></a:prstGeom>"#,
            r#"<a:prstGeom prst="circularArrow"><a:avLst><a:gd name="adj1" fmla="val 5274"/><a:gd name="adj2" fmla="val 312630"/><a:gd name="adj3" fmla="val 14269887"/><a:gd name="adj4" fmla="val 17102626"/><a:gd name="adj5" fmla="val 5477"/></a:avLst></a:prstGeom>"#,
            r#"<a:prstGeom prst="round2SameRect"><a:avLst/></a:prstGeom>"#,
            r#"<a:prstGeom prst="donut"><a:avLst/></a:prstGeom>"#,
        ] {
            let raw = saved_shape_xml(geom);
            let cached = Document::parse(&raw).unwrap();
            let svg = render_saved(cached.root_element(), &theme(), None, 200.0, 90.0, None).unwrap();
            assert!(
                svg.contains("<path d=") && svg.contains(" A "),
                "preset must render arc path rather than fallback rect: {svg}"
            );
        }
    }

    #[test]
    fn elliptical_pie_and_block_arc_endpoints_follow_the_authored_ray() {
        for preset in ["pie", "blockArc"] {
            let xml = saved_shape_xml(&format!(
                r#"<a:prstGeom prst="{preset}"><a:avLst>
                    <a:gd name="adj1" fmla="val 0"/>
                    <a:gd name="adj2" fmla="val 2700000"/>
                </a:avLst></a:prstGeom>"#,
            ));
            let doc = Document::parse(&xml).unwrap();
            let svg = render_saved(doc.root_element(), &theme(), None, 200.0, 90.0, None).unwrap();
            assert!(svg.contains("A 50.0000 20.0000 0 0 1 88.5695 48.5695"));
            if preset == "blockArc" {
                assert!(svg.contains("L 79.7014 39.7014 A 40.0000 10.0000"));
            }
        }
    }

    #[test]
    fn circular_arrow_without_adjustments_uses_the_preset_angles() {
        let render = |geom| {
            let raw = saved_shape_xml(geom);
            let cached = Document::parse(&raw).unwrap();
            render_saved(cached.root_element(), &theme(), None, 200.0, 90.0, None).unwrap()
        };
        let implicit = render(r#"<a:prstGeom prst="circularArrow"><a:avLst/></a:prstGeom>"#);
        let explicit = render(
            r#"<a:prstGeom prst="circularArrow"><a:avLst>
                <a:gd name="adj3" fmla="val 20457681"/>
            </a:avLst></a:prstGeom>"#,
        );
        assert_eq!(implicit, explicit);
        assert!(implicit.contains(" A ") && implicit.contains("<path"));
    }

    #[test]
    fn saved_shape_resolves_invisible_lt1_text_on_lt1_fill_using_colors_part() {
        let raw = format!(
            r#"<dsp:drawing xmlns:dsp="{DSP}" xmlns:a="{A_NS}"><dsp:spTree><dsp:sp modelId="a">
          <dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="508000"/></a:xfrm>
          <a:prstGeom prst="homePlate"><a:avLst/></a:prstGeom>
          <a:solidFill><a:schemeClr val="lt1"/></a:solidFill></dsp:spPr>
          <dsp:style><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></dsp:style>
          <dsp:txBody><a:bodyPr anchor="ctr"/><a:p><a:r><a:rPr sz="1000"/><a:t>Visible Title</a:t></a:r></a:p></dsp:txBody>
          </dsp:sp></dsp:spTree></dsp:drawing>"#
        );
        let doc = Document::parse(&raw).unwrap();
        let colors_xml = format!(
            r#"<dgm:colorsDef xmlns:dgm="{DGM}" xmlns:a="{A_NS}"><dgm:styleLbl name="node0">
            <dgm:txFillClrLst><a:schemeClr val="dk1"/></dgm:txFillClrLst></dgm:styleLbl></dgm:colorsDef>"#
        );
        let colors_doc = Document::parse(&colors_xml).unwrap();
        let t = theme();
        let tx = diagram_tx_fill_color(colors_doc.root_element(), &t);
        let svg =
            render_saved_with_tx(doc.root_element(), &t, None, (100.0, 40.0), None, tx, None, None)
                .unwrap();
        assert!(
            svg.contains("Visible Title") && svg.contains(r##"fill="#000000""##),
            "lt1 fontRef on lt1 background must resolve to dark text from colors.xml: {svg}"
        );
    }

    #[test]
    fn saved_diagram_renders_pattern_fill_on_shape_and_background() {
        let raw = format!(
            r#"<dsp:drawing xmlns:dsp="{DSP}" xmlns:a="{A_NS}"><dsp:spTree><dsp:sp modelId="p">
          <dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="635000"/></a:xfrm>
          <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
          <a:pattFill prst="ltDnDiag"><a:fgClr><a:srgbClr val="336699"/></a:fgClr><a:bgClr><a:srgbClr val="FFFFFF"/></a:bgClr></a:pattFill>
          </dsp:spPr></dsp:sp></dsp:spTree></dsp:drawing>"#
        );
        let bg_xml = format!(
            r#"<dgm:bg xmlns:dgm="{DGM}" xmlns:a="{A_NS}"><a:pattFill prst="shingle"><a:fgClr><a:srgbClr val="CCCCCC"/></a:fgClr><a:bgClr><a:srgbClr val="FFFFFF"/></a:bgClr></a:pattFill></dgm:bg>"#
        );
        let doc = Document::parse(&raw).unwrap();
        let bg_doc = Document::parse(&bg_xml).unwrap();
        let t = theme();
        let svg = render_saved_with_tx(
            doc.root_element(),
            &t,
            None,
            (100.0, 50.0),
            None,
            None,
            Some(bg_doc.root_element()),
            None,
        )
        .unwrap();
        assert_eq!(
            svg.matches("<pattern id=\"paint").count(),
            2,
            "both shape pattFill and diagram bg pattFill must emit SVG pattern defs: {svg}"
        );
        assert!(svg.contains("url(#paint1)") && svg.contains("url(#paint2)"));
    }

    #[test]
    fn smartart_text_renders_buchar_and_buautonum_and_skips_empty_bullet() {
        let raw = format!(
            r#"<dsp:drawing xmlns:dsp="{DSP}" xmlns:a="{A_NS}"><dsp:spTree><dsp:sp modelId="b">
          <dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="2540000" cy="1270000"/></a:xfrm>
          <a:prstGeom prst="roundRect"><a:avLst/></a:prstGeom>
          <a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill></dsp:spPr>
          <dsp:txBody><a:bodyPr/>
            <a:p><a:pPr marL="57150" indent="-57150" algn="l"><a:buChar char="•"/></a:pPr><a:r><a:rPr sz="1000"/><a:t>Item One</a:t></a:r></a:p>
            <a:p><a:pPr marL="57150" indent="-57150" algn="ctr"><a:buChar char="•"/></a:pPr><a:r><a:rPr sz="1000"/><a:t>Centered</a:t></a:r></a:p>
            <a:p><a:pPr marL="57150" indent="-57150" algn="l"><a:buAutoNum type="arabicPeriod"/></a:pPr><a:r><a:rPr sz="1000"/><a:t>First</a:t></a:r></a:p>
            <a:p><a:pPr marL="57150" indent="-57150" algn="l"><a:buAutoNum type="arabicPeriod"/></a:pPr><a:r><a:rPr sz="1000"/><a:t>Second</a:t></a:r></a:p>
            <a:p><a:pPr marL="57150" indent="-57150" algn="l"><a:buChar char="•"/></a:pPr><a:endParaRPr sz="1000"/></a:p>
          </dsp:txBody>
          </dsp:sp></dsp:spTree></dsp:drawing>"#
        );
        let doc = Document::parse(&raw).unwrap();
        let svg = render_saved(doc.root_element(), &theme(), None, 200.0, 100.0, None).unwrap();
        assert_eq!(svg.matches('•').count(), 2, "expected 2 bullets (empty para skipped): {svg}");
        assert!(svg.contains(">1.</text>") && svg.contains(">2.</text>"), "expected auto numbers 1. and 2.: {svg}");
    }
}
