use std::{borrow::Cow, collections::HashMap};

use roxmltree::Node;
use unicode_bidi::{BidiClass, bidi_class};

use crate::compiler::typst_str;
use crate::metrics::{
    get_font_metrics, has_exact_font, is_pure_rust, normalize_font_name, typst_font_expr,
};
use crate::styles::{RPr, StyleResolver};
use crate::xml_util::{attr_w, child_w, int_attr, is_w, onoff};

#[path = "../../../vendor/typst-layout/src/inline/rtl_face.rs"]
mod rtl_face;

pub(crate) mod complex_theme;
pub(crate) mod native_faces;

pub(crate) fn line_metrics(family: &str, bold: bool) -> Option<(f64, f64)> {
    rtl_face::line_metrics(requested_family(family), bold)
}

pub(crate) fn typo_metrics(family: &str, bold: bool) -> Option<(f64, f64)> {
    rtl_face::typo_metrics(requested_family(family), bold)
}

fn requested_family(family: &str) -> &str {
    let family = family.trim().trim_matches(['"', '\'']);
    // The style resolver maps an available derivative to its Typst family.
    if family.eq_ignore_ascii_case("David Libre") {
        "David"
    } else {
        family
    }
}

pub(crate) fn uses_portable_arabic_edges(family: &str) -> bool {
    ["Simplified Arabic", "Traditional Arabic", "Arabic Typesetting", "Sakkal Majalla"]
        .iter().any(|name| family.eq_ignore_ascii_case(name))
        && (is_pure_rust() || !has_exact_font("Times New Roman"))
}

