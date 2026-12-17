use std::collections::HashMap;

use roxmltree::Document;

use crate::xml_util::{A_NS, attr_w, child_ns, child_w, desc_ns, is_ns};

pub(super) fn is_japanese_family(name: &str) -> bool {
    [
        "MS Gothic", "MS PGothic", "MS UI Gothic", "MS Mincho", "MS PMincho",
        "Yu Gothic", "Yu Mincho", "Meiryo", "メイリオ",
        "HG丸ｺﾞｼｯｸM-PRO", "HG平成丸ｺﾞｼｯｸ体W4",
    ].iter().any(|family| name.eq_ignore_ascii_case(family))
}

fn is_dengxian_face(name: &str) -> bool {
    let low = name.trim().to_lowercase();
    low == "dengxian"
        || low.starts_with("dengxian ")
        || low.starts_with('\u{7b49}')
}

fn has_narrow_lines_doc_grid(parts: &HashMap<String, Vec<u8>>) -> bool {
    let Some(bytes) = parts.get("word/document.xml") else {
        return false;
    };
    if !bytes.windows(7).any(|w| w == b"docGrid") {
        return false;
    }
    let Ok(xml) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(doc) = Document::parse(xml) else {
        return false;
    };
    doc.descendants().any(|node| {
        node.is_element()
            && crate::xml_util::is_w(node, "docGrid")
            && attr_w(node, "type").is_some_and(|t| t.eq_ignore_ascii_case("lines"))
            && attr_w(node, "linePitch")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .is_some_and(|pitch| pitch > 0 && pitch <= 325)
    })
}

/// The document default can use a theme slot without an explicit East Asian face.
/// East Asian themes can supply the font in the supplemental
/// `<a:font script="..."/>` element.
pub(super) fn japanese_default_face(
    parts: &HashMap<String, Vec<u8>>,
    language: Option<&str>,
) -> Option<String> {
    let styles = crate::styles::document_rel_part(parts, "/styles", "word/styles.xml")?;
    let styles = Document::parse(std::str::from_utf8(styles).ok()?).ok()?;
    let defaults = child_w(styles.root_element(), "docDefaults")?;
    let props = child_w(child_w(defaults, "rPrDefault")?, "rPr")?;
    let fonts = child_w(props, "rFonts")?;
    let script = language.and_then(crate::styles::Theme::ea_script_for_lang).or_else(|| {
        child_w(props, "lang")
            .and_then(|lang| attr_w(lang, "eastAsia"))
            .and_then(crate::styles::Theme::ea_script_for_lang)
    });
    let group_name = match attr_w(fonts, "eastAsiaTheme")? {
        "majorEastAsia" => "majorFont",
        "minorEastAsia" => "minorFont",
        _ => return None,
    };
    let theme = crate::styles::theme_part(parts)?;
    let theme = Document::parse(std::str::from_utf8(theme).ok()?).ok()?;
    let scheme = desc_ns(theme.root_element(), A_NS, "fontScheme")?;
    let group = child_ns(scheme, A_NS, group_name)?;
    let face = child_ns(group, A_NS, "ea")
        .and_then(|node| node.attribute("typeface"))
        .map(str::trim)
        .filter(|face| !face.is_empty())
        .or_else(|| {
            let script = script?;
            group
                .children()
                .filter(|node| is_ns(*node, A_NS, "font") && node.attribute("script") == Some(script))
                .filter_map(|node| node.attribute("typeface"))
                .map(str::trim)
                .find(|face| !face.is_empty())
        })?;
    if script == Some("Hans") && is_dengxian_face(face) && has_narrow_lines_doc_grid(parts) {
        return None;
    }
    Some(face.to_owned())
}

/// Keep a short continuation in a Japanese cell when fitting it on the first
/// line would require compressing fullwidth signs. Mixed and proportional runs
/// follow the usual line fitter.
#[cfg(test)]
pub(super) fn preserve_fullwidth_cell_wrap(text: &str, width_pt: f64, em_pt: f64) -> bool {
    if width_pt <= 0.0 || em_pt <= 0.0 {
        return false;
    }
    let Some(count) = text.chars().try_fold(0usize, |count, ch| {
        matches!(ch,
            '\u{3000}'..='\u{303f}' | '\u{3041}'..='\u{3096}' | '\u{30a0}'..='\u{30ff}'
            | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}' | '\u{ff01}'..='\u{ff60}' | '\u{ffe0}'..='\u{ffe6}'
            | '\u{20000}'..='\u{2fa1f}'
        ).then_some(count + 1)
    }) else {
        return false;
    };
    let overflow_pt = count as f64 * em_pt - width_pt;
    overflow_pt > 0.05 * em_pt && overflow_pt <= 2.0 * em_pt
}

#[cfg(test)]
mod tests {

