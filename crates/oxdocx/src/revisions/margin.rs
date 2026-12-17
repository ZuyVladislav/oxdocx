use super::{AuthorColor, Comment};
use crate::styles::{RPrPatch, parse_theme};
use crate::xml_util::{W_NS, attr_w, child_w, is_w};
use roxmltree::Node;
use std::fmt::Write;
use typst::layout::{Abs, Frame, FrameItem, Point, Ratio, Size, Transform};
use typst::model::Document;
use typst::syntax::Span;
use typst::visualize::{Color, Curve, CurveItem, Geometry, Paint};
use typst_layout::{PagedDocument, find_pane_marker};

pub(super) const REVIEW_NS: &str = "urn:directcore:review";
const PANE_MARKER: &str = "dc-margin-pane";
const CHANGE_BAR_STROKE_SIG: &str = "stroke: (left: 1.25pt + rgb(\"#000000\"))";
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

pub(crate) fn has_pane_markers(source: &str) -> bool {
    source.contains(PANE_MARKER)
}

pub(crate) fn has_change_bar_strokes(source: &str) -> bool {
    source.contains(CHANGE_BAR_STROKE_SIG) || source.contains("/*dc-row-bar*/")
}

// A transparent fill follows the exact box of each cell fragment, even
// across page breaks and repeated headers. Carry the page x in twips.
pub(crate) fn row_bar_fill(x: f64) -> String {
    let twips = (x * 20.0).round() as u16;
    format!("fill: /*dc-row-bar*/rgb(\"#dc{twips:04x}00\")")
}

fn row_bar_center(paint: &Paint) -> Option<Abs> {
    let Paint::Solid(color) = paint else { return None };
    let [0xdc, hi, lo, 0] = color.to_vec4_u8() else { return None };
    Some(Abs::pt(f64::from(u16::from_be_bytes([hi, lo])) / 20.0))
}

fn is_solid_black(paint: &Paint) -> bool {
    let Paint::Solid(color) = paint else {
        return false;
    };
    color.to_vec4_u8() == [0, 0, 0, 255]
}

/// Returns `(min_x, min_y, width, height)` in pt if `curve` is a pure
/// axis-aligned polygon representing a vertical 1.25pt block border bar.
fn filled_change_bar_bbox(curve: &Curve) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut points = Vec::new();
    for item in &curve.0 {
        let point = match *item {
            CurveItem::Move(p) if points.is_empty() => p,
            CurveItem::Line(p) if !points.is_empty() => p,
            CurveItem::Close => continue,
            _ => return None,
        };
        let (x, y) = (point.x.to_pt(), point.y.to_pt());
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
        points.push((x, y));
    }
    if !(4..=6).contains(&points.len()) {
        return None;
    }
    let w = max_x - min_x;
    let h = max_y - min_y;
    if (w - 1.25).abs() >= 0.02 || h <= 2.0 {
        return None;
    }
    // The bounding box alone also matches narrow diamonds and triangles.
    // Only a rectangle with four corners and axis-aligned edges is a bar.
    let mut corners = [false; 4];
    for (&(x, y), &(next_x, next_y)) in points.iter().zip(points.iter().cycle().skip(1)) {
        let left = (x - min_x).abs() < 0.01;
        let top = (y - min_y).abs() < 0.01;
        if (!left && (x - max_x).abs() >= 0.01)
            || (!top && (y - max_y).abs() >= 0.01)
            || ((x - next_x).abs() >= 0.01 && (y - next_y).abs() >= 0.01)
        {
            return None;
        }
        corners[usize::from(left) + 2 * usize::from(top)] = true;
    }
    corners.into_iter().all(|present| present).then_some((min_x, min_y, w, h))
}

