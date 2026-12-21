use super::{AuthorColor, Comment};
use crate::styles::{RPrPatch, parse_theme};
use crate::xml_util::{W_NS, attr_w, child_w, is_w};
use roxmltree::Node;

pub(super) const REVIEW_NS: &str = "urn:directcore:review";
/// Logical canvas reserved by layout, including the outer print allowance.
const GUTTER: f64 = 3.875 * 72.0;

// Word's review print transform uses a 300 dpi device grid. The printable
// strip and the space reserved by layout are not the same measurement.
const DPI: f64 = 300.0;
const DOT: f64 = 72.0 / DPI;
const HORIZONTAL_INSET_DOTS: f64 = 36.0;
const REVIEW_SPAN_DOTS: f64 = 1107.0;
const LEFT_DOTS: f64 = 4.0;
const TOP_BIAS_DOTS: f64 = 2.25;

const RESOLVED_ACCENT: &str = "64748B";
const RESOLVED_BORDER: &str = "CBD5E1";
const RESOLVED_FILL: &str = "F8F9FA";



// A transparent fill follows the exact box of each cell fragment, even
// across page breaks and repeated headers. Carry the page x in twips.

// For shaded cells, carry the cell fill plus the row bar position in a
// degenerate linear gradient, then restore the solid fill and emit the bar
// directly in post-layout frame refinement so table row heights stay untouched.




/// Returns `(min_x, min_y, width, height)` in pt if `curve` is a pure
/// axis-aligned polygon representing a vertical 1.25pt block border bar.


/// Refines paragraph-level change-bar strokes to MS Word's crisp 0.75pt line
/// weight in the rendered frame tree without altering paragraph flow geometry.

/// Pure-geometry review print transform `(scale, offset_x_pt, offset_y_pt)`.
/// Fit the text rectangle plus the review strip. The origin is computed
/// from the continuous fit, before quantizing the scale to whole steps.
pub(crate) fn print_transform_pt(orig_w: f64, orig_h: f64, pane_w: f64) -> Option<(f64, f64, f64)> {
    if [orig_w, orig_h, pane_w]
        .into_iter()
        .any(|dimension| !dimension.is_finite() || dimension <= 0.0)
    {
        return None;
    }
    let width = (orig_w / DOT).round();
    let height = (orig_h / DOT).round();
    let right = ((GUTTER - pane_w) / DOT).round();
    if width <= HORIZONTAL_INSET_DOTS || height < 1.0 {
        return None;
    }
    let fit = (width - HORIZONTAL_INSET_DOTS) / (width - right + REVIEW_SPAN_DOTS);
    let scale = (fit * DPI).floor() / DPI;
    if !(scale > 0.0 && scale < 1.0) {
        return None;
    }
    let top = (height * (1.0 - fit) / 2.0 + TOP_BIAS_DOTS).floor();
    Some((scale, LEFT_DOTS * DOT, top * DOT))
}