/// Keep the requested family visible to the shaper when it is unavailable.
/// The font book resolves the remaining names from the current environment.
pub(crate) fn complex_font_expr(family: &str) -> Option<String> {
    let family = requested_family(family);
    let lower = family.to_ascii_lowercase();
    let fallbacks: &[&str] = match lower.as_str() {
        "traditional arabic" if crate::metrics::doc_prefers_noto_arabic() => &[
            "Noto Naskh Arabic",
            "Amiri",
            "Noto Sans Arabic",
            "DejaVu Sans",
            "Liberation Serif",
        ],
        "simplified arabic" | "traditional arabic" | "arabic typesetting" | "sakkal majalla" => {
            if is_pure_rust() {
                // Prefer static Naskh/Amiri faces when installed, then static DejaVu Sans
                // (4 static weights, single-glyph presentation forms, compatible hhea box)
                // ahead of variable Noto Sans Arabic (tall 2.11em box and decomposed marks).
                &[
                    "Noto Naskh Arabic",
                    "Amiri",
                    "DejaVu Sans",
                    "Noto Sans Arabic",
                    "Liberation Serif",
                ]
            } else {
                &[
                    "Times New Roman",
                    "Noto Naskh Arabic",
                    "Amiri",
                    "Noto Sans Arabic",
                    "DejaVu Sans",
                ]
            }
        }
        "david" => &[
            "David Libre",
            "Liberation Serif",
            "Noto Serif Hebrew",
            "Noto Sans Hebrew",
            "DejaVu Sans",
        ],
        "frankruehl" | "frank ruehl" => &[
            "Frank Ruhl Hofshi",
            "Frank Ruehl CLM",
            "Noto Serif Hebrew",
            "Liberation Serif",
            "Noto Sans Hebrew",
            "DejaVu Sans",
        ],
        "miriam" => &[
            "Miriam Libre",
            "Miriam CLM",
            "Noto Sans Hebrew",
            "Liberation Sans",
            "DejaVu Sans",
        ],
        "narkisim" => &[
            "Noto Serif Hebrew",
            "Liberation Serif",
            "Noto Sans Hebrew",
            "DejaVu Sans",
        ],
        _ => return None,
    };
    if has_exact_font(family) {
        return None;
    }
    let mut names = vec![typst_str(family)];
    for fallback in fallbacks {
        let available = has_exact_font(fallback);
        let name = if available {
            typst_str(&normalize_font_name(Some(fallback)))
        } else {
            typst_str(fallback)
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Some(format!("({})", names.join(", ")))
}

pub(crate) fn empty_cell_mark_size(p: Node, props: &crate::styles::PPr) -> Option<f64> {
    if !p.parent().is_some_and(|parent| is_w(parent, "tc")) {
        return None;
    }
    empty_bidi_mark_size(p, props)
}

/// In an empty bidi paragraph the mark keeps the Latin face, but its
/// line box uses the complex-script size. Explicit RTL marks have their own
/// face resolution and direct mark sizes override the paragraph style.
pub(crate) fn empty_bidi_mark_size(p: Node, props: &crate::styles::PPr) -> Option<f64> {
    let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
    if !props.bidi || mark.rtl || props.line_rule.as_deref().unwrap_or("auto") != "auto"
        || !p.children().filter(Node::is_element).all(|n| is_w(n, "pPr"))
        || child_w(p, "pPr").and_then(|pr| child_w(pr, "rPr"))
            .is_some_and(|pr| child_w(pr, "sz").is_some())
    {
        return None;
    }
    mark.complex.size_pt.filter(|size| *size > 0.0 && *size != mark.size_pt)
}

/// Apply the complex-script formatting to a paragraph mark resolved by the
/// paragraph styles. An RTL mark uses the same slot as an RTL run.
pub(crate) fn resolve_complex_paragraph_mark(mark: &mut RPr) {
    if !mark.rtl || !mark.complex.font.as_deref().is_some_and(|name|
        line_metrics(name, mark.complex.bold.unwrap_or(false)).is_some())
    {
        return;
    }
    if let Some(family) = &mark.complex.font {
        mark.font.clone_from(family);
    }
    if let Some(size) = mark.complex.size_pt {
        mark.size_pt = size;
    }
    mark.bold = mark.complex.bold.unwrap_or(false);
    mark.italic = mark.complex.italic.unwrap_or(false);
}

/// Tracking can make a directional mark affect a line break even though the
/// mark itself has no advance. Keep the established wrapping when an RTL run
/// or style specifies nonzero character spacing.
pub(crate) fn has_rtl_character_spacing(parts: &HashMap<String, Vec<u8>>) -> bool {
    let rtl = |c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL);
    parts
        .iter()
        .filter(|(name, _)| name.starts_with("word/") && name.ends_with(".xml"))
        .filter_map(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .filter(|xml| xml.contains("spacing") && xml.contains("rPr"))
        .filter_map(|xml| roxmltree::Document::parse(xml).ok())
        .any(|doc| {
            doc.descendants().filter(|&node| is_w(node, "rPr")).any(|props| {
                let tracked = props.children().filter(|&node| is_w(node, "spacing")).last()
                    .and_then(|spacing| int_attr(Some(spacing), "val"))
                    .is_some_and(|value| value != 0);
                tracked && (onoff(child_w(props, "rtl"), false)
                    || props.parent().filter(|&node| is_w(node, "r")).is_some_and(|run| {
                        run.children().filter(|&node| is_w(node, "t") || is_w(node, "delText"))
                            .filter_map(|node| node.text()).any(|text| text.chars().any(rtl))
                    }))
            })
        })
}

/// OOXML w:rtl directs neutral and selected weak characters to the RTL run.
/// Let Typst's Unicode BiDi pass arrange the strong letters and numbers.
pub(crate) fn mark_rtl_neutrals(text: &str) -> Cow<'_, str> {
    const RTL_MARK: char = '\u{200f}';

    let neutral = |c: char| matches!(bidi_class(c), BidiClass::WS | BidiClass::ON | BidiClass::ES);
    // Per Unicode UAX #9 (W1/X9), nonspacing marks and boundary neutrals
    // inherit the preceding character's class and must not split an RTL script run.
    let transparent = |c: char| matches!(bidi_class(c), BidiClass::NSM | BidiClass::BN);
    let rtl = |c: char| matches!(bidi_class(c), BidiClass::R | BidiClass::AL);
    let latin = |c: char| bidi_class(c) == BidiClass::L;
    let number = |c: char| matches!(bidi_class(c), BidiClass::EN | BidiClass::AN);

    let mut output = String::new();
    let mut chars = text.char_indices().peekable();
    let mut previous = None;
    let mut copied = 0;
    while let Some((start, c)) = chars.next() {
        if !neutral(c) {
            if !transparent(c) {
                previous = Some(c);
            }
            continue;
        }
        // Keep a following nonspacing mark or join control in the same span as
        // its neutral predecessor when inserting directional marks.
        let (mut last_index, mut last) = (start, c);
        let mut end = start + c.len_utf8();
        while let Some((index, ch)) = chars.next_if(|&(_, ch)| neutral(ch) || transparent(ch)) {
            if neutral(ch) {
                (last_index, last) = (index, ch);
            }
            end = index + ch.len_utf8();
        }
        let next = chars.peek().map(|&(_, ch)| ch);
        let stays_in_script = previous.zip(next).is_some_and(|(left, right)| {
            (rtl(left) && rtl(right)) || (latin(left) && latin(right))
        });
        let stays_in_token = start == last_index && previous.zip(next).is_some_and(|(left, right)| {
            (number(left) && number(right) && matches!(c, '-' | '/' | '\u{2212}'))
                || (left.is_ascii_alphanumeric() && right.is_ascii_alphanumeric()
                    && matches!(c, '-' | '/'))
        });

        // Word preserves LTR phrases and identifiers within a mixed-direction
        // run. Neutrals already surrounded by RTL letters resolve the same way
        // without introducing directional marks into the shaped text.
        // UAX #9 rules W6 and N1 resolve a common separator and the
        // following space to RTL when both neighbors are strong RTL letters.
        // Preserve directional marks at run boundaries and in mixed tokens.
        let stays_after_rtl_separator = start == last_index
            && c == ' '
            && previous.is_some_and(|ch| bidi_class(ch) == BidiClass::CS && !ch.is_whitespace())
            && next.is_some_and(rtl)
            && text[..start]
                .chars()
                .rev()
                .filter(|&ch| !transparent(ch))
                .nth(1)
                .is_some_and(rtl)
            && !crate::metrics::doc_has_rtl_character_spacing();

        if !stays_in_script && !stays_in_token && !stays_after_rtl_separator {
            output.push_str(&text[copied..start]);
            // Reuse authored marks at the boundary of the neutral span.
            if previous != Some(RTL_MARK) {
                output.push(RTL_MARK);
            }
            output.push_str(&text[start..end]);
            if next != Some(RTL_MARK) {
                output.push(RTL_MARK);
            }
            copied = end;
        }
        previous = Some(last);
    }
    if copied == 0 {
        Cow::Borrowed(text)
    } else {
        output.push_str(&text[copied..]);
        Cow::Owned(output)
    }
}

/// Keeps the direction of a mixed-script run independent of its cell's
/// paragraph direction. An explicit RTL run starts at its right edge;
/// otherwise, Unicode first-strong resolution determines its direction.
pub(crate) fn isolate_mixed_cell_run(text: &str, rtl: bool) -> Cow<'_, str> {
    if text.contains(['\u{202a}', '\u{202b}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}']) {
        return Cow::Borrowed(text);
    }
    let mut has_left = false;
    let mut has_right = false;
    for c in text.chars() {
        match bidi_class(c) {
            BidiClass::L => has_left = true,
            BidiClass::R | BidiClass::AL if c != '\u{200f}' => has_right = true,
            _ => {}
        }
        if has_left && has_right {
            let start = if rtl { '\u{2067}' } else { '\u{2068}' };
            return Cow::Owned(format!("{start}{text}\u{2069}"));
        }
    }
    Cow::Borrowed(text)
}

