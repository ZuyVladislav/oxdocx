//! Route Word drawing geometry through the existing shape-group renderer.

use crate::xml_util::{A_NS, WP_NS, WPG_NS, WPS_NS, child_ns, is_ns};
use roxmltree::Node;
use std::fmt::Write;

use super::super::{Box2, EMU, adjustment, arrow_points, geometry, paint, star_points, svg};

pub(crate) struct LoweredShape<'a, 'input> {
    pub geometry: Option<(Node<'a, 'input>, String)>,
    pub group_start: String,
    pub group_end: &'static str,
}

pub(crate) fn lower<'a, 'input>(
    shape: Node<'a, 'input>,
    frame: Node<'a, 'input>,
) -> Option<LoweredShape<'a, 'input>> {
    if !(is_ns(frame, WP_NS, "inline") || is_ns(frame, WP_NS, "anchor")) {
        return None;
    }
    let properties = vector_properties(shape)?;
    let transform = child_ns(properties, A_NS, "xfrm")?;
    let offset = child_ns(transform, A_NS, "off")?;
    let (x, y) = (value(offset, "x")?, value(offset, "y")?);
    let extent = child_ns(transform, A_NS, "ext")?;
    let (width, height) = (extent_value(extent, "cx")?, extent_value(extent, "cy")?);
    let frame_extent = child_ns(frame, WP_NS, "extent")?;
    let (frame_width, frame_height) = (
        extent_value(frame_extent, "cx")?,
        extent_value(frame_extent, "cy")?,
    );
    let geometry = if let Some(preset) = child_ns(properties, A_NS, "prstGeom") {
        let kind = preset.attribute("prst")?;
        let path = if matches!(kind, "line" | "lineInv" | "straightConnector1") {
            if is_ns(frame, WP_NS, "anchor")
                && (child_ns(frame, WP_NS, "wrapNone").is_none()
                    || matches!(frame.attribute("behindDoc"), Some("1" | "true")))
            {
                return None;
            }
            // Thin paragraph-relative rules already have a placement path
            // that keeps their paragraph footprint and baseline.
            let paragraph_relative = child_ns(frame, WP_NS, "positionV")
                .and_then(|position| position.attribute("relativeFrom"))
                == Some("paragraph");
            if width < 12_700
                || height < 25_400
                || (paragraph_relative && height < 50_800)
                || has_line_end(properties)
            {
                return None;
            }
            diagonal_line(kind, width, height)
        } else {
            preset_geometry(preset, width, height)?
        };
        Some((preset, path))
    } else {
        child_ns(properties, A_NS, "custGeom")?;
        if is_ns(frame, WP_NS, "anchor")
            && (child_ns(frame, WP_NS, "wrapNone").is_none()
                || matches!(frame.attribute("behindDoc"), Some("1" | "true"))
                || (child_ns(frame, WP_NS, "positionH")
                    .and_then(|position| position.attribute("relativeFrom"))
                    == Some("page")
                    && child_ns(frame, WP_NS, "positionV")
                        .and_then(|position| position.attribute("relativeFrom"))
                        == Some("paragraph")))
        {
            return None;
        }
        None
    };

    // The group maps the shape's full authored frame to the existing drawing
    // extent. The child retains its fill, stroke, rotation and flip settings.
    let group_start = format!(
        r#"<shapeGroup:wgp xmlns:shapeGroup="{WPG_NS}"><shapeGroup:cNvGrpSpPr/><shapeGroup:grpSpPr><xfrm xmlns="{A_NS}"><off x="0" y="0"/><ext cx="{frame_width}" cy="{frame_height}"/><chOff x="{x}" y="{y}"/><chExt cx="{width}" cy="{height}"/></xfrm></shapeGroup:grpSpPr>"#
    );
    Some(LoweredShape {
        geometry,
        group_start,
        group_end: "</shapeGroup:wgp>",
    })
}

