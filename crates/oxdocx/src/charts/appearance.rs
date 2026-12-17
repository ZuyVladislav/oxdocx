use super::{A_NS, C_NS, c_bool_attr, c_val_attr, child_ns, extract_rich_text, is_ns};
use super::xml_escape;
use crate::styles::Theme;
use crate::xml_util::{drawing_percentage, resolve_drawing_color_rgba, write_svg_pattern_def};
use roxmltree::Node;
use std::fmt::Write;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_CHART_DEF_ID: AtomicUsize = AtomicUsize::new(1);

pub(super) fn solid_fill_color(fill: Node, theme: &Theme) -> Option<(String, f64)> {
    resolve_drawing_color_rgba(fill, &theme.colors)
}

pub(super) fn next_chart_def_id(prefix: &str) -> String {
    let id = NEXT_CHART_DEF_ID.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{id}")
}

#[derive(Clone, Copy)]
pub(super) struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn right(self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(self) -> f64 {
        self.y + self.h
    }

    pub fn center(self) -> (f64, f64) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn inset(self, left: f64, top: f64, right: f64, bottom: f64) -> Self {
        Self {
            x: self.x + left,
            y: self.y + top,
            w: (self.w - left - right).max(1.0),
            h: (self.h - top - bottom).max(1.0),
        }
    }

    pub fn draw(self, svg: &mut String, fill: &str) {
        self.draw_with_opacity(svg, fill, 1.0);
    }

    pub fn draw_with_opacity(self, svg: &mut String, fill: &str, opacity: f64) {
        if opacity <= 1e-4 {
            return;
        }
        let Self { x, y, w, h } = self;
        if opacity < 0.999 {
            let _ = write!(
                svg,
                r#"<rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}" fill="{fill}" fill-opacity="{opacity:.4}"/>"#
            );
        } else {
            let _ = write!(
                svg,
                r#"<rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}" fill="{fill}"/>"#
            );
        }
    }
}

fn manual_layout<'a, 'i>(node: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    child_ns(child_ns(node, C_NS, "layout")?, C_NS, "manualLayout")
}

fn layout_value(node: Node, name: &str) -> Option<f64> {
    c_val_attr(node, name)?
        .parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
}

pub(super) fn saved_inner_plot(plot: Node, chart: Rect) -> Option<Rect> {
    let layout = manual_layout(plot)?;
    if c_val_attr(layout, "layoutTarget") != Some("inner") {
        return None;
    }
    manual_layout_box(layout, chart)
}

pub(super) fn saved_manual_box(node: Node, chart: Rect) -> Option<Rect> {
    manual_layout_box(manual_layout(node)?, chart)
}

fn manual_layout_box(layout: Node, chart: Rect) -> Option<Rect> {
    if c_val_attr(layout, "xMode") != Some("edge")
        || c_val_attr(layout, "yMode") != Some("edge")
    {
        return None;
    }
    let (x, y) = (layout_value(layout, "x")?, layout_value(layout, "y")?);
    let (mut w, mut h) = (layout_value(layout, "w")?, layout_value(layout, "h")?);
    if c_val_attr(layout, "wMode") == Some("edge") {
        w -= x;
    }
    if c_val_attr(layout, "hMode") == Some("edge") {
        h -= y;
    }
    (x >= 0.0 && y >= 0.0 && w > 0.0 && h > 0.0 && x < 1.0 && y < 1.0).then_some(Rect {
        x: chart.x + x * chart.w,
        y: chart.y + y * chart.h,
        w: (w * chart.w).min(chart.w - x * chart.w).max(1.0),
        h: (h * chart.h).min(chart.h - y * chart.h).max(1.0),
    })
}

#[derive(Clone)]
pub(super) enum ShapeFill {
    None,
    Solid(String, f64),
    LinearGradient {
        angle_deg: f64,
        stops: Vec<(f64, String, f64)>,
    },
    RadialGradient {
        cx: f64,
        cy: f64,
        stops: Vec<(f64, String, f64)>,
    },
    Pattern {
        preset: String,
        fg: (String, f64),
        bg: (String, f64),
    },
}

fn read_grad_stops(grad: Node, theme: &Theme) -> Vec<(f64, String, f64)> {
    let mut stops: Vec<(f64, String, f64)> = child_ns(grad, A_NS, "gsLst")
        .into_iter()
        .flat_map(|lst| lst.children())
        .filter(|n| is_ns(*n, A_NS, "gs"))
        .filter_map(|gs| {
            let pos = gs
                .attribute("pos")
                .and_then(drawing_percentage)
                .unwrap_or(0.0);
            let (col, alpha) = resolve_drawing_color_rgba(gs, &theme.colors)?;
            Some((pos.clamp(0.0, 1.0), col, alpha))
        })
        .collect();
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    stops
}

pub(super) fn read_sp_fill(node: Node, theme: &Theme) -> Option<ShapeFill> {
    let sp = child_ns(node, C_NS, "spPr")?;
    if child_ns(sp, A_NS, "noFill").is_some() {
        return Some(ShapeFill::None);
    }
    if let Some((color, alpha)) =
        child_ns(sp, A_NS, "solidFill").and_then(|f| solid_fill_color(f, theme))
    {
        return Some(ShapeFill::Solid(color, alpha));
    }
    if let Some(grad) = child_ns(sp, A_NS, "gradFill") {
        let stops = read_grad_stops(grad, theme);
        if !stops.is_empty() {
            if let Some(path) = child_ns(grad, A_NS, "path") {
                let rect = child_ns(path, A_NS, "fillToRect");
                let pct = |attr: &str, def: f64| {
                    rect.and_then(|r| r.attribute(attr))
                        .and_then(drawing_percentage)
                        .unwrap_or(def)
                };
                let l = pct("l", 0.5);
                let t = pct("t", 0.5);
                let r_edge = pct("r", 0.5);
                let b_edge = pct("b", 0.5);
                let cx = (l + (1.0 - r_edge)) * 0.5;
                let cy = (t + (1.0 - b_edge)) * 0.5;
                return Some(ShapeFill::RadialGradient { cx, cy, stops });
            }
            let angle_deg = child_ns(grad, A_NS, "lin")
                .and_then(|lin| lin.attribute("ang"))
                .and_then(|a| a.parse::<f64>().ok())
                .map_or(90.0, |a| a / 60_000.0);
            return Some(ShapeFill::LinearGradient { angle_deg, stops });
        }
    }
    if let Some(patt) = child_ns(sp, A_NS, "pattFill") {
        let fg = child_ns(patt, A_NS, "fgClr")
            .and_then(|c| resolve_drawing_color_rgba(c, &theme.colors));
        let bg = child_ns(patt, A_NS, "bgClr")
            .and_then(|c| resolve_drawing_color_rgba(c, &theme.colors));
        if fg.is_none() && bg.is_none() {
            return None;
        }
        let preset = patt.attribute("prst").unwrap_or("pct50").to_owned();
        let fg = fg.unwrap_or_else(|| ("#000000".to_owned(), 1.0));
        let bg = bg.unwrap_or_else(|| ("#FFFFFF".to_owned(), 1.0));
        return Some(ShapeFill::Pattern { preset, fg, bg });
    }
    None
}

fn emit_gradient_stops(svg: &mut String, stops: &[(f64, String, f64)]) {
    for (pos, col, alpha) in stops {
        if *alpha < 0.999 {
            let _ = write!(
                svg,
                r#"<stop offset="{:.1}%" stop-color="{col}" stop-opacity="{alpha:.4}"/>"#,
                pos * 100.0
            );
        } else {
            let _ = write!(
                svg,
                r#"<stop offset="{:.1}%" stop-color="{col}"/>"#,
                pos * 100.0
            );
        }
    }
}

