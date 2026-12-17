//! Paint and effects in a saved DrawingML diagram.
use super::{A_NS, Box2, EMU, child_ns, is_ns, number, rotation_values};
use crate::styles::Theme;
use crate::xml_util::{drawing_percentage, hsl_to_rgb, preset_color_hex, rgb_to_hsl};
use std::collections::HashMap;
use roxmltree::Node;
use std::fmt::Write;

#[derive(Clone, Copy)]
pub(super) struct Color {
    rgb: [f64; 3],
    pub alpha: f64,
}

impl Color {
    pub const BLACK: Self = Self {
        rgb: [0.0; 3],
        alpha: 1.0,
    };

    pub fn from_hex(value: &str) -> Option<Self> {
        let value = value.trim_start_matches('#');
        if value.len() != 6 {
            return None;
        }
        let rgb = u32::from_str_radix(value, 16).ok()?;
        Some(Self {
            rgb: [16, 8, 0].map(|shift| f64::from((rgb >> shift) & 255) / 255.0),
            alpha: 1.0,
        })
    }

    pub fn hex(self) -> String {
        let [r, g, b] = self.rgb.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        format!("#{r:02X}{g:02X}{b:02X}")
    }

    pub fn luminance(self) -> f64 {
        0.2126 * self.rgb[0] + 0.7152 * self.rgb[1] + 0.0722 * self.rgb[2]
    }

    fn transformed(mut self, node: Node) -> Self {
        for transform in node
            .children()
            .filter(|n| n.tag_name().namespace() == Some(A_NS))
        {
            let name = transform.tag_name().name();
            // Hue angles are in 1/60000 degrees. Proportions can be either
            // integer thousandths of a percent or explicit percentages.
            let value = match name {
                "hue" | "hueOff" => number(transform, "val").map(|angle| angle / 21_600_000.0),
                "inv" | "gamma" | "invGamma" | "gray" | "comp" => Some(0.0),
                _ => transform.attribute("val").and_then(drawing_percentage),
            };
            let Some(value) = value else { continue };
            match name {
                "alpha" => self.alpha = value,
                "alphaMod" => self.alpha *= value,
                "alphaOff" => self.alpha += value,
                "shade" => self = self.tint(value, false),
                "tint" => self = self.tint(value, true),
                "inv" => self.rgb = self.rgb.map(|c| 1.0 - c),
                "gamma" => self.rgb = self.rgb.map(linear_to_srgb),
                "invGamma" => self.rgb = self.rgb.map(srgb_to_linear),
                "gray" => {
                    let [r, g, b] = self.rgb;
                    self.rgb = [r * 0.22 + g * 0.72 + b * 0.06; 3];
                }
                "hue" | "hueMod" | "hueOff" | "comp" | "sat" | "satMod" | "satOff" | "lum"
                | "lumMod" | "lumOff" => {
                    let (mut h, mut s, mut l) = rgb_to_hsl(self.rgb);
                    match name {
                        "hue" => h = value,
                        "hueMod" => h *= value,
                        "hueOff" => h += value,
                        "comp" => h += 0.5,
                        "sat" => s = value,
                        "satMod" => s *= value,
                        "satOff" => s += value,
                        "lum" => l = value,
                        "lumMod" => l *= value,
                        "lumOff" => l += value,
                        _ => {}
                    }
                    self.rgb = hsl_to_rgb(h, s, l);
                }
                "red" | "green" | "blue" => self.rgb[channel(name)] = value,
                "redMod" | "greenMod" | "blueMod" => self.rgb[channel(name)] *= value,
                "redOff" | "greenOff" | "blueOff" => self.rgb[channel(name)] += value,
                _ => {}
            }
            self.alpha = self.alpha.clamp(0.0, 1.0);
            self.rgb = self.rgb.map(|c| c.clamp(0.0, 1.0));
        }
        self
    }