pub(crate) struct RubyRun {
    pub(crate) text: String,
    pub(crate) style: RPr,
}

pub(crate) struct Ruby {
    pub(crate) base: Vec<RubyRun>,
    pub(crate) guide: Vec<RubyRun>,
    alignment: &'static str,
    distribute: Option<bool>,
    raise_pt: Option<f64>,
    language: Option<String>,
}

impl Ruby {
    pub(crate) fn parse(node: Node, styles: &StyleResolver, parent: &RPr) -> Option<Self> {
        let properties = child_w(node, "rubyPr");
        let value = |tag| {
            properties
                .and_then(|p| child_w(p, tag))
                .and_then(|n| attr_w(n, "val"))
        };
        let number = |tag| int_attr(properties.and_then(|p| child_w(p, tag)), "val");
        let base_size = number("hpsBaseText")
            .filter(|v| *v > 0)
            .map(|v| v as f64 / 2.0);
        let guide_size = number("hps")
            .filter(|v| *v > 0)
            .map(|v| v as f64 / 2.0)
            .unwrap_or((base_size.unwrap_or(parent.size_pt) * 0.5).max(0.5));

        let base = Self::runs(child_w(node, "rubyBase")?, styles, parent, base_size);
        if base.is_empty() {
            return None;
        }
        let guide = child_w(node, "rt")
            .map(|r| Self::runs(r, styles, parent, Some(guide_size)))
            .unwrap_or_default();
        let alignment = match value("rubyAlign") {
            Some("left") => "left",
            Some("right" | "rightVertical") => "right",
            _ => "center",
        };
        let distribute = match value("rubyAlign") {
            Some("distributeLetter") => Some(false),
            Some("distributeSpace") => Some(true),
            _ => None,
        };
        let language = value("lid")
            .and_then(|v| v.split('-').next())
            .filter(|v| (2..=3).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphabetic()))
            .map(str::to_ascii_lowercase);
        Some(Self {
            base,
            guide,
            alignment,
            distribute,
            raise_pt: number("hpsRaise").map(|v| v as f64 / 2.0),
            language,
        })
    }

    fn runs(node: Node, styles: &StyleResolver, parent: &RPr, size: Option<f64>) -> Vec<RubyRun> {
        node.descendants()
            .filter(|r| is_w(*r, "r"))
            .filter(|r| {
                !r.ancestors()
                    .take_while(|a| *a != node)
                    .any(|a| is_w(a, "del") || is_w(a, "moveFrom"))
            })
            .filter_map(|run| {
                let mut style = styles.resolve_run(run, parent);
                if style.vanish {
                    return None;
                }
                if let Some(size) = size {
                    style.size_pt = size;
                }
                let text: String = run
                    .children()
                    .filter(|t| is_w(*t, "t"))
                    .filter_map(|t| t.text())
                    .collect();
                (!text.is_empty()).then_some(RubyRun { text, style })
            })
            .collect()
    }

    pub(crate) fn estimated_width_pt(&self) -> f64 {
        let width = |runs: &[RubyRun]| {
            runs.iter()
                .map(|run| {
                    run.text
                        .chars()
                        .map(|c| run.style.size_pt * if c.is_ascii() { 0.5 } else { 1.0 })
                        .sum::<f64>()
                })
                .sum::<f64>()
        };
        width(&self.base).max(width(&self.guide))
    }

    pub(crate) fn to_typst(&self, quote: impl Fn(&str) -> String) -> String {
        let render = |runs: &[RubyRun]| {
            let mut code = String::new();
            for run in runs {
                let rpr = &run.style;
                let font = rpr.east_asia_font.as_deref().unwrap_or(&rpr.font);
                let font_expr = typst_font_expr(Some(font), rpr.bold, rpr.italic);
                let mut opts = vec![format!("font: {font_expr}, size: {:.2}pt", rpr.size_pt)];
                if let Some(lang) = self.language.as_deref() {
                    opts.push(format!("lang: {}", quote(lang)));
                }
                if rpr.bold {
                    opts.push("weight: \"bold\"".into());
                }
                if rpr.italic {
                    opts.push("style: \"italic\"".into());
                }
                if let Some(color) = rpr.color.as_deref() {
                    opts.push(format!("fill: rgb({})", quote(color)));
                }
                let styled = format!("#text({}, {})", opts.join(", "), quote(&run.text));
                if rpr.underline {
                    code.push_str(&format!("#underline[{styled}]"));
                } else {
                    code.push_str(&styled);
                }
            }
            code
        };
        let base = render(&self.base);
        let guide = render(&self.guide);
        let (base_top, base_bottom) = text_edges(&self.base);
        let (_, guide_bottom) = text_edges(&self.guide);
        let separation = self.raise_pt.unwrap_or(base_top + guide_bottom + 0.5);
        let leading = (separation - base_top - guide_bottom).max(0.0);
        let align = self.alignment;
        let distribute = if let Some(margins) = self.distribute {
            // Typst tracking applies between adjacent glyph clusters. For
            // distributeSpace, reserve one extra tracking gap at the edges.
            let count: usize = self.guide.iter().map(|r| r.text.chars().count()).sum();
            let divisions = if margins {
                count
            } else {
                count.saturating_sub(1)
            };
            if divisions == 0 {
                String::new()
            } else {
                format!(
                    "let _track = (_w - measure(_guide).width) / {divisions}; \
                     _guide = text(tracking: _track, _guide); "
                )
            }
        } else {
            String::new()
        };
        format!(
            "#context {{ let _base = [{base}]; let _guide = [{guide}]; \
             let _w = calc.max(measure(_base).width, measure(_guide).width); {distribute}\
             box(width: _w, baseline: (at: bottom, shift: {base_bottom:.3}pt), \
             stack(dir: ttb, spacing: {leading:.3}pt, \
             align({align}, _guide), align({align}, _base))) }}"
        )
    }
}