fn refine_change_bars_in_frame(frame: &Frame, origin: Abs) -> Option<Frame> {
    let mut rebuilt: Option<Vec<(Point, FrameItem)>> = None;
    for (idx, &(pos, ref item)) in frame.items().enumerate() {
        let replacement: Option<(Point, FrameItem)> = match item {
            FrameItem::Group(group) => refine_change_bars_in_frame(&group.frame, origin + pos.x).map(|new_frame| {
                let mut g = group.clone();
                g.frame = new_frame;
                (pos, FrameItem::Group(g))
            }),
            FrameItem::Shape(shape, span) => match &shape.geometry {
                Geometry::Rect(size) if shape.stroke.is_none()
                    && let Some(x) = shape.fill.as_ref().and_then(row_bar_center) =>
                {
                    let bar = Geometry::Rect(Size::new(Abs::pt(0.75), size.y))
                        .filled(Color::from_u8(0, 0, 0, 255));
                    let at = Point::new(x - origin - Abs::pt(0.375), pos.y);
                    Some((at, FrameItem::Shape(bar, *span)))
                }
                Geometry::Line(end)
                    if end.x.to_pt().abs() < 0.01
                        && end.y.to_pt().abs() > 0.5
                        && shape.stroke.as_ref().is_some_and(|s| {
                            (s.thickness.to_pt() - 1.25).abs() < 0.01 && is_solid_black(&s.paint)
                        }) =>
                {
                    let mut new_shape = shape.clone();
                    if let Some(st) = &mut new_shape.stroke {
                        st.thickness = Abs::pt(0.75);
                    }
                    Some((pos, FrameItem::Shape(new_shape, *span)))
                }
                Geometry::Curve(curve)
                    if shape.stroke.is_none()
                        && shape.fill.as_ref().is_some_and(is_solid_black) =>
                {
                    filled_change_bar_bbox(curve).map(|(min_x, min_y, _w, h)| {
                        let mut new_shape = shape.clone();
                        new_shape.geometry = Geometry::Rect(Size::new(Abs::pt(0.75), Abs::pt(h)));
                        let new_pos = Point::new(
                            pos.x + Abs::pt(min_x + 0.25),
                            pos.y + Abs::pt(min_y),
                        );
                        (new_pos, FrameItem::Shape(new_shape, *span))
                    })
                }
                _ => None,
            },
            _ => None,
        };
        if let Some((new_pos, new_item)) = replacement {
            let items = rebuilt.get_or_insert_with(|| {
                frame
                    .items()
                    .take(idx)
                    .map(|&(p, ref it)| (p, it.clone()))
                    .collect()
            });
            items.push((new_pos, new_item));
        } else if let Some(items) = &mut rebuilt {
            items.push((pos, item.clone()));
        }
    }
    let items = rebuilt?;
    let mut out = Frame::new(frame.size(), frame.kind());
    if frame.has_baseline() {
        out.set_baseline(frame.baseline());
    }
    for (pos, item) in items {
        out.push(pos, item);
    }
    Some(out)
}

/// Refines paragraph-level change-bar strokes to MS Word's crisp 0.75pt line
/// weight in the rendered frame tree without altering paragraph flow geometry.
pub(crate) fn refine_change_bars(document: PagedDocument) -> PagedDocument {
    let mut pages = document.pages().to_vec();
    let mut any_changed = false;
    for page in &mut pages {
        if let Some(updated) = refine_change_bars_in_frame(&page.frame, Abs::zero()) {
            page.frame = updated;
            any_changed = true;
        }
    }
    if any_changed {
        PagedDocument::new(pages.into_iter().collect(), document.info().clone())
    } else {
        document
    }
}

/// Fit the text rectangle plus the review strip. The origin is computed
/// from the continuous fit, before quantizing the scale to whole steps.
fn print_transform(orig_w: f64, orig_h: f64, pane_w: f64) -> Option<(f64, Point)> {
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
    Some((scale, Point::new(Abs::pt(LEFT_DOTS * DOT), Abs::pt(top * DOT))))
}

/// Scales each review-margin page back to its original OOXML paper size while
/// preserving line wraps and pagination. The pane stays open on every page of
/// a document with rendered review anchors. If none render, pages regain their
/// original width at native scale.
pub(crate) fn scale_pages(document: PagedDocument) -> PagedDocument {
    let mut pages: Option<Vec<_>> = None;
    for (page_index, page) in document.pages().iter().enumerate() {
        let Some((orig_w, orig_h, pane_w)) = find_pane_marker(&page.frame) else {
            continue;
        };
        if page.frame.width().to_pt() <= orig_w + 0.5 {
            continue;
        }
        let frame = &mut pages.get_or_insert_with(|| document.pages().to_vec())[page_index].frame;
        if let Some((scale, origin)) = print_transform(orig_w, orig_h, pane_w) {
            frame.transform(Transform::scale(Ratio::new(scale), Ratio::new(scale)));
            frame.translate(origin);

            // Draw the pane in physical page coordinates behind the scaled content.
            let edge = Abs::pt(orig_w * scale);
            let pane = Geometry::Rect(Size::new(Abs::pt(orig_w) - edge, Abs::pt(orig_h)))
                .filled(Color::from_u8(255, 255, 255, 255));
            frame.prepend(
                Point::new(edge, Abs::zero()),
                FrameItem::Shape(pane, Span::detached()),
            );
        }
        frame.set_size(Size::new(Abs::pt(orig_w), Abs::pt(orig_h)));
    }
    match pages {
        Some(pages) => PagedDocument::new(pages.into_iter().collect(), document.info().clone()),
        None => document,
    }
}

