//! Fit a shaped run to the straight WordArt text path.
use crate::metrics::find_font_file_or_open;
use rustybuzz::{Face, Feature, UnicodeBuffer};
use std::fmt::Write;
use ttf_parser::{GlyphId, OutlineBuilder, Tag};

#[derive(Default)]
struct Path {
    svg: String,
    points: Vec<(f64, f64)>,
    cur: (f64, f64),
}

impl OutlineBuilder for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        let _ = write!(self.svg, "M{x} {y}");
        let p = (f64::from(x), f64::from(y));
        self.points.push(p);
        self.cur = p;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let _ = write!(self.svg, "L{x} {y}");
        let p = (f64::from(x), f64::from(y));
        self.points.push(p);
        self.cur = p;
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let _ = write!(self.svg, "Q{x1} {y1} {x} {y}");
        let (x0, y0) = self.cur;
        let (cx, cy) = (f64::from(x1), f64::from(y1));
        let (px, py) = (f64::from(x), f64::from(y));
        for t in [0.25_f64, 0.5, 0.75] {
            let u = 1.0 - t;
            self.points.push((
                u * u * x0 + 2.0 * u * t * cx + t * t * px,
                u * u * y0 + 2.0 * u * t * cy + t * t * py,
            ));
        }
        self.points.push((px, py));
        self.cur = (px, py);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let _ = write!(self.svg, "C{x1} {y1} {x2} {y2} {x} {y}");
        let (x0, y0) = self.cur;
        let (c1x, c1y) = (f64::from(x1), f64::from(y1));
        let (c2x, c2y) = (f64::from(x2), f64::from(y2));
        let (px, py) = (f64::from(x), f64::from(y));
        for t in [0.25_f64, 0.5, 0.75] {
            let u = 1.0 - t;
            self.points.push((
                u * u * u * x0
                    + 3.0 * u * u * t * c1x
                    + 3.0 * u * t * t * c2x
                    + t * t * t * px,
                u * u * u * y0
                    + 3.0 * u * u * t * c1y
                    + 3.0 * u * t * t * c2y
                    + t * t * t * py,
            ));
        }
        self.points.push((px, py));
        self.cur = (px, py);
    }

    fn close(&mut self) {
        self.svg.push('Z');
    }
}

pub(crate) fn svg(
    text: &str,
    family: &str,
    color: &str,
    alpha: f64,
    width: f64,
    height: f64,
    angle: f64,
) -> Option<(String, f64, f64)> {
    svg_styled(text, family, color, alpha, width, height, angle, false, false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn svg_styled(
    text: &str,
    family: &str,
    color: &str,
    alpha: f64,
    width: f64,
    height: f64,
    angle: f64,
    bold: bool,
    italic: bool,
) -> Option<(String, f64, f64)> {
    // Limit the vector path to the short text a watermark is designed to carry.
    if text.len() > 4096 {
        return None;
    }
    let (file, _) = find_font_file_or_open(&family.to_ascii_lowercase(), bold, italic)?;
    let font = std::fs::read(file).ok()?;
    let face = Face::from_slice(&font, 0)?;
    let mut input = UnicodeBuffer::new();
    input.push_str(text);
    input.guess_segment_properties();
    let kern = Feature::new(Tag::from_bytes(b"kern"), 0, ..);
    let glyphs = rustybuzz::shape(&face, &[kern], input);
    let (mut advance, mut y) = (0.0_f64, 0.0_f64);
    let (mut left, mut bottom, mut top) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY);
    let mut outline_points: Vec<(f64, f64)> = Vec::new();
    let mut content = String::new();
    for (glyph, position) in glyphs.glyph_infos().iter().zip(glyphs.glyph_positions()) {
        if glyph.glyph_id == 0 {
            return None;
        }
        let x = advance + f64::from(position.x_offset);
        let origin_y = y + f64::from(position.y_offset);
        let mut path = Path::default();
        if let Some(b) = face.outline_glyph(GlyphId(glyph.glyph_id as u16), &mut path) {
            let gx0 = x + f64::from(b.x_min);
            let gy0 = origin_y + f64::from(b.y_min);
            let gy1 = origin_y + f64::from(b.y_max);
            left = left.min(gx0);
            bottom = bottom.min(gy0);
            top = top.max(gy1);
            outline_points.extend(
                path.points
                    .iter()
                    .map(|&(px, py)| (x + px, origin_y + py)),
            );
            let _ = write!(
                content,
                r#"<path transform="translate({x:.4} {origin_y:.4})" d="{}"/>"#,
                path.svg
            );
        }
        advance += f64::from(position.x_advance);
        y += f64::from(position.y_advance);
    }
    if content.is_empty() || advance <= left || top <= bottom {
        return None;
    }
    // Scale horizontally by total shaped advance (preserving left side bearing
    // like Word's WordArt straight path) and place the baseline at `upm - winDescent`
    // within the declared em-square frame height (matching GDI negative lfHeight
    // even for fonts whose OS/2 typographic line gap is zero).
    let upm = f64::from(face.units_per_em());
    let sx = width / advance;
    let sy = height / upm;
    let tx = 0.0;
    let baseline_ratio = face
        .tables()
        .os2
        .and_then(|os2| {
            let desc = f64::from(os2.windows_descender()).abs();
            let asc = upm - desc;
            (asc > 0.0 && upm > 0.0).then_some((asc / upm).clamp(0.5, 0.92))
        })
        .unwrap_or_else(|| {
            let asc = f64::from(face.ascender());
            if asc > 0.0 && upm > 0.0 {
                (asc / upm).clamp(0.5, 0.92)
            } else {
                0.5 + (top + bottom) * 0.5 / upm
            }
        });
    let ty = height * baseline_ratio;
    // For diagonally rotated VML textpath watermarks, Word centers the rotated
    // glyph outline vertically within the declared vertical reference box, and
    // expands the horizontal centering span when rotated glyphs overhang [0..width].
    let (dx_center, dy_center) = if angle.rem_euclid(180.0) > 0.5 && !outline_points.is_empty() {
        let rad = angle.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();
        let (cx, cy) = (width * 0.5, height * 0.5);
        let (mut rmin_x, mut rmax_x) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut rmin_y, mut rmax_y) = (f64::INFINITY, f64::NEG_INFINITY);
        for &(gx, gy) in &outline_points {
            let lx = tx + gx * sx;
            let ly = ty - gy * sy;
            let rx = (lx - cx) * cos_a - (ly - cy) * sin_a + cx;
            let ry = (lx - cx) * sin_a + (ly - cy) * cos_a + cy;
            rmin_x = rmin_x.min(rx);
            rmax_x = rmax_x.max(rx);
            rmin_y = rmin_y.min(ry);
            rmax_y = rmax_y.max(ry);
        }
        let dx = if rmin_x.is_finite() && rmax_x.is_finite() {
            let x0 = rmin_x.min(0.0);
            let x1 = rmax_x.max(width);
            cx - (x0 + x1) * 0.5
        } else {
            0.0
        };
        let dy = if rmin_y.is_finite() && rmax_y.is_finite() {
            cy - (rmin_y + rmax_y) * 0.5
        } else {
            0.0
        };
        (dx, dy)
    } else {
        (0.0, 0.0)
    };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.4}pt" height="{height:.4}pt" viewBox="0 0 {width:.4} {height:.4}"><g transform="translate({tx:.5} {ty:.5}) scale({sx:.7} {:.7})" fill="#{color}" fill-opacity="{alpha:.6}">{content}</g></svg>"##,
        -sy
    );
    Some((svg, dx_center, dy_center))
}