/// Replace a group child's preset without changing any frame or transform.
pub(crate) fn group_geometry<'a, 'input>(
    shape: Node<'a, 'input>,
) -> Option<(Node<'a, 'input>, String)> {
    let properties = vector_properties(shape)?;
    let geometry = child_ns(properties, A_NS, "prstGeom")?;
    let transform = child_ns(properties, A_NS, "xfrm")?;
    let extent = child_ns(transform, A_NS, "ext")?;
    let width = extent_value(extent, "cx")?;
    let height = extent_value(extent, "cy")?;
    let paths = preset_geometry(geometry, width, height)?;
    Some((geometry, paths))
}

fn vector_properties<'a, 'input>(shape: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    if !is_ns(shape, WPS_NS, "wsp")
        || child_ns(shape, WPS_NS, "txbx").is_some()
        || child_ns(shape, WPS_NS, "linkedTxbx").is_some()
    {
        return None;
    }
    let properties = child_ns(shape, WPS_NS, "spPr")?;
    if properties.children().filter(Node::is_element).any(|node| {
        node.tag_name().namespace() != Some(A_NS)
            || match node.tag_name().name() {
                "xfrm" | "prstGeom" | "custGeom" | "noFill" | "solidFill" | "ln" | "extLst" => {
                    false
                }
                "effectLst" => node.first_element_child().is_some(),
                _ => true,
            }
    }) {
        return None;
    }
    if child_ns(properties, A_NS, "prstGeom")
        .and_then(|n| n.attribute("prst"))
        .is_some_and(|kind| kind.starts_with("bentConnector"))
        && has_line_end(properties)
    {
        return None;
    }
    Some(properties)
}

fn has_line_end(properties: Node) -> bool {
    child_ns(properties, A_NS, "ln").is_some_and(|line| {
        ["headEnd", "tailEnd"].into_iter().any(|side| {
            child_ns(line, A_NS, side)
                .and_then(|end| end.attribute("type"))
                .is_some_and(|kind| kind != "none")
        })
    })
}

fn diagonal_line(kind: &str, width: i64, height: i64) -> String {
    let (begin, end) = if kind == "lineInv" {
        (height, 0)
    } else {
        (0, height)
    };
    format!(
        r#"<custGeom xmlns="{A_NS}"><pathLst><path w="{width}" h="{height}" fill="none"><moveTo><pt x="0" y="{begin}"/></moveTo><lnTo><pt x="{width}" y="{end}"/></lnTo></path></pathLst></custGeom>"#
    )
}

fn value(node: Node, name: &str) -> Option<i64> {
    node.attribute(name)?.trim().parse().ok()
}

fn extent_value(node: Node, name: &str) -> Option<i64> {
    value(node, name).filter(|v| *v > 0)
}