#[derive(Clone, Debug)]
struct MarginCard {
    kind: &'static str,
    comment_thread_number: Option<usize>,
    thread_len: usize,
    color: &'static str,
    border: &'static str,
    fill: &'static str,
    resolved: bool,
    initial: String,
    author: String,
    date: String,
    rtl: bool,
    body: String,
}

#[derive(Default)]
pub(crate) struct MarginComments {
    pub(super) show_formatting: bool,
    cards: Vec<MarginCard>,
    label_font: Option<String>,
    balloon_size: Option<f64>,
}

impl MarginComments {
    /// The heading takes the Balloon Text face. The comment itself keeps
    /// the surrounding document face. Both share the balloon point size.
    pub(super) fn read_balloon_style(&mut self, parts: &std::collections::HashMap<String, Vec<u8>>) {
        let Some(styles) = parts.get("word/styles.xml").and_then(|v| super::parse(v)) else {
            return;
        };
        let Some(props) = styles.root_element().children().find(|s| {
            is_w(*s, "style") && (attr_w(*s, "styleId") == Some("BalloonText")
                || child_w(*s, "name").and_then(|n| attr_w(n, "val"))
                    .is_some_and(|name| name.eq_ignore_ascii_case("Balloon Text")))
        }).and_then(|s| child_w(s, "rPr")) else {
            return;
        };
        let run = RPrPatch::from_node(props, &parse_theme(parts));
        self.label_font = run.font.filter(|s| !s.trim().is_empty());
        self.balloon_size = run.size_pt.filter(|size| *size > 0.0);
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
            let body = match (
                paragraphs.iter().position(|p| !p.trim().is_empty()),
                paragraphs.iter().rposition(|p| !p.trim().is_empty()),
            ) {
                (Some(start), Some(end)) => paragraphs[start..=end].join("\n"),
                _ => String::new(),
            };
            self.cards.push(MarginCard {
                kind: "comment",
                // Formatting and replies have separate placement indices.
                // The markup-with-formatting view labels a whole comment thread
                // using its root's number among the annotated threads.
                comment_thread_number: self.show_formatting.then_some(thread_number),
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
        });
        self.cards.len()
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

    pub(crate) fn preamble(&self) -> Option<String> {
        if !self.enabled() {
            return None;
        }
        let mut out = String::from("#let dc-review-cards = (\n");
        for (i, card) in self.cards.iter().enumerate() {
            let _ = writeln!(
                out,
                "(number: {}, thread-len: {}, kind: {}, color: rgb(\"#{}\"), border: rgb(\"#{}\"), fill: rgb(\"#{}\"), resolved: {}, initial: {}, author: {}, date: {}, rtl: {}, body: {}),",
                card.comment_thread_number.unwrap_or(i + 1),
                card.thread_len,
                typst_string(card.kind),
                card.color,
                card.border,
                card.fill,
                card.resolved,
                typst_string(&card.initial),
                typst_string(&card.author),
                typst_string(&card.date),
                card.rtl,
                typst_string(&insert_soft_breaks(&card.body)),
            );
        }
        out.push_str(")\n");
        let label = self.label_font.as_deref().unwrap_or("Times New Roman");
        let size = self.balloon_size.unwrap_or(9.0);
        let _ = writeln!(out, "#let dc-review-label-font = {}", typst_string(label));
        let _ = writeln!(out, "#let dc-review-size = {size:.2}pt");
        out.push_str(MARGIN_TYPST_TEMPLATE);
        Some(out)
    }

    pub(crate) fn foreground(
        &self, page_w: f64, page_h: f64, right_margin: f64, even_margin: Option<f64>,
        _vertical_margins: (f64, f64),
    ) -> Option<String> {
        let extension = self.page_width(page_w, right_margin);
        (extension > 0.0).then(|| {
            let odd = page_w - right_margin;
            let right = match even_margin {
                Some(margin) => format!(
                    "if calc.even(here().page()) {{ {:.2}pt }} else {{ {odd:.2}pt }}",
                    page_w - margin,
                ),
                None => format!("{odd:.2}pt"),
            };
            let scale = print_transform(page_w, page_h, extension).map_or(1.0, |(k, _)| k);
            format!(
                "foreground: context dc-review-margin({page_w:.2}pt, {page_h:.2}pt, {right}, {extension:.2}pt, {scale:.8})"
            )
        })
    }

    pub(crate) fn appendix(&self) -> Option<&'static str> {
        self.enabled().then_some("#context dc-review-overflow()")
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
pub(super) fn insert_soft_breaks(text: &str) -> String {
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

fn typst_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' | '\r' => out.push_str("\\n"),
            '\t' => out.push(' '),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

pub(super) fn xml_anchor(number: usize, in_run: bool) -> String {
    let node = format!(
        r#"<dcw:t xmlns:dcw="{W_NS}" xmlns:dcr="{REVIEW_NS}" dcr:comment="{number}">[{number}]</dcw:t>"#
    );
    if in_run {
        node
    } else {
        format!(r#"<dcw:r xmlns:dcw="{W_NS}">{node}</dcw:r>"#)
    }
}

pub(crate) fn margin_anchor(node: Node) -> Option<String> {
    if let Some(raw) = node.attribute((REVIEW_NS, "comment"))
        && let Ok(number) = raw.parse::<usize>()
        && number > 0
    {
        return Some(format!("#dc-review-anchor({number})"));
    }
    None
}

const MARGIN_TYPST_TEMPLATE: &str = include_str!("margin.typ");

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
    fn change_bar_detection_preserves_narrow_nonrectangular_artwork() {
        let point = |x, y| Point::new(Abs::pt(x), Abs::pt(y));
        let diamond = Curve(vec![
            CurveItem::Move(point(0.625, 0.0)),
            CurveItem::Line(point(1.25, 5.0)),
            CurveItem::Line(point(0.625, 10.0)),
            CurveItem::Line(point(0.0, 5.0)),
            CurveItem::Close,
        ].into());
        assert!(filled_change_bar_bbox(&diamond).is_none());
        let rectangle = Curve(vec![
            CurveItem::Move(point(0.0, 0.0)),
            CurveItem::Line(point(1.25, 0.0)),
            CurveItem::Line(point(1.25, 10.0)),
            CurveItem::Line(point(0.0, 10.0)),
            CurveItem::Close,
        ].into());
        assert_eq!(filled_change_bar_bbox(&rectangle), Some((0.0, 0.0, 1.25, 10.0)));
    }

    #[test]
    fn review_paper_is_centered_before_zoom_is_quantized() {
        for (width, height, right, steps, top) in [
            (612.0, 792.0, 72.0, 224.0, 99.84),
            (595.3, 841.9, 72.0, 223.0, 108.48),
            (841.9, 595.3, 36.0, 233.0, 66.72),
            (612.0, 792.0, 90.0, 229.0, 93.12),
        ] {
            let (scale, offset) = print_transform(width, height, GUTTER - right).unwrap();
            assert!((scale * DPI - steps).abs() < 1e-6);
            assert!((offset.x.to_pt() - 0.96).abs() < 1e-6);
            assert!((offset.y.to_pt() - top).abs() < 1e-6);
        }
        for (width, height, pane) in [
            (0.0, 792.0, GUTTER), (612.0, 792.0, 0.0), (612.0, f64::NAN, GUTTER),
            (6.0, 20.0, 3.0),
        ] {
            assert!(print_transform(width, height, pane).is_none());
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
        assert_eq!(margin_anchor(nodes[0]).as_deref(), Some("#dc-review-anchor(3)"));
        assert!(margin_anchor(nodes[1]).is_none());
        assert!(margin_anchor(nodes[2]).is_none());
        assert!(margin_anchor(nodes[3]).is_none());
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
        assert!(margin.preamble().is_none());
        assert!(margin.foreground(612.0, 792.0, 72.0, None, (72.0, 72.0)).is_none());
        assert!(margin.appendix().is_none());
    }

    #[test]
    fn formatting_cards_do_not_renumber_comments_or_change_anchor_indices() {
        let color = super::super::AUTHOR_COLORS[0];
        let comment = |author: &str, order| (
            Comment {
                author: author.to_owned(),
                initials: String::new(),
                date: String::new(),
                paragraphs: vec!["Body".to_owned()],
                para_ids: vec![],
                order,
                resolved: false,
            },
            color,
        );
        let mut margin = MarginComments {
            show_formatting: true,
            ..MarginComments::default()
        };
        assert_eq!(margin.add_format_change("Formatter", "", "Bold", color), 1);
        assert_eq!(
            margin.add_comment_thread(1, vec![comment("Reviewer", 0), comment("Reply", 1)]),
            2,
        );
        assert_eq!(margin.add_format_change("Formatter", "", "Italic", color), 4);
        assert_eq!(margin.add_comment_thread(2, vec![comment("Other reviewer", 2)]), 5);

        let preamble = margin.preamble().unwrap();
        assert_eq!(margin.page_width(612.0, 60.0) - margin.page_width(612.0, 72.0), 12.0);
        let foreground = margin.foreground(612.0, 792.0, 60.0, Some(90.0), (55.0, 66.0)).unwrap();
        assert!(foreground.contains("if calc.even(here().page()) { 522.00pt } else { 552.00pt }"));
        let (scale, _) = print_transform(612.0, 792.0, 219.0).unwrap();
        assert!(foreground.contains(&format!("219.00pt, {scale:.8})")));
        let comment_labels: Vec<_> = preamble.lines()
            .filter(|line| line.contains("kind: \"comment\""))
            .map(|line| line.split(',').next().unwrap())
            .collect();
        assert_eq!(comment_labels, ["(number: 1", "(number: 1", "(number: 2"]);
    }

    #[test]
    fn margin_preamble_uses_english_labels_and_word_balloon_geometry() {
        let mut margin = MarginComments::default();
        margin.add_comment_thread(1, vec![
            (
                Comment {
                    author: "Alice".to_owned(),
                    initials: "AL".to_owned(),
                    date: "2026-11-12T09:30:00Z".to_owned(),
                    paragraphs: vec!["".to_owned(), "Check wording.".to_owned(), "  ".to_owned()],
                    para_ids: vec![],
                    order: 0,
                    resolved: true,
                },
                super::super::AUTHOR_COLORS[0],
            ),
            (
                Comment {
                    author: "Bob".to_owned(),
                    initials: "BO".to_owned(),
                    date: "2026-11-12T10:00:00Z".to_owned(),
                    paragraphs: vec!["Done.".to_owned()],
                    para_ids: vec![],
                    order: 1,
                    resolved: false,
                },
                super::super::AUTHOR_COLORS[1],
            ),
        ]);
        assert!(margin.has_comment_cards());
        assert!(margin.enabled());
        assert_eq!(margin.page_width(612.0, 72.0), GUTTER - 72.0);
        assert_eq!(margin.page_width(612.0, 36.0), GUTTER - 36.0);
        assert_eq!(margin.page_width(612.0, 180.0), GUTTER - 180.0);
        assert_eq!(margin.page_width(240.0, 36.0), 240.0 * 0.65);
        let preamble = margin.preamble().unwrap();
        assert!(!preamble.contains("[Решено]"));
        assert!(!preamble.contains("Комментарии"));
        assert!(preamble.contains("[Resolved]"));
        assert!(preamble.contains("\"Comments\""));
        assert!(preamble.contains("Commented [#ntag]:"));
        assert!(preamble.contains("let elbow = pane-left - 3.5pt / k"));
        assert!(preamble.contains("fill: rgb(\"#F2F2F2\")"));
        assert!(preamble.contains("dc-review-size = 9.00pt"));
        assert!(preamble.contains("body: \"Check wording.\""));
        assert!(!preamble.contains("\\nCheck wording."));
        // Resolving the root also mutes each reply card.
        assert_eq!(preamble.matches(", resolved: true,").count(), 2);
        assert!(preamble.contains("number: 1, thread-len: 2"));
        assert!(preamble.contains("number: 2, thread-len: 1"));
        assert!(!preamble.contains(", resolved: false,"));
    }
}
