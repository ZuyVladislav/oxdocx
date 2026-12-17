//! A WordprocessingML font slot may reference the theme's complex-script group
//! even when the characters in the slot use another writing system.

use std::collections::{HashMap, HashSet};

use roxmltree::{Document, Node};

use crate::xml_util::{A_NS, W_NS, attr_w, property_attr, child_ns, child_w, desc_ns, is_ns, is_w};

fn script_from_lang_tag(lang: &str) -> Option<String> {
    let mut tags = lang.trim().split(['-', '_']);
    let primary = tags.next()?.to_ascii_lowercase();
    if let Some(script) =
        tags.find(|tag| tag.len() == 4 && tag.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        return Some(script.to_owned());
    }
    Some(
        match primary.as_str() {
            "ar" | "fa" | "ur" | "ps" | "ug" => "Arab",
            "he" | "iw" | "yi" => "Hebr",
            "syr" => "Syrc",
            "dv" => "Thaa",
            "hi" | "mr" | "ne" | "sa" => "Deva",
            _ => return None,
        }
        .to_owned(),
    )
}

pub(super) fn complex_theme_faces(
    parts: &HashMap<String, Vec<u8>>,
    theme: &Document<'_>,
) -> [Option<String>; 2] {
    let script = bidi_theme_script(parts);
    let scheme = desc_ns(theme.root_element(), A_NS, "fontScheme");
    ["majorFont", "minorFont"].map(|group| {
        let group = child_ns(scheme?, A_NS, group)?;
        theme_typeface(child_ns(group, A_NS, "cs"))
            .or_else(|| {
                let script = script.as_deref()?;
                group.children()
                    .filter(|node| {
                        is_ns(*node, A_NS, "font")
                            && node.attribute("script")
                                .is_some_and(|tag| tag.eq_ignore_ascii_case(script))
                    })
                    .find_map(|node| theme_typeface(Some(node)))
            })
            .map(str::to_owned)
    })
}

fn theme_typeface<'a>(node: Option<Node<'a, '_>>) -> Option<&'a str> {
    node?.attribute("typeface").filter(|name| !name.is_empty())
}

/// Resolves the active complex-script OpenType script tag (e.g. `Arab`, `Hebr`)
/// from `settings.xml` (`w:themeFontLang/@w:bidi`), falling back to `styles.xml`
/// (`docDefaults/rPrDefault/rPr/lang/@w:bidi`) and finally to the dominant
/// Arabic/Hebrew Unicode script present in `word/document.xml`.
pub(crate) fn bidi_theme_script(parts: &HashMap<String, Vec<u8>>) -> Option<String> {
    let from_settings = crate::styles::document_rel_part(parts, "/settings", "word/settings.xml")
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|xml| Document::parse(xml).ok())
        .and_then(|doc| attr_w(child_w(doc.root_element(), "themeFontLang")?, "bidi").map(str::to_owned))
        .and_then(|lang| script_from_lang_tag(&lang));
    if from_settings.is_some() {
        return from_settings;
    }

    let from_styles = crate::styles::document_rel_part(parts, "/styles", "word/styles.xml")
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|xml| Document::parse(xml).ok())
        .and_then(|doc| {
            child_w(doc.root_element(), "docDefaults")
                .and_then(|dd| child_w(dd, "rPrDefault"))
                .and_then(|rd| child_w(rd, "rPr"))
                .and_then(|rpr| child_w(rpr, "lang"))
                .and_then(|lang| attr_w(lang, "bidi"))
                .map(str::to_owned)
        })
        .and_then(|lang| script_from_lang_tag(&lang));
    if from_styles.is_some() {
        return from_styles;
    }

    let doc_bytes = parts.get("word/document.xml")?;
    let has_rtl_lead_byte = doc_bytes
        .iter()
        .any(|&b| matches!(b, 0xD6..=0xDB | 0xDD | 0xE0));
    if !has_rtl_lead_byte {
        return None;
    }
    let doc_xml = std::str::from_utf8(doc_bytes).ok()?;
    let mut arab = 0usize;
    let mut hebr = 0usize;
    for ch in doc_xml.chars() {
        match ch {
            '\u{0600}'..='\u{06FF}' | '\u{0750}'..='\u{077F}' | '\u{08A0}'..='\u{08FF}' => {
                arab += 1;
            }
            '\u{0590}'..='\u{05FF}' => {
                hebr += 1;
            }
            _ => {}
        }
    }
    if arab == 0 && hebr == 0 {
        None
    } else if arab >= hebr {
        Some("Arab".to_owned())
    } else {
        Some("Hebr".to_owned())
    }
}

