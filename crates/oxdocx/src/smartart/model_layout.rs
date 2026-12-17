//! Layout for diagram models that have no saved DrawingML picture.
use super::{
    A_NS, Box2, DGM, EMU, TextStyle, accent, child_ns, desc_ns, drawing, drawing_text, inset,
    is_ns, label, number, paint, rect, svg,
};
use crate::styles::Theme;
use roxmltree::Node;
use std::collections::HashMap;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};
use std::fmt::Write;

struct Model<'a, 'input> {
    root: Node<'a, 'input>,
    reversed: bool,
    points: HashMap<&'a str, Node<'a, 'input>>,
    children: HashMap<&'a str, Vec<&'a str>>,
    pictures: HashMap<&'a str, Node<'a, 'input>>,
}

impl<'a, 'input> Model<'a, 'input> {
    fn new(model: Node<'a, 'input>) -> Option<Self> {
        let pts = child_ns(model, DGM, "ptLst")?;
        let mut root = None;
        let mut points = HashMap::new();
        let mut pictures = HashMap::new();
        for point in pts.children().filter(|n| is_ns(*n, DGM, "pt")) {
            let Some(id) = point.attribute("modelId") else {
                continue;
            };
            match point.attribute("type").unwrap_or("node") {
                "doc" => root = Some(point),
                "node" | "asst" => {
                    points.entry(id).or_insert(point);
                }
                "pres" => {
                    if let Some(association) =
                        child_ns(point, DGM, "prSet").and_then(|n| n.attribute("presAssocID"))
                        && picture_fill(point).is_some()
                    {
                        pictures.entry(association).or_insert(point);
                    }
                }
                _ => {}
            }
        }
        let root = root?;
        let root_id = root.attribute("modelId")?;
        let direction =
            |node: Node<'a, 'input>| desc_ns(node, DGM, "dir").and_then(|d| d.attribute("val"));
        let reversed = direction(root).or_else(|| {
            pts.children()
                .filter(|n| is_ns(*n, DGM, "pt") && n.attribute("type") == Some("pres"))
                .filter_map(|n| child_ns(n, DGM, "prSet"))
                .filter(|n| n.attribute("presAssocID") == Some(root_id))
                .find_map(direction)
        }) == Some("rev");
        let mut edges: Vec<_> = child_ns(model, DGM, "cxnLst")?
            .children()
            .filter(|n| is_ns(*n, DGM, "cxn") && n.attribute("type").unwrap_or("parOf") == "parOf")
            .filter_map(|n| {
                let source = n.attribute("srcId")?;
                let dest = n.attribute("destId")?;
                let order = n
                    .attribute("srcOrd")
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(0);
                points.contains_key(dest).then_some((source, order, dest))
            })
            .collect();
        edges.sort_by_key(|(source, order, _)| (*source, *order));
        let mut children: HashMap<_, Vec<_>> = HashMap::new();
        for (source, _, dest) in edges {
            children.entry(source).or_default().push(dest);
        }
        Some(Self {
            root,
            reversed,
            points,
            children,
            pictures,
        })
    }

    fn roots(&self) -> &[&'a str] {
        self.children(self.root.attribute("modelId").unwrap_or_default())
    }

    fn children(&self, id: &str) -> &[&'a str] {
        self.children.get(id).map_or(&[], Vec::as_slice)
    }

    fn photo(&self, id: &str) -> Option<Node<'a, 'input>> {
        let point = self.points[id];
        picture_fill(point).or_else(|| picture_fill(*self.pictures.get(id)?))
    }

    fn text(&self, id: &str) -> String {
        child_ns(self.points[id], DGM, "t").map_or_else(String::new, drawing_text)
    }

    fn style(&self, id: &str, bg_fill: &str, default_size: f64, theme: &Theme) -> TextStyle {
        let mut style = TextStyle::fallback(bg_fill, default_size);
        if !theme.minor_latin.is_empty() {
            style.font = theme.minor_latin.clone();
        }
        if let Some(t) = child_ns(self.points[id], DGM, "t") {
            if let Some(ppr) = desc_ns(t, A_NS, "pPr") {
                if let Some(algn) = ppr.attribute("algn") {
                    style.align = match algn {
                        "l" => "start",
                        "r" => "end",
                        "ctr" => "middle",
                        _ => style.align,
                    };
                }
            }
            if let Some(run) = desc_ns(t, A_NS, "rPr") {
                style.bold = matches!(run.attribute("b"), Some("1" | "true"));
                style.italic = matches!(run.attribute("i"), Some("1" | "true"));
                if let Some(sz) = number(run, "sz").filter(|v| *v >= 100.0 && *v <= 40000.0) {
                    style.size = sz / 100.0;
                }
                if let Some(fill) =
                    child_ns(run, A_NS, "solidFill").and_then(|n| paint::color(n, theme, None))
                {
                    style.color = fill.hex();
                }
                if let Some(face) =
                    child_ns(run, A_NS, "latin").and_then(|n| n.attribute("typeface"))
                {
                    style.font = match face {
                        "+mj-lt" => theme.major_latin.clone(),
                        "+mn-lt" => theme.minor_latin.clone(),
                        other if !other.is_empty() => other.to_owned(),
                        _ => style.font,
                    };
                }
            }
        }
        style
    }

    fn explicit_font_size(&self, id: &str) -> Option<f64> {
        let t = child_ns(self.points[id], DGM, "t")?;
        let run = desc_ns(t, A_NS, "rPr")?;
        number(run, "sz")
            .filter(|v| *v >= 100.0 && *v <= 40000.0)
            .map(|v| v / 100.0)
    }
}

fn picture_fill<'a, 'input>(point: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    child_ns(child_ns(point, DGM, "spPr")?, A_NS, "blipFill")
}

