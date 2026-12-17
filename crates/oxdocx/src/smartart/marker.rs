//! Page-relative positioning for saved inline SmartArt.
use roxmltree::{Document, Node};
use std::ops::Range;

use super::text::{ANCHOR_STEP_PT, GRID_PT};

fn marker_patch(node: Node) -> Option<(Range<usize>, String)> {
    // The SVG renderer emits the four geometry attributes before the paint.
    if !node.has_tag_name("ellipse")
        || !node
            .attributes()
            .take(4)
            .map(|attr| attr.name())
            .eq(["cx", "cy", "rx", "ry"])
    {
        return None;
    }
    let cx = super::number(node, "cx")?;
    let cy = super::number(node, "cy")?;
    let rx = super::number(node, "rx").filter(|v| *v > 0.0)?;
    let ry = super::number(node, "ry").filter(|v| *v > 0.0)?;
    let start = node.range().start;
    let end = node.attribute_node("ry")?.range().end;
    Some((start..end, format!("marker({cx}, {cy}, {rx}, {ry})")))
}

fn label_patches(node: Node) -> Option<[(Range<usize>, String); 2]> {
    let left = super::number(node, "data-layout-left")?;
    let center_x = super::number(node, "data-layout-center-x")?;
    let offset = super::number(node, "data-layout-offset")?;
    let x = super::number(node, "x")?;
    let y = super::number(node, "y")?;
    let group = node.parent()?;
    let top = super::number(group, "data-layout-top")?;
    let height = super::number(group, "data-layout-height")?;
    let center_y = super::number(group, "data-layout-center-y")?;
    let anchor = super::number(group, "data-layout-anchor")?;
    let glyph_positions = |attr| {
        node.attribute(attr)?
            .split_ascii_whitespace()
            .map(|value| {
                value
                    .parse::<f64>()
                    .ok()
                    .map(|position| format!("{position}, "))
            })
            .collect::<Option<String>>()
    };
    let vertical = format!("{top}, {height}, {center_y}, {anchor}, {y}");
    let nominal = glyph_positions("data-layout-glyph-x").unwrap_or_default();
    let positions = if let Some(size) = super::number(node, "data-layout-glyph-size")
        && let Some(adjusted) = glyph_positions("data-layout-glyph-x-adjusted")
    {
        format!("glyph-positions(({nominal}), ({adjusted}), {size}, ({vertical}))")
    } else {
        format!("({nominal})")
    };
    Some([
        (
            node.attribute_node("x")?.range_value(),
            format!("label-x({left}, {center_x}, {offset}, {x}, {positions})"),
        ),
        (
            node.attribute_node("y")?.range_value(),
            format!("label-y({vertical})"),
        ),
    ])
}