/// Prefer the Arabic-specific substitute on automatic single lines. The
/// calibrated static substitute retains its line edges on exact and minimum
/// line heights, where the variable face's outlines can overlap adjacent lines.
pub(crate) fn has_auto_traditional_arabic_lines(parts: &HashMap<String, Vec<u8>>) -> bool {
    let Some(story) = parts.get("word/document.xml") else {
        return false;
    };
    if !story.windows(b"Traditional Arabic".len()).any(|s| s.eq_ignore_ascii_case(b"Traditional Arabic")) {
        return false;
    }
    let Some(doc) = std::str::from_utf8(story).ok().and_then(|xml| Document::parse(xml).ok())
    else {
        return false;
    };
    let mut has_auto = false;
    for paragraph in doc.descendants().filter(|node| is_w(*node, "p")) {
        let Some(spacing) = paragraph.children().filter(|node| is_w(*node, "pPr"))
            .flat_map(|pr| pr.children().filter(|node| is_w(*node, "spacing"))).last()
        else {
            continue;
        };
        let uses_family = paragraph.descendants().filter(|node| is_w(*node, "rFonts")).any(|fonts| {
            ["ascii", "hAnsi", "cs"].iter().any(|slot| {
                attr_w(fonts, slot).is_some_and(|name| name.trim().eq_ignore_ascii_case("Traditional Arabic"))
            })
        });
        if !uses_family {
            continue;
        }
        match attr_w(spacing, "lineRule") {
            Some("exact" | "atLeast") => return false,
            Some("auto") if attr_w(spacing, "line").is_none_or(|value| value == "240") => {
                has_auto = true;
            }
            _ => {}
        }
    }
    has_auto
}

pub(crate) const EMBEDDED_BIZ_UDP_GOTHIC_METRICS: &str = "BIZ UDPゴシック (embedded metrics)";

fn is_biz_udp_gothic(name: &str) -> bool {
    ["BIZ UDPゴシック", "BIZ UDPGothic", "BIZ-UDPGothic"]
        .iter()
        .any(|family| name.trim().eq_ignore_ascii_case(family))
}

fn needs_embedded_biz_metrics(parts: &HashMap<String, Vec<u8>>, font_table: Option<&[u8]>) -> bool {
    if !crate::metrics::is_pure_rust()
        || !font_table.is_some_and(|table| {
            table.windows(3).any(|word| word.eq_ignore_ascii_case(b"BIZ"))
        })
    {
        return false;
    }
    crate::embedded_fonts::extract_embedded_fonts(parts).iter().any(|face| {
        !face.bold
            && !face.italic
            && is_biz_udp_gothic(&face.declared_family)
            && !crate::metrics::has_exact_font(&face.declared_family)
            && !crate::embedded_fonts::open_document_font_allowed(&face.data)
    })
}