fn emit_radial_gradient(
    svg: &mut String,
    id: &str,
    rect: Rect,
    cx: f64,
    cy: f64,
    stops: &[(f64, String, f64)],
) {
    // Word's chart renderer keeps `a:path path="circle"` circular in user space and falls
    // back to the box center when an Office style preset places fillToRect outside [0, 1].
    let eff_cx = if (0.0..=1.0).contains(&cx) { cx } else { 0.5 };
    let eff_cy = if (0.0..=1.0).contains(&cy) { cy } else { 0.5 };
    let cx_pt = rect.x + eff_cx * rect.w;
    let cy_pt = rect.y + eff_cy * rect.h;
    let dx_pt = (eff_cx * rect.w).max((1.0 - eff_cx) * rect.w);
    let dy_pt = (eff_cy * rect.h).max((1.0 - eff_cy) * rect.h);
    let r_pt = dx_pt.hypot(dy_pt).max(1.0);
    let _ = write!(
        svg,
        r#"<defs><radialGradient id="{id}" gradientUnits="userSpaceOnUse" cx="{cx_pt:.3}" cy="{cy_pt:.3}" r="{r_pt:.3}">"#
    );
    emit_gradient_stops(svg, stops);
    svg.push_str("</radialGradient></defs>");
}

pub(super) fn emit_shape_fill_paint(
    svg: &mut String,
    id: &str,
    rect: Rect,
    fill: &ShapeFill,
) -> Option<(String, f64)> {
    match fill {
        ShapeFill::None => None,
        ShapeFill::Solid(col, alpha) => (*alpha > 1e-4).then(|| (col.clone(), *alpha)),
        ShapeFill::LinearGradient { angle_deg, stops } => {
            if stops.iter().all(|(_, _, a)| *a <= 1e-4) {
                return None;
            }
            let rad = angle_deg.to_radians();
            let dx = rad.cos() * 0.5;
            let dy = rad.sin() * 0.5;
            let (x1, y1, x2, y2) = (0.5 - dx, 0.5 - dy, 0.5 + dx, 0.5 + dy);
            let _ = write!(
                svg,
                r#"<defs><linearGradient id="{id}" x1="{x1:.4}" y1="{y1:.4}" x2="{x2:.4}" y2="{y2:.4}">"#
            );
            emit_gradient_stops(svg, stops);
            svg.push_str("</linearGradient></defs>");
            Some((format!("url(#{id})"), 1.0))
        }
        ShapeFill::RadialGradient { cx, cy, stops } => {
            if stops.iter().all(|(_, _, a)| *a <= 1e-4) {
                return None;
            }
            emit_radial_gradient(svg, id, rect, *cx, *cy, stops);
            Some((format!("url(#{id})"), 1.0))
        }
        ShapeFill::Pattern { preset, fg, bg } => {
            svg.push_str("<defs>");
            write_svg_pattern_def(svg, id, preset, &fg.0, fg.1, &bg.0, bg.1);
            svg.push_str("</defs>");
            Some((format!("url(#{id})"), 1.0))
        }
    }
}

#[derive(Clone)]
pub(super) struct OuterShadow {
    pub(super) color: String,
    pub(super) alpha: f64,
    pub(super) dx: f64,
    pub(super) dy: f64,
    pub(super) blur_pt: f64,
    pub(super) sx: f64,
    pub(super) sy: f64,
}

impl OuterShadow {
    pub(super) fn read(node: Node, theme: &Theme) -> Option<Self> {
        let sp = child_ns(node, C_NS, "spPr")?;
        // Читаем строго прямой a:effectLst (никогда не заходим в a:extLst / a14:hiddenEffects).
        let eff = child_ns(sp, A_NS, "effectLst")?;
        let shdw = child_ns(eff, A_NS, "outerShdw")?;
        let (color, alpha) = resolve_drawing_color_rgba(shdw, &theme.colors)
            .unwrap_or_else(|| ("#000000".to_owned(), 1.0));
        if alpha <= 1e-4 {
            return None;
        }
        let dist = shdw
            .attribute("dist")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0)
            .max(0.0)
            / 12_700.0;
        let dir_rad = (shdw
            .attribute("dir")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 60_000.0)
            .to_radians();
        let dx = dist * dir_rad.cos();
        let dy = dist * dir_rad.sin();
        let blur_pt = shdw
            .attribute("blurRad")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0)
            .max(0.0)
            / 12_700.0;
        let sx = shdw
            .attribute("sx")
            .and_then(|s| s.parse::<f64>().ok())
            .map_or(1.0, |v| (v / 100_000.0).clamp(0.5, 1.5));
        let sy = shdw
            .attribute("sy")
            .and_then(|s| s.parse::<f64>().ok())
            .map_or(1.0, |v| (v / 100_000.0).clamp(0.5, 1.5));
        if dist < 1e-4 && blur_pt < 1e-4 && (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4 {
            return None;
        }
        Some(Self {
            color,
            alpha,
            dx,
            dy,
            blur_pt,
            sx,
            sy,
        })
    }

    /// Рисует тень позади переданного SVG-примитива, используя фильтр `feGaussianBlur`
    /// (аналогично SmartArt) при `blur_pt >= 0.25` или чистую смещенную подложку при резкой тени.
    pub(super) fn draw_behind(&self, svg: &mut String, bbox: Rect, shape_svg: &str) {
        if shape_svg.is_empty() || self.alpha <= 1e-4 {
            return;
        }
        let scale_tf = if (self.sx - 1.0).abs() > 1e-3 || (self.sy - 1.0).abs() > 1e-3 {
            let (cx, cy) = bbox.center();
            format!(
                "translate({cx:.3} {cy:.3}) scale({:.5} {:.5}) translate({:.3} {:.3})",
                self.sx, self.sy, -cx, -cy
            )
        } else {
            String::new()
        };
        if self.blur_pt >= 0.25 {
            let sigma = (self.blur_pt * 0.5).clamp(0.2, 12.0);
            let id = next_chart_def_id("shdw");
            let scale_pad = bbox.w.max(bbox.h) * (self.sx.max(self.sy) - 1.0).max(0.0) * 0.5;
            let pad = sigma * 3.5 + self.dx.abs().max(self.dy.abs()) + scale_pad + 2.0;
            let _ = write!(
                svg,
                r#"<defs><filter id="{id}" filterUnits="userSpaceOnUse" x="{:.3}" y="{:.3}" width="{:.3}" height="{:.3}" color-interpolation-filters="sRGB"><feGaussianBlur in="SourceAlpha" stdDeviation="{sigma:.3}" result="blur"/><feOffset in="blur" dx="{:.3}" dy="{:.3}" result="offset"/><feFlood flood-color="{}" flood-opacity="{:.4}" result="color"/><feComposite in="color" in2="offset" operator="in"/></filter></defs>"#,
                bbox.x - pad,
                bbox.y - pad,
                bbox.w + 2.0 * pad,
                bbox.h + 2.0 * pad,
                self.dx,
                self.dy,
                self.color,
                self.alpha
            );
            if scale_tf.is_empty() {
                let _ = write!(svg, r#"<g filter="url(#{id})">{shape_svg}</g>"#);
            } else {
                let _ = write!(
                    svg,
                    r#"<g filter="url(#{id})"><g transform="{scale_tf}">{shape_svg}</g></g>"#
                );
            }
        } else {
            let mut tf = format!("translate({:.3} {:.3})", self.dx, self.dy);
            if !scale_tf.is_empty() {
                tf.push(' ');
                tf.push_str(&scale_tf);
            }
            let _ = write!(
                svg,
                r#"<g transform="{tf}" opacity="{:.4}">{shape_svg}</g>"#,
                self.alpha
            );
        }
    }
}

pub(super) fn draw_shape_background(
    svg: &mut String,
    node: Node,
    rect: Rect,
    theme: &Theme,
    grad_id: &str,
) -> bool {
    let mut drew = false;
    let shadow = OuterShadow::read(node, theme);
    if let Some(fill) = read_sp_fill(node, theme) {
        if let Some((paint, opacity)) = emit_shape_fill_paint(svg, grad_id, rect, &fill) {
            if let Some(sh) = &shadow {
                let mut shape = String::new();
                rect.draw(&mut shape, "#000000");
                sh.draw_behind(svg, rect, &shape);
            }
            rect.draw_with_opacity(svg, &paint, opacity);
            drew = true;
        }
    }
    if let Some(border) = Stroke::border(node, theme) {
        border.draw_rect_border(svg, rect);
        drew = true;
    }
    drew
}

