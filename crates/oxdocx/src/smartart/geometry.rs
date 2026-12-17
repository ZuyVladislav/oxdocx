//! Paths from saved DrawingML geometry.
use super::paint::{Fill, Outline};
use super::{A_NS, Box2, EMU, child_ns, is_ns, number};
use roxmltree::Node;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fmt::Write;

const FULL_CIRCLE: f64 = 21_600_000.0;

/// Intersects a ray at a DrawingML angle with a centered ellipse.
pub(super) fn ellipse_point((rx, ry): (f64, f64), angle: f64) -> (f64, f64) {
    let (sin, cos) = angle.sin_cos();
    let eccentric = (sin * rx).atan2(cos * ry);
    (rx * eccentric.cos(), ry * eccentric.sin())
}

struct Guides<'a> {
    w: f64,
    h: f64,
    values: HashMap<&'a str, f64>,
}

impl<'a> Guides<'a> {
    fn read(geometry: Node<'a, 'a>, w: f64, h: f64) -> Self {
        let mut guides = Self {
            w,
            h,
            values: HashMap::new(),
        };
        for list in ["avLst", "gdLst"] {
            for guide in child_ns(geometry, A_NS, list)
                .into_iter()
                .flat_map(|n| n.children().filter(|n| is_ns(*n, A_NS, "gd")))
            {
                if let Some((name, value)) = guide.attribute("name").zip(
                    guide
                        .attribute("fmla")
                        .and_then(|formula| guides.evaluate(formula)),
                ) {
                    guides.values.insert(name, value);
                }
            }
        }
        guides
    }

    fn get(&self, key: &str) -> Option<f64> {
        if let Ok(number) = key.parse::<f64>() {
            return number.is_finite().then_some(number);
        }
        if let Some(&value) = self.values.get(key) {
            return Some(value);
        }
        let Self { w, h, .. } = *self;
        match key {
            "l" | "t" => Some(0.0),
            "w" | "r" => Some(w),
            "h" | "b" => Some(h),
            "hc" => Some(w / 2.0),
            "vc" => Some(h / 2.0),
            "ss" => Some(w.min(h)),
            "ls" => Some(w.max(h)),
            _ => {
                let ratio = |prefix| {
                    key.strip_prefix(prefix)?
                        .parse::<u32>()
                        .ok()
                        .filter(|n| *n > 0)
                        .map(f64::from)
                };
                if let Some(divisor) = ratio("wd") {
                    Some(w / divisor)
                } else if let Some(divisor) = ratio("hd") {
                    Some(h / divisor)
                } else if let Some(divisor) = ratio("ssd") {
                    Some(w.min(h) / divisor)
                } else {
                    let (multiple, divisor) = key.split_once("cd")?;
                    let multiple = if multiple.is_empty() {
                        1.0
                    } else {
                        multiple.parse::<u32>().ok().map(f64::from)?
                    };
                    let divisor = divisor.parse::<u32>().ok().map(f64::from)?;
                    (divisor > 0.0).then_some(FULL_CIRCLE * multiple / divisor)
                }
            }
        }
    }

    fn evaluate(&self, formula: &str) -> Option<f64> {
        let mut args = formula.split_ascii_whitespace();
        let op = args.next()?;
        let mut next = || self.get(args.next()?);
        let x = next()?;
        let radians = |angle: f64| angle * TAU / FULL_CIRCLE;
        let value = match op {
            "val" => x,
            "*/" => x * next()? / next()?,
            "+-" => x + next()? - next()?,
            "+/" => (x + next()?) / next()?,
            "?:" => {
                let (yes, no) = (next()?, next()?);
                if x > 0.0 { yes } else { no }
            }
            "abs" => x.abs(),
            "at2" => next()?.atan2(x) * FULL_CIRCLE / TAU,
            "cat2" => {
                let (y, z) = (next()?, next()?);
                x * z.atan2(y).cos()
            }
            "sat2" => {
                let (y, z) = (next()?, next()?);
                x * z.atan2(y).sin()
            }
            "cos" => x * radians(next()?).cos(),
            "sin" => x * radians(next()?).sin(),
            "tan" => x * radians(next()?).tan(),
            "max" => x.max(next()?),
            "min" => x.min(next()?),
            "mod" => x.hypot(next()?).hypot(next()?),
            "pin" => {
                let (value, max) = (next()?, next()?);
                if value < x { x } else { value.min(max) }
            }
            "sqrt" => x.sqrt(),
            _ => return None,
        };
        value.is_finite().then_some(value)
    }
}