fn preset_geometry(geometry: Node, width: i64, height: i64) -> Option<String> {
    let b = Box2 {
        x: 0.0,
        y: 0.0,
        w: width as f64,
        h: height as f64,
    };
    let mut output = format!(r#"<custGeom xmlns="{A_NS}"><pathLst>"#);
    let mode = geometry.attribute("prst")?;
    match mode {
        "bracketPair" => bracket_pair(&mut output, width, height, geometry),
        "leftBracket" | "rightBracket" | "leftBrace" | "rightBrace" => {
            single_bracket(&mut output, width, height, geometry, mode);
        }
        "flowChartMultidocument" => multidocument(&mut output),
        "roundRect" | "round1Rect" | "round2SameRect" | "round2DiagRect" => {
            let short_side = b.w.min(b.h);
            let scaled = |name, default| {
                short_side
                    * adjustment(geometry, name)
                        .unwrap_or(default)
                        .clamp(0.0, 50_000.0)
                    / 100_000.0
            };
            let radii = match mode {
                "roundRect" => {
                    [short_side * adjustment(geometry, "adj")?.clamp(0.0, 50_000.0) / 100_000.0; 4]
                }
                "round1Rect" => [0.0, scaled("adj", 16_667.0), 0.0, 0.0],
                "round2SameRect" => {
                    let top = scaled("adj1", 16_667.0);
                    let bottom = scaled("adj2", 0.0);
                    [top, top, bottom, bottom]
                }
                _ => {
                    let first = scaled("adj1", 16_667.0);
                    let second = scaled("adj2", 0.0);
                    [first, second, first, second]
                }
            };
            rounded_rectangle(&mut output, width, height, radii);
        }
        "bentConnector2" | "bentConnector3" | "bentConnector4" | "bentConnector5" => {
            let fraction = |key| adjustment(geometry, key).unwrap_or(50_000.0) / 100_000.0;
            let (w, h) = (b.w, b.h);
            let elbow_x = w * fraction("adj1");
            let elbow_y = h * fraction("adj2");
            let second_x = w * fraction("adj3");
            let points = match mode {
                "bentConnector2" => vec![(0.0, 0.0), (w, 0.0), (w, h)],
                "bentConnector3" => vec![(0.0, 0.0), (elbow_x, 0.0), (elbow_x, h), (w, h)],
                "bentConnector4" => vec![
                    (0.0, 0.0),
                    (elbow_x, 0.0),
                    (elbow_x, elbow_y),
                    (w, elbow_y),
                    (w, h),
                ],
                _ => vec![
                    (0.0, 0.0),
                    (elbow_x, 0.0),
                    (elbow_x, elbow_y),
                    (second_x, elbow_y),
                    (second_x, h),
                    (w, h),
                ],
            };
            let _ = write!(output, r#"<path w="{width}" h="{height}" fill="none">"#);
            polyline(&mut output, &points);
            output.push_str("</path>");
        }
        _ => {
            let points = star_points(b, geometry)
                .or_else(|| arrow_points(b, geometry))
                .or_else(|| polygon_points(b, geometry, mode))?;
            let _ = write!(output, r#"<path w="{width}" h="{height}">"#);
            polyline(&mut output, &points);
            output.push_str("<close/></path>");
        }
    }
    output.push_str("</pathLst></custGeom>");
    Some(output)
}

fn polyline(output: &mut String, points: &[(f64, f64)]) {
    if let Some((&first, rest)) = points.split_first() {
        point_command(output, "moveTo", first);
        for &point in rest {
            point_command(output, "lnTo", point);
        }
    }
}

fn single_bracket(output: &mut String, width: i64, height: i64, geometry: Node, mode: &str) {
    let (w, h) = (width as f64, height as f64);
    let mirror = mode.starts_with("right");
    let is_brace = mode.ends_with("Brace");
    let tip = h * adjustment(geometry, "adj2")
        .unwrap_or(50_000.0)
        .clamp(0.0, 100_000.0)
        / 100_000.0;
    let limit = if is_brace {
        tip.min(h - tip) / 2.0
    } else {
        h / 2.0
    };
    let key = if is_brace { "adj1" } else { "adj" };
    let radius_y =
        (w.min(h) * adjustment(geometry, key).unwrap_or(8_333.0) / 100_000.0).clamp(0.0, limit);
    let radius_x = if is_brace { w / 2.0 } else { w };
    let stem = w - radius_x;
    let point = |out: &mut String, command, (x, y)| {
        point_command(out, command, (if mirror { w - x } else { x }, y));
    };
    let arc = |out: &mut String, start: i32, sweep: i32, end| {
        if radius_y.round() == 0.0 {
            point(out, "lnTo", end);
        } else {
            let (start, sweep) = if mirror {
                (10_800_000 - start, -sweep)
            } else {
                (start, sweep)
            };
            arc_command(out, radius_x, radius_y, start, sweep);
        }
    };
    let trace = |out: &mut String| {
        point(out, "moveTo", (w, h));
        arc(out, 5_400_000, 5_400_000, (stem, h - radius_y));
        if is_brace {
            point(out, "lnTo", (stem, tip + radius_y));
            arc(out, 0, -5_400_000, (0.0, tip));
            arc(out, 5_400_000, -5_400_000, (stem, tip - radius_y));
        }
        point(out, "lnTo", (stem, radius_y));
        arc(out, 10_800_000, 5_400_000, (w, 0.0));
    };
    let _ = write!(output, r#"<path w="{width}" h="{height}" stroke="false">"#);
    trace(output);
    output.push_str("<close/></path>");
    let _ = write!(output, r#"<path w="{width}" h="{height}" fill="none">"#);
    trace(output);
    output.push_str("</path>");
}

fn polygon_points(b: Box2, geometry: Node, mode: &str) -> Option<Vec<(f64, f64)>> {
    let (w, h) = (b.w, b.h);
    let points = match mode {
        "diamond" | "flowChartDecision" => {
            vec![(w / 2.0, 0.0), (w, h / 2.0), (w / 2.0, h), (0.0, h / 2.0)]
        }
        "triangle" => {
            let tip = adjustment(geometry, "adj")
                .unwrap_or(50_000.0)
                .clamp(0.0, 100_000.0);
            vec![(w * tip / 100_000.0, 0.0), (w, h), (0.0, h)]
        }
        "rtTriangle" => vec![(0.0, 0.0), (w, h), (0.0, h)],
        "parallelogram" => {
            let adj = adjustment(geometry, "adj").unwrap_or(25_000.0);
            let cut = (w.min(h) * adj / 100_000.0).clamp(0.0, w);
            vec![(cut, 0.0), (w, 0.0), (w - cut, h), (0.0, h)]
        }
        "flowChartOffpageConnector" => {
            vec![
                (0.0, 0.0),
                (w, 0.0),
                (w, h * 0.8),
                (w / 2.0, h),
                (0.0, h * 0.8),
            ]
        }
        _ => return None,
    };
    Some(points)
}

fn rounded_rectangle(output: &mut String, width: i64, height: i64, [tl, tr, br, bl]: [f64; 4]) {
    let (w, h) = (width as f64, height as f64);
    let _ = write!(output, r#"<path w="{width}" h="{height}">"#);
    point_command(output, "moveTo", (tl, 0.0));
    for (point, radius, start) in [
        ((w - tr, 0.0), tr, 16_200_000),
        ((w, h - br), br, 0),
        ((bl, h), bl, 5_400_000),
        ((0.0, tl), tl, 10_800_000),
    ] {
        point_command(output, "lnTo", point);
        quarter_arc(output, radius, start);
    }
    output.push_str("<close/></path>");
}

fn multidocument(output: &mut String) {
    // All three pages share the 21600-square coordinate system of the
    // DrawingML preset. Paint the silhouette, then the visible page edges.
    let curve = |out: &mut String, points: [(i32, i32); 3]| {
        out.push_str("<cubicBezTo>");
        for (x, y) in points {
            let _ = write!(out, r#"<pt x="{x}" y="{y}"/>"#);
        }
        out.push_str("</cubicBezTo>");
    };
    output.push_str(r#"<path w="21600" h="21600" stroke="false">"#);
    point_command(output, "moveTo", (0.0, 20_782.0));
    curve(output, [(9298, 23542), (9298, 18022), (18595, 18022)]);
    point_command(output, "lnTo", (18_595.0, 16_352.0));
    curve(output, [(18595, 16352), (19298, 16252), (20000, 16252)]);
    point_command(output, "lnTo", (20_000.0, 14_467.0));
    curve(output, [(20000, 14467), (20800, 14392), (21600, 14392)]);
    for point in [
        (21600.0, 0.0),
        (2972.0, 0.0),
        (2972.0, 1815.0),
        (1532.0, 1815.0),
        (1532.0, 3675.0),
        (0.0, 3675.0),
    ] {
        point_command(output, "lnTo", point);
    }
    output.push_str(r#"<close/></path><path w="21600" h="21600" fill="none">"#);
    polyline(
        output,
        &[(0.0, 3675.0), (18595.0, 3675.0), (18595.0, 18022.0)],
    );
    curve(output, [(9298, 18022), (9298, 23542), (0, 20782)]);
    output.push_str("<close/>");
    polyline(
        output,
        &[
            (1532.0, 3675.0),
            (1532.0, 1815.0),
            (20000.0, 1815.0),
            (20000.0, 16252.0),
        ],
    );
    curve(output, [(19298, 16252), (18595, 16352), (18595, 16352)]);
    polyline(
        output,
        &[
            (2972.0, 1815.0),
            (2972.0, 0.0),
            (21600.0, 0.0),
            (21600.0, 14392.0),
        ],
    );
    curve(output, [(20800, 14392), (20000, 14467), (20000, 14467)]);
    output.push_str("</path>");
}

fn point_command(output: &mut String, command: &str, (x, y): (f64, f64)) {
    let _ = write!(
        output,
        r#"<{command}><pt x="{x:.0}" y="{y:.0}"/></{command}>"#
    );
}

fn bracket_pair(output: &mut String, width: i64, height: i64, geometry: Node) {
    let (w, h) = (width as f64, height as f64);
    let radius = w.min(h)
        * adjustment(geometry, "adj")
            .unwrap_or(16_667.0)
            .clamp(0.0, 50_000.0)
        / 100_000.0;
    bracket_pair_paths(output, width, height, radius);
}

pub(crate) fn vml_bracket_pair_svg(
    size: (f64, f64),
    adjustment: f64,
    fill: Option<&str>,
    stroke: Option<(&str, f64, Option<&str>)>,
) -> Option<(String, f64)> {
    let (width, height) = size;
    let (w, h) = ((width * EMU).round() as i64, (height * EMU).round() as i64);
    let radius = w.min(h) as f64 * adjustment;
    let mut paths = String::new();
    bracket_pair_paths(&mut paths, w, h, radius);
    let xml = format!(r#"<custGeom xmlns="{A_NS}"><pathLst>{paths}</pathLst></custGeom>"#);
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let solid = |color: Option<&str>| {
        color.and_then(paint::Color::from_hex).map_or(paint::Fill::None, paint::Fill::Solid)
    };
    let (color, weight, dash) = stroke.unwrap_or(("", 0.0, None));
    let extra = match dash {
        Some("dashed") => format!(r#" stroke-dasharray="{} {}""#, 3.0 * weight, 2.0 * weight),
        Some("dotted") => format!(r#" stroke-dasharray="{} {}""#, weight, 2.0 * weight),
        Some("dash-dotted") => format!(
            r#" stroke-dasharray="{} {} {} {}""#, 3.0 * weight, 2.0 * weight, weight, 2.0 * weight
        ),
        _ => String::new(),
    };
    let outline = paint::Outline { fill: solid(Some(color)), width: weight, extra };
    let mut contents = String::new();
    let bounds = Box2 { x: 0.0, y: 0.0, w: width, h: height };
    geometry::custom(&mut contents, doc.root_element(), bounds, &solid(fill), &outline);
    // Expand the viewport to retain the part of the stroke outside the frame.
    let pad = (weight * 50.0).ceil() / 100.0;
    let viewport = Box2 { x: -pad, y: -pad, w: width + 2.0 * pad, h: height + 2.0 * pad };
    Some((svg(viewport.w, viewport.h, viewport, contents), pad))
}

fn bracket_pair_paths(output: &mut String, width: i64, height: i64, radius: f64) {
    let (w, h) = (width as f64, height as f64);
    let left = |output: &mut String| {
        quarter_arc(output, radius, 5_400_000);
        point_command(output, "lnTo", (0.0, radius));
        quarter_arc(output, radius, 10_800_000);
    };
    let right = |output: &mut String| {
        quarter_arc(output, radius, 16_200_000);
        point_command(output, "lnTo", (w, h - radius));
        quarter_arc(output, radius, 0);
    };

    // The fill is one closed path. The outline only follows the two brackets.
    let _ = write!(output, r#"<path w="{width}" h="{height}" stroke="false">"#);
    point_command(output, "moveTo", (radius, h));
    left(output);
    point_command(output, "lnTo", (w - radius, 0.0));
    right(output);
    output.push_str("<close/></path>");
    let _ = write!(output, r#"<path w="{width}" h="{height}" fill="none">"#);
    point_command(output, "moveTo", (radius, h));
    left(output);
    point_command(output, "moveTo", (w - radius, 0.0));
    right(output);
    output.push_str("</path>");
}

fn quarter_arc(output: &mut String, radius: f64, start: i32) {
    if radius.round() > 0.0 {
        arc_command(output, radius, radius, start, 5_400_000);
    }
}

fn arc_command(output: &mut String, rx: f64, ry: f64, start: i32, sweep: i32) {
    let _ = write!(
        output,
        r#"<arcTo wR="{rx:.0}" hR="{ry:.0}" stAng="{start}" swAng="{sweep}"/>"#
    );
}