pub(crate) fn inline_image_with_markers(
    path: &str,
    svg: &str,
    width: f64,
    height: f64,
) -> Option<String> {
    let align_baseline = svg.starts_with(r#"<svg data-align-inline-baseline="1" "#);
    // A diagram occupying its own Word paragraph sits above the font descent
    // included in the inline box. Move only the paint so line spacing is preserved.
    let descent = if align_baseline { "text.size * 0.2" } else { "0pt" };
    let plain = || {
        align_baseline.then(|| {
            format!(
                r#"#box[#context {{
    let y = here().position().y
    let top = calc.round((y - {descent}) / 0.01pt) * 0.01pt
    move(dy: top - y, image("{path}", width: {width:.2}pt, height: {height:.2}pt))
}}]"#
            )
        })
    };
    if !svg.contains("<ellipse ") {
        return plain();
    }
    let parsed = Document::parse(svg).ok()?;
    let root = parsed.root_element();
    // Only root-level ellipses in an unscaled viewBox use page-aligned axes.
    let view_box = format!("0.00 0.00 {width:.2} {height:.2}");
    if root.attribute("viewBox") != Some(view_box.as_str()) {
        return plain();
    }
    let mut patches: Vec<_> = root.children().filter_map(marker_patch).collect();
    if patches.is_empty() {
        return plain();
    }

    // Only direct, unrotated text groups have the same axes as the page.
    patches.extend(
        root.children()
            .flat_map(|group| group.children())
            .filter_map(label_patches)
            .flatten(),
    );
    patches.sort_unstable_by_key(|(range, _)| range.start);
    let patches: String = patches
        .into_iter()
        .map(|(range, patch)| format!("({}, {}, {patch}), ", range.start, range.end))
        .collect();

    // Match the five significant digits of the Word reference in PDF page
    // coordinates. Round from the layout origin, then express the points in
    // the moved image. The SVG keeps its paint attributes and drawing order.
    Some(format!(
        r##"#box[#context {{
  let origin = here().position()
  let pos = (x: origin.x, y: origin.y - {descent})
  let snapped-y = calc.round(pos.y / 0.01pt) * 0.01pt
  let size = (width: {width:.2}pt, height: {height:.2}pt)
  let drawing = if page.height == auto {{
    image("{path}", ..size)
  }} else {{
    let page-x = pos.x / 1pt
    let pdf-y = (page.height - pos.y) / 1pt
    let snapped-pdf-y = (page.height - snapped-y) / 1pt
    let round-pdf(value) = if value == 0 {{ 0 }} else {{
      calc.round(value, digits: 4 - calc.floor(calc.log(calc.abs(value))))
    }}
    let point(x, y) = str(round-pdf(page-x + x) - page-x) + " " + str(snapped-pdf-y - round-pdf(pdf-y - y))
    let text-step = {ANCHOR_STEP_PT}
    let snap(value, step) = calc.round(value / step) * step
    let single(value) = if value == 0 {{ 0 }} else {{
      let unit = calc.pow(2.0, calc.floor(calc.log(calc.abs(value), base: 2)) - 23)
      let scaled = value / unit
      let lower = calc.floor(scaled)
      let halfway = lower + 0.5
      let round-up = scaled > halfway or (scaled == halfway and not calc.even(lower))
      unit * if round-up {{ lower + 1 }} else {{ lower }}
    }}
    // PDF label origins use single-precision inches followed by points.
    let label-coordinate(ticks) = round-pdf(single(single(ticks / (72 / text-step)) * 72))
    // Word's hinted layout spans the distance between pixel endpoints.
    // Project the paragraph origin, then add the measured line offset.
    let label-x(left, center, offset, fallback, glyphs) = if page.width == auto or page.width <= {GRID_PT}pt {{
      str(fallback)
    }} else {{
      let projection = {GRID_PT} / (page.width / 1pt - {GRID_PT})
      let first = page-x + left + (page-x + center) * projection
      let ticks = calc.round(first / text-step) + calc.round(offset / text-step)
      let origin = label-coordinate(ticks) - page-x
      if glyphs.len() == 0 {{ str(origin) }} else {{ glyphs.map(x => str(origin + x)).join(" ") }}
    }}
    let projected-label-y(top, height, center, anchor, baseline) = {{
      let projection = {GRID_PT} / (page.height / 1pt - {GRID_PT})
      let origin = snap(pos.y / 1pt, {GRID_PT} / 16)
      // Quantize the projected frame height before applying vertical alignment.
      let edge = origin + height - center * projection
      let shift = anchor * (snap(edge, text-step / 2) - edge)
      let line = origin + top + shift + baseline * (1 + projection)
      page.height / 1pt - line
    }}
    let label-y(top, height, center, anchor, baseline) = if page.height <= {GRID_PT}pt {{
      str(baseline)
    }} else {{
      let ticks = calc.round(projected-label-y(top, height, center, anchor, baseline) / text-step)
      str(snapped-pdf-y - label-coordinate(ticks) - top)
    }}
    let glyph-positions(nominal, adjusted, font-size, vertical) = if page.height <= {GRID_PT}pt {{
      nominal
    }} else {{
      // Measure the projected em between two independently rounded endpoints.
      let y = projected-label-y(..vertical)
      let projection = {GRID_PT} / (page.height / 1pt - {GRID_PT})
      let end = y - font-size * (1 + projection)
      let ticks = calc.round(y / text-step) - calc.round(end / text-step)
      if calc.abs(ticks * text-step - font-size - text-step) < 0.000001 {{ adjusted }} else {{ nominal }}
    }}
    let marker(cx, cy, rx, ry) = {{
      let k = 4 * (calc.sqrt(2) - 1) / 3
      let (left, right, top, bottom) = (cx - rx, cx + rx, cy - ry, cy + ry)
      let (dx, dy) = (k * rx, k * ry)
      let curve(a, b, c) = "C " + point(..a) + " " + point(..b) + " " + point(..c)
      (
        "<path d=\"M " + point(left, cy),
        curve((left, cy - dy), (cx - dx, top), (cx, top)),
        curve((cx + dx, top), (right, cy - dy), (right, cy)),
        curve((right, cy + dy), (cx + dx, bottom), (cx, bottom)),
        curve((cx - dx, bottom), (left, cy + dy), (left, cy)),
        "Z\"",
      ).join(" ")
    }}
    let svg = read("{path}")
    let parts = ()
    let cursor = 0
    for (start, end, replacement) in ({patches}) {{
      parts.push(svg.slice(cursor, start))
      parts.push(replacement)
      cursor = end
    }}
    parts.push(svg.slice(cursor))
    image(bytes(parts.join()), format: "svg", ..size)
  }}
  move(dy: snapped-y - origin.y, drawing)
}}]"##
    ))
}