pub(super) fn custom(
    svg: &mut String,
    geometry: Node,
    b: Box2,
    fill: &Fill,
    line: &Outline,
) -> bool {
    let Some(paths) = child_ns(geometry, A_NS, "pathLst") else {
        return false;
    };
    let mut drawn = false;
    for path in paths.children().filter(|n| is_ns(*n, A_NS, "path")) {
        let w = number(path, "w")
            .filter(|v| *v > 0.0)
            .unwrap_or((b.w * EMU).max(1.0));
        let h = number(path, "h")
            .filter(|v| *v > 0.0)
            .unwrap_or((b.h * EMU).max(1.0));
        let guides = Guides::read(geometry, w, h);
        let map = |(x, y)| (b.x + x / w * b.w, b.y + y / h * b.h);
        let attr = |node: Node, key| guides.get(node.attribute(key)?);
        let mut d = String::new();
        let mut first = (0.0, 0.0);
        let mut at = first;
        for cmd in path
            .children()
            .filter(|n| n.tag_name().namespace() == Some(A_NS))
        {
            let points: Vec<_> = cmd
                .children()
                .filter(|n| is_ns(*n, A_NS, "pt"))
                .filter_map(|n| Some((attr(n, "x")?, attr(n, "y")?)))
                .collect();
            match (cmd.tag_name().name(), points.as_slice()) {
                ("moveTo" | "lnTo", &[p]) => {
                    at = p;
                    let op = if is_ns(cmd, A_NS, "moveTo") {
                        first = p;
                        'M'
                    } else {
                        'L'
                    };
                    let (x, y) = map(p);
                    let _ = write!(d, "{op} {x:.4} {y:.4} ");
                }
                ("quadBezTo", &[a, p]) => {
                    at = p;
                    let (ax, ay) = map(a);
                    let (x, y) = map(p);
                    let _ = write!(d, "Q {ax:.4} {ay:.4} {x:.4} {y:.4} ");
                }
                ("cubicBezTo", &[a, c, p]) => {
                    at = p;
                    let (ax, ay) = map(a);
                    let (cx, cy) = map(c);
                    let (x, y) = map(p);
                    let _ = write!(d, "C {ax:.4} {ay:.4} {cx:.4} {cy:.4} {x:.4} {y:.4} ");
                }
                ("arcTo", _) => {
                    let Some((rx, ry, start, sweep)) = attr(cmd, "wR")
                        .zip(attr(cmd, "hR"))
                        .zip(attr(cmd, "stAng"))
                        .zip(attr(cmd, "swAng"))
                        .map(|(((a, b), c), d)| (a, b, c, d))
                    else {
                        continue;
                    };
                    if rx <= 0.0 || ry <= 0.0 || sweep == 0.0 {
                        continue;
                    }
                    let start = start / FULL_CIRCLE * TAU;
                    let sweep = (sweep / FULL_CIRCLE * TAU).clamp(-TAU, TAU);
                    // DrawingML angles are measured from the center along a ray.
                    let point = |angle| ellipse_point((rx, ry), angle);
                    let (ox, oy) = point(start);
                    let center = (at.0 - ox, at.1 - oy);
                    let count = (sweep.abs() / (TAU * 0.25)).ceil() as u32;
                    let clockwise = u8::from(sweep > 0.0);
                    let (sx, sy) = (rx / w * b.w, ry / h * b.h);
                    for i in 1..=count {
                        let angle = start + sweep * f64::from(i) / f64::from(count);
                        let (px, py) = point(angle);
                        at = (center.0 + px, center.1 + py);
                        let (x, y) = map(at);
                        let _ = write!(d, "A {sx:.4} {sy:.4} 0 0 {clockwise} {x:.4} {y:.4} ");
                    }
                }
                ("close", _) => {
                    d.push_str("Z ");
                    at = first;
                }
                _ => {}
            }
        }
        if d.is_empty() {
            continue;
        }
        let fill = fill.path_variant(path.attribute("fill")).attr("fill");
        let stroke = if matches!(path.attribute("stroke"), Some("0" | "false")) {
            r#"stroke="none""#.to_owned()
        } else {
            line.svg()
        };
        let _ = write!(svg, r#"<path d="{}" {fill} {stroke}/>"#, d.trim_end());
        drawn = true;
    }
    drawn
}