fn text_edges(runs: &[RubyRun]) -> (f64, f64) {
    runs.iter().fold((0.0f64, 0.0f64), |(top, bottom), run| {
        let rpr = &run.style;
        let font = rpr.east_asia_font.as_deref().unwrap_or(&rpr.font);
        let metrics = get_font_metrics(Some(font), rpr.bold, rpr.italic);
        (
            top.max(metrics.ascent_ratio * rpr.size_pt),
            bottom.max(metrics.descent_ratio * rpr.size_pt),
        )
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod nsm_tests {
    use super::{has_rtl_character_spacing, mark_rtl_neutrals};
    use std::collections::HashMap;

    #[test]
    fn only_rtl_run_spacing_preserves_directional_mark_boundaries() {
        for (story, tracked) in [
            (r#"<w:pPr><w:spacing w:line="240"/></w:pPr>"#, false),
            (r#"<w:r><w:rPr><w:spacing w:val="-2"/></w:rPr><w:t>Latin</w:t></w:r>"#, false),
            (r#"<w:r><w:rPr><w:spacing w:val="-2"/></w:rPr><w:t>&#x0642;</w:t></w:r>"#, true),
            (r#"<w:rPr><w:rtl/><w:spacing w:val="2"/></w:rPr>"#, true),
            (r#"<w:rPr><w:rtl/><w:spacing w:val="0"/></w:rPr>"#, false),
        ] {
            let xml = format!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{story}</w:document>"#
            );
            let parts = HashMap::from([("word/document.xml".into(), xml.into_bytes())]);
            assert_eq!(has_rtl_character_spacing(&parts), tracked, "{story}");
        }
    }

    #[test]
    fn common_separator_between_rtl_words_needs_no_directional_marks() {
        for separator in ['\u{060c}', '.', ':'] {
            let prose = format!("\u{0642}\u{064e}{separator} \u{0644}");
            assert!(matches!(mark_rtl_neutrals(&prose), std::borrow::Cow::Borrowed(_)));
        }
        assert_eq!(
            mark_rtl_neutrals("\u{0642}: 12"),
            "\u{0642}:\u{200f} \u{200f}12",
        );
        assert_eq!(
            mark_rtl_neutrals("\u{0642}\u{060c} 12"),
            "\u{0642}\u{060c}\u{200f} \u{200f}12",
        );
        assert_eq!(
            mark_rtl_neutrals("\u{060c} \u{0644}"),
            "\u{060c}\u{200f} \u{200f}\u{0644}",
        );
    }

    #[test]
    fn vocalized_arabic_words_do_not_receive_spurious_rlm_around_spaces() {
        // Nonspacing marks (fatha, damma, sukun) and ZWNJ are BiDi-transparent.
        let vocalized = "وَمِنۡ \u{200c}ءَايَٰتِهِ الرَّحْمَنُ الرَّحِيمُ";
        assert_eq!(mark_rtl_neutrals(vocalized).as_ref(), vocalized);

        // Spaces between vocalized Arabic and Western digits still receive RLM.
        let mixed = "الفقرةُ 20";
        assert_eq!(mark_rtl_neutrals(mixed).as_ref(), "الفقرةُ\u{200f} \u{200f}20");
    }
}