    #[test]
    fn preserves_short_fullwidth_japanese_cell_continuations() {
        let text = "甲乙「丙」丁戊";
        assert!(super::preserve_fullwidth_cell_wrap(text, 72.0, 12.0));
        assert!(super::preserve_fullwidth_cell_wrap(text, 60.0, 12.0));
        assert!(!super::preserve_fullwidth_cell_wrap(text, 84.0, 12.0));
        assert!(!super::preserve_fullwidth_cell_wrap(text, 48.0, 12.0));
        assert!(!super::preserve_fullwidth_cell_wrap("甲乙123丙丁", 72.0, 12.0));
        assert!(!super::preserve_fullwidth_cell_wrap("甲乙ｶﾅ丙丁", 60.0, 12.0));
    }

    use super::*;

    #[test]
    fn default_theme_uses_linked_styles_and_resolves_unset_settings_language() {
        let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="styles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="layout/styles.xml"/>
        </Relationships>"#;
        let styles = br#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:eastAsiaTheme="minorEastAsia"/>
           <w:lang w:eastAsia="ko-KR"/></w:rPr></w:rPrDefault></w:docDefaults>
        </w:styles>"#;
        let theme = br#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <a:themeElements><a:fontScheme><a:minorFont><a:ea typeface=" "/>
            <a:font script="Hang" typeface="Malgun Gothic"/>
            <a:font script="Jpan" typeface="Yu Mincho"/>
          </a:minorFont></a:fontScheme></a:themeElements>
        </a:theme>"#;
        let mut parts = HashMap::from([
            ("word/_rels/document.xml.rels".into(), rels.to_vec()),
            ("word/layout/styles.xml".into(), styles.to_vec()),
            ("word/theme/theme1.xml".into(), theme.to_vec()),
        ]);
        assert_eq!(japanese_default_face(&parts, None).as_deref(), Some("Malgun Gothic"));
        assert_eq!(japanese_default_face(&parts, Some("ja-JP")).as_deref(), Some("Yu Mincho"));

        let styles = std::str::from_utf8(styles).unwrap().replace("<w:lang w:eastAsia=\"ko-KR\"/>", "");
        parts.insert("word/layout/styles.xml".into(), styles.into_bytes());
        assert_eq!(japanese_default_face(&parts, None), None);

        let theme = std::str::from_utf8(theme).unwrap().replace("typeface=\" \"", "typeface=\" MS Gothic \"");
        parts.insert("word/theme/theme1.xml".into(), theme.into_bytes());
        assert_eq!(japanese_default_face(&parts, None).as_deref(), Some("MS Gothic"));
    }

    #[test]
    fn japanese_default_uses_the_referenced_theme_group() {
        let theme = br#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <a:themeElements><a:fontScheme>
           <a:majorFont><a:ea typeface="Theme Heading"/><a:font script="Jpan" typeface="Ignored"/></a:majorFont>
           <a:minorFont><a:ea typeface=""/><a:font script="Hans" typeface="DengXian"/>
             <a:font script="Hang" typeface="Malgun Gothic"/>
             <a:font script="Hant" typeface="PMingLiU"/>
             <a:font script="Jpan" typeface="Yu Mincho"/></a:minorFont>
          </a:fontScheme></a:themeElements>
        </a:theme>"#;
        let mut parts = HashMap::from([("word/theme/theme1.xml".into(), theme.to_vec())]);
        for (slot, ja_exp, zh_exp, ko_exp, hant_exp) in [
            ("minorEastAsia", "Yu Mincho", "DengXian", "Malgun Gothic", "PMingLiU"),
            ("majorEastAsia", "Theme Heading", "Theme Heading", "Theme Heading", "Theme Heading"),
        ] {
            let styles = format!(r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
              <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:eastAsiaTheme="{slot}"/></w:rPr>
              </w:rPrDefault></w:docDefaults>
            </w:styles>"#);
            parts.insert("word/styles.xml".into(), styles.into_bytes());
            assert_eq!(japanese_default_face(&parts, Some("ja-JP")).as_deref(), Some(ja_exp));
            assert_eq!(japanese_default_face(&parts, Some("zh-CN")).as_deref(), Some(zh_exp));
            assert_eq!(japanese_default_face(&parts, Some("ko-KR")).as_deref(), Some(ko_exp));
            assert_eq!(japanese_default_face(&parts, Some("zh-TW")).as_deref(), Some(hant_exp));
            assert_eq!(japanese_default_face(&parts, Some("zh_Hant_HK")).as_deref(), Some(hant_exp));
        }
        // Narrow `lines` docGrid (<=325 twips) suppresses DengXian theme substitution.
        let styles = br#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:eastAsiaTheme="minorEastAsia"/></w:rPr>
          </w:rPrDefault></w:docDefaults>
        </w:styles>"#;
        parts.insert("word/styles.xml".into(), styles.to_vec());
        parts.insert(
            "word/document.xml".into(),
            br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
              <w:body><w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:body>
            </w:document>"#
                .to_vec(),
        );
        assert_eq!(japanese_default_face(&parts, Some("zh-CN")), None);
        assert_eq!(japanese_default_face(&parts, Some("ja-JP")).as_deref(), Some("Yu Mincho"));
    }
}