fn model_style<'a, 'input>(model: &Model<'a, 'input>, key: &str) -> Option<&'a str> {
    child_ns(model.root, DGM, "prSet")?
        .attribute(key)?
        .rsplit('/')
        .next()
}

fn style_list_color(
    colors: Option<Node>,
    name: &str,
    list_tag: &str,
    index: usize,
    theme: &Theme,
) -> Option<String> {
    let style = colors?
        .children()
        .find(|n| is_ns(*n, DGM, "styleLbl") && n.attribute("name") == Some(name))?;
    let lst = child_ns(style, DGM, list_tag)?;
    let count = lst.children().filter(Node::is_element).count();
    if count == 0 {
        return None;
    }
    let paint = lst
        .children()
        .filter(Node::is_element)
        .nth(index % count)?;
    super::paint::color_value(paint, theme, None).map(|c| c.hex())
}

fn style_color(colors: Option<Node>, name: &str, index: usize, theme: &Theme) -> Option<String> {
    style_list_color(colors, name, "fillClrLst", index, theme)
}

fn style_tx_color(colors: Option<Node>, name: &str, index: usize, theme: &Theme) -> Option<String> {
    style_list_color(colors, name, "txFillClrLst", index, theme)
}

fn style_line_color(
    colors: Option<Node>,
    name: &str,
    index: usize,
    theme: &Theme,
) -> Option<String> {
    style_list_color(colors, name, "linClrLst", index, theme)
}

fn node_color(
    model: &Model<'_, '_>,
    colors: Option<Node>,
    theme: &Theme,
    fallback: usize,
) -> String {
    if let Some(fill) = style_color(colors, "node0", 0, theme) {
        return fill;
    }
    let color = model_style(model, "csTypeId")
        .and_then(|s| s.strip_prefix("accent"))
        .and_then(|s| s.split('_').next())
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1));
    accent(theme, color.unwrap_or(fallback)).to_owned()
}

fn constraint(layout: Option<Node>, predicate: impl Fn(Node) -> bool, fallback: f64) -> f64 {
    layout
        .and_then(|root| {
            root.descendants()
                .find(|n| is_ns(*n, DGM, "constr") && predicate(*n))
        })
        .and_then(|node| number(node, "fact"))
        .filter(|v| (0.0..=5.0).contains(v))
        .unwrap_or(fallback)
}

fn ellipse(out: &mut String, b: Box2, attributes: &str) {
    let (cx, cy) = b.center();
    let _ = write!(
        out,
        r#"<ellipse cx="{cx:.4}" cy="{cy:.4}" rx="{:.4}" ry="{:.4}" {attributes}/>"#,
        b.w / 2.0,
        b.h / 2.0
    );
}

fn mix_hex(hex: &str, target: (u8, u8, u8), factor: f64) -> String {
    let rgb = hex
        .strip_prefix('#')
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .unwrap_or(0x4F81BD);
    let r = ((rgb >> 16) & 255) as f64;
    let g = ((rgb >> 8) & 255) as f64;
    let b = (rgb & 255) as f64;
    let f = factor.clamp(0.0, 1.0);
    let blend = |c: f64, t: u8| (c + (f64::from(t) - c) * f).round().clamp(0.0, 255.0) as u8;
    format!(
        "#{:02X}{:02X}{:02X}",
        blend(r, target.0),
        blend(g, target.1),
        blend(b, target.2)
    )
}

fn draw_math_symbol(content: &mut String, b: Box2, is_equal: bool, base: &str, idx: usize) {
    let (cx, cy) = b.center();
    let grad_id = format!("eq-sym-grad-{idx}");
    let top_col = mix_hex(base, (255, 255, 255), 0.72);
    let mid_col = mix_hex(base, (255, 255, 255), 0.35);
    let bot_col = mix_hex(base, (255, 255, 255), 0.15);
    let stroke_col = mix_hex(base, (0, 0, 0), 0.12);
    let _ = write!(
        content,
        r#"<defs><linearGradient id="{grad_id}" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="{top_col}"/><stop offset="55%" stop-color="{mid_col}"/><stop offset="100%" stop-color="{bot_col}"/></linearGradient></defs>"#
    );
    let paint = format!(
        r#"fill="url(#{grad_id})" stroke="{stroke_col}" stroke-width="0.6" stroke-opacity="0.55""#
    );
    if is_equal {
        // OOXML mathEqual: two horizontal bars (adj1=23520, adj2=11760)
        let w = b.w;
        let bar_h = (b.h * 0.28).max(2.0);
        let gap = (b.h * 0.16).max(1.5);
        let x = cx - w * 0.5;
        let y1 = cy - gap * 0.5 - bar_h;
        let y2 = cy + gap * 0.5;
        rect(
            content,
            Box2 {
                x,
                y: y1,
                w,
                h: bar_h,
            },
            0.4,
            &paint,
        );
        rect(
            content,
            Box2 {
                x,
                y: y2,
                w,
                h: bar_h,
            },
            0.4,
            &paint,
        );
    } else {
        // OOXML mathPlus: symmetric plus cross (adj1=23520)
        let s = b.w.min(b.h);
        let arm = (s * 0.25).max(2.0);
        let half = s * 0.5;
        let a = arm * 0.5;
        let _ = write!(
            content,
            r#"<path d="M {:.4} {:.4} H {:.4} V {:.4} H {:.4} V {:.4} H {:.4} V {:.4} H {:.4} V {:.4} H {:.4} V {:.4} H {:.4} Z" {paint}/>"#,
            cx - a,
            cy - half,
            cx + a,
            cy - a,
            cx + half,
            cy + a,
            cx + a,
            cy + half,
            cx - a,
            cy + a,
            cx - half,
            cy - a,
            cx - a,
        );
    }
}

