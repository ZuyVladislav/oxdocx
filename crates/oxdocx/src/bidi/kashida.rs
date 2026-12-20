use std::collections::HashMap;

use roxmltree::{Document, Node};

use crate::styles::StyleResolver;
use crate::xml_util::{attr_w, child_w, is_w};

#[derive(Clone, Copy)]
enum Justification {
    Space,
    Low,
    Medium,
    High,
}

fn justification(ppr: Node) -> Option<Justification> {
    let value = attr_w(child_w(ppr, "jc")?, "val")?;
    Some(match value.to_ascii_lowercase().as_str() {
        "lowkashida" => Justification::Low,
        "mediumkashida" => Justification::Medium,
        "highkashida" => Justification::High,
        _ => Justification::Space,
    })
}

#[derive(Default)]
struct StyleAlignment {
    paragraph: Option<Justification>,
    conditions: Vec<(String, Justification)>,
}

#[derive(Default)]
pub(crate) struct KashidaStyles {
    default: Option<Justification>,
    styles: HashMap<String, StyleAlignment>,
}

impl KashidaStyles {
    pub(crate) fn read(bytes: Option<&[u8]>) -> Self {
        let Some(raw) = bytes else {
            return Self::default();
        };
        let has_kashida = raw
            .windows(7)
            .any(|w| w.eq_ignore_ascii_case(b"kashida"));
        if !has_kashida {
            return Self::default();
        }
        let Some(document) = std::str::from_utf8(raw)
            .ok()
            .and_then(|text| Document::parse(text).ok())
        else {
            return Self::default();
        };
        let root = document.root_element();
        let default = child_w(root, "docDefaults")
            .and_then(|node| child_w(node, "pPrDefault"))
            .and_then(|node| child_w(node, "pPr"))
            .and_then(justification);
        let styles = root
            .children()
            .filter(|node| is_w(*node, "style"))
            .filter_map(|node| {
                let id = attr_w(node, "styleId")?;
                let paragraph = child_w(node, "pPr").and_then(justification);
                let conditions = node
                    .children()
                    .filter(|node| is_w(*node, "tblStylePr"))
                    .filter_map(|node| {
                        let condition = attr_w(node, "type")?;
                        let value = justification(child_w(node, "pPr")?)?;
                        Some((condition.to_owned(), value))
                    })
                    .collect::<Vec<_>>();
                (paragraph.is_some() || !conditions.is_empty()).then(|| {
                    (
                        id.to_owned(),
                        StyleAlignment {
                            paragraph,
                            conditions,
                        },
                    )
                })
            })
            .collect();
        Self { default, styles }
    }

    pub(crate) fn feature(
        &self,
        resolver: &StyleResolver,
        paragraph: Node,
        table_style: Option<&str>,
        table_conditions: Option<&HashMap<String, bool>>,
    ) -> Option<u32> {
        let ppr = child_w(paragraph, "pPr");
        let mut mode = ppr.and_then(justification);
        if mode.is_none() {
            let paragraph_style = ppr
                .and_then(|node| child_w(node, "pStyle"))
                .and_then(|node| attr_w(node, "val"))
                .or(resolver.default_p_style.as_deref());
            mode = self.default;
            if let Some(table_style) = table_style {
                for style in resolver.style_chain(Some(table_style)) {
                    if let Some(alignment) = self.styles.get(&style.id) {
                        mode = alignment.paragraph.or(mode);
                        if let Some(conditions) = table_conditions {
                            for (condition, value) in &alignment.conditions {
                                if conditions.get(condition).copied().unwrap_or(false) {
                                    mode = Some(*value);
                                }
                            }
                        }
                    }
                }
            }
            for style in resolver.style_chain(paragraph_style) {
                if let Some(alignment) = self.styles.get(&style.id) {
                    mode = alignment.paragraph.or(mode);
                }
            }
        }
        match mode? {
            Justification::Space => None,
            Justification::Low => Some(1),
            Justification::Medium => Some(2),
            Justification::High => Some(3),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml_util::W_NS;

    #[test]
    fn explicit_kashida_resolves_through_styles_and_direct_overrides() {
        let styles = format!(
            r#"<w:styles xmlns:w="{W_NS}">
          <w:docDefaults><w:pPrDefault><w:pPr><w:jc w:val="lowKashida"/></w:pPr></w:pPrDefault></w:docDefaults>
          <w:style w:type="paragraph" w:styleId="Base">
            <w:pPr><w:jc w:val="mediumKashida"/></w:pPr>
          </w:style>
          <w:style w:type="paragraph" w:styleId="Inherit"><w:basedOn w:val="Base"/></w:style>
          <w:style w:type="paragraph" w:styleId="Reset">
            <w:basedOn w:val="Base"/><w:pPr><w:jc w:val="both"/></w:pPr>
          </w:style>
        </w:styles>"#
        );
        let resolved = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".to_owned(),
            styles.as_bytes().to_vec(),
        )]));
        let style_modes = KashidaStyles::read(Some(styles.as_bytes()));
        for (properties, expected) in [
            ("", Some(1)),
            (r#"<w:pStyle w:val="Inherit"/>"#, Some(2)),
            (r#"<w:pStyle w:val="Reset"/>"#, None),
            (
                r#"<w:pStyle w:val="Inherit"/><w:jc w:val="highKashida"/>"#,
                Some(3),
            ),
            (r#"<w:pStyle w:val="Inherit"/><w:jc w:val="both"/>"#, None),
        ] {
            let paragraph = format!(r#"<w:p xmlns:w="{W_NS}"><w:pPr>{properties}</w:pPr></w:p>"#);
            let paragraph = Document::parse(&paragraph).unwrap();
            assert_eq!(
                style_modes.feature(&resolved, paragraph.root_element(), None, None),
                expected
            );
        }
    }
}