/// European numeral groups inside a Traditional Arabic kashida run use the
/// authored Latin face at the complex-script size. Preserve the RTL run flag
/// so the surrounding text still controls the group's placement.
fn resolve_kashida_numeral_faces(xml: &str) -> Option<String> {
    if !(xml.contains("mediumKashida") || xml.contains("highKashida")) {
        return None;
    }
    let doc = Document::parse(xml).ok()?;
    let mut result = String::new();
    let mut copied = 0;
    for paragraph in doc.descendants().filter(|node| is_w(*node, "p")) {
        let properties = child_w(paragraph, "pPr");
        let alignment = properties.and_then(|pr| child_w(pr, "jc"));
        if !matches!(alignment.and_then(|jc| attr_w(jc, "val")), Some("mediumKashida" | "highKashida")) {
            continue;
        }
        for run in paragraph.children().filter(|node| is_w(*node, "r")) {
            let (Some(properties), Some(text)) = (child_w(run, "rPr"), child_w(run, "t")) else {
                continue;
            };
            if run.children().filter(Node::is_element).count() != 2
                || !crate::xml_util::onoff(child_w(properties, "rtl"), false)
                || crate::xml_util::onoff(child_w(properties, "cs"), false)
            {
                continue;
            }
            let Some(fonts) = child_w(properties, "rFonts") else {
                continue;
            };
            let (Some(complex), Some(latin)) = (property_attr(fonts, W_NS, "cs"), attr_w(fonts, "ascii")) else {
                continue;
            };
            if !complex.value().eq_ignore_ascii_case("Traditional Arabic")
                || latin.is_empty() || latin.eq_ignore_ascii_case(complex.value())
                || ["cstheme", "csTheme", "asciiTheme"].iter().any(|slot| attr_w(fonts, slot).is_some())
            {
                continue;
            }
            let Some(chars) = text.text() else { continue };
            if !chars.bytes().any(|byte| byte.is_ascii_digit())
                || !chars.chars().any(|ch| unicode_bidi::bidi_class(ch) == unicode_bidi::BidiClass::AL)
            {
                continue;
            }
            let Some(source) = text.first_child().filter(Node::is_text) else { continue };
            if text.children().count() != 1 || xml.get(source.range()) != Some(chars) {
                // Keep entity-bearing or compound text nodes in their original run.
                continue;
            }
            let latin = latin.replace('&', "&amp;").replace('"', "&quot;")
                .replace('\'', "&apos;").replace('<', "&lt;");
            let run_range = run.range();
            let font_range = complex.range_value();
            let source_range = source.range();
            if font_range.end > source_range.start {
                continue;
            }
            result.push_str(&xml[copied..run_range.start]);
            for group in chars.as_bytes().chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit()) {
                let digits = group[0].is_ascii_digit();
                result.push_str(&xml[run_range.start..font_range.start]);
                result.push_str(if digits { &latin } else { &xml[font_range.clone()] });
                result.push_str(&xml[font_range.end..source_range.start]);
                // Only ASCII digit boundaries can separate chunks of UTF-8.
                result.push_str(std::str::from_utf8(group).ok()?);
                result.push_str(&xml[source_range.end..run_range.end]);
            }
            copied = run_range.end;
        }
    }
    if copied == 0 {
        return None;
    }
    result.push_str(&xml[copied..]);
    Some(result)
}

