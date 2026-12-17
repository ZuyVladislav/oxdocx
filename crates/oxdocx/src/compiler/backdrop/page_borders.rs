use super::Page;
use crate::styles::{BorderDef, parse_border_node};
use crate::xml_util::{attr_w, child_w, onoff};
use roxmltree::Node;
use std::collections::HashMap;
use std::fmt::Write;

#[derive(Clone)]
struct Edge {
    stroke: BorderDef,
    gap: f64,
    bands: Vec<(f64, f64)>,
}

impl Edge {
    fn read(node: Node, theme: &HashMap<String, String>) -> Option<Self> {
        let mut stroke = parse_border_node(node, theme);
        if stroke.none {
            return None;
        }
        if let Some(color) = attr_w(node, "themeColor").and_then(|key| theme.get(key)) {
            stroke.color.clone_from(color);
        }
        let gap = attr_w(node, "space")
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(0).min(31) as f64;
        let pt = stroke.pt;
        let style = attr_w(node, "val").unwrap_or_default().to_ascii_lowercase();
        let bands = if style.starts_with("thickthin") || style.starts_with("thinthick") {
            let (outer, inner) = if style.starts_with("thickthin") { (0.5, 1.0) } else { (1.0, 0.5) };
            let separation = if style.ends_with("largegap") { 1.0 } else { 0.5 };
            vec![(0.0, pt * outer), (pt * (outer + separation), pt * inner)]
        } else if style == "double" {
            vec![(0.0, pt / 3.0), (2.0 * pt / 3.0, pt / 3.0)]
        } else if style == "triple" {
            (0..3).map(|index| (2.0 * pt * f64::from(index) / 5.0, pt / 5.0)).collect()
        } else {
            vec![(0.0, pt)]
        };
        Some(Self { stroke, gap, bands })
    }

    fn thickness(&self) -> f64 {
        self.bands.last().map_or(0.0, |(offset, width)| offset + width)
    }
}

#[derive(Clone, Copy)]
enum Display {
    All,
    First,
    ExceptFirst,
}

#[derive(Clone)]
pub(in crate::compiler) struct PageBorders {
    edges: [Option<Edge>; 4],
    display: Display,
    from_page: bool,
    pub(in crate::compiler) behind: bool,
}

impl PageBorders {
    pub(in crate::compiler) fn read(section: Node, theme: &HashMap<String, String>) -> Option<Self> {
        let node = child_w(section, "pgBorders")?;
        let edges = ["top", "left", "bottom", "right"]
            .map(|edge| child_w(node, edge).and_then(|node| Edge::read(node, theme)));
        if edges.iter().all(Option::is_none) {
            return None;
        }
        Some(Self {
            edges,
            display: match attr_w(node, "display") {
                Some("firstPage") => Display::First,
                Some("notFirstPage") => Display::ExceptFirst,
                _ => Display::All,
            },
            from_page: attr_w(node, "offsetFrom") == Some("page"),
            behind: attr_w(node, "zOrder") == Some("back"),
        })
    }

    pub(in crate::compiler) fn excludes_header(settings: Option<Node>) -> bool {
        onoff(settings.and_then(|node| child_w(node, "bordersDoNotSurroundHeader")), false)
    }

