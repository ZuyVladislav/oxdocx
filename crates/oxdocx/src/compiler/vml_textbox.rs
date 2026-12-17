use super::{DocxToTypstCompiler, O_NS, V_NS, attr_ns, child_ns, is_ns};
use crate::smartart::drawing::word_shape::vml_bracket_pair_svg;
use roxmltree::Node;

pub(super) fn reserves_vertical_band(wrap: Option<Node>, width: f64, text_width: f64) -> bool {
    let kind = wrap.and_then(|node| node.attribute("type")).unwrap_or("");
    kind.eq_ignore_ascii_case("topAndBottom")
        || kind.eq_ignore_ascii_case("square") && width >= text_width * 0.75
}

fn bracket_adjustment(shape: Node) -> Option<f64> {
    let reference = shape
        .attribute("type")
        .and_then(|value| value.strip_prefix('#'));
    let template = reference.and_then(|id| {
        shape
            .prev_siblings()
            .skip(1)
            .find(|node| is_ns(*node, V_NS, "shapetype") && node.attribute("id") == Some(id))
    });
    let preset = attr_ns(shape, O_NS, "spt")
        .or_else(|| template.and_then(|node| attr_ns(node, O_NS, "spt")));
    if preset != Some("185") && (preset.is_some() || reference != Some("_x0000_t185")) {
        return None;
    }
    if shape.attribute("path").is_some()
        || child_ns(shape, V_NS, "path").is_some_and(|node| node.attribute("v").is_some())
    {
        return None;
    }
    let adjustment = shape
        .attribute("adj")
        .or_else(|| template.and_then(|node| node.attribute("adj")))
        .and_then(|value| value.split(',').next()?.trim().parse::<i32>().ok())
        .unwrap_or(3_600);
    Some(f64::from(adjustment.clamp(0, 10_800)) / 21_600.0)
}

pub(super) fn bracket_pair(
    compiler: &mut DocxToTypstCompiler,
    shape: Node,
    origin: (f64, f64),
    size: (f64, f64),
) -> Option<String> {
    let (width, height) = size;
    if !(0.0 < width && width <= 14_400.0 && 0.0 < height && height <= 14_400.0) {
        return None;
    }
    let adjustment = bracket_adjustment(shape)?;
    let fill = shape
        .attribute("filled")
        .map_or_else(
            || shape.attribute("fillcolor").is_some(),
            |value| matches!(value, "t" | "true" | "1"),
        )
        .then(|| {
            DocxToTypstCompiler::parse_vml_color(
                shape.attribute("fillcolor"),
                Some(&compiler.styles.theme.colors),
            )
            .unwrap_or_else(|| "#FFFFFF".into())
        });
    let stroke = compiler.vml_stroke(shape);
    if fill.is_none() && stroke.is_none() {
        return Some(String::new());
    }
    let (svg, pad) = vml_bracket_pair_svg(
        size,
        adjustment,
        fill.as_deref(),
        stroke
            .as_ref()
            .map(|(color, width, dash)| (color.as_str(), *width, *dash)),
    )?;
    compiler.image_counter += 1;
    let path = format!("media/vml_textbox_{}.svg", compiler.image_counter);
    compiler
        .virtual_files
        .insert(path.clone(), svg.into_bytes());
    let (x, y) = (origin.0 - pad, origin.1 - pad);
    let (w, h) = (width + 2.0 * pad, height + 2.0 * pad);
    Some(format!(
        "#place(top + left, dx: {x:.3}pt, dy: {y:.3}pt)[#image(\"{path}\", width: {w:.3}pt, height: {h:.3}pt)]"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn top_and_bottom_reserves_a_band_even_for_a_narrow_textbox() {
        let xml = r#"<shape xmlns:w10="urn:schemas-microsoft-com:office:word">
            <w10:wrap type="topAndBottom" side="left"/>
            <w10:wrap type="square" side="left"/>
        </shape>"#;
        let doc = Document::parse(xml).unwrap();
        let mut wraps = doc.root_element().children().filter(Node::is_element);
        assert!(reserves_vertical_band(wraps.next(), 90.0, 400.0));
        let square = wraps.next();
        assert!(!reserves_vertical_band(square, 90.0, 400.0));
        assert!(reserves_vertical_band(square, 300.0, 400.0));
        assert!(!reserves_vertical_band(None, 400.0, 400.0));
    }

    #[test]
    fn vml_bracket_pair_uses_template_adjustment_and_separate_stroke() {
        let xml = format!(
            r##"<pict xmlns:v="{V_NS}" xmlns:o="{O_NS}">
        <v:shapetype id="preset" o:spt="185" adj="5400"/>
        <v:shape type="#preset"/>
        <v:shape type="#preset" adj="2160"/>
        <v:shape type="#preset" path="m0,0 l100,100 e"/>
        </pict>"##
        );
        let doc = Document::parse(&xml).unwrap();
        let mut shapes = doc
            .root_element()
            .children()
            .filter(|n| is_ns(*n, V_NS, "shape"));
        let adjustment = bracket_adjustment(shapes.next().unwrap()).unwrap();
        assert_eq!(adjustment, 0.25);
        assert_eq!(bracket_adjustment(shapes.next().unwrap()), Some(0.1));
        assert_eq!(bracket_adjustment(shapes.next().unwrap()), None);

        let (svg, pad) = vml_bracket_pair_svg(
            (60.0, 24.0),
            adjustment,
            Some("#FFFFFF"),
            Some(("#000000", 2.0, None)),
        )
        .unwrap();
        assert_eq!(pad, 1.0);
        let doc = Document::parse(&svg).unwrap();
        let [fill, stroke]: [Node; 2] = doc
            .root_element()
            .children()
            .filter(Node::is_element)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        assert_eq!(fill.attribute("stroke"), Some("none"));
        assert!(fill.attribute("d").unwrap().ends_with('Z'));
        assert_eq!(stroke.attribute("fill"), Some("none"));
        let outline = stroke.attribute("d").unwrap();
        assert_eq!(outline.matches("M ").count(), 2);
        assert_eq!(outline.matches("A 6.0000 6.0000").count(), 4);
        assert!(!outline.contains('Z'));
    }
}