pub(crate) fn resolve_cross_slot_themes(parts: &mut HashMap<String, Vec<u8>>) {
    for (name, bytes) in parts.iter_mut() {
        if name.starts_with("word/") && name.ends_with(".xml")
            && let Ok(xml) = std::str::from_utf8(bytes)
            && let Some(updated) = resolve_kashida_numeral_faces(xml)
        {
            *bytes = updated.into_bytes();
        }
    }
    let arabic_fallbacks = absent_arabic_font_fallbacks(parts);
    let has_bidi_theme = parts.iter().any(|(name, bytes)| {
        name.starts_with("word/")
            && name.ends_with(".xml")
            && bytes.windows(4).any(|w| w == b"Bidi")
    });
    let has_japanese_aliases = parts.iter().any(|(name, bytes)| {
        name.starts_with("word/") && name.ends_with(".xml")
            && std::str::from_utf8(bytes).is_ok_and(may_have_fullwidth_font)
    });
    let font_table_path =
        crate::styles::document_rel_part_path(parts, "/fontTable", "word/fontTable.xml");
    let font_table = font_table_path.as_ref().and_then(|path| parts.get(path));
    let use_embedded_biz_metrics = needs_embedded_biz_metrics(parts, font_table.map(Vec::as_slice));
    if !has_bidi_theme && arabic_fallbacks.is_empty() && !has_japanese_aliases && !use_embedded_biz_metrics {
        return;
    }
    let embedded_names = font_table
        .filter(|_| has_japanese_aliases)
        .and_then(|table| std::str::from_utf8(table).ok())
        .and_then(|xml| Document::parse(xml).ok())
        .map_or_else(HashSet::new, |table| {
            table.root_element().children()
                .filter(|node| is_w(*node, "font"))
                .filter(|node| {
                    ["embedRegular", "embedBold", "embedItalic", "embedBoldItalic"].iter()
                        .any(|tag| child_w(*node, tag).is_some())
                })
                .filter_map(|node| attr_w(node, "name").map(str::to_lowercase))
                .collect()
        });
    let faces = if has_bidi_theme {
        let theme = crate::styles::theme_part(parts)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|xml| Document::parse(xml).ok());
        let resolved = theme.as_ref()
            .map_or([None, None], |doc| complex_theme_faces(parts, doc))
            .map(|face| face.unwrap_or_else(|| "Times New Roman".to_owned()));
        Some(resolved)
    } else {
        None
    };
    for (name, bytes) in parts.iter_mut() {
        if !name.starts_with("word/")
            || !name.ends_with(".xml")
            || name == "word/fontTable.xml"
            || font_table_path.as_deref() == Some(name.as_str())
        {
            continue;
        }
        let Ok(xml) = std::str::from_utf8(bytes) else {
            continue;
        };
        let mut updated: Option<String> = None;
        if let Some(ref f) = faces {
            if let Some(res) = resolve_part(xml, f) {
                updated = Some(res);
            }
        }
        if !arabic_fallbacks.is_empty() {
            let src = updated.as_deref().unwrap_or(xml);
            if let Some(res) = apply_arabic_font_fallbacks(src, &arabic_fallbacks) {
                updated = Some(res);
            }
        }
        if has_japanese_aliases {
            let src = updated.as_deref().unwrap_or(xml);
            if may_have_fullwidth_font(src)
                && let Some(res) = rewrite_run_font_slots(src, &["eastAsia"], |name| {
                    // Only normalize fullwidth Japanese MS spellings; keep hyphenated
                    // aliases like "MS-PGothic" untouched so theme fallback stays intact.
                    if !name.chars().any(|c| matches!(c, 'Ｍ' | 'ｍ' | 'Ｓ' | 'ｓ' | '　')) {
                        return None;
                    }
                    let canonical = crate::metrics::ms_japanese_family(name)?;
                    (!name.eq_ignore_ascii_case(canonical)
                        && !matches!(name, "ＭＳ ゴシック" | "ＭＳ Ｐゴシック" | "ＭＳ 明朝" | "ＭＳ Ｐ明朝")
                        && !embedded_names.contains(&name.to_lowercase()))
                        .then_some(canonical)
                })
            {
                updated = Some(res);
            }
        }
        if use_embedded_biz_metrics {
            let src = updated.as_deref().unwrap_or(xml);
            // The authored family name alone does not establish Word's font metrics.
            // A valid embedded face can supply its metrics even when the Open profile
            // renders the glyphs with a different font.
            if let Some(res) = rewrite_run_font_slots(src, &["ascii", "hAnsi", "eastAsia"], |name| {
                is_biz_udp_gothic(name).then_some(EMBEDDED_BIZ_UDP_GOTHIC_METRICS)
            }) {
                updated = Some(res);
            }
        }
        if let Some(res) = updated {
            *bytes = res.into_bytes();
        }
    }
}