    pub(in crate::compiler) fn layer(
        &self, page: Page, top: f64, bottom: f64, mirror: bool, section: &str,
        excluded_header: Option<&str>,
    ) -> String {
        let mut out = String::from("context {\n");
        if !matches!(self.display, Display::All) {
            let _ = write!(out, "let start = query(<{section}>)\nif start.len() > 0 and here().page() {} start.first().location().page() {{\n",
                if matches!(self.display, Display::First) { "==" } else { "!=" });
        }
        // Margins are physical distances. A mirrored binding swaps them even
        // when the displayed page counter restarts at an odd number.
        let mut origins = ["0pt".to_owned(), "0pt".to_owned(), "0pt".to_owned(), "0pt".to_owned()];
        if !self.from_page {
            origins = [format!("{top:.3}pt"), format!("{:.3}pt", page.left),
                format!("{bottom:.3}pt"), format!("{:.3}pt", page.right)];
            if let Some(header) = excluded_header.filter(|_| self.edges[0].is_some()) {
                // A running header can wrap and extend past its estimated height.
                // Keep the text-relative border below the rendered header.
                let width = page.text_width();
                let _ = writeln!(out, "let header-end = measure(width: {width:.3}pt, {header}).height");
                origins[0] = format!("calc.max({top:.3}pt, header-end)");
            }
            if mirror && (page.left - page.right).abs() > 0.01 {
                let _ = writeln!(out, "let even = calc.even(here().page())");
                let left = origins[1].clone();
                let right = origins[3].clone();
                origins[1] = format!("(if even {{ {right} }} else {{ {left} }})");
                origins[3] = format!("(if even {{ {left} }} else {{ {right} }})");
            }
        }
        let thickness = self.edges.each_ref().map(|edge| edge.as_ref().map_or(0.0, Edge::thickness));
        for (i, name) in ["y0", "x0", "y1", "x1"].into_iter().enumerate() {
            let adjustment = self.edges[i].as_ref().map_or(0.0, |edge| {
                if self.from_page { edge.gap } else { -edge.gap - thickness[i] }
            });
            let base = format!("{} + {adjustment:.3}pt", origins[i]);
            let value = match i {
                2 => format!("{:.3}pt - ({base})", page.height),
                3 => format!("{:.3}pt - ({base})", page.width),
                _ => base,
            };
            let _ = writeln!(out, "let {name} = {value}");
        }
        let _ = writeln!(out, "let ww = x1 - x0\nlet hh = y1 - y0 - {:.3}pt",
            thickness[0] + thickness[2]);
        out.push_str("if ww > 0pt and hh > 0pt {\n");
        for (side, edge) in self.edges.iter().enumerate() {
            let Some(edge) = edge else { continue };
            let paint = format!("rgb(\"{}\")", edge.stroke.color);
            for &(offset, width) in &edge.bands {
                let dash = edge.stroke.dash.as_deref();
                let shift = offset + if dash.is_some() { width / 2.0 } else { 0.0 };
                let bottom_shift = offset + width - if dash.is_some() { width / 2.0 } else { 0.0 };
                let (x, y, w, h) = match side {
                    0 => ("x0".to_owned(), format!("y0 + {shift:.3}pt"), "ww".to_owned(), format!("{width:.3}pt")),
                    1 => (format!("x0 + {shift:.3}pt"), format!("y0 + {:.3}pt", thickness[0]), format!("{width:.3}pt"), "hh".to_owned()),
                    2 => ("x0".to_owned(), format!("y1 - {bottom_shift:.3}pt"), "ww".to_owned(), format!("{width:.3}pt")),
                    _ => (format!("x1 - {bottom_shift:.3}pt"), format!("y0 + {:.3}pt", thickness[0]), format!("{width:.3}pt"), "hh".to_owned()),
                };
                let shape = if let Some(dash) = dash {
                    let end = if side % 2 == 0 { "(ww, 0pt)" } else { "(0pt, hh)" };
                    format!("line(end: {end}, stroke: (paint: {paint}, thickness: {width:.3}pt, dash: \"{dash}\"))")
                } else {
                    format!("rect(width: {w}, height: {h}, stroke: none, fill: {paint})")
                };
                let _ = writeln!(out, "place(top + left, dx: {x}, dy: {y}, {shape})");
            }
        }
        out.push_str("}\n");
        if !matches!(self.display, Display::All) {
            out.push_str("}\n");
        }
        out.push('}');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml_util::W_NS;
    use roxmltree::Document;

    #[test]
    fn section_borders_respect_display_layer_offsets_and_disabled_edges() {
        let xml = format!(r#"<w:sectPr xmlns:w="{W_NS}">
            <w:pgBorders w:display="notFirstPage" w:offsetFrom="page" w:zOrder="back">
                <w:top w:val="single" w:space="24" w:sz="12"/>
                <w:left w:val="nil"/>
            </w:pgBorders>
        </w:sectPr>"#);
        let doc = Document::parse(&xml).unwrap();
        let borders = PageBorders::read(doc.root_element(), &HashMap::new()).unwrap();
        let page = Page { width: 600.0, height: 800.0, left: 80.0, right: 44.0, ..Page::default() };
        let layer = borders.layer(page, 56.0, 56.0, true, "section", Some("[Header]"));
        assert!(!layer.contains("header-end"));
        assert!(borders.behind);
        assert!(layer.contains("here().page() != start.first().location().page()"));
        assert!(layer.contains("let y0 = 0pt + 24.000pt"));
        assert!(!layer.contains("let even"));
        assert_eq!(layer.matches("rect(width:").count(), 1);

        let xml = xml.replace("offsetFrom=\"page\"", "offsetFrom=\"text\"")
            .replace("notFirstPage", "firstPage");
        let doc = Document::parse(&xml).unwrap();
        let borders = PageBorders::read(doc.root_element(), &HashMap::new()).unwrap();
        let layer = borders.layer(page, 58.0, 56.0, true, "section", None);
        assert!(layer.contains("let y0 = 58.000pt + -25.500pt"));
        assert!(layer.contains("let even = calc.even(here().page())"));
        assert!(layer.contains("here().page() == start.first().location().page()"));

        let layer = borders.layer(page, 58.0, 56.0, true, "section", Some("[Header]"));
        assert!(layer.contains("let header-end = measure(width: 476.000pt, [Header]).height"));
        assert!(layer.contains("let y0 = calc.max(58.000pt, header-end) + -25.500pt"));
    }

    #[test]
    fn header_exclusion_defaults_to_off_and_honors_explicit_values() {
        for (setting, expected) in [
            ("", false),
            ("<w:bordersDoNotSurroundHeader/>", true),
            (r#"<w:bordersDoNotSurroundHeader w:val="0"/>"#, false),
        ] {
            let xml = format!(r#"<w:settings xmlns:w="{W_NS}">{setting}</w:settings>"#);
            let doc = Document::parse(&xml).unwrap();
            assert_eq!(PageBorders::excludes_header(Some(doc.root_element())), expected);
        }
    }
}