pub(super) fn draw_chart_background(
    svg: &mut String,
    chart_space: Option<Node>,
    chart_box: Rect,
    theme: &Theme,
) {
    let fill = chart_space.and_then(|cs| read_sp_fill(cs, theme));
    match fill {
        Some(ShapeFill::None) => {}
        Some(f) => {
            if let Some((paint, opacity)) = emit_shape_fill_paint(svg, "chartBg", chart_box, &f) {
                chart_box.draw_with_opacity(svg, &paint, opacity);
            }
        }
        None => chart_box.draw(svg, "white"),
    }
    if let Some(border) = chart_space.and_then(|cs| {
        // Chart space has an implicit frame. Plot areas and other shapes
        // still require an authored line.
        Stroke::read(cs, theme, Stroke::chart_border_default())
    }) {
        let half = border.width * 0.5;
        let inset_rect = Rect {
            x: chart_box.x + half,
            y: chart_box.y + half,
            w: (chart_box.w - border.width).max(0.5),
            h: (chart_box.h - border.width).max(0.5),
        };
        border.draw_rect_border(svg, inset_rect);
    }
}

#[derive(Clone)]
pub(super) struct StrokeGradient {
    pub(super) angle_deg: f64,
    pub(super) stops: Vec<(f64, String, f64)>,
}

#[derive(Clone)]
pub(super) struct Stroke {
    pub(super) width: f64,
    pub(super) color: String,
    pub(super) opacity: f64,
    pub(super) gradient: Option<StrokeGradient>,
    pub(super) dash: Vec<f64>,
    pub(super) round_cap: bool,
}

impl Stroke {
    fn default_grid(theme: &Theme, minor: bool) -> Self {
        // Empty c:majorGridlines and c:minorGridlines use the chart style.
        let modern = theme.minor_latin.eq_ignore_ascii_case("Aptos");
        Self {
            width: if modern { 0.5 } else { 0.75 },
            color: if minor {
                "#B7B7B7"
            } else if modern {
                "#898989"
            } else {
                "#868686"
            }
            .to_owned(),
            opacity: 1.0,
            gradient: None,
            dash: Vec::new(),
            round_cap: false,
        }
    }

    fn read(node: Node, theme: &Theme, mut style: Self) -> Option<Self> {
        let Some(ln) = child_ns(node, C_NS, "spPr").and_then(|p| child_ns(p, A_NS, "ln")) else {
            return Some(style);
        };
        if child_ns(ln, A_NS, "noFill").is_some() {
            return None;
        }
        if let Some(w) = ln.attribute("w").and_then(|w| w.parse::<u32>().ok()) {
            style.width = f64::from(w) / 12700.0;
        }
        if ln.attribute("cap") == Some("rnd") {
            style.round_cap = true;
        }
        if let Some((color, alpha)) = child_ns(ln, A_NS, "solidFill")
            .and_then(|fill| resolve_drawing_color_rgba(fill, &theme.colors))
        {
            if alpha <= 1e-4 {
                return None;
            }
            style.color = color;
            style.opacity = alpha;
            style.gradient = None;
        } else if let Some(grad) = child_ns(ln, A_NS, "gradFill") {
            let stops = read_grad_stops(grad, theme);
            if !stops.is_empty() {
                if stops.iter().all(|(_, _, a)| *a <= 1e-4) {
                    return None;
                }
                let mid = &stops[stops.len() / 2];
                style.color = mid.1.clone();
                style.opacity = mid.2;
                let angle_deg = child_ns(grad, A_NS, "lin")
                    .and_then(|lin| lin.attribute("ang"))
                    .and_then(|a| a.parse::<f64>().ok())
                    .map_or(90.0, |a| a / 60_000.0);
                style.gradient = Some(StrokeGradient { angle_deg, stops });
            }
        }
        let dash = child_ns(ln, A_NS, "prstDash").and_then(|d| d.attribute("val"));
        let pattern: &[f64] = match dash {
            Some("sysDot") => &[1.0, 1.0],
            Some("sysDash") => &[3.0, 1.0],
            Some("sysDashDot") => &[3.0, 1.0, 1.0, 1.0],
            Some("sysDashDotDot") => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
            Some("dot") => &[1.0, 3.0],
            Some("dash") => &[4.0, 3.0],
            Some("dashDot") => &[4.0, 3.0, 1.0, 3.0],
            Some("lgDash") => &[8.0, 3.0],
            Some("lgDashDot") => &[8.0, 3.0, 1.0, 3.0],
            Some("lgDashDotDot") => &[8.0, 3.0, 1.0, 3.0, 1.0, 3.0],
            _ => &[],
        };
        // DrawingML presets size the painted dash. SVG adds a half-width
        // round cap at each end, so transfer that width to the following gap.
        let cap = if style.round_cap { 1.0 } else { 0.0 };
        style.dash = pattern
            .chunks_exact(2)
            .flat_map(|pair| [
                (pair[0] - cap) * style.width,
                (pair[1] + cap) * style.width,
            ])
            .collect();
        (style.width > 0.0).then_some(style)
    }

    pub fn axis(node: Node, theme: &Theme) -> Option<Self> {
        Self::read(node, theme, Self::default_grid(theme, false))
    }

    fn chart_border_default() -> Self {
        Self {
            width: 0.75,
            color: "#BFBFBF".to_owned(),
            opacity: 1.0,
            gradient: None,
            dash: Vec::new(),
            round_cap: false,
        }
    }

    pub fn border(node: Node, theme: &Theme) -> Option<Self> {
        // Возвращаем рамку только если <c:spPr><a:ln> явно присутствует и не имеет <a:noFill/>.
        let _ln = child_ns(node, C_NS, "spPr").and_then(|p| child_ns(p, A_NS, "ln"))?;
        let base = Self {
            width: 0.75,
            color: "#D9D9D9".to_owned(),
            opacity: 1.0,
            gradient: None,
            dash: Vec::new(),
            round_cap: false,
        };
        Self::read(node, theme, base)
    }

    pub fn series_line(ser: Node, theme: &Theme, default_color: &str) -> Option<Self> {
        let base = Self {
            width: 1.6,
            color: default_color.to_owned(),
            opacity: 1.0,
            gradient: None,
            dash: Vec::new(),
            round_cap: false,
        };
        Self::read(ser, theme, base)
    }

    fn emit_gradient_for_box(&self, svg: &mut String, rect: Rect) -> Option<String> {
        let grad = self.gradient.as_ref()?;
        let id = next_chart_def_id("lnGrad");
        let rad = grad.angle_deg.to_radians();
        let (sin, cos) = rad.sin_cos();
        let bw = rect.w.max(self.width.max(0.5));
        let bh = rect.h.max(self.width.max(0.5));
        let (cx, cy) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        let half = (cos.abs() * bw + sin.abs() * bh) * 0.5;
        let (x1, y1, x2, y2) = (cx - cos * half, cy - sin * half, cx + cos * half, cy + sin * half);
        let _ = write!(
            svg,
            r#"<defs><linearGradient id="{id}" gradientUnits="userSpaceOnUse" x1="{x1:.3}" y1="{y1:.3}" x2="{x2:.3}" y2="{y2:.3}">"#
        );
        emit_gradient_stops(svg, &grad.stops);
        svg.push_str("</linearGradient></defs>");
        Some(format!("url(#{id})"))
    }

    pub fn write_svg_attrs(&self, svg: &mut String) {
        self.write_svg_attrs_with_paint(svg, &self.color, self.opacity);
    }