    fn tint(self, factor: f64, lighter: bool) -> Self {
        let mut tinted = self;
        let factor = factor.clamp(0.0, 1.0);
        tinted.rgb = self.rgb.map(|c| {
            linear_to_srgb(srgb_to_linear(c) * factor + if lighter { 1.0 - factor } else { 0.0 })
        });
        tinted
    }
}

fn channel(name: &str) -> usize {
    if name.starts_with("red") {
        0
    } else if name.starts_with("green") {
        1
    } else {
        2
    }
}

fn linear_to_srgb(c: f64) -> f64 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn color(node: Node, theme: &Theme, placeholder: Option<Color>) -> Option<Color> {
    node.children()
        .find_map(|c| color_value(c, theme, placeholder))
}

pub(super) fn color_value(c: Node, theme: &Theme, placeholder: Option<Color>) -> Option<Color> {
    palette_color(c, &theme.colors, placeholder)
}

pub(super) fn palette_color(
    c: Node,
    colors: &HashMap<String, String>,
    placeholder: Option<Color>,
) -> Option<Color> {
    if c.tag_name().namespace() != Some(A_NS) {
        return None;
    }
    let v = || c.attribute("val");
    let raw = match c.tag_name().name() {
        "srgbClr" => Color::from_hex(v()?)?,
        "sysClr" => Color::from_hex(c.attribute("lastClr")?)?,
        "prstClr" => Color::from_hex(preset_color_hex(v()?)?)?,
        "schemeClr" => match v()? {
            "phClr" => placeholder?,
            name => {
                let hex = match name {
                    "tx1" => colors.get("text1").or_else(|| colors.get("dk1")),
                    "tx2" => colors.get("text2").or_else(|| colors.get("dk2")),
                    "bg1" => colors.get("background1").or_else(|| colors.get("lt1")),
                    "bg2" => colors.get("background2").or_else(|| colors.get("lt2")),
                    _ => None,
                }.or_else(|| colors.get(name))?;
                Color::from_hex(hex)?
            }
        },
        "scrgbClr" => {
            let linear = |k| drawing_percentage(c.attribute(k)?).map(|v| linear_to_srgb(v.clamp(0.0, 1.0)));
            Color {
                rgb: [linear("r")?, linear("g")?, linear("b")?],
                alpha: 1.0,
            }
        }
        "hslClr" => Color {
            rgb: hsl_to_rgb(
                number(c, "hue")? / 21_600_000.0,
                drawing_percentage(c.attribute("sat")?)?,
                drawing_percentage(c.attribute("lum")?)?,
            ),
            alpha: 1.0,
        },
        _ => return None,
    };
    Some(raw.transformed(c))
}

pub(super) fn paint_child<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    node.children().find(|n| {
        n.tag_name().namespace() == Some(A_NS)
            && matches!(
                n.tag_name().name(),
                "noFill" | "solidFill" | "gradFill" | "blipFill" | "pattFill" | "grpFill"
            )
    })
}

#[derive(Clone)]
pub(super) enum Fill {
    None,
    Solid(Color),
    Gradient(usize),
    Pattern(usize),
}

impl Fill {
    pub fn css(&self) -> String {
        match self {
            Self::None => "none".to_owned(),
            Self::Solid(c) => c.hex(),
            Self::Gradient(id) | Self::Pattern(id) => format!("url(#paint{id})"),
        }
    }