/// Scales each review-margin page back to its original OOXML paper size while
/// preserving line wraps and pagination. The pane stays open on every page of
/// a document with rendered review anchors. If none render, pages regain their
/// original width at native scale.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CommentRun {
    pub(crate) text: String,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strike: bool,
    pub(crate) color: Option<String>,
    pub(crate) font: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct MarginCard {
    pub(crate) kind: &'static str,
    pub(crate) comment_thread_number: Option<usize>,
    pub(crate) reply_tag: String,
    pub(crate) thread_len: usize,
    pub(crate) color: &'static str,
    pub(crate) border: &'static str,
    pub(crate) fill: &'static str,
    pub(crate) resolved: bool,
    pub(crate) initial: String,
    pub(crate) author: String,
    pub(crate) date: String,
    pub(crate) rtl: bool,
    pub(crate) body: String,
    pub(crate) rich_paragraphs: Vec<Vec<CommentRun>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MarginComments {
    pub(super) show_formatting: bool,
    cards: Vec<MarginCard>,
    label_font: Option<String>,
    body_font: Option<String>,
    balloon_size: Option<f64>,
}

impl MarginComments {
    /// The heading takes the Balloon Text face. The comment body resolves from
    /// Comment Text -> Normal -> docDefaults, sharing the balloon point size.
    pub(super) fn read_balloon_style(&mut self, parts: &std::collections::HashMap<String, Vec<u8>>) {
        let Some(styles) = parts.get("word/styles.xml").and_then(|v| super::parse(v)) else {
            return;
        };
        let theme = parse_theme(parts);
        let root = styles.root_element();
        let find_by_id = |sid: &str| {
            root.children()
                .find(|s| is_w(*s, "style") && attr_w(*s, "styleId") == Some(sid))
        };
        let resolve_chain = |start: Node<'_, '_>| -> (Option<String>, Option<f64>) {
            let mut font: Option<String> = None;
            let mut size: Option<f64> = None;
            let mut cur = Some(start);
            let mut depth = 0usize;
            while let Some(node) = cur
                && depth < 8
            {
                depth += 1;
                if let Some(props) = child_w(node, "rPr") {
                    let run = RPrPatch::from_node(props, &theme);
                    if font.is_none() {
                        font = run.font.filter(|s| !s.trim().is_empty());
                    }
                    if size.is_none() {
                        size = run.size_pt.filter(|sz| *sz > 0.0);
                    }
                }
                if font.is_some() && size.is_some() {
                    break;
                }
                cur = child_w(node, "basedOn")
                    .and_then(|b| attr_w(b, "val"))
                    .and_then(&find_by_id);
            }
            (font, size)
        };

        if let Some(balloon) = root.children().find(|s| {
            is_w(*s, "style")
                && (attr_w(*s, "styleId") == Some("BalloonText")
                    || child_w(*s, "name")
                        .and_then(|n| attr_w(n, "val"))
                        .is_some_and(|name| name.eq_ignore_ascii_case("Balloon Text")))
        }) {
            if let Some(props) = child_w(balloon, "rPr") {
                let run = RPrPatch::from_node(props, &theme);
                self.label_font = run.font.filter(|s| !s.trim().is_empty());
                self.balloon_size = run.size_pt.filter(|sz| *sz > 0.0);
            }
        }

        let comment_style = root
            .children()
            .find(|s| {
                is_w(*s, "style")
                    && (attr_w(*s, "styleId") == Some("CommentText")
                        || child_w(*s, "name").and_then(|n| attr_w(n, "val")).is_some_and(
                            |name| {
                                name.eq_ignore_ascii_case("Comment Text")
                                    || name.eq_ignore_ascii_case("annotation text")
                            },
                        ))
            })
            .or_else(|| {
                root.children().find(|s| {
                    is_w(*s, "style")
                        && attr_w(*s, "type") == Some("paragraph")
                        && (attr_w(*s, "default") == Some("1")
                            || attr_w(*s, "styleId") == Some("Normal"))
                })
            });
        if let Some(cs) = comment_style {
            let (font, _) = resolve_chain(cs);
            self.body_font = font;
        }
    }

    /// A single zero-width mark locates the whole thread. Number each reply
    /// separately so layout and overflow can place it independently of the root.
    pub(super) fn add_comment_thread(
        &mut self,
        thread_number: usize,
        entries: Vec<(Comment, AuthorColor)>,
    ) -> usize {
        let first = self.cards.len() + 1;
        let thread_len = entries.len();
        let root_resolved = entries.first().is_some_and(|(c, _)| c.resolved);
        for (i, (comment, author_color)) in entries.into_iter().enumerate() {
            let resolved = root_resolved || comment.resolved;
            let (color, border, fill) = if resolved {
                (RESOLVED_ACCENT, RESOLVED_BORDER, RESOLVED_FILL)
            } else {
                let fill = match author_color.accent {
                    "D13438" => "F8DCDD",
                    "0078D4" => "D5EDFF",
                    _ => author_color.highlight,
                };
                (author_color.accent, author_color.border, fill)
            };
            let paragraphs = &comment.paragraphs;
            let (body, rich_paragraphs) = match (
                paragraphs.iter().position(|p| !p.trim().is_empty()),
                paragraphs.iter().rposition(|p| !p.trim().is_empty()),
            ) {
                (Some(start), Some(end)) => {
                    let rich = if comment.rich_paragraphs.len() == paragraphs.len() {
                        comment.rich_paragraphs[start..=end].to_vec()
                    } else {
                        Vec::new()
                    };
                    (paragraphs[start..=end].join("\n"), rich)
                }
                _ => (String::new(), Vec::new()),
            };
            let reply_tag = if i == 0 {
                format!("{thread_number}")
            } else {
                format!("{thread_number}R{i}")
            };
            self.cards.push(MarginCard {
                kind: "comment",
                // Formatting and replies have separate placement indices.
                // The markup-with-formatting view labels a whole comment thread
                // using its root's number among the annotated threads.
                comment_thread_number: self.show_formatting.then_some(thread_number),
                reply_tag,
                thread_len: if i == 0 { thread_len } else { 1 },
                color,
                border,
                fill,
                resolved,
                initial: comment.initials,
                rtl: is_rtl_text(&body) || is_rtl_text(&comment.author),
                author: comment.author,
                date: format_short_date(&comment.date),
                body,
                rich_paragraphs,
            });
        }
        first
    }

    #[allow(dead_code)]
    pub(super) fn add_format_change(
        &mut self,
        author: &str,
        date: &str,
        summary: &str,
        color: AuthorColor,
    ) -> usize {
        let rtl = is_rtl_text(author) || is_rtl_text(summary);
        self.cards.push(MarginCard {
            kind: "format",
            comment_thread_number: None,
            reply_tag: String::new(),
            color: color.accent,
            border: color.border,
            fill: color.highlight,
            resolved: false,
            thread_len: 1,
            initial: String::new(),
            author: author.to_owned(),
            date: format_short_date(date),
            rtl,
            body: summary.to_owned(),
            rich_paragraphs: Vec::new(),
        });
        self.cards.len()
    }

    pub(crate) fn cards(&self) -> &[MarginCard] {
        &self.cards
    }

    pub(crate) fn label_font(&self) -> &str {
        self.label_font.as_deref().unwrap_or("Times New Roman")
    }

    pub(crate) fn body_font(&self) -> Option<&str> {
        self.body_font.as_deref()
    }

    pub(crate) fn balloon_size(&self) -> f64 {
        self.balloon_size.unwrap_or(9.0)
    }

    pub(crate) fn has_comment_cards(&self) -> bool {
        self.cards.iter().any(|card| card.kind == "comment")
    }

    pub(crate) fn enabled(&self) -> bool {
        self.has_comment_cards() || (self.show_formatting && !self.cards.is_empty())
    }

    pub(crate) fn page_width(&self, paper: f64, right_margin: f64) -> f64 {
        if !self.enabled() {
            return 0.0;
        }
        // Keep a constant balloon gutter from the body text edge across margins.
        (GUTTER - right_margin).max(0.0).min(paper * 0.65)
    }




}

/// Formats ISO-8601 OOXML timestamps (`2026-11-12T09:30:00Z`) into a compact
/// single-line review timestamp (`2026-11-12 09:30` or `2026-11-12`).
pub(super) fn format_short_date(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        let date = &s[..10];
        if bytes.len() >= 16
            && matches!(bytes[10], b'T' | b' ')
            && bytes[11..13].iter().all(u8::is_ascii_digit)
            && bytes[13] == b':'
            && bytes[14..16].iter().all(u8::is_ascii_digit)
        {
            let hm = &s[11..16];
            if hm != "00:00" {
                return format!("{date} {hm}");
            }
        }
        return date.to_owned();
    }
    s.to_owned()
}