/// Identifies absent, non-embedded Arabic/Urdu non-serif fonts in `fontTable.xml`
/// that omit `<w:altName>` and advertise Windows-1256 Arabic (`csb0 & 0x40`)
/// without European/Hebrew/CJK codepages (`0x000F_003E`), mapping them to Arial
/// per MS Word's font substitution behavior.
fn absent_arabic_font_fallbacks(parts: &HashMap<String, Vec<u8>>) -> HashMap<String, &'static str> {
    let Some(ft_path) =
        crate::styles::document_rel_part_path(parts, "/fontTable", "word/fontTable.xml")
    else {
        return HashMap::new();
    };
    let Some(ft_raw) = parts.get(&ft_path) else {
        return HashMap::new();
    };
    if !ft_raw.windows(4).any(|w| w == b"csb0") {
        return HashMap::new();
    }
    // Fast byte prefilter: skip XML parsing of fontTable.xml on documents without
    // any Arabic-block UTF-8 text (U+0600..=U+06FF -> 0xD8..=0xDB, 0x80..=0xBF).
    let has_arabic_story = parts.iter().any(|(name, bytes)| {
        name.starts_with("word/")
            && name.ends_with(".xml")
            && name != "word/fontTable.xml"
            && name != &ft_path
            && bytes
                .windows(2)
                .any(|w| (0xD8..=0xDB).contains(&w[0]) && (w[1] & 0xC0) == 0x80)
    });
    if !has_arabic_story {
        return HashMap::new();
    }
    let Some(doc) = std::str::from_utf8(ft_raw)
        .ok()
        .and_then(|xml| Document::parse(xml).ok())
    else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for font in doc.root_element().children().filter(|n| is_w(*n, "font")) {
        let Some(declared) = attr_w(font, "name").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if child_w(font, "altName").is_some()
            || child_w(font, "embedRegular").is_some()
            || child_w(font, "embedBold").is_some()
            || child_w(font, "embedItalic").is_some()
            || child_w(font, "embedBoldItalic").is_some()
        {
            continue;
        }
        let family_kind = child_w(font, "family")
            .and_then(|f| attr_w(f, "val"))
            .map(str::trim)
            .unwrap_or("auto");
        let non_serif = family_kind.eq_ignore_ascii_case("auto")
            || family_kind.eq_ignore_ascii_case("swiss");
        if !non_serif {
            continue;
        }
        let csb0 = child_w(font, "sig")
            .and_then(|s| attr_w(s, "csb0"))
            .and_then(|hex| u32::from_str_radix(hex.trim(), 16).ok())
            .unwrap_or(0);
        if (csb0 & 0x0000_0040) == 0 || (csb0 & 0x000F_003E) != 0 {
            continue;
        }
        let low = declared.to_ascii_lowercase();
        let is_known_builtin = matches!(
            low.as_str(),
            "arial"
                | "times new roman"
                | "calibri"
                | "tahoma"
                | "segoe ui"
                | "simplified arabic"
                | "traditional arabic"
                | "arabic typesetting"
                | "sakkal majalla"
                | "urdu typesetting"
        );
        if is_known_builtin || crate::metrics::has_exact_font(declared) {
            continue;
        }
        map.insert(low, "Arial");
    }
    map
}

fn may_have_fullwidth_font(xml: &str) -> bool {
    xml.contains("rFonts")
        && (xml.contains(['Ｍ', 'ｍ', 'Ｓ', 'ｓ', '　']) || xml.contains("&#"))
}

fn apply_arabic_font_fallbacks(
    xml: &str,
    fallbacks: &HashMap<String, &'static str>,
) -> Option<String> {
    rewrite_run_font_slots(xml, &["ascii", "hAnsi", "cs"], |name| {
        fallbacks.get(&name.trim().to_ascii_lowercase()).copied()
    })
}