fn equation(
    content: &mut String,
    model: &Model<'_, '_>,
    layout: Option<Node>,
    colors: Option<Node>,
    theme: &Theme,
    canvas: Box2,
    images: &drawing::Images<'_>,
) -> Option<()> {
    let nodes = model.roots();
    if nodes.is_empty() || !nodes.iter().any(|id| model.photo(id).is_some()) {
        return None;
    }
    let transition = constraint(
        layout,
        |n| n.attribute("ptType") == Some("sibTrans") && n.attribute("type") == Some("w"),
        0.58,
    );
    // In equation1, `sibTrans` (0.58 * node.w) is the total gap between adjacent circles;
    // spacerL / spacerR sit inside the transition span around the + / = operator.
    let gap_ratio = transition;
    let total_units = nodes.len() as f64 + gap_ratio * (nodes.len() - 1) as f64;
    let diameter = (canvas.w / total_units).min(canvas.h);
    let width = diameter * total_units;
    let start = canvas.x + (canvas.w - width) * 0.5;
    let cy = canvas.y + canvas.h * 0.5;
    for (idx, id) in nodes.iter().enumerate() {
        let b = Box2 {
            x: start + idx as f64 * diameter * (1.0 + gap_ratio),
            y: cy - diameter * 0.5,
            w: diameter,
            h: diameter,
        };
        let base = style_color(
            colors,
            if idx == 0 { "node0" } else { "node1" },
            idx.saturating_sub(1),
            theme,
        )
        .unwrap_or_else(|| accent(theme, idx).to_owned());
        let shape =
            format!(r##"fill="{base}" stroke-opacity=".35" stroke="#425F79" stroke-width=".7""##);
        let sp_pr = child_ns(model.points[id], DGM, "spPr");
        let has_explicit_ln = sp_pr.and_then(|n| child_ns(n, A_NS, "ln")).is_some();
        if let Some(fill) = model.photo(id) {
            let mut bitmap = String::new();
            if drawing::bitmap(&mut bitmap, fill, b, images).is_some() {
                let clip_id = format!("equation-photo-{idx}");
                if let Some(effect) = sp_pr
                    .and_then(|n| child_ns(n, A_NS, "effectLst"))
                    .and_then(|n| child_ns(n, A_NS, "outerShdw"))
                {
                    let blur = number(effect, "blurRad").unwrap_or(0.0) / EMU;
                    let shadow = format!("equation-shadow-{idx}");
                    let _ = write!(
                        content,
                        r#"<defs><filter id="{shadow}" x="-50%" y="-100%" width="200%" height="300%"><feGaussianBlur stdDeviation="{:.3}"/></filter></defs>"#,
                        (blur * 0.5).max(0.8)
                    );
                    let (cx, _) = b.center();
                    let _ = write!(
                        content,
                        r#"<ellipse cx="{:.4}" cy="{:.4}" rx="{:.4}" ry="{:.4}" fill="black" opacity=".24" filter="url(#{shadow})"/>"#,
                        cx + b.w * 0.08,
                        b.y + b.h * 1.12,
                        b.w * 0.48,
                        b.h * 0.08
                    );
                }
                let _ = write!(content, r#"<defs><clipPath id="{clip_id}">"#);
                ellipse(content, b, "");
                let _ = write!(
                    content,
                    r#"</clipPath></defs><g clip-path="url(#{clip_id})">{bitmap}</g>"#
                );
                if has_explicit_ln || idx > 0 {
                    ellipse(
                        content,
                        b,
                        r##"fill="none" stroke="#425F79" stroke-opacity=".40" stroke-width=".7""##,
                    );
                }
            } else {
                ellipse(content, b, &shape);
            }
        } else {
            ellipse(content, b, &shape);
        }
        let mut text = model.style(id, "#FFFFFF", diameter * 0.49, theme);
        if model.photo(id).is_some() {
            text.color = "#000000".to_owned();
        }
        label(content, inset(b, None), &model.text(id), &text);
        if idx + 1 < nodes.len() {
            let is_end = idx + 2 == nodes.len();
            let sym_w = diameter * (if is_end { 0.42 } else { 0.40 });
            let sym_h = diameter * (if is_end { 0.33 } else { 0.40 });
            let mid_x = b.x + diameter + diameter * gap_ratio * 0.5;
            let sym_box = Box2 {
                x: mid_x - sym_w * 0.5,
                y: cy - sym_h * 0.5,
                w: sym_w,
                h: sym_h,
            };
            let sym_color = style_color(colors, "sibTrans2D1", idx, theme)
                .unwrap_or_else(|| accent(theme, if is_end { 2 } else { 1 }).to_owned());
            draw_math_symbol(content, sym_box, is_end, &sym_color, idx);
        }
    }
    Some(())
}

fn picture_list(
    content: &mut String,
    model: &Model<'_, '_>,
    layout: Option<Node>,
    colors: Option<Node>,
    theme: &Theme,
    canvas: Box2,
    images: &drawing::Images<'_>,
) -> Option<()> {
    let nodes = model.roots();
    if nodes.is_empty() || !nodes.iter().any(|id| model.photo(id).is_some()) {
        return None;
    }
    let gap = constraint(layout, |n| n.attribute("forName") == Some("sibTrans"), 0.2);
    let img_ratio = constraint(
        layout,
        |n| n.attribute("forName") == Some("image") && n.attribute("type") == Some("w"),
        0.33,
    );
    let panel_w_ratio = constraint(
        layout,
        |n| n.attribute("forName") == Some("childNode") && n.attribute("type") == Some("w"),
        0.85,
    );
    let panel_h_ratio = constraint(
        layout,
        |n| n.attribute("forName") == Some("childNode") && n.attribute("type") == Some("h"),
        0.78,
    );
    let panel_l_ratio = constraint(
        layout,
        |n| n.attribute("forName") == Some("childNode") && n.attribute("type") == Some("l"),
        0.50,
    );
    let panel_t_ratio = constraint(
        layout,
        |n| n.attribute("forName") == Some("childNode") && n.attribute("type") == Some("t"),
        0.66,
    );
    // In hList2, compositeNode sits inside the full diagram box with small stroke padding.
    let pad_x = (canvas.w * 0.008).min(3.0);
    let pad_y = (canvas.h * 0.045).min(7.0);
    let inner_w = (canvas.w - pad_x * 2.0).max(10.0);
    let inner_h = (canvas.h - pad_y).max(10.0);
    let composite_w = inner_w / (nodes.len() as f64 + gap * (nodes.len() - 1) as f64);
    let thumb = (composite_w * img_ratio).min(inner_h * img_ratio);
    let base = node_color(model, colors, theme, 0);
    let border_col = style_line_color(colors, "node1", 0, theme)
        .unwrap_or_else(|| "#FFFFFF".to_owned());
    let heading_col = style_tx_color(colors, "revTx", 0, theme)
        .unwrap_or_else(|| "#000000".to_owned());

    for (idx, id) in nodes.iter().enumerate() {
        let x = canvas.x + pad_x + idx as f64 * composite_w * (1.0 + gap);
        let y = canvas.y + pad_y;
        let photo = Box2 {
            x,
            y,
            w: thumb,
            h: thumb,
        };
        let panel_x = x + thumb * panel_l_ratio;
        let panel_y = y + thumb * panel_t_ratio;
        let panel_w = (composite_w * panel_w_ratio).min(composite_w - thumb * panel_l_ratio);
        let panel_h = (canvas.h * panel_h_ratio).min((canvas.y + canvas.h) - panel_y - 1.0);
        let panel = Box2 {
            x: panel_x,
            y: panel_y,
            w: panel_w.max(10.0),
            h: panel_h.max(10.0),
        };
        rect(
            content,
            panel,
            0.0,
            &format!(r#"fill="{base}" stroke="{border_col}" stroke-width="2""#),
        );
        if let Some(fill) = model.photo(id) {
            rect(
                content,
                photo,
                0.0,
                r#"fill="white" stroke="white" stroke-width="2""#,
            );
            drawing::bitmap(content, fill, photo, images);
        }
        // Vertical rotated heading sits OUTSIDE the blue panel, directly under the thumbnail,
        // occupying horizontal strip [photo.x .. panel.x] with dark `revTx` text color.
        let strip_w = (panel.x - photo.x).max(8.0);
        let heading_top = photo.y + thumb + 2.5;
        let heading_len = (panel.y + panel.h - heading_top).max(10.0);
        let heading_size = (strip_w * 0.88).clamp(6.0, 13.0);
        let _ = write!(
            content,
            r#"<g transform="rotate(-90 {:.4} {:.4})">"#,
            photo.x, heading_top
        );
        let mut name = model.style(id, "#FFFFFF", heading_size, theme);
        // Only override color when the run itself didn't specify a custom solidFill.
        let has_custom_color = child_ns(model.points[id], DGM, "t")
            .and_then(|t| desc_ns(t, A_NS, "rPr"))
            .and_then(|r| child_ns(r, A_NS, "solidFill"))
            .is_some();
        if !has_custom_color {
            name.color = heading_col.clone();
        }
        name.align = "end";
        label(
            content,
            Box2 {
                x: photo.x - heading_len,
                y: heading_top,
                w: heading_len,
                h: strip_w,
            },
            &model.text(id),
            &name,
        );
        content.push_str("</g>");

        let child_ids: Vec<&str> = model
            .children(id)
            .iter()
            .copied()
            .filter(|cid| !model.text(cid).trim().is_empty())
            .collect();
        if !child_ids.is_empty() {
            let bullets: Vec<String> = child_ids
                .iter()
                .map(|cid| format!("• {}", model.text(cid)))
                .collect();
            let bx = panel.x + panel.w * 0.12;
            let by = photo.y + thumb + 1.5;
            let default_bullet_sz = (panel.w * 0.245).clamp(7.0, 18.0);
            let bullet_sz = child_ids
                .first()
                .and_then(|cid| model.explicit_font_size(cid))
                .unwrap_or(default_bullet_sz);
            let mut list_style = TextStyle::fallback(&base, bullet_sz);
            if !theme.minor_latin.is_empty() {
                list_style.font = theme.minor_latin.clone();
            }
            list_style.align = "start";
            list_style.anchor = "top";
            list_style.color = "#FFFFFF".to_owned();
            label(
                content,
                Box2 {
                    x: bx,
                    y: by,
                    w: (panel.x + panel.w - bx - 2.0).max(6.0),
                    h: (panel.y + panel.h - by - 2.0).max(6.0),
                },
                &bullets.join("\n"),
                &list_style,
            );
        }
    }
    Some(())
}

struct Camera3D {
    lat: f64,
    lon: f64,
    rev: f64,
    extrusion_pt: f64,
    perspective: bool,
}

impl Camera3D {
    fn from_quick_style(qs: Option<Node>) -> Option<Self> {
        let root = qs?;
        let scene = child_ns(root, DGM, "scene3d")?;
        let cam = child_ns(scene, A_NS, "camera")?;
        let rot = child_ns(cam, A_NS, "rot")?;
        let lat = number(rot, "lat").unwrap_or(0.0) / 60_000.0;
        let lon = number(rot, "lon").unwrap_or(0.0) / 60_000.0;
        let rev = number(rot, "rev").unwrap_or(0.0) / 60_000.0;
        if lat.abs() < 1e-3 && lon.abs() < 1e-3 && rev.abs() < 1e-3 {
            return None;
        }
        let extrusion_pt = root
            .children()
            .find(|n| is_ns(*n, DGM, "styleLbl") && n.attribute("name") == Some("node1"))
            .and_then(|n| child_ns(n, DGM, "sp3d"))
            .and_then(|sp| number(sp, "extrusionH"))
            .map_or(10.0, |v| (v / EMU).clamp(2.0, 24.0));
        let perspective = cam
            .attribute("prst")
            .is_some_and(|p| p.starts_with("perspective"));
        Some(Self {
            lat: lat.to_radians(),
            lon: lon.to_radians(),
            rev: rev.to_radians(),
            extrusion_pt,
            perspective,
        })
    }

    /// ECMA-376 camera transform: Ry(-lon) -> Rx(lat) -> Rz(rev) + optional perspective.
    fn project(&self, x: f64, y: f64, z: f64, fov_dist: f64) -> (f64, f64, f64, f64) {
        let (slon, clon) = (-self.lon).sin_cos();
        let (x1, y1, z1) = (x * clon + z * slon, y, -x * slon + z * clon);
        let (slat, clat) = self.lat.sin_cos();
        let (x2, y2, z2) = (x1, y1 * clat - z1 * slat, y1 * slat + z1 * clat);
        let (srev, crev) = self.rev.sin_cos();
        let (x3, y3, z3) = (x2 * crev - y2 * srev, x2 * srev + y2 * crev, z2);
        let scale = if self.perspective && fov_dist > 1.0 {
            fov_dist / (fov_dist - z3).max(fov_dist * 0.25)
        } else {
            1.0
        };
        (x3 * scale, -y3 * scale, z3, scale)
    }
}

fn radial(
    content: &mut String,
    model: &Model<'_, '_>,
    layout: Option<Node>,
    colors: Option<Node>,
    quick_style: Option<Node>,
    theme: &Theme,
    canvas: Box2,
) -> Option<()> {
    let &[center] = model.roots() else {
        return None;
    };
    let leaves = model.children(center);
    if leaves.is_empty() {
        return None;
    }
    let base = node_color(model, colors, theme, 5);
    let shaded = model_style(model, "qsTypeId").is_some_and(|s| s.starts_with("3d"));
    let camera = Camera3D::from_quick_style(quick_style);

    let node_to_center = constraint(
        layout,
        |n| {
            n.attribute("forName") == Some("node")
                && n.attribute("refForName") == Some("centerShape")
                && n.attribute("type") == Some("w")
        },
        1.25,
    );
    let sp_to_center = constraint(
        layout,
        |n| {
            n.attribute("forName") == Some("parTrans")
                && n.attribute("refForName") == Some("centerShape")
                && n.attribute("type") == Some("w")
        },
        0.40,
    );

    if let Some(cam) = camera {
        // Compute 2D layout first, then project through the 3D scene camera and fit to canvas.
        let c_unit = 1.0_f64;
        let d_unit = node_to_center * c_unit;
        let r_unit = c_unit * 0.5 + sp_to_center * c_unit + d_unit * 0.5;
        let dir = if model.reversed { -1.0 } else { 1.0 };
        let mut pts2d = Vec::with_capacity(leaves.len() + 1);
        pts2d.push((center, 0.0_f64, 0.0_f64, c_unit));
        for (idx, &id) in leaves.iter().enumerate() {
            // stAng=0 is 12 o'clock (90 deg in math Y-up), advancing clockwise (-dir).
            let ang = std::f64::consts::FRAC_PI_2 - dir * TAU * idx as f64 / leaves.len() as f64;
            pts2d.push((id, r_unit * ang.cos(), r_unit * ang.sin(), d_unit));
        }

        // First normalize to a nominal 2D diameter that matches canvas scale, then project.
        let nominal_c = (canvas.w.min(canvas.h) / (2.0 * r_unit + d_unit) * 1.12).max(8.0);
        let fov_dist = canvas.w.max(canvas.h) * 2.1;
        let mut projected = Vec::with_capacity(pts2d.len());
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for &(id, x, y, diam_u) in &pts2d {
            let (x, y) = (x * nominal_c, y * nominal_c);
            let radius = diam_u * nominal_c * 0.5;
            let (px, py, pz, _) = cam.project(x, y, 0.0, fov_dist);
            let rings = [0.0, -cam.extrusion_pt].map(|z| {
                (0..48)
                    .map(|i| {
                        let (sin, cos) = (TAU * i as f64 / 48.0).sin_cos();
                        let (sx, sy, _, _) =
                            cam.project(x + radius * cos, y + radius * sin, z, fov_dist);
                        min_x = min_x.min(sx);
                        min_y = min_y.min(sy);
                        max_x = max_x.max(sx);
                        max_y = max_y.max(sy);
                        (sx, sy)
                    })
                    .collect::<Vec<_>>()
            });
            let (right, down) = (
                cam.project(x + 1.0, y, 0.0, fov_dist),
                cam.project(x, y - 1.0, 0.0, fov_dist),
            );
            let basis = (right.0 - px, right.1 - py, down.0 - px, down.1 - py);
            projected.push((id, px, py, pz, radius, basis, rings));
        }

        let span_w = (max_x - min_x).max(1.0);
        let span_h = (max_y - min_y).max(1.0);
        let fit = ((canvas.w * 1.02) / span_w)
            .min((canvas.h * 0.82) / span_h)
            .min(1.24);
        // Perspective camera shifts the 3D plane downward into the lower ~75% of the frame.
        let ox = canvas.x + (canvas.w - span_w * fit) * 0.5 - min_x * fit;
        let oy = canvas.y + canvas.h * 0.25 + (canvas.h * 0.72 - span_h * fit) * 0.5 - min_y * fit;

        let to_screen = |px: f64, py: f64| (ox + px * fit, oy + py * fit);
        let (scx, scy) = to_screen(projected[0].1, projected[0].2);

        // Paint center-to-center links behind the caps so their visible portions
        // meet each node edge even when perspective changes the apparent radius.
        let conn_col = mix_hex(&base, (0, 0, 0), 0.18);
        for (_, px, py, _, _, _, _) in projected.iter().skip(1) {
            let p1 = to_screen(*px, *py);
            let p0 = (scx, scy);
            if (p1.0 - p0.0).hypot(p1.1 - p0.1) > 2.0 {
                let _ = write!(
                    content,
                    r#"<line x1="{:.4}" y1="{:.4}" x2="{:.4}" y2="{:.4}" stroke="{conn_col}" stroke-width="{:.3}"/>"#,
                    p0.0,
                    p0.1,
                    p1.0,
                    p1.1,
                    (nominal_c * fit * 0.11).max(1.5)
                );
            }
        }

        let side_col = mix_hex(&base, (80, 50, 30), 0.38);
        let side_paint = format!(r#"fill="{side_col}""#);
        let top_hi = mix_hex(&base, (255, 255, 255), 0.42);
        let top_lo = mix_hex(&base, (70, 40, 20), 0.28);
        let _ = write!(
            content,
            r#"<defs><radialGradient id="radial-bevel" cx="35%" cy="25%" r="72%"><stop offset="0%" stop-color="{top_hi}"/><stop offset="52%" stop-color="{base}"/><stop offset="100%" stop-color="{top_lo}"/></radialGradient></defs>"#
        );

        // Painter's algorithm: farthest z first, nearest z last.
        projected.sort_by(|a, b| a.3.total_cmp(&b.3));
        for (id, px, py, _, radius, (a, b, c, d), [front, back]) in projected {
            let front: Vec<_> = front.into_iter().map(|(x, y)| to_screen(x, y)).collect();
            let back: Vec<_> = back.into_iter().map(|(x, y)| to_screen(x, y)).collect();
            super::polygon(content, &back, &side_paint);
            for i in 0..front.len() {
                let j = (i + 1) % front.len();
                super::polygon(content, &[front[i], front[j], back[j], back[i]], &side_paint);
            }
            super::polygon(content, &front, r#"fill="url(#radial-bevel)""#);
            let (sx, sy) = to_screen(px, py);
            let r = radius * fit;
            let txt = model.text(id);
            let mut style = model.style(id, &base, (r * 0.56).clamp(6.0, 14.0), theme);
            style.color = "#FFFFFF".to_owned();
            let _ = write!(
                content,
                r#"<g transform="matrix({a:.5} {b:.5} {c:.5} {d:.5} {sx:.4} {sy:.4})">"#
            );
            let half_text_side = r * FRAC_1_SQRT_2;
            label(
                content,
                Box2 {
                    x: -half_text_side,
                    y: -half_text_side,
                    w: half_text_side * 2.0,
                    h: half_text_side * 2.0,
                },
                &txt,
                &style,
            );
            content.push_str("</g>");
        }
        return Some(());
    }

    // 2D fallback when no 3D camera rotation is specified.
    let (cx, cy) = canvas.center();
    let mut circles = Vec::with_capacity(leaves.len() + 1);
    let d = canvas.w.min(canvas.h) * (0.82 / (leaves.len() as f64).sqrt()).min(0.32);
    let core = d / node_to_center;
    circles.push((
        center,
        Box2 {
            x: cx - core * 0.5,
            y: cy - core * 0.5,
            w: core,
            h: core,
        },
    ));
    for (idx, id) in leaves.iter().enumerate() {
        let direction = if model.reversed { -1.0 } else { 1.0 };
        let angle = TAU * (direction * idx as f64 / leaves.len() as f64 - 0.25);
        let x = cx + angle.cos() * (canvas.w - d) * 0.46;
        let y = cy + angle.sin() * (canvas.h - d) * 0.44;
        let _ = write!(
            content,
            r#"<line x1="{cx:.4}" y1="{cy:.4}" x2="{x:.4}" y2="{y:.4}" stroke="{base}" stroke-width="{:.4}"/>"#,
            core * 0.13
        );
        circles.push((
            id,
            Box2 {
                x: x - d * 0.5,
                y: y - d * 0.5,
                w: d,
                h: d,
            },
        ));
    }
    if shaded {
        let _ = write!(
            content,
            r#"<defs><radialGradient id="radial-bevel" cx="32%" cy="20%" r="72%"><stop offset="0" stop-color="white" stop-opacity=".62"/><stop offset=".39" stop-color="{base}"/><stop offset="1" stop-color="black" stop-opacity=".50"/></radialGradient></defs>"#
        );
    }
    for (id, b) in circles {
        ellipse(content, b, &format!(r#"fill="{base}""#));
        if shaded {
            ellipse(content, b, r#"fill="url(#radial-bevel)""#);
        }
        let mut style = model.style(id, &base, b.h * 0.38, theme);
        if shaded {
            style.color = "#FFFFFF".to_owned();
        }
        label(content, inset(b, None), &model.text(id), &style);
    }
    Some(())
}

fn assign_hierarchy_slots<'a>(
    model: &Model<'a, '_>,
    id: &'a str,
    depth: usize,
    next_leaf: &mut usize,
    visited: &mut std::collections::HashSet<&'a str>,
    slot_y: &mut HashMap<&'a str, f64>,
    node_depth: &mut HashMap<&'a str, usize>,
) -> Option<f64> {
    if depth >= 32 || !visited.insert(id) {
        return None;
    }
    node_depth.insert(id, depth);
    let mut child_ys = Vec::new();
    for &cid in model.children(id) {
        if let Some(cy) = assign_hierarchy_slots(
            model,
            cid,
            depth + 1,
            next_leaf,
            visited,
            slot_y,
            node_depth,
        ) {
            child_ys.push(cy);
        }
    }
    let y = if child_ys.is_empty() {
        let s = *next_leaf as f64;
        *next_leaf += 1;
        s
    } else {
        (child_ys[0] + *child_ys.last().unwrap()) * 0.5
    };
    slot_y.insert(id, y);
    Some(y)
}

fn hierarchy(
    content: &mut String,
    model: &Model<'_, '_>,
    layout: Option<Node>,
    colors: Option<Node>,
    theme: &Theme,
    canvas: Box2,
) -> Option<()> {
    let roots = model.roots();
    if roots.is_empty() {
        return None;
    }
    let mut visited = std::collections::HashSet::new();
    let mut slot_y = HashMap::new();
    let mut node_depth = HashMap::new();
    let mut leaf_count = 0usize;
    for &root in roots {
        assign_hierarchy_slots(
            model,
            root,
            0,
            &mut leaf_count,
            &mut visited,
            &mut slot_y,
            &mut node_depth,
        );
    }
    if leaf_count == 0 || node_depth.is_empty() {
        return None;
    }
    let max_depth = *node_depth.values().max().unwrap_or(&0);
    let levels_count = max_depth + 1;
    let reverse = model.reversed;

    let aspect = constraint(
        layout,
        |n| {
            n.attribute("ptType") == Some("node")
                && n.attribute("type") == Some("w")
                && n.attribute("refType") == Some("h")
        },
        2.0,
    );
    let sp_ratio = constraint(
        layout,
        |n| n.attribute("type") == Some("sp") && n.attribute("refType") == Some("w"),
        0.40,
    );
    let sib_sp_ratio = constraint(
        layout,
        |n| n.attribute("type") == Some("sibSp") && n.attribute("refType") == Some("h"),
        0.15,
    );

    // Fill the full SmartArt extent (leaving only half a 2pt stroke margin) matching Word's
    // hierarchy2 solver: total_w = levels * w + (levels - 1) * sp_ratio * w.
    let margin = 1.0;
    let avail_w = (canvas.w - margin * 2.0).max(10.0);
    let avail_h = (canvas.h - margin * 2.0).max(10.0);
    let total_w_units = levels_count as f64 + levels_count.saturating_sub(1) as f64 * sp_ratio;
    let total_h_units = leaf_count as f64 + leaf_count.saturating_sub(1) as f64 * sib_sp_ratio;
    let node_h = (avail_w / (total_w_units * aspect)).min(avail_h / total_h_units);
    let node_w = node_h * aspect;
    let sp = node_w * sp_ratio;
    let sib_sp = node_h * sib_sp_ratio;
    let used_w = total_w_units * node_w;
    let used_h = total_h_units * node_h;
    let start_x = canvas.x + (canvas.w - used_w) * 0.5;
    let start_y = canvas.y + (canvas.h - used_h) * 0.5;

    let base = node_color(model, colors, theme, 0);
    let node_stroke = style_line_color(colors, "node0", 0, theme)
        .unwrap_or_else(|| "#FFFFFF".to_owned());
    let conn_stroke = mix_hex(&base, (0, 0, 0), 0.16);

    let mut positions = HashMap::new();
    for (&id, &lvl) in &node_depth {
        let col = if reverse {
            levels_count - 1 - lvl
        } else {
            lvl
        };
        let slot = slot_y[&id];
        positions.insert(
            id,
            Box2 {
                x: start_x + col as f64 * (node_w + sp),
                y: start_y + slot * (node_h + sib_sp),
                w: node_w,
                h: node_h,
            },
        );
    }

    // Draw parent-child connectors first (behind rounded rectangles).
    for &id in node_depth.keys() {
        let Some(&b) = positions.get(&id) else {
            continue;
        };
        for &child in model.children(id) {
            let Some(&c) = positions.get(&child) else {
                continue;
            };
            let (bx, cx) = if reverse {
                (b.x, c.x + c.w)
            } else {
                (b.x + b.w, c.x)
            };
            let _ = write!(
                content,
                r#"<line x1="{bx:.4}" y1="{:.4}" x2="{cx:.4}" y2="{:.4}" stroke="{conn_stroke}" stroke-width="2.0"/>"#,
                b.center().1,
                c.center().1
            );
        }
    }

    // Draw nodes and labels.
    let radius = node_w.min(node_h) * 0.1667;
    let default_font_sz = node_h * 0.76;
    for (&id, &b) in &positions {
        rect(
            content,
            b,
            radius,
            &format!(r#"fill="{base}" stroke="{node_stroke}" stroke-width="2.0""#),
        );
        let style = model.style(id, &base, default_font_sz, theme);
        // hierarchy2 layout specifies 0.05 * primFontSz margins (~1.1pt), allowing 22pt labels to fit.
        let pad_x = (style.size * 0.08).clamp(1.2, 3.0);
        let pad_y = (style.size * 0.05).clamp(0.8, 2.0);
        let text_box = Box2 {
            x: b.x + pad_x,
            y: b.y + pad_y,
            w: (b.w - pad_x * 2.0).max(2.0),
            h: (b.h - pad_y * 2.0).max(2.0),
        };
        label(content, text_box, &model.text(id), &style);
    }
    Some(())
}

pub(super) fn render(
    model: Node,
    layout: Option<Node>,
    colors: Option<Node>,
    quick_style: Option<Node>,
    theme: &Theme,
    w: f64,
    h: f64,
    images: &drawing::Images<'_>,
) -> Option<String> {
    let model = Model::new(model)?;
    let name = layout
        .and_then(|n| n.attribute("uniqueId"))
        .and_then(|s| s.rsplit('/').next())
        .or_else(|| model_style(&model, "loTypeId"))?;
    let viewport = Box2 {
        x: 0.0,
        y: 0.0,
        w,
        h,
    };
    let mut content = String::new();
    match name {
        "equation1" => equation(&mut content, &model, layout, colors, theme, viewport, images)?,
        "hList2" => picture_list(&mut content, &model, layout, colors, theme, viewport, images)?,
        "radial5" => radial(
            &mut content,
            &model,
            layout,
            colors,
            quick_style,
            theme,
            viewport,
        )?,
        "hierarchy2" => hierarchy(&mut content, &model, layout, colors, theme, viewport)?,
        _ => return None,
    }
    Some(svg(w, h, viewport, content))
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn hierarchy_can_take_direction_from_its_presentation_root() {
        let xml = format!(
            r#"<dgm:dataModel xmlns:dgm="{DGM}">
            <dgm:ptLst>
              <dgm:pt modelId="root" type="doc"/>
              <dgm:pt modelId="child" type="pres">
                <dgm:prSet presAssocID="root">
                  <dgm:presLayoutVars><dgm:dir val="rev"/></dgm:presLayoutVars>
                </dgm:prSet>
              </dgm:pt>
            </dgm:ptLst>
            <dgm:cxnLst/>
        </dgm:dataModel>"#
        );
        let doc = Document::parse(&xml).unwrap();
        assert!(Model::new(doc.root_element()).unwrap().reversed);
    }

    #[test]
    fn model_layout_resolves_theme_font_tokens_and_explicit_styles() {
        let xml = format!(
            r#"<dgm:dataModel xmlns:dgm="{DGM}" xmlns:a="{A_NS}">
            <dgm:ptLst>
              <dgm:pt modelId="root" type="doc"/>
              <dgm:pt modelId="item" type="node">
                <dgm:t><a:bodyPr/><a:lstStyle/><a:p><a:pPr algn="l"/><a:r><a:rPr sz="1400" b="1" i="1"/><a:t>Hello</a:t></a:r></a:p></dgm:t>
              </dgm:pt>
            </dgm:ptLst>
            <dgm:cxnLst/>
        </dgm:dataModel>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let model = Model::new(doc.root_element()).unwrap();
        let mut theme = crate::styles::parse_theme(&HashMap::new());
        theme.minor_latin = "Aptos".to_owned();
        let style = model.style("item", "#16658A", 20.0, &theme);
        assert_eq!(style.font, "Aptos");
        assert_eq!(style.size, 14.0);
        assert!(style.bold);
        assert!(style.italic);
        assert_eq!(style.align, "start");
    }

    #[test]
    fn hierarchy_centers_parents_on_their_children_slots() {
        let xml = format!(
            r#"<dgm:dataModel xmlns:dgm="{DGM}">
            <dgm:ptLst>
              <dgm:pt modelId="doc" type="doc"/>
              <dgm:pt modelId="n1" type="node"/>
              <dgm:pt modelId="n2" type="node"/>
              <dgm:pt modelId="n3" type="node"/>
              <dgm:pt modelId="n4" type="node"/>
              <dgm:pt modelId="n5" type="node"/>
              <dgm:pt modelId="n6" type="node"/>
            </dgm:ptLst>
            <dgm:cxnLst>
              <dgm:cxn srcId="doc" destId="n1" srcOrd="0"/>
              <dgm:cxn srcId="n1" destId="n2" srcOrd="0"/>
              <dgm:cxn srcId="n1" destId="n3" srcOrd="1"/>
              <dgm:cxn srcId="n2" destId="n4" srcOrd="0"/>
              <dgm:cxn srcId="n2" destId="n5" srcOrd="1"/>
              <dgm:cxn srcId="n3" destId="n6" srcOrd="0"/>
            </dgm:cxnLst>
        </dgm:dataModel>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let model = Model::new(doc.root_element()).unwrap();
        let mut visited = std::collections::HashSet::new();
        let mut slot_y = HashMap::new();
        let mut node_depth = HashMap::new();
        let mut leaf_count = 0;
        assign_hierarchy_slots(
            &model,
            "n1",
            0,
            &mut leaf_count,
            &mut visited,
            &mut slot_y,
            &mut node_depth,
        );
        assert_eq!(leaf_count, 3);
        assert_eq!(slot_y["n4"], 0.0);
        assert_eq!(slot_y["n5"], 1.0);
        assert_eq!(slot_y["n6"], 2.0);
        assert_eq!(slot_y["n2"], 0.5);
        assert_eq!(slot_y["n3"], 2.0);
        assert_eq!(slot_y["n1"], 1.25);
    }

    #[test]
    fn camera3d_parses_quick_style_scene_and_math_symbols_render_vectors() {
        let qs_xml = format!(
            r#"<dgm:styleDef xmlns:dgm="{DGM}" xmlns:a="{A_NS}">
            <dgm:scene3d>
              <a:camera prst="perspectiveLeft"><a:rot lat="1800000" lon="2400000" rev="0"/></a:camera>
            </dgm:scene3d>
            <dgm:styleLbl name="node1">
              <dgm:sp3d extrusionH="190500"/>
            </dgm:styleLbl>
        </dgm:styleDef>"#
        );
        let doc = Document::parse(&qs_xml).unwrap();
        let cam = Camera3D::from_quick_style(Some(doc.root_element())).unwrap();
        assert!(cam.perspective);
        assert!(cam.extrusion_pt > 10.0);
        let (x_front, _, z_front, s_front) = cam.project(20.0, 0.0, 10.0, 400.0);
        let (x_back, _, z_back, s_back) = cam.project(20.0, 0.0, -10.0, 400.0);
        assert!(z_front > z_back && s_front > s_back && (x_front - x_back).abs() > 1.0);

        let mut svg = String::new();
        draw_math_symbol(
            &mut svg,
            Box2 { x: 10.0, y: 10.0, w: 24.0, h: 24.0 },
            false,
            "#C0504D",
            0,
        );
        draw_math_symbol(
            &mut svg,
            Box2 { x: 40.0, y: 10.0, w: 24.0, h: 24.0 },
            true,
            "#9BBB59",
            1,
        );
        assert!(svg.contains("<path d=\"M ") && svg.contains("eq-sym-grad-0"));
        assert!(svg.contains("eq-sym-grad-1") && svg.matches("<rect ").count() >= 2);
    }
}
