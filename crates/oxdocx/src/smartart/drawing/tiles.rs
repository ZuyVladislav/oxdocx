//! A DrawingML bitmap repeated at its physical size within a shape.
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;

use super::{Box2, fraction};
use roxmltree::Node;

fn jpeg_density(bytes: &[u8]) -> Option<(f64, f64)> {
    // JFIF APP0 density, before image data. Zero-unit densities describe
    // only a pixel aspect ratio and cannot set a physical size.
    if bytes.get(..4) != Some(b"\xff\xd8\xff\xe0") || bytes.get(6..11) != Some(b"JFIF\0") {
        return None;
    }
    let &[unit, x_hi, x_lo, y_hi, y_lo] = bytes.get(13..18)? else {
        return None;
    };
    let factor = match unit {
        1 => 1.0,
        2 => 2.54,
        _ => return None,
    };
    let x = f64::from(u16::from_be_bytes([x_hi, x_lo])) * factor;
    let y = f64::from(u16::from_be_bytes([y_hi, y_lo])) * factor;
    (x > 0.0 && y > 0.0).then_some((x, y))
}

fn advance(tile: Node, key: &str, pixels: u32, dpi: f64) -> f64 {
    let scale = tile.attribute(key).and_then(fraction).unwrap_or(1.0);
    f64::from(pixels) * 72.0 / dpi * scale
}

fn offset(tile: Node, attr: &str) -> f64 {
    tile.attribute(attr)
        .and_then(|s| s.parse::<i64>().ok())
        .map_or(0.0, |emu| emu as f64 / super::super::EMU)
}

pub(super) fn paint(
    tile: Node,
    dpi: Option<f64>,
    bytes: &[u8],
    href: &str,
    source: Box2,
    dest: Box2,
    opacity: f64,
) -> Option<String> {
    let format = image::guess_format(bytes).ok()?;
    let (px, py) = image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .ok()?;
    let (dpix, dpiy) = dpi
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| (v, v))
        .or_else(|| jpeg_density(bytes))
        .unwrap_or((96.0, 96.0));
    let w = advance(tile, "sx", px, dpix);
    let h = advance(tile, "sy", py, dpiy);
    let tw = source.w * w;
    let th = source.h * h;
    if !tw.is_finite() || !th.is_finite() || tw < dest.w / 128.0 || th < dest.h / 128.0 {
        return None;
    }
    let anchor = tile.attribute("algn").unwrap_or("tl");
    let ax = match anchor {
        "tr" | "r" | "br" => 1.0,
        "t" | "ctr" | "b" => 0.5,
        _ => 0.0,
    };
    let ay = match anchor {
        "bl" | "b" | "br" => 1.0,
        "l" | "ctr" | "r" => 0.5,
        _ => 0.0,
    };
    let x = dest.x + (dest.w - tw) * ax + offset(tile, "tx");
    let y = dest.y + (dest.h - th) * ay + offset(tile, "ty");
    let flip = tile.attribute("flip").unwrap_or("none");
    let cols = if matches!(flip, "x" | "xy") { 2 } else { 1 };
    let rows = if matches!(flip, "y" | "xy") { 2 } else { 1 };
    let pw = tw * f64::from(cols);
    let ph = th * f64::from(rows);
    let mut hasher = DefaultHasher::new();
    href.hash(&mut hasher);
    [x, y, w, h, pw, ph, source.x, source.y, opacity]
        .map(f64::to_bits)
        .hash(&mut hasher);
    let id = hasher.finish();
    let mut svg = format!(
        r#"<defs><pattern id="tile{id:x}" patternUnits="userSpaceOnUse" x="{x:.4}" y="{y:.4}" width="{pw:.4}" height="{ph:.4}"><defs><image id="bitmap{id:x}" x="{:.4}" y="{:.4}" width="{w:.4}" height="{h:.4}" opacity="{opacity:.5}" preserveAspectRatio="none" href="{href}"/></defs>"#,
        -source.x * w,
        -source.y * h,
    );
    // An SVG definition is separate from the repeated rectangles. Keep the
    // cropped pixels out of the neighboring tiles.
    for col in 0..cols {
        for row in 0..rows {
            let move_x = tw * f64::from(col);
            let move_y = th * f64::from(row);
            let sx = if col == 0 { 1 } else { -1 };
            let sy = if row == 0 { 1 } else { -1 };
            let fx = move_x + if col == 0 { 0.0 } else { tw };
            let fy = move_y + if row == 0 { 0.0 } else { th };
            let _ = write!(
                svg,
                r##"<g transform="translate({fx:.4} {fy:.4}) scale({sx} {sy})"><svg width="{tw:.4}" height="{th:.4}" overflow="hidden"><use href="#bitmap{id:x}"/></svg></g>"##
            );
        }
    }
    let _ = write!(
        svg,
        r##"</pattern></defs><rect x="{:.4}" y="{:.4}" width="{:.4}" height="{:.4}" fill="url(#tile{id:x})"/>"##,
        dest.x, dest.y, dest.w, dest.h,
    );
    Some(svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jfif_density_is_physical_only_when_units_are_present() {
        let mut metadata = b"\xff\xd8\xff\xe0\0\x10JFIF\0\x01\x01\x01\0\x4b\0\x60".to_vec();
        assert_eq!(jpeg_density(&metadata), Some((75.0, 96.0)));
        metadata[13] = 0;
        assert_eq!(jpeg_density(&metadata), None);
    }
}