    pub fn attr(&self, name: &str) -> String {
        let css = self.css();
        match self {
            Self::Solid(c) if c.alpha < 1.0 => {
                format!(r#"{name}="{css}" {name}-opacity="{:.6}""#, c.alpha)
            }
            _ => format!(r#"{name}="{css}""#),
        }
    }

    pub fn path_variant(&self, variant: Option<&str>) -> Self {
        match (self, variant) {
            (_, Some("none")) => Self::None,
            (Self::Solid(color), Some("lighten")) => Self::Solid(color.tint(0.6, true)),
            (Self::Solid(color), Some("lightenLess")) => Self::Solid(color.tint(0.8, true)),
            (Self::Solid(color), Some("darken")) => Self::Solid(color.tint(0.6, false)),
            (Self::Solid(color), Some("darkenLess")) => Self::Solid(color.tint(0.8, false)),
            _ => self.clone(),
        }
    }
}

pub(super) struct Outline {
    pub fill: Fill,
    pub width: f64,
    pub extra: String,
}

impl Outline {
    pub fn svg(&self) -> String {
        let width = self.width;
        format!(
            r#"{} stroke-width="{width:.4}"{}"#,
            self.fill.attr("stroke"),
            self.extra
        )
    }
}

pub(super) struct Styles<'a, 'input> {
    theme: &'a Theme,
    format: Option<Node<'a, 'input>>,
    pub defs: String,
    next_id: usize,
}

impl<'a, 'input> Styles<'a, 'input> {
    pub fn new(theme: &'a Theme, format: Option<Node<'a, 'input>>) -> Self {
        Self {
            theme,
            format,
            defs: String::new(),
            next_id: 0,
        }
    }

    pub(super) fn id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id
    }

    fn theme_slot(&self, reference: Node, list: &str) -> Option<Node<'a, 'input>> {
        let index = reference.attribute("idx")?.parse::<usize>().ok()?;
        let (list, index) = match (list, index) {
            ("fillStyleLst", 1001..) => ("bgFillStyleLst", index - 1000),
            (_, 0 | 1000) => return None,
            _ => (list, index),
        };
        child_ns(self.format?, A_NS, list)?
            .children()
            .filter(|n| n.tag_name().namespace() == Some(A_NS))
            .nth(index - 1)
    }

    fn gradient(&mut self, fill: Node, placeholder: Option<Color>, b: Box2, xfrm: Node) -> Fill {
        let mut stops: Vec<_> = child_ns(fill, A_NS, "gsLst")
            .into_iter()
            .flat_map(|stops| stops.children().filter(|n| is_ns(*n, A_NS, "gs")))
            .filter_map(|n| {
                Some((
                    (number(n, "pos")? / 100_000.0).clamp(0.0, 1.0),
                    color(n, self.theme, placeholder)?,
                ))
            })
            .collect();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        let Some(&(_, first)) = stops.first() else {
            return Fill::None;
        };
        if stops.len() == 1 || b.w == 0.0 || b.h == 0.0 {
            return Fill::Solid(first);
        }

        let id = self.id();
        let (rotate, flip_h, flip_v) = rotation_values(xfrm);
        let fixed = matches!(fill.attribute("rotWithShape"), Some("0" | "false"));
        let (cx, cy) = b.center();
        let transform = if fixed {
            format!(
                r#" gradientTransform="translate({cx:.4} {cy:.4}) scale({flip_h} {flip_v}) rotate({rotate:.4}) translate({:.4} {:.4})""#,
                -cx, -cy
            )
        } else {
            String::new()
        };
        let region =
            |node: Option<Node>, key| node.and_then(|n| number(n, key)).unwrap_or(0.0) / 100_000.0;
        let tile = child_ns(fill, A_NS, "tileRect");
        let frame = Box2 {
            x: b.x + b.w * region(tile, "l"),
            y: b.y + b.h * region(tile, "t"),
            w: b.w * (1.0 - region(tile, "l") - region(tile, "r")),
            h: b.h * (1.0 - region(tile, "t") - region(tile, "b")),
        };
        let tag = if let Some(path) = child_ns(fill, A_NS, "path") {
            let target = child_ns(path, A_NS, "fillToRect");
            let coordinate = |lo, hi| {
                let read =
                    |key| target.and_then(|n| number(n, key)).unwrap_or(50_000.0) / 100_000.0;
                (1.0 + read(lo) - read(hi)) / 2.0
            };
            let cx = frame.x + frame.w * coordinate("l", "r");
            let cy = frame.y + frame.h * coordinate("t", "b");
            let radius = [
                (frame.x, frame.y),
                (frame.x + frame.w, frame.y),
                (frame.x, frame.y + frame.h),
                (frame.x + frame.w, frame.y + frame.h),
            ]
            .into_iter()
            .map(|(x, y)| (x - cx).hypot(y - cy))
            .fold(0.0, f64::max);
            // DrawingML path gradients run from the boundary toward the focal rectangle.
            for (pos, _) in &mut stops {
                *pos = 1.0 - *pos;
            }
            stops.reverse();
            let _ = write!(
                self.defs,
                r#"<radialGradient id="paint{id}" gradientUnits="userSpaceOnUse" cx="{cx:.4}" cy="{cy:.4}" r="{radius:.4}"{transform}>"#
            );
            "radialGradient"
        } else {
            let linear = child_ns(fill, A_NS, "lin");
            let angle = linear.and_then(|n| number(n, "ang")).unwrap_or(0.0) / 60_000.0;
            let (sin, cos) = angle.to_radians().sin_cos();
            let (dx, dy) =
                if linear.is_some_and(|n| matches!(n.attribute("scaled"), Some("1" | "true"))) {
                    (cos / frame.w.max(0.001), sin / frame.h.max(0.001))
                } else {
                    (cos, sin)
                };
            let length = dx.hypot(dy);
            let (dx, dy) = (dx / length, dy / length);
            let half = (dx.abs() * frame.w + dy.abs() * frame.h) / 2.0;
            let (cx, cy) = frame.center();
            let (x1, y1, x2, y2) = (
                cx - dx * half,
                cy - dy * half,
                cx + dx * half,
                cy + dy * half,
            );
            let _ = write!(
                self.defs,
                r#"<linearGradient id="paint{id}" gradientUnits="userSpaceOnUse" x1="{x1:.4}" y1="{y1:.4}" x2="{x2:.4}" y2="{y2:.4}"{transform}>"#
            );
            "linearGradient"
        };
        for (offset, c) in stops {
            let _ = write!(
                self.defs,
                r#"<stop offset="{offset:.6}" stop-color="{}" stop-opacity="{:.6}"/>"#,
                c.hex(),
                c.alpha
            );
        }
        let _ = write!(self.defs, "</{tag}>");
        Fill::Gradient(id)
    }

    fn pattern(&mut self, fill: Node, placeholder: Option<Color>) -> Fill {
        let fg = child_ns(fill, A_NS, "fgClr").and_then(|c| color(c, self.theme, placeholder));
        let bg = child_ns(fill, A_NS, "bgClr").and_then(|c| color(c, self.theme, placeholder));
        if fg.is_none() && bg.is_none() {
            return Fill::None;
        }
        let fg = fg.unwrap_or(Color::BLACK);
        let bg = bg.unwrap_or(Color {
            rgb: [1.0, 1.0, 1.0],
            alpha: 1.0,
        });
        let preset = fill.attribute("prst").unwrap_or("pct50");
        let id = self.id();
        let pat_id = format!("paint{id}");
        crate::xml_util::write_svg_pattern_def(
            &mut self.defs,
            &pat_id,
            preset,
            &fg.hex(),
            fg.alpha,
            &bg.hex(),
            bg.alpha,
        );
        Fill::Pattern(id)
    }

    fn from_fill(&mut self, fill: Node, placeholder: Option<Color>, b: Box2, xfrm: Node) -> Fill {
        match fill.tag_name().name() {
            "solidFill" => color(fill, self.theme, placeholder).map_or(Fill::None, Fill::Solid),
            "gradFill" => self.gradient(fill, placeholder, b, xfrm),
            "pattFill" => self.pattern(fill, placeholder),
            _ => Fill::None,
        }
    }

    pub fn background(&mut self, bg: Node, b: Box2) -> Fill {
        let Some(fill) = paint_child(bg) else {
            return Fill::None;
        };
        self.from_fill(fill, None, b, bg)
    }

    pub fn fill(&mut self, sp: Node, reference: Option<Node>, b: Box2, xfrm: Node) -> Fill {
        if let Some(fill) = paint_child(sp) {
            return self.from_fill(fill, None, b, xfrm);
        }
        let placeholder = reference.and_then(|n| color(n, self.theme, None));
        if let Some(fill) = reference.and_then(|n| self.theme_slot(n, "fillStyleLst")) {
            return self.from_fill(fill, placeholder, b, xfrm);
        }
        match reference.and_then(|n| n.attribute("idx")) {
            Some("0" | "1000") | None => Fill::None,
            _ => placeholder.map_or(Fill::None, Fill::Solid),
        }
    }

    pub fn outline(
        &mut self,
        line: Option<Node>,
        reference: Option<Node>,
        b: Box2,
        xfrm: Node,
    ) -> Outline {
        let placeholder = reference.and_then(|n| color(n, self.theme, None));
        let base = reference.and_then(|n| self.theme_slot(n, "lnStyleLst"));
        let width = line
            .and_then(|n| number(n, "w"))
            .or_else(|| base.and_then(|n| number(n, "w")))
            .map_or(0.75, |v| v.max(0.0) / EMU);
        let fill_node = line
            .and_then(paint_child)
            .or_else(|| base.and_then(paint_child));
        let fill = if width <= f64::EPSILON {
            Fill::None
        } else if let Some(node) = fill_node {
            self.from_fill(node, placeholder, b, xfrm)
        } else if reference.is_some_and(|n| !matches!(n.attribute("idx"), Some("0" | "1000"))) {
            placeholder.map_or(Fill::None, Fill::Solid)
        } else {
            Fill::None
        };
        let pick = |key| {
            line.and_then(|n| child_ns(n, A_NS, key))
                .or_else(|| base.and_then(|n| child_ns(n, A_NS, key)))
        };
        let cap = line
            .and_then(|n| n.attribute("cap"))
            .or_else(|| base.and_then(|n| n.attribute("cap")));
        let cap = match cap {
            Some("rnd") => "round",
            Some("sq") => "square",
            _ => "butt",
        };
        let miter = pick("miter");
        let join = if pick("round").is_some() {
            "round"
        } else if pick("bevel").is_some() {
            "bevel"
        } else if miter.is_some() {
            "miter"
        } else {
            "round"
        };
        let miter = miter.and_then(|n| number(n, "lim")).unwrap_or(800_000.0) / 100_000.0;
        let mut extra = format!(
            r#" stroke-linecap="{cap}" stroke-linejoin="{join}" stroke-miterlimit="{miter:.4}""#
        );
        let preset = match pick("prstDash").and_then(|n| n.attribute("val")) {
            Some("dot") => &[1.0, 3.0][..],
            Some("dash") => &[4.0, 3.0],
            Some("dashDot") => &[4.0, 3.0, 1.0, 3.0],
            Some("lgDash") => &[8.0, 3.0],
            Some("lgDashDot") => &[8.0, 3.0, 1.0, 3.0],
            Some("lgDashDotDot") => &[8.0, 3.0, 1.0, 3.0, 1.0, 3.0],
            Some("sysDash") => &[3.0, 1.0],
            Some("sysDot") => &[1.0, 1.0],
            Some("sysDashDot") => &[3.0, 1.0, 1.0, 1.0],
            Some("sysDashDotDot") => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
            _ => &[],
        };
        let dash: Vec<_> = if let Some(custom) = pick("custDash") {
            custom
                .children()
                .filter(|n| is_ns(*n, A_NS, "ds"))
                .filter_map(|n| Some([number(n, "d")? / 100_000.0, number(n, "sp")? / 100_000.0]))
                .flatten()
                .collect()
        } else {
            preset.to_vec()
        };
        if !dash.is_empty() && width > 0.0 {
            let lengths = dash
                .iter()
                .map(|v| format!("{:.4}", (v * width).max(0.0)))
                .collect::<Vec<_>>()
                .join(" ");
            let _ = write!(extra, r#" stroke-dasharray="{lengths}""#);
        }
        Outline { fill, width, extra }
    }

    pub fn effects(
        &mut self,
        out: &mut String,
        sp: Node,
        reference: Option<Node>,
        bounds: Box2,
        xfrm: Node,
        weight: f64,
        shape: &str,
    ) {
        let placeholder = reference.and_then(|n| color(n, self.theme, None));
        let list = child_ns(sp, A_NS, "effectLst").or_else(|| {
            child_ns(
                reference.and_then(|n| self.theme_slot(n, "effectStyleLst"))?,
                A_NS,
                "effectLst",
            )
        });
        if let Some(effect) = list.and_then(|l| child_ns(l, A_NS, "outerShdw")) {
            self.shadow(out, effect, placeholder, bounds, xfrm, weight, shape, false);
        }
        out.push_str(shape);
        if let Some(effect) = list.and_then(|l| child_ns(l, A_NS, "innerShdw")) {
            self.shadow(out, effect, placeholder, bounds, xfrm, weight, shape, true);
        }
    }

    fn shadow(
        &mut self,
        out: &mut String,
        effect: Node,
        placeholder: Option<Color>,
        b: Box2,
        xfrm: Node,
        weight: f64,
        shape: &str,
        inner: bool,
    ) {
        let c = color(effect, self.theme, placeholder).unwrap_or(Color::BLACK);
        if c.alpha == 0.0 || shape.is_empty() {
            return;
        }
        let dist = number(effect, "dist").unwrap_or(0.0) / EMU;
        let angle = (number(effect, "dir").unwrap_or(0.0) / 60_000.0).to_radians();
        let (mut dx, mut dy) = (dist * angle.cos(), dist * angle.sin());
        if !inner && matches!(effect.attribute("rotWithShape"), Some("0" | "false")) {
            let (angle, h, v) = rotation_values(xfrm);
            let (sin, cos) = angle.to_radians().sin_cos();
            (dx, dy) = (
                (dx * cos + dy * sin) * f64::from(h),
                (-dx * sin + dy * cos) * f64::from(v),
            );
        }
        let blur = number(effect, "blurRad").unwrap_or(0.0).max(0.0) / EMU;
        let sigma = blur / 2.0;
        let id = self.id();
        let pad = sigma * 4.0 + dx.abs().max(dy.abs()) + weight + 1.0;
        let _ = write!(
            self.defs,
            r#"<filter id="effect{id}" filterUnits="userSpaceOnUse" x="{:.4}" y="{:.4}" width="{:.4}" height="{:.4}" color-interpolation-filters="sRGB"><feGaussianBlur in="SourceAlpha" stdDeviation="{sigma:.4}" result="blur"/><feOffset in="blur" dx="{dx:.4}" dy="{dy:.4}" result="offset"/>"#,
            b.x - pad,
            b.y - pad,
            b.w + 2.0 * pad,
            b.h + 2.0 * pad
        );
        let mask = if inner {
            self.defs.push_str(
                r#"<feComposite in="SourceAlpha" in2="offset" operator="out" result="inside"/>"#,
            );
            "inside"
        } else {
            "offset"
        };
        let _ = write!(
            self.defs,
            r#"<feFlood flood-color="{}" flood-opacity="{:.6}" result="color"/><feComposite in="color" in2="{mask}" operator="in"/></filter>"#,
            c.hex(),
            c.alpha
        );
        let _ = write!(out, r#"<g filter="url(#effect{id})">{shape}</g>"#);
    }
}