/// Returns true when the majority of alphabetic characters belong to RTL scripts
/// (Hebrew / Arabic / Syriac / Thaana / presentation forms).
pub(super) fn is_rtl_text(text: &str) -> bool {
    let mut rtl = 0usize;
    let mut ltr = 0usize;
    for ch in text.chars() {
        let cp = ch as u32;
        if (0x0590..=0x08FF).contains(&cp)
            || (0xFB1D..=0xFDFF).contains(&cp)
            || (0xFE70..=0xFEFF).contains(&cp)
        {
            rtl += 1;
        } else if ch.is_alphabetic() {
            ltr += 1;
        }
    }
    rtl > ltr
}

/// Inserts zero-width break opportunities inside long unbroken tokens (URLs,
/// file paths, long identifiers > 24 chars) so comment text wraps cleanly
/// inside narrow margin cards without overflowing or clipping.
pub(crate) fn insert_soft_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run_len = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            run_len = 0;
            out.push(ch);
            continue;
        }
        out.push(ch);
        run_len += 1;
        if run_len >= 12 && matches!(ch, '/' | '?' | '&' | '=' | '_' | '-' | '.' | ';' | ',') {
            out.push('\u{200B}');
        } else if run_len >= 26 {
            out.push('\u{200B}');
            run_len = 0;
        }
    }
    out
}