    fn write_svg_attrs_with_paint(&self, svg: &mut String, paint: &str, opacity: f64) {
        let _ = write!(svg, r#" stroke="{paint}" stroke-width="{:.5}""#, self.width);
        if opacity < 0.999 {
            let _ = write!(svg, r#" stroke-opacity="{opacity:.4}""#);
        }
        if self.round_cap {
            svg.push_str(r#" stroke-linecap="round" stroke-linejoin="round""#);
        }
        if !self.dash.is_empty() {
            svg.push_str(" stroke-dasharray=\"");
            for (i, d) in self.dash.iter().enumerate() {
                if i > 0 {
                    svg.push(' ');
                }
                let _ = write!(svg, "{d:.5}");
            }
            svg.push('"');
        }
    }

    pub fn draw_rect_border(&self, svg: &mut String, rect: Rect) {
        let grad_paint = self.emit_gradient_for_box(svg, rect);
        let _ = write!(
            svg,
            r#"<rect x="{:.3}" y="{:.3}" width="{:.3}" height="{:.3}" fill="none""#,
            rect.x, rect.y, rect.w, rect.h
        );
        if let Some(paint) = grad_paint {
            self.write_svg_attrs_with_paint(svg, &paint, 1.0);
        } else {
            self.write_svg_attrs(svg);
        }
        svg.push_str("/>");
    }

    pub fn line(&self, svg: &mut String, (x1, y1): (f64, f64), (x2, y2): (f64, f64)) {
        let bbox = Rect {
            x: x1.min(x2),
            y: y1.min(y2),
            w: (x2 - x1).abs(),
            h: (y2 - y1).abs(),
        };
        let grad_paint = self.emit_gradient_for_box(svg, bbox);
        let _ = write!(
            svg,
            r#"<line x1="{x1:.3}" y1="{y1:.3}" x2="{x2:.3}" y2="{y2:.3}""#
        );
        if let Some(paint) = grad_paint {
            self.write_svg_attrs_with_paint(svg, &paint, 1.0);
        } else {
            self.write_svg_attrs(svg);
        }
        svg.push_str("/>");
    }

    /// Рисует образец линии в легенде: если цикл пунктира слишком длинный для короткого
    /// отрезка легенды, пропорционально сжимает `stroke-dasharray`, чтобы штрих/точка читались.
    pub fn swatch_line(&self, svg: &mut String, (x1, y1): (f64, f64), (x2, y2): (f64, f64)) {
        if self.dash.is_empty() {
            self.line(svg, (x1, y1), (x2, y2));
            return;
        }
        let len = (x2 - x1).hypot(y2 - y1).max(1.0);
        // A round-capped swatch can show its final dot without fitting
        // the trailing gap. Retain zero-length dashes for circular dots.
        let mut cycle: f64 = self.dash.iter().sum();
        if self.round_cap {
            cycle -= self.dash.last().copied().unwrap_or_default();
        }
        let target_cycle = len * 0.90;
        let scale = if cycle > target_cycle && cycle > 0.0 {
            target_cycle / cycle
        } else {
            1.0
        };
        let mut adjusted = self.clone();
        let min_segment = if self.round_cap { 0.0 } else { 0.8 };
        for segment in &mut adjusted.dash {
            *segment = (*segment * scale).max(min_segment);
        }
        adjusted.line(svg, (x1, y1), (x2, y2));
    }
}

#[derive(Clone, Default)]
pub(super) struct GridLines {
    pub major: Option<Stroke>,
    pub minor: Option<Stroke>,
    minor_unit: Option<f64>,
}

impl GridLines {
    pub fn read(axis: Node, theme: &Theme) -> Self {
        Self {
            major: child_ns(axis, C_NS, "majorGridlines")
                .and_then(|n| Stroke::read(n, theme, Stroke::default_grid(theme, false))),
            minor: child_ns(axis, C_NS, "minorGridlines")
                .and_then(|n| Stroke::read(n, theme, Stroke::default_grid(theme, true))),
            minor_unit: layout_value(axis, "minorUnit").filter(|v| *v > 0.0),
        }
    }

    pub fn implicit(theme: &Theme) -> Self {
        Self {
            major: Some(Stroke::default_grid(theme, false)),
            ..Self::default()
        }
    }

    pub fn draw_linear(
        &self,
        svg: &mut String,
        plot: Rect,
        horizontal: bool,
        (lo, hi, step): (f64, f64, f64),
        reverse: bool,
    ) {
        let fraction = |v| {
            let f = (v - lo) / (hi - lo);
            if reverse { 1.0 - f } else { f }
        };
        if let Some(pen) = &self.minor {
            let minor = self.minor_unit.unwrap_or(step / 5.0);
            let positions = axis_ticks(lo, hi, minor, 640)
                .filter(|v| {
                    let major = (v - lo) / step;
                    (major - major.round()).abs() > 1e-7
                })
                .map(fraction);
            draw_grid(svg, plot, horizontal, pen, positions);
        }
        if let Some(pen) = &self.major {
            draw_grid(
                svg,
                plot,
                horizontal,
                pen,
                axis_ticks(lo, hi, step, 128).map(fraction),
            );
        }
    }
}

pub(super) fn axis_ticks(start: f64, end: f64, step: f64, limit: u16) -> impl Iterator<Item = f64> {
    (0..limit)
        .map(move |i| start + f64::from(i) * step)
        .take_while(move |v| step.is_finite() && step > 0.0 && *v <= end + step * 1e-7)
}

pub(super) fn draw_grid(
    svg: &mut String,
    plot: Rect,
    horizontal: bool,
    pen: &Stroke,
    positions: impl IntoIterator<Item = f64>,
) {
    for f in positions
        .into_iter()
        .filter(|f| (-1e-7..=1.0 + 1e-7).contains(f))
    {
        let f = f.clamp(0.0, 1.0);
        if horizontal {
            let x = plot.x + plot.w * f;
            pen.line(svg, (x, plot.y), (x, plot.bottom()));
        } else {
            let y = plot.bottom() - plot.h * f;
            pen.line(svg, (plot.x, y), (plot.right(), y));
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct TextStyle {
    family: String,
    pub size: f64,
    bold: bool,
    italic: bool,
    all_caps: bool,
    color: String,
    opacity: f64,
}

impl TextStyle {
    pub fn read(owner: Option<Node>, theme: &Theme, size: f64, bold: bool) -> Self {
        let mut style = Self {
            family: theme.minor_latin.clone(),
            size,
            bold,
            italic: false,
            all_caps: false,
            color: theme
                .colors
                .get("dk1")
                .cloned()
                .unwrap_or_else(|| "#000000".to_owned()),
            opacity: 1.0,
        };
        if let Some(node) = owner {
            let space = node.ancestors().find(|&n| is_ns(n, C_NS, "chartSpace"));
            for node in space.into_iter().chain([node]) {
                if let Some(properties) =
                    child_ns(node, C_NS, "txPr").and_then(default_text_properties)
                {
                    style.apply(properties, theme);
                }
            }
        }
        style
    }

    pub fn chart_label_defaults(owner: Node, theme: &Theme) -> Option<Self> {
        let chart = owner.ancestors().find(|&n| is_ns(n, C_NS, "chartSpace"))?;
        let properties = child_ns(chart, C_NS, "txPr").and_then(default_text_properties)?;
        if properties.attributes().len() == 0 && properties.first_element_child().is_none() {
            return None;
        }
        let mut style = Self::read(None, theme, 10.0, false);
        style.apply(properties, theme);
        Some(style)
    }

    pub fn read_label(owner: Node, theme: &Theme, inherited: Option<&Self>) -> Option<Self> {
        let tx_pr = child_ns(owner, C_NS, "txPr");
        let rich = || child_ns(owner, C_NS, "tx").and_then(|tx| child_ns(tx, C_NS, "rich"));
        let body = tx_pr.or_else(rich)?;
        let mut style = inherited
            .cloned()
            .unwrap_or_else(|| Self::read(None, theme, 9.0, false));
        if let Some(properties) = default_text_properties(body) {
            style.apply(properties, theme);
        }
        if tx_pr.is_none()
            && let Some(rpr) = child_ns(body, A_NS, "p")
                .and_then(|p| child_ns(p, A_NS, "r"))
                .and_then(|r| child_ns(r, A_NS, "rPr"))
        {
            style.apply(rpr, theme);
        }
        Some(style)
    }

    pub fn font_data(&self) -> Option<Vec<u8>> {
        crate::metrics::find_font_file_or_open(&self.family.to_lowercase(), self.bold, self.italic)
            .or_else(|| crate::metrics::find_font_file_or_open("calibri", self.bold, self.italic))
            .and_then(|(path, _)| std::fs::read(path).ok())
    }

    pub fn label(
        &self,
        svg: &mut String,
        s: &str,
        (x, y): (f64, f64),
        anchor: &str,
        rotation: i32,
    ) {
        let rendered: std::borrow::Cow<'_, str> = if self.all_caps {
            std::borrow::Cow::Owned(s.to_uppercase())
        } else {
            std::borrow::Cow::Borrowed(s)
        };
        let _ = write!(svg, r#"<text x="{x:.3}" y="{y:.3}" text-anchor="{anchor}""#);
        if rotation != 0 {
            let _ = write!(svg, r#" transform="rotate({rotation} {x:.3} {y:.3})""#);
        }
        if rendered.trim() != rendered.as_ref() {
            svg.push_str(r#" xml:space="preserve""#);
        }
        self.attributes(svg);
        let _ = write!(svg, ">{}</text>", xml_escape(&rendered));
    }

    /// Рисует повернутую подпись оси как векторный `<path>` из контуров активного шрифта
    /// (аналогично экспорту диагональных подписей осей в MS Word PDF).
    /// Использует строго переданный `face` (Open-шрифт на Open, системный на Win).
    /// При отсутствии глифов возвращает `false` для безопасного отката к `<text>`.
    pub fn label_outlined(
        &self,
        svg: &mut String,
        s: &str,
        (x, y): (f64, f64),
        anchor: &str,
        rotation: i32,
        face: Option<&ttf_parser::Face<'_>>,
    ) -> bool {
        let Some(face) = face else {
            return false;
        };
        let rendered: std::borrow::Cow<'_, str> = if self.all_caps {
            std::borrow::Cow::Owned(s.to_uppercase())
        } else {
            std::borrow::Cow::Borrowed(s)
        };
        if rendered.trim().is_empty() {
            return true;
        }
        let upem = f64::from(face.units_per_em());
        if upem <= 0.0 {
            return false;
        }
        let scale = self.size / upem;
        let mut glyphs = Vec::with_capacity(rendered.len());
        let mut total_w = 0.0_f64;
        for ch in rendered.chars() {
            let Some(gid) = face.glyph_index(ch) else {
                return false;
            };
            let Some(adv) = face.glyph_hor_advance(gid) else {
                return false;
            };
            let adv_pt = f64::from(adv) * scale;
            glyphs.push((ch, gid, adv_pt));
            total_w += adv_pt;
        }
        let mut cursor_x = match anchor {
            "end" => -total_w,
            "middle" => -total_w * 0.5,
            _ => 0.0,
        };
        struct SvgPathOut {
            d: String,
            ox: f64,
            scale: f64,
        }
        impl ttf_parser::OutlineBuilder for SvgPathOut {
            fn move_to(&mut self, x: f32, y: f32) {
                let _ = write!(
                    self.d,
                    "M{:.2} {:.2}",
                    self.ox + f64::from(x) * self.scale,
                    -f64::from(y) * self.scale
                );
            }
            fn line_to(&mut self, x: f32, y: f32) {
                let _ = write!(
                    self.d,
                    "L{:.2} {:.2}",
                    self.ox + f64::from(x) * self.scale,
                    -f64::from(y) * self.scale
                );
            }
            fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
                let _ = write!(
                    self.d,
                    "Q{:.2} {:.2} {:.2} {:.2}",
                    self.ox + f64::from(x1) * self.scale,
                    -f64::from(y1) * self.scale,
                    self.ox + f64::from(x) * self.scale,
                    -f64::from(y) * self.scale
                );
            }
            fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
                let _ = write!(
                    self.d,
                    "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
                    self.ox + f64::from(x1) * self.scale,
                    -f64::from(y1) * self.scale,
                    self.ox + f64::from(x2) * self.scale,
                    -f64::from(y2) * self.scale,
                    self.ox + f64::from(x) * self.scale,
                    -f64::from(y) * self.scale
                );
            }
            fn close(&mut self) {
                self.d.push('Z');
            }
        }
        let mut builder = SvgPathOut {
            d: String::with_capacity(glyphs.len() * 48),
            ox: cursor_x,
            scale,
        };
        for (ch, gid, adv_pt) in glyphs {
            builder.ox = cursor_x;
            if !ch.is_whitespace() && face.outline_glyph(gid, &mut builder).is_none() {
                return false;
            }
            cursor_x += adv_pt;
        }
        if builder.d.is_empty() {
            return true;
        }
        let op_attr = if self.opacity < 0.999 {
            format!(r#" fill-opacity="{:.4}""#, self.opacity)
        } else {
            String::new()
        };
        if rotation != 0 {
            let _ = write!(
                svg,
                r#"<path d="{}" fill="{}"{op_attr} transform="translate({x:.3} {y:.3}) rotate({rotation})"/>"#,
                builder.d, self.color
            );
        } else {
            let _ = write!(
                svg,
                r#"<path d="{}" fill="{}"{op_attr} transform="translate({x:.3} {y:.3})"/>"#,
                builder.d, self.color
            );
        }
        true
    }

    fn apply(&mut self, properties: Node, theme: &Theme) {
        if let Some(size) = properties
            .attribute("sz")
            .and_then(|sz| sz.parse::<u32>().ok())
            .filter(|sz| (100..=400_000).contains(sz))
        {
            self.size = f64::from(size) / 100.0;
        }
        let flag = |name| match properties.attribute(name) {
            Some("1" | "true" | "on") => Some(true),
            Some("0" | "false" | "off") => Some(false),
            _ => None,
        };
        self.bold = flag("b").unwrap_or(self.bold);
        self.italic = flag("i").unwrap_or(self.italic);
        match properties.attribute("cap") {
            Some("all") => self.all_caps = true,
            Some("none") => self.all_caps = false,
            _ => {}
        }
        if let Some(font) = child_ns(properties, A_NS, "latin")
            .and_then(|n| n.attribute("typeface"))
            .filter(|f| !f.is_empty())
        {
            self.family = match font {
                "+mn-lt" => &theme.minor_latin,
                "+mj-lt" => &theme.major_latin,
                _ => font,
            }
            .to_owned();
        }
        if let Some((color, opacity)) = child_ns(properties, A_NS, "solidFill")
            .and_then(|n| resolve_drawing_color_rgba(n, &theme.colors))
        {
            self.color = color;
            self.opacity = opacity;
        }
    }

    fn attributes(&self, svg: &mut String) {
        let weight = if self.bold { "bold" } else { "normal" };
        let style = if self.italic { "italic" } else { "normal" };
        let stack = crate::wmf::svg_font_family_stack_with_defaults(&self.family, &["Calibri", "Arial"]);
        let _ = write!(
            svg,
            r#" font-family="{stack}" font-size="{:.2}" font-weight="{weight}" font-style="{style}" fill="{}""#,
            self.size,
            self.color,
        );
        if self.opacity < 0.999 {
            let _ = write!(svg, r#" fill-opacity="{:.4}""#, self.opacity);
        }
    }
}

fn default_text_properties<'a, 'i>(body: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    let para = child_ns(body, A_NS, "p")?;
    child_ns(child_ns(para, A_NS, "pPr")?, A_NS, "defRPr")
}

struct Run {
    text: String,
    style: TextStyle,
}

pub(super) struct Title {
    paragraphs: Vec<Vec<Run>>,
    size: f64,
    centered: bool,
}

impl Title {
    pub fn read(owner: Node, theme: &Theme) -> Option<Self> {
        let title = child_ns(owner, C_NS, "title")?;
        let size = if is_ns(owner, C_NS, "chart") {
            18.0
        } else {
            10.0
        };
        let base = TextStyle::read(Some(title), theme, size, true);
        let rich = child_ns(title, C_NS, "tx").and_then(|tx| child_ns(tx, C_NS, "rich"));
        let mut centered = rich
            .and_then(|body| child_ns(body, A_NS, "bodyPr"))
            .or_else(|| child_ns(title, C_NS, "txPr").and_then(|tx| child_ns(tx, A_NS, "bodyPr")))
            .is_some_and(|bp| matches!(bp.attribute("anchorCtr"), Some("1" | "true")));
        let mut paragraphs = Vec::new();
        if let Some(body) = rich {
            for para in body.children().filter(|&n| is_ns(n, A_NS, "p")) {
                let mut style = base.clone();
                if let Some(ppr) = child_ns(para, A_NS, "pPr") {
                    if let Some(algn) = ppr.attribute("algn") {
                        centered = algn == "ctr";
                    }
                    if let Some(properties) = child_ns(ppr, A_NS, "defRPr") {
                        style.apply(properties, theme);
                    }
                }
                let mut runs = Vec::new();
                for run in para.children() {
                    if is_ns(run, A_NS, "br") {
                        paragraphs.push(std::mem::take(&mut runs));
                    } else if let Some(text) = child_ns(run, A_NS, "t").and_then(|t| t.text()) {
                        let mut style = style.clone();
                        if let Some(properties) = child_ns(run, A_NS, "rPr") {
                            style.apply(properties, theme);
                        }
                        let text = if style.all_caps {
                            text.to_uppercase()
                        } else {
                            text.to_owned()
                        };
                        runs.push(Run { text, style });
                    }
                }
                paragraphs.push(runs);
            }
        } else if let Some(tx) = child_ns(title, C_NS, "tx") {
            let raw = extract_rich_text(tx);
            let text = if base.all_caps {
                raw.to_uppercase()
            } else {
                raw
            };
            paragraphs.push(vec![Run { text, style: base }]);
        } else if is_ns(owner, C_NS, "chart") {
            // ECMA-376 §21.2.2.210: when <c:title> is present without <c:tx> and the chart has
            // a single named series, Word/Excel displays that series name as the automatic title.
            let mut series_nodes = child_ns(owner, C_NS, "plotArea")
                .into_iter()
                .flat_map(|pa| pa.children())
                .filter(|g| g.tag_name().namespace() == Some(C_NS) && g.tag_name().name().ends_with("Chart"))
                .flat_map(|g| g.children().filter(|s| is_ns(*s, C_NS, "ser")));
            let first_ser = series_nodes.next()?;
            if series_nodes.next().is_some() {
                return None;
            }
            let raw = child_ns(first_ser, C_NS, "tx")
                .map(extract_rich_text)
                .filter(|s| !s.trim().is_empty())?;
            let text = if base.all_caps {
                raw.to_uppercase()
            } else {
                raw
            };
            paragraphs.push(vec![Run { text, style: base }]);
        } else {
            return None;
        }
        let size = paragraphs
            .iter()
            .flatten()
            .filter(|r| !r.text.trim().is_empty())
            .map(|r| r.style.size)
            .reduce(f64::max)?;
        Some(Self {
            paragraphs,
            size,
            centered,
        })
    }

    pub fn size(&self) -> f64 {
        self.size
    }

    fn measured_box(&self, width: f64, limit: usize) -> (usize, f64) {
        let mut count = 0usize;
        let mut max_w = 0.0_f64;
        let min_chars = 12;
        for runs in &self.paragraphs {
            let text: String = runs.iter().map(|r| r.text.as_str()).collect();
            let font_data = runs.first().and_then(|r| r.style.font_data());
            let face = font_data
                .as_deref()
                .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
            let ranges = if width.is_finite() && face.is_some() {
                text_lines_measured(&text, width, self.size, face.as_ref())
            } else {
                let max_chars =
                    ((width / (self.size * 0.56).max(4.0)).floor() as usize).max(min_chars);
                text_lines(&text, max_chars)
            };
            for (line, mut range) in ranges.into_iter().enumerate() {
                if line == 0 {
                    range.start = 0;
                }
                if count == limit {
                    return (count, max_w);
                }
                count += 1;
                let slice = &text[range];
                let lw = font_width(slice, self.size, face.as_ref())
                    .unwrap_or_else(|| slice.chars().count() as f64 * self.size * 0.54);
                max_w = max_w.max(lw);
            }
        }
        (count, max_w)
    }

    fn max_paragraph_width(&self) -> f64 {
        self.paragraphs
            .iter()
            .map(|runs| {
                let text: String = runs.iter().map(|r| r.text.as_str()).collect();
                let font_data = runs.first().and_then(|r| r.style.font_data());
                let face = font_data
                    .as_deref()
                    .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
                font_width(&text, self.size, face.as_ref())
                    .unwrap_or_else(|| text.chars().count() as f64 * self.size * 0.54)
            })
            .fold(0.0, f64::max)
    }

    pub fn axis_lines(&self, width: f64) -> usize {
        if self.axis_fits_single_line(width) {
            self.paragraphs.len().clamp(1, 2)
        } else {
            self.measured_box(width, 2).0.max(1)
        }
    }

    fn axis_fits_single_line(&self, width: f64) -> bool {
        self.paragraphs.iter().all(|runs| {
            let mut advance = 0.0;
            for run in runs {
                let data = run.style.font_data();
                let face = data
                    .as_deref()
                    .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
                let Some(w) = font_width(&run.text, run.style.size, face.as_ref()) else {
                    return false;
                };
                advance += w;
            }
            advance <= width
        })
    }

    pub fn draw_axis(&self, svg: &mut String, mut point: (f64, f64), width: f64, angle: i32) {
        let fits = self.axis_fits_single_line(width);
        let lines = if fits {
            self.paragraphs.len().clamp(1, 2)
        } else {
            self.measured_box(width, 2).0.max(1)
        };
        if lines > 1 {
            let extra = (lines - 1) as f64 * self.size * 1.22;
            if angle == -90 {
                point.0 -= extra;
            } else if angle == 90 {
                point.0 += extra;
            }
        }
        self.draw(
            svg,
            point,
            if fits { f64::INFINITY } else { width },
            "middle",
            angle,
            2,
        );
    }

    pub fn draw(
        &self,
        svg: &mut String,
        point: (f64, f64),
        width: f64,
        anchor: &str,
        rotation: i32,
        limit: usize,
    ) -> f64 {
        let mut baseline = point.1;
        let mut count = 0;
        let min_chars = 12;
        for runs in &self.paragraphs {
            let text: String = runs.iter().map(|r| r.text.as_str()).collect();
            let font_data = runs.first().and_then(|r| r.style.font_data());
            let face = font_data
                .as_deref()
                .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
            let ranges = if width.is_finite() && face.is_some() {
                text_lines_measured(&text, width, self.size, face.as_ref())
            } else {
                let max_chars =
                    ((width / (self.size * 0.56).max(4.0)).floor() as usize).max(min_chars);
                text_lines(&text, max_chars)
            };
            for (line, mut range) in ranges.into_iter().enumerate() {
                if line == 0 {
                    range.start = 0;
                }
                if count == limit {
                    return baseline;
                }
                baseline = point.1 + count as f64 * self.size * 1.22;
                count += 1;
                let (x, y) = (point.0, baseline);
                let _ = write!(
                    svg,
                    r#"<text x="{x:.3}" y="{y:.3}" text-anchor="{anchor}" xml:space="preserve""#
                );
                if rotation != 0 {
                    let _ = write!(
                        svg,
                        r#" transform="rotate({rotation} {:.3} {:.3})""#,
                        point.0, point.1
                    );
                }
                let mut offset = 0;
                let mut spans = runs.iter().filter_map(|r| {
                    let start = range.start.saturating_sub(offset);
                    let end = range.end.saturating_sub(offset).min(r.text.len());
                    offset += r.text.len();
                    (start < end).then(|| (&r.style, &r.text[start..end]))
                });
                let Some((style, first)) = spans.next() else {
                    svg.push_str("/>");
                    continue;
                };
                style.attributes(svg);
                svg.push('>');
                svg.push_str(&xml_escape(first));
                for (properties, text) in spans {
                    if properties == style {
                        svg.push_str(&xml_escape(text));
                    } else {
                        svg.push_str("<tspan");
                        properties.attributes(svg);
                        svg.push('>');
                        svg.push_str(&xml_escape(text));
                        svg.push_str("</tspan>");
                    }
                }
                svg.push_str("</text>");
            }
        }
        baseline
    }
}

pub(super) fn font_width(text: &str, size: f64, face: Option<&ttf_parser::Face>) -> Option<f64> {
    let face = face?;
    let upem = f64::from(face.units_per_em());
    let sum = text.chars().try_fold(0.0, |sum, ch| {
        let w = face.glyph_hor_advance(face.glyph_index(ch)?)?;
        Some(sum + f64::from(w))
    })?;
    Some(sum * size / upem)
}

fn text_lines_measured(
    text: &str,
    max_width: f64,
    size: f64,
    face: Option<&ttf_parser::Face>,
) -> Vec<Range<usize>> {
    let measure = |s: &str| {
        font_width(s, size, face).unwrap_or_else(|| s.chars().count() as f64 * size * 0.54)
    };
    let mut lines = Vec::new();
    let mut start = 0;
    let mut end = 0;
    let mut has_word = false;
    for word in text.split_whitespace() {
        let word_start = text.len() - text[end..].trim_start().len();
        let word_end = word_start + word.len();
        if !has_word {
            start = word_start;
            has_word = true;
        } else if measure(&text[start..word_end]) > max_width {
            lines.push(start..end);
            start = word_start;
        }
        end = word_end;
    }
    if start < end {
        lines.push(start..end);
    }
    lines
}

fn text_lines(text: &str, max_chars: usize) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut end = 0;
    let mut chars = 0;
    for word in text.split_whitespace() {
        let word_start = text.len() - text[end..].trim_start().len();
        let word_chars = word.chars().count();
        let gap = text[end..word_start].chars().count();
        if chars == 0 {
            start = word_start;
            chars = word_chars;
        } else if chars + gap + word_chars > max_chars {
            lines.push(start..end);
            start = word_start;
            chars = word_chars;
        } else {
            chars += gap + word_chars;
        }
        end = word_start + word.len();
    }
    if start < end {
        lines.push(start..end);
    }
    lines
}

/// Draws the chart title and returns the space it needs from the top of the plot frame.
pub(super) fn draw_chart_title(
    svg: &mut String,
    chart: Node,
    theme: &Theme,
    w: f64,
    h: f64,
) -> Option<f64> {
    if c_bool_attr(chart, "autoTitleDeleted", false) {
        return None;
    }
    let node = child_ns(chart, C_NS, "title")?;
    let Some(title) = Title::read(chart, theme) else {
        // ECMA-376: an explicit <c:title> without <c:tx> when autoTitleDeleted="0" and
        // overlay="0" still reserves vertical header space for the default chart title.
        if c_bool_attr(node, "overlay", false) {
            return None;
        }
        let base = TextStyle::read(Some(node), theme, 14.0, true);
        return Some(base.size * 1.45 + 10.5);
    };
    let size = title.size();
    let manual = manual_layout(node).filter(|n| {
        c_val_attr(*n, "xMode") == Some("edge") && c_val_attr(*n, "yMode") == Some("edge")
    });
    let manual_rect = manual.and_then(|n| {
        let (x, y) = (layout_value(n, "x")?, layout_value(n, "y")?);
        let mw = layout_value(n, "w").filter(|v| *v > 0.0 && *v <= 1.0);
        (x >= 0.0 && x < 1.0 && y >= 0.0 && y < 1.0)
            .then_some((x * w + 2.9, y * h + size + 0.9, mw.map(|v| v * w)))
    });
    let limit = ((h * 0.34 / size).floor() as usize).max(1);
    let (position, width, anchor) = match manual_rect {
        Some((px, py, Some(mw))) => {
            let box_w = mw.min((w - px - 2.0).max(1.0)).max(1.0);
            if title.centered {
                ((px + box_w * 0.5, py), box_w, "middle")
            } else {
                ((px, py), box_w, "start")
            }
        }
        Some((px, py, None)) => {
            let right_avail = (w - px - 4.0).max(1.0);
            let needs_wrap = title.max_paragraph_width() > right_avail;
            let avail = if needs_wrap && title.centered && px < w * 0.35 {
                let sym = (w - 2.0 * (px - 2.9)).max(1.0) + 12.0;
                sym.clamp((w * 0.45).min(right_avail), right_avail)
            } else {
                right_avail
            };
            if title.centered {
                let (lines, max_w) = title.measured_box(avail, limit);
                if lines > 1 && max_w > 1.0 {
                    let box_w = max_w.min(avail);
                    ((px + box_w * 0.5, py), avail, "middle")
                } else {
                    ((px, py), avail, "start")
                }
            } else {
                ((px, py), avail, "start")
            }
        }
        None => {
            // Word/Excel auto-placed centered chart titles wrap inside ~80% of the chart width
            // minus default left/right text box insets (~7.2pt total).
            let auto_w = (w * 0.80 - 7.2).min(w - 20.0).max(24.0);
            ((w * 0.5, size * 0.88 + 6.2), auto_w, "middle")
        }
    };
    let last = title.draw(svg, position, width, anchor, 0, limit);
    if c_bool_attr(node, "overlay", false) {
        None
    } else {
        Some(last + if manual_rect.is_some() { 1.5 } else { 5.5 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_chart_text_properties_ignore_indentation() {
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        for (contents, expected) in [("\n  <!-- empty -->\n", false), ("<a:latin typeface='Arial'/>", true)] {
            let xml = format!(r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}">
                <c:txPr><a:p><a:pPr><a:defRPr>{contents}</a:defRPr></a:pPr></a:p></c:txPr>
            </c:chartSpace>"#);
            let doc = roxmltree::Document::parse(&xml).unwrap();
            assert_eq!(TextStyle::chart_label_defaults(doc.root_element(), &theme).is_some(), expected);
        }
    }

    #[test]
    fn radial_gradient_keeps_percentage_stops_and_center() {
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let xml = format!(r#"<c:ser xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:spPr>
            <a:gradFill><a:gsLst>
            <a:gs pos="25%"><a:srgbClr val="003366"/></a:gs>
            <a:gs pos="75000"><a:srgbClr val="ffffff"/></a:gs>
            </a:gsLst><a:path><a:fillToRect l="25%" r="75%" t="60%" b="40000"/></a:path>
            </a:gradFill></c:spPr></c:ser>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let Some(ShapeFill::RadialGradient { cx, cy, stops }) = read_sp_fill(doc.root_element(), &theme)
        else { panic!("expected radial fill") };
        assert_eq!((cx, cy), (0.25, 0.6));
        assert_eq!((stops[0].0, stops[1].0), (0.25, 0.75));
    }

    #[test]
    fn chart_space_paints_an_implicit_border_unless_the_line_is_disabled() {
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let bounds = Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let draw = |props| {
            let xml = format!(
                r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}">{props}</c:chartSpace>"#
            );
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let mut svg = String::new();
            draw_chart_background(&mut svg, Some(doc.root_element()), bounds, &theme);
            svg
        };
        assert!(draw("").contains(r##"stroke="#BFBFBF""##));
        assert!(!draw("<c:spPr><a:ln><a:noFill/></a:ln></c:spPr>").contains("stroke="));
        assert!(draw(r#"<c:spPr><a:ln><a:solidFill><a:srgbClr val="124578"/></a:solidFill></a:ln></c:spPr>"#)
            .contains(r##"stroke="#124578""##));
    }

    #[test]
    fn rounded_dash_dot_keeps_the_authored_pitch_in_curve_and_legend() {
        let xml = format!(
            r#"<c:ser xmlns:c="{C_NS}" xmlns:a="{A_NS}">
              <c:spPr><a:ln w="38100" cap="rnd"><a:prstDash val="dashDot"/></a:ln></c:spPr>
            </c:ser>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let stroke = Stroke::series_line(doc.root_element(), &theme, "#000000").unwrap();
        assert_eq!(stroke.dash, [9.0, 12.0, 0.0, 12.0]);
        let mut svg = String::new();
        stroke.swatch_line(&mut svg, (0.0, 0.0), (25.2, 0.0));
        assert!(svg.contains(r#"stroke-dasharray="9.00000 12.00000 0.00000 12.00000""#));
    }

    #[test]
    fn saved_inner_plot_clamps_overflowing_manual_width_and_height() {
        let xml = format!(
            r#"<c:plotArea xmlns:c="{C_NS}"><c:layout><c:manualLayout>
            <c:layoutTarget val="inner"/><c:xMode val="edge"/><c:yMode val="edge"/>
            <c:x val="0.20"/><c:y val="0.30"/><c:w val="0.94"/><c:h val="0.62"/>
            </c:manualLayout></c:layout></c:plotArea>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let chart = Rect {
            x: 0.0,
            y: 0.0,
            w: 400.0,
            h: 200.0,
        };
        let rect = saved_inner_plot(doc.root_element(), chart)
            .expect("overflowing x+w inner manualLayout must be clamped, not dropped");
        assert!((rect.x - 80.0).abs() < 1e-6);
        assert!((rect.y - 60.0).abs() < 1e-6);
        assert!((rect.w - 320.0).abs() < 1e-6);
        assert!((rect.h - 124.0).abs() < 1e-6);
    }

    #[test]
    fn manual_plot_and_legend_resolve_an_edge_and_a_factor() {
        let xml = format!(
            r#"<c:layout xmlns:c="{C_NS}"><c:manualLayout>
                <c:layoutTarget val="inner"/><c:xMode val="edge"/><c:yMode val="edge"/>
                <c:wMode val="edge"/><c:hMode val="factor"/>
                <c:x val="0.25"/><c:y val="0.125"/><c:w val="0.875"/><c:h val="0.5"/>
            </c:manualLayout></c:layout>"#
        );
        let chart = Rect { x: 10.0, y: 20.0, w: 400.0, h: 200.0 };
        for prefix in ["plotArea", "legend"] {
            let wrapped = format!(r#"<c:{prefix} xmlns:c="{C_NS}">{xml}</c:{prefix}>"#);
            let doc = roxmltree::Document::parse(&wrapped).unwrap();
            let node = doc.root_element();
            let rect = if prefix == "plotArea" {
                saved_inner_plot(node, chart)
            } else {
                saved_manual_box(node, chart)
            }
            .unwrap();
            assert_eq!((rect.x, rect.y, rect.w, rect.h), (110.0, 45.0, 250.0, 100.0));
        }
        let invalid = format!(
            r#"<c:legend xmlns:c="{C_NS}">{}</c:legend>"#,
            xml.replace("0.875", "0.125"),
        );
        let doc = roxmltree::Document::parse(&invalid).unwrap();
        assert!(saved_manual_box(doc.root_element(), chart).is_none());
    }

    #[test]
    fn outer_shadow_ignores_hidden_effects_and_zero_alpha() {
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let hidden_xml = format!(
            r#"<c:ser xmlns:c="{C_NS}" xmlns:a="{A_NS}" xmlns:a14="http://schemas.microsoft.com/office/drawing/2010/main">
            <c:spPr><a:effectLst/><a:extLst><a:ext uri="urn:test"><a14:hiddenEffects><a:effectLst>
            <a:outerShdw blurRad="50800" dist="38100" dir="5400000"><a:srgbClr val="000000"><a:alpha val="50000"/></a:srgbClr></a:outerShdw>
            </a:effectLst></a14:hiddenEffects></a:ext></a:extLst></c:spPr></c:ser>"#
        );
        let doc_h = roxmltree::Document::parse(&hidden_xml).unwrap();
        assert!(OuterShadow::read(doc_h.root_element(), &theme).is_none());

        let zero_xml = format!(
            r#"<c:ser xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:spPr><a:effectLst>
            <a:outerShdw blurRad="50800" dist="38100" dir="5400000"><a:srgbClr val="000000"><a:alpha val="0"/></a:srgbClr></a:outerShdw>
            </a:effectLst></c:spPr></c:ser>"#
        );
        let doc_z = roxmltree::Document::parse(&zero_xml).unwrap();
        assert!(OuterShadow::read(doc_z.root_element(), &theme).is_none());

        let live_xml = format!(
            r#"<c:ser xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:spPr><a:effectLst>
            <a:outerShdw blurRad="57150" dist="19050" dir="5400000"><a:srgbClr val="000000"><a:alpha val="63000"/></a:srgbClr></a:outerShdw>
            </a:effectLst></c:spPr></c:ser>"#
        );
        let doc_l = roxmltree::Document::parse(&live_xml).unwrap();
        let sh = OuterShadow::read(doc_l.root_element(), &theme).unwrap();
        assert!((sh.alpha - 0.63).abs() < 1e-6);
        assert!((sh.dy - 1.5).abs() < 1e-3);
        let mut svg = String::new();
        sh.draw_behind(
            &mut svg,
            Rect { x: 10.0, y: 10.0, w: 30.0, h: 40.0 },
            r##"<rect x="10" y="10" width="30" height="40" fill="#000000"/>"##,
        );
        assert!(svg.contains("<feGaussianBlur") && svg.contains(r#"flood-opacity="0.6300""#));
    }

    #[test]
    fn line_gradient_and_translucent_solid_fill_render_svg_attributes() {
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let ln_xml = format!(
            r#"<c:majorGridlines xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:spPr><a:ln w="9525"><a:gradFill>
            <a:gsLst><a:gs pos="0"><a:srgbClr val="F2F2F2"/></a:gs><a:gs pos="100000"><a:srgbClr val="D9D9D9"><a:alpha val="50000"/></a:srgbClr></a:gs></a:gsLst>
            <a:lin ang="5400000" scaled="0"/></a:gradFill></a:ln></c:spPr></c:majorGridlines>"#
        );
        let doc = roxmltree::Document::parse(&ln_xml).unwrap();
        let st = Stroke::axis(doc.root_element(), &theme).unwrap();
        let mut svg = String::new();
        st.line(&mut svg, (10.0, 20.0), (110.0, 20.0));
        assert!(svg.contains("<linearGradient") && svg.contains(r#"stop-opacity="0.5000""#) && svg.contains(r#"stroke="url(#"#));

        let leg_xml = format!(
            r#"<c:legend xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:spPr><a:solidFill>
            <a:srgbClr val="F2F2F2"><a:alpha val="39000"/></a:srgbClr></a:solidFill></c:spPr></c:legend>"#
        );
        let doc_l = roxmltree::Document::parse(&leg_xml).unwrap();
        let mut svg_l = String::new();
        assert!(draw_shape_background(
            &mut svg_l,
            doc_l.root_element(),
            Rect { x: 0.0, y: 0.0, w: 60.0, h: 30.0 },
            &theme,
            "legendBg",
        ));
        assert!(svg_l.contains(r#"fill-opacity="0.3900""#));
    }

    #[test]
    fn empty_chart_title_reserves_top_height_unless_overlay_or_deleted() {
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let make = |inner: &str| {
            let xml = format!(r#"<c:chart xmlns:c="{C_NS}" xmlns:a="{A_NS}">{inner}</c:chart>"#);
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let mut svg = String::new();
            draw_chart_title(&mut svg, doc.root_element(), &theme, 300.0, 140.0)
        };
        let reserved = make(r#"<c:title><c:overlay val="0"/></c:title><c:autoTitleDeleted val="0"/>"#);
        assert!(reserved.is_some_and(|h| h > 20.0));
        assert!(make(r#"<c:title><c:overlay val="1"/></c:title><c:autoTitleDeleted val="0"/>"#).is_none());
        assert!(make(r#"<c:title><c:overlay val="0"/></c:title><c:autoTitleDeleted val="1"/>"#).is_none());
    }
}