fn rewrite_run_font_slots(
    xml: &str,
    slots: &[&str],
    substitute: impl Fn(&str) -> Option<&'static str>,
) -> Option<String> {
    if !xml.contains("rFonts") {
        return None;
    }
    let doc = Document::parse(xml).ok()?;
    let mut edits = Vec::new();
    for node in doc.descendants().filter(|n| is_w(*n, "rFonts")) {
        for &slot in slots {
            let Some(attr) = property_attr(node, W_NS, slot) else {
                continue;
            };
            if let Some(target) = substitute(attr.value()) {
                edits.push((attr.range_value(), target));
            }
        }
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut result = String::with_capacity(xml.len());
    let mut pos = 0;
    for (range, value) in edits {
        result.push_str(&xml[pos..range.start]);
        result.push_str(value);
        pos = range.end;
    }
    result.push_str(&xml[pos..]);
    Some(result)
}

fn resolve_part(xml: &str, faces: &[String; 2]) -> Option<String> {
    if !xml.contains("Bidi")
        || !(xml.contains("asciiTheme")
            || xml.contains("hAnsiTheme")
            || xml.contains("eastAsiaTheme"))
    {
        return None;
    }
    let doc = Document::parse(xml).ok()?;
    let mut edits = Vec::new();
    for node in doc.descendants().filter(|n| is_w(*n, "rFonts")) {
        for (theme_key, slot) in [
            ("asciiTheme", "ascii"),
            ("hAnsiTheme", "hAnsi"),
            ("eastAsiaTheme", "eastAsia"),
        ] {
            let Some(attr) = property_attr(node, W_NS, theme_key) else {
                continue;
            };
            let face = match attr.value() {
                "majorBidi" => &faces[0],
                "minorBidi" => &faces[1],
                _ => continue,
            };
            let face = face
                .replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('\'', "&apos;")
                .replace('<', "&lt;");
            if let Some(explicit) = property_attr(node, W_NS, slot) {
                edits.push((explicit.range_value(), face));
                edits.push((attr.range(), String::new()));
            } else {
                let qname = &xml[attr.range_qname()];
                let prefix = qname.strip_suffix(theme_key)?;
                edits.push((attr.range(), format!("{prefix}{slot}=\"{face}\"")));
            }
        }
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut result = String::with_capacity(xml.len());
    let mut pos = 0;
    for (range, value) in edits {
        result.push_str(&xml[pos..range.start]);
        result.push_str(&value);
        pos = range.end;
    }
    result.push_str(&xml[pos..]);
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_default_namespace_font_slots_without_creating_duplicates() {
        let xml = format!(r#"<rFonts xmlns="{W_NS}" ascii="Cached" asciiTheme="minorBidi" hAnsiTheme="majorBidi"/>"#);
        let rewritten = resolve_part(&xml, &["Major".into(), "Minor".into()]).unwrap();
        let doc = Document::parse(&rewritten).unwrap();
        assert_eq!(doc.root_element().attribute("ascii"), Some("Minor"));
        assert_eq!(doc.root_element().attribute("hAnsi"), Some("Major"));
        assert_eq!(doc.root_element().attributes().len(), 2);
    }

    #[test]
    fn localized_east_asian_font_aliases_bind_the_run_slot() {
        let xml = format!(
            r#"<w:rFonts xmlns:w="{W_NS}" w:ascii="Century" w:eastAsia="ＭＳ　Ｐゴシック"/>"#,
        );
        let mut parts = HashMap::from([("word/document.xml".into(), xml.into_bytes())]);
        resolve_cross_slot_themes(&mut parts);
        let rewritten = std::str::from_utf8(&parts["word/document.xml"]).unwrap();
        assert!(rewritten.contains(r#"w:eastAsia="MS PGothic""#));
        assert!(rewritten.contains(r#"w:ascii="Century""#));

        let fonts = format!(
            r#"<w:fonts xmlns:w="{W_NS}"><w:font w:name="ＭＳ　Ｐゴシック"><w:embedRegular/></w:font></w:fonts>"#,
        );
        let authored = format!(
            r#"<w:rFonts xmlns:w="{W_NS}" w:eastAsia="ＭＳ　Ｐゴシック"/>"#,
        ).into_bytes();
        parts.insert("word/document.xml".into(), authored.clone());
        parts.insert("word/fontTable.xml".into(), fonts.into_bytes());
        resolve_cross_slot_themes(&mut parts);
        assert_eq!(parts["word/document.xml"], authored);
    }

    #[test]
    fn complex_theme_uses_the_devanagari_language_and_explicit_faces() {
        let parts = HashMap::from([(
            "word/settings.xml".into(),
            format!(
                r#"<w:settings xmlns:w="{W_NS}"><w:themeFontLang w:bidi="mr-IN"/></w:settings>"#
            ).into_bytes(),
        )]);
        let xml = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:cs typeface=""/><a:font script="Deva" typeface="Mangal"/></a:majorFont>
                <a:minorFont><a:cs typeface="Explicit"/><a:font script="Deva" typeface="Mangal"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let theme = Document::parse(&xml).unwrap();
        assert_eq!(
            complex_theme_faces(&parts, &theme),
            [Some("Mangal".into()), Some("Explicit".into())],
        );
    }

    #[test]
    fn a_latin_slot_can_reference_a_complex_theme_face() {
        let xml = format!(
            r#"<q:rFonts xmlns:q="{W_NS}" q:ascii="Cached" q:asciiTheme = 'majorBidi'
            q:hAnsiTheme="minorBidi" q:eastAsiaTheme="majorEastAsia" q:cstheme="minorBidi"/>"#
        );
        let resolved = resolve_part(&xml, &["A & B".into(), "C's".into()]).unwrap();
        let doc = Document::parse(&resolved).unwrap();
        let node = doc.root_element();
        assert_eq!(attr_w(node, "ascii"), Some("A & B"));
        assert_eq!(attr_w(node, "hAnsi"), Some("C's"));
        assert_eq!(attr_w(node, "eastAsiaTheme"), Some("majorEastAsia"));
        assert_eq!(attr_w(node, "cstheme"), Some("minorBidi"));
    }

    #[test]
    fn kashida_numeral_groups_retain_the_complex_size_and_use_the_ascii_face() {
        let xml = format!(r#"<w:p xmlns:w="{W_NS}"><w:pPr><w:jc w:val="mediumKashida"/></w:pPr>
            <w:r><w:rPr><w:rFonts w:ascii="A &amp; B" w:cs="Traditional Arabic"/>
                <w:rtl/><w:szCs w:val="28"/></w:rPr><w:t xml:space="preserve">عام 2026 نص</w:t></w:r>
        </w:p>"#);
        let resolved = resolve_kashida_numeral_faces(&xml).unwrap();
        let doc = Document::parse(&resolved).unwrap();
        let runs = doc.root_element().children().filter(|n| is_w(*n, "r"));
        let mut segments = Vec::new();
        for run in runs {
            let props = child_w(run, "rPr").unwrap();
            assert_eq!(attr_w(child_w(props, "szCs").unwrap(), "val"), Some("28"));
            assert!(child_w(props, "rtl").is_some());
            segments.push((
                child_w(run, "t").unwrap().text().unwrap(),
                attr_w(child_w(props, "rFonts").unwrap(), "cs").unwrap(),
            ));
        }
        assert_eq!(segments, [("عام ", "Traditional Arabic"), ("2026", "A & B"), (" نص", "Traditional Arabic")]);
        assert!(resolve_kashida_numeral_faces(&resolved).is_none());
        assert!(resolve_kashida_numeral_faces(&xml.replace("mediumKashida", "both")).is_none());
    }

    #[test]
    fn traditional_arabic_auto_spacing_prefers_the_arabic_substitute() {
        let paragraph = |rule| format!(r#"<w:p>
            <w:pPr><w:spacing w:lineRule="{rule}" w:line="240"/></w:pPr>
            <w:r><w:rPr><w:rFonts w:cs="Traditional Arabic"/></w:rPr><w:t>نص</w:t></w:r>
        </w:p>"#);
        let body = paragraph("auto");
        let parts = |extra: &str| HashMap::from([(
            "word/document.xml".to_owned(),
            format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}{extra}</w:body></w:document>"#)
                .into_bytes(),
        )]);
        assert!(has_auto_traditional_arabic_lines(&parts("")));
        assert!(!has_auto_traditional_arabic_lines(&parts(&paragraph("atLeast"))));
        assert!(!has_auto_traditional_arabic_lines(&parts(&paragraph("exact"))));
    }

    #[test]
    fn absent_arabic_font_fallbacks_resolve_to_arial() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/fontTable.xml".into(),
            format!(
                r#"<w:fonts xmlns:w="{W_NS}">
                    <w:font w:name="Jameel Noori Nastaleeq"><w:family w:val="auto"/><w:sig w:csb0="00000041"/></w:font>
                    <w:font w:name="Alt Nastaleeq"><w:altName w:val="Times New Roman"/><w:family w:val="auto"/><w:sig w:csb0="00000041"/></w:font>
                </w:fonts>"#
            )
            .into_bytes(),
        );
        parts.insert(
            "word/document.xml".into(),
            format!(
                r#"<w:document xmlns:w="{W_NS}"><w:rFonts w:cs="Jameel Noori Nastaleeq"/><w:rFonts w:cs="Alt Nastaleeq"/><w:t>اردو</w:t></w:document>"#
            )
            .into_bytes(),
        );
        resolve_cross_slot_themes(&mut parts);
        let out = std::str::from_utf8(parts.get("word/document.xml").unwrap()).unwrap();
        assert!(out.contains(r#"w:cs="Arial""#));
        assert!(out.contains(r#"w:cs="Alt Nastaleeq""#));
    }

    #[test]
    fn cross_slot_theme_falls_back_to_styles_lang_and_document_script() {
        let theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:cs typeface=""/><a:font script="Arab" typeface="Times New Roman"/><a:font script="Hebr" typeface="David"/></a:majorFont>
                <a:minorFont><a:cs typeface=""/><a:font script="Arab" typeface="Arial"/><a:font script="Hebr" typeface="Tahoma"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let doc_arab = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body><w:p><w:r><w:rPr><w:rFonts w:asciiTheme="minorBidi" w:hAnsiTheme="minorBidi"/></w:rPr><w:t>مرحبا</w:t></w:r></w:p></w:body></w:document>"#
        );
        let styles_arab = format!(
            r#"<w:styles xmlns:w="{W_NS}"><w:docDefaults><w:rPrDefault><w:rPr><w:lang w:val="en-US" w:bidi="ar-SA"/></w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#
        );

        // Fallback via styles.xml (linked through document.xml.rels) without themeFontLang.
        let rels = format!(
            r#"<Relationships xmlns="{}">
                <Relationship Id="r1" Type="{}/styles" Target="styles2.xml"/>
                <Relationship Id="r2" Type="{}/theme" Target="theme/theme2.xml"/>
            </Relationships>"#,
            crate::xml_util::PKG_REL_NS,
            crate::xml_util::R_NS,
            crate::xml_util::R_NS,
        );
        let mut parts_styles = HashMap::from([
            ("word/_rels/document.xml.rels".into(), rels.into_bytes()),
            ("word/styles2.xml".into(), styles_arab.into_bytes()),
            ("word/theme/theme2.xml".into(), theme.as_bytes().to_vec()),
            ("word/document.xml".into(), doc_arab.as_bytes().to_vec()),
        ]);
        resolve_cross_slot_themes(&mut parts_styles);
        let out_styles = std::str::from_utf8(parts_styles.get("word/document.xml").unwrap()).unwrap();
        assert!(out_styles.contains(r#"w:ascii="Arial""#), "got: {out_styles}");
        assert!(out_styles.contains(r#"w:hAnsi="Arial""#), "got: {out_styles}");

        // Fallback via Hebrew Unicode script in document.xml when settings and styles lack bidi lang.
        let doc_hebr = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body><w:p><w:r><w:rPr><w:rFonts w:asciiTheme="minorBidi" w:hAnsiTheme="majorBidi"/></w:rPr><w:t>שלום</w:t></w:r></w:p></w:body></w:document>"#
        );
        let mut parts_hebr = HashMap::from([
            ("word/theme/theme1.xml".into(), theme.into_bytes()),
            ("word/document.xml".into(), doc_hebr.into_bytes()),
        ]);
        resolve_cross_slot_themes(&mut parts_hebr);
        let out_hebr = std::str::from_utf8(parts_hebr.get("word/document.xml").unwrap()).unwrap();
        assert!(out_hebr.contains(r#"w:ascii="Tahoma""#), "got: {out_hebr}");
        assert!(out_hebr.contains(r#"w:hAnsi="David""#), "got: {out_hebr}");
    }
}