pub(super) fn xml_anchor(number: usize, in_run: bool) -> String {
    let node = format!(
        r#"<dcw:t xmlns:dcw="{W_NS}" xmlns:dcr="{REVIEW_NS}" dcr:comment="{number}"/>"#
    );
    if in_run {
        node
    } else {
        format!(r#"<dcw:r xmlns:dcw="{W_NS}">{node}</dcw:r>"#)
    }
}

pub(crate) fn margin_anchor_id(node: Node) -> Option<usize> {
    node.attribute((REVIEW_NS, "comment"))
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|&number| number > 0)
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_short_date_condenses_iso8601_and_preserves_custom_strings() {
        assert_eq!(format_short_date("2026-11-12T09:30:00Z"), "2026-11-12 09:30");
        assert_eq!(format_short_date("2026-11-12T00:00:00Z"), "2026-11-12");
        assert_eq!(format_short_date("2026-11-12"), "2026-11-12");
        assert_eq!(format_short_date("Nov 12"), "Nov 12");
        assert_eq!(format_short_date("  "), "");
    }

    #[test]
    fn rtl_detection_distinguishes_hebrew_arabic_from_latin_cyrillic() {
        assert!(is_rtl_text("הערה לבדיקה בעברית"));
        assert!(is_rtl_text("ملاحظة للمراجعة"));
        assert!(!is_rtl_text("Please verify latency target"));
        assert!(!is_rtl_text("Проверить расчётную формулу"));
        assert!(!is_rtl_text("123456"));
    }

    #[test]
    fn insert_soft_breaks_splits_long_urls_without_touching_normal_words() {
        let normal = "Short review note with ordinary words.";
        assert_eq!(insert_soft_breaks(normal), normal);
        let url = "https://example.org/very/long/path/section/subsection/document.html?foo=bar";
        let broken = insert_soft_breaks(url);
        assert!(broken.contains('\u{200B}'));
        assert_eq!(broken.replace('\u{200B}', ""), url);
    }


    #[test]
    fn review_paper_is_centered_before_zoom_is_quantized() {
        for (width, height, right, steps, top) in [
            (612.0, 792.0, 72.0, 224.0, 99.84),
            (595.3, 841.9, 72.0, 223.0, 108.48),
            (841.9, 595.3, 36.0, 233.0, 66.72),
            (612.0, 792.0, 90.0, 229.0, 93.12),
        ] {
            let (scale, ox, oy) = print_transform_pt(width, height, GUTTER - right).unwrap();
            assert!((scale * DPI - steps).abs() < 1e-6);
            assert!((ox - 0.96).abs() < 1e-6);
            assert!((oy - top).abs() < 1e-6);
        }
        for (width, height, pane) in [
            (0.0, 792.0, GUTTER), (612.0, 792.0, 0.0), (612.0, f64::NAN, GUTTER),
            (6.0, 20.0, 3.0),
        ] {
            assert!(print_transform_pt(width, height, pane).is_none());
        }
    }

    #[test]
    fn margin_anchor_decodes_positive_comment_ids_only() {
        let xml = format!(
            r#"<w:p xmlns:w="{W_NS}" xmlns:dcr="{REVIEW_NS}">
              <w:t dcr:comment="3">[3]</w:t>
              <w:t dcr:comment="0">[0]</w:t>
              <w:t dcr:comment="bad">bad</w:t>
              <w:t>plain</w:t>
            </w:p>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let nodes: Vec<_> = doc.descendants().filter(|n| n.tag_name().name() == "t").collect();
        assert_eq!(margin_anchor_id(nodes[0]), Some(3));
        assert!(margin_anchor_id(nodes[1]).is_none());
        assert!(margin_anchor_id(nodes[2]).is_none());
        assert!(margin_anchor_id(nodes[3]).is_none());
    }

    #[test]
    fn format_cards_alone_do_not_open_the_default_margin_pane() {
        let mut margin = MarginComments::default();
        let id = margin.add_format_change(
            "Reviewer",
            "2026-11-12T08:00:00Z",
            "Bold",
            super::super::AUTHOR_COLORS[0],
        );
        assert_eq!(id, 1);
        assert!(!margin.has_comment_cards());
        assert!(!margin.enabled());
    }

    #[test]
    fn read_balloon_style_resolves_comment_body_via_based_on_while_keeping_direct_label() {
        let styles = format!(
            r#"<w:styles xmlns:w="{W_NS}">
              <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
                <w:name w:val="Normal"/>
                <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr>
              </w:style>
              <w:style w:type="paragraph" w:styleId="CommentText">
                <w:name w:val="annotation text"/>
                <w:basedOn w:val="Normal"/>
                <w:rPr><w:sz w:val="20"/></w:rPr>
              </w:style>
              <w:style w:type="paragraph" w:styleId="BalloonText">
                <w:name w:val="Balloon Text"/>
                <w:basedOn w:val="Normal"/>
                <w:rPr><w:sz w:val="18"/></w:rPr>
              </w:style>
            </w:styles>"#
        );
        let parts = std::collections::HashMap::from([(
            "word/styles.xml".to_owned(),
            styles.into_bytes(),
        )]);
        let mut margin = MarginComments::default();
        margin.read_balloon_style(&parts);
        assert_eq!(margin.label_font(), "Times New Roman");
        assert_eq!(margin.body_font(), Some("Calibri"));
        assert!((margin.balloon_size() - 9.0).abs() < 1e-6);
    }
}
