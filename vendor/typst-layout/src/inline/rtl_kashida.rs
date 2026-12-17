use std::collections::VecDeque;

use icu_properties::{CodePointMapDataBorrowed, props::JoiningType};
use rustybuzz::{BufferFlags, Direction, Feature, UnicodeBuffer};
use ttf_parser::{GlyphId, OutlineBuilder, Tag};
use typst_library::engine::Engine;
use typst_library::layout::{Abs, Dir, Em, Point};
use typst_library::text::{
    BottomEdge, BottomEdgeMetric, FontStyle, TextElem, TopEdge, TopEdgeMetric, families,
    features, language,
};
use typst_library::visualize::Curve;
use unicode_script::Script;

use super::{ShapedGlyph, ShapedText, create_shape_plan};

const JOINING_TYPE: CodePointMapDataBorrowed<JoiningType> = CodePointMapDataBorrowed::new();

const TATWEEL: char = '\u{0640}';
const FEATURE_NAME: &[u8; 4] = b"DCKA";
pub(super) const FEATURE: Tag = Tag::from_bytes(FEATURE_NAME);

#[derive(Default)]
pub(super) struct Plan {
    pub(super) space_fraction: f64,
    pub(super) omit_trimmed_spaces: bool,
    insertions: VecDeque<(usize, Abs, Curve)>,
}

impl Plan {
    pub(super) fn take(&mut self, index: usize) -> Option<(Abs, Curve)> {
        if self.insertions.front()?.0 != index {
            return None;
        }
        self.insertions
            .pop_front()
            .map(|(_, width, outline)| (width, outline))
    }
}

pub(in crate::inline) fn level(text: &ShapedText) -> Option<u32> {
    text.styles
        .get_cloned(TextElem::features)
        .0
        .iter()
        .find_map(|(tag, value)| (&tag.to_bytes() == FEATURE_NAME).then_some(*value))
}

/// A wrapped line of Western digits in Word's kashida layout uses the
/// Windows ascender of the numeric face instead of its typographic ascender.
pub(in crate::inline) fn numeric_ascent(text: &ShapedText) -> Option<Abs> {
    if !matches!(
        (text.styles.get(TextElem::top_edge), text.styles.get(TextElem::bottom_edge)),
        (TopEdge::Metric(TopEdgeMetric::Ascender), BottomEdge::Metric(BottomEdgeMetric::Descender))
    ) || !matches!(level(text), Some(2..=3))
        || !text.glyphs.iter().any(|glyph| glyph.c.is_ascii_digit())
    {
        return None;
    }

    let family = families(text.styles).next()?;
    let metrics = super::super::metric_match::lookup_vertical_metrics(
        family.as_str(),
        text.variant.weight.to_number() >= 600,
        text.variant.style != FontStyle::Normal,
    )?;
    Some(text.styles.resolve(TextElem::size) * metrics.win_ascent_ratio)
}

/// Minimum room for elongation during Word's modern medium/high justification.
/// Reserve one ordinary gap's advance for a word that has a joining pair.
/// The final advances are still distributed by `plan` after choosing the break.
pub(in crate::inline) fn break_reserve(text: &ShapedText) -> Abs {
    let scale = match level(text) {
        Some(2) => 1.0,
        Some(3) => 1.5,
        _ => return Abs::zero(),
    };
    if text.dir != Dir::RTL {
        return Abs::zero();
    }

    let mut previous: Option<&ShapedGlyph> = None;
    let mut joined = false;
    let mut reserve = Abs::zero();
    for glyph in text.glyphs.iter() {
        let joining = JOINING_TYPE.get(glyph.c);
        if joining == JoiningType::Transparent {
            continue;
        }
        if glyph.c == ' ' && joined {
            reserve += glyph.x_advance.at(glyph.size);
        }
        if !glyph.c.is_alphabetic() {
            joined = false;
        } else if glyph.script == Script::Arabic {
            joined |= previous.is_some_and(|left| {
                left.script == Script::Arabic
                    && left.font == glyph.font
                    && may_join(joining, JOINING_TYPE.get(left.c))
            });
        }
        previous = Some(glyph);
    }
    if joined && let Some(glyph) = previous
        && families(text.styles).next().is_some_and(|requested| {
            requested.as_str().eq_ignore_ascii_case(glyph.font.info().family.as_str())
        })
    {
        // A run can end with a joining word and no shaped space. Use the
        // requested face's nominal gap there. On a substitute, only use
        // actual shaped spaces, which may have metric-matched advances.
        let gap = glyph.font.ttf().glyph_index(' ')
            .and_then(|id| glyph.font.ttf().glyph_hor_advance(id));
        if let Some(gap) = gap {
            reserve += glyph.font.to_em(i32::from(gap)).at(glyph.size);
        }
    }
    reserve * scale
}

pub(super) fn plan(text: &ShapedText, engine: &Engine, ratio: f64, extra: Abs) -> Plan {
    if text.dir != Dir::RTL || ratio < 0.0 || (ratio == 0.0 && extra == Abs::zero()) {
        return Plan::default();
    }

    let limit = match level(text) {
        // One site per word. Higher levels can use longer extensions at that site.
        Some(1) => 0.50,
        Some(2) => 0.75,
        Some(3) => 1.00,
        _ => return Plan::default(),
    };

    // Word 2013+ uses a different justification policy from legacy compatibility
    // modes. Keep the legacy distribution when the document requests that layout.
    let modern = super::super::gdi_metrics::config_for_world(engine.world).compat_mode >= 15;
    let limit = limit * if modern { 2.0 } else { 1.0 };

    // The line layout has already assigned this part of the remaining width to
    // the run. Move some of it from inter-word spaces (including non-breaking
    // spaces, which share justify stretchability) without changing the width
    // the line breaker used or the final width of this run.
    let budget: Abs = text
        .glyphs
        .iter()
        .filter(|glyph| matches!(glyph.c, ' ' | '\u{00A0}'))
        .map(|glyph| (glyph.stretchability().1 * ratio).at(glyph.size) + extra)
        .sum();
    let size = text.styles.resolve(TextElem::size);
    let min_extension = size * if modern { 0.015 } else { 0.035 };
    if size <= Abs::zero() || budget < min_extension {
        return Plan::default();
    }

    let mut features = features(text.styles);
    features.retain(|feature| feature.tag != FEATURE);
    let lang = language(text.styles);
    let mut sites = Vec::new();
    // Find the strongest available join inside each word. The first words in
    // visual order can have weaker joins than words later in the run.
    let mut word_best: Option<(u8, usize, &ShapedGlyph, Connector)> = None;
    for (i, pair) in text.glyphs.windows(2).enumerate() {
        let [left, right] = pair else { continue };
        // Transparent marks can occupy their own glyph slots inside a word.
        // Leave the selected site pending until a real word boundary.
        if JOINING_TYPE.get(left.c) == JoiningType::Transparent
            || JOINING_TYPE.get(right.c) == JoiningType::Transparent
        {
            continue;
        }
        if left.script != Script::Arabic || right.script != Script::Arabic {
            if let Some(site) = word_best.take() {
                sites.push(site);
                if !modern && sites.len() >= (budget / min_extension).floor() as usize {
                    break;
                }
            }
            continue;
        }
        if left.size != right.size
            || left.size <= Abs::zero()
            || !may_join(JOINING_TYPE.get(right.c), JOINING_TYPE.get(left.c))
        {
            continue;
        }
        let prio = word_kashida_priority(right.c, left.c);
        if word_best.as_ref().is_some_and(|b| b.0 >= prio) {
            continue;
        }
        if let Some(glyph) = confirm_site(text, left, right, &features, &lang) {
            word_best = Some((prio, i, left, glyph));
        }
    }
    if let Some(site) = word_best {
        sites.push(site);
    }
    let Some(priority) = sites.iter().map(|site| site.0).max() else {
        return Plan::default();
    };

    // Share the extension among the strongest joins first. Only the width
    // that exceeds their capacity goes to other words or back to the spaces.
    let (preferred, other): (Vec<_>, Vec<_>) = if modern {
        sites.into_iter().partition(|site| site.0 == priority)
    } else {
        (sites, Vec::new())
    };
    let mut remaining = budget;
    let mut insertions = Vec::new();
    for sites in [preferred, other] {
        let count = ((remaining / min_extension).floor() as usize).min(sites.len());
        if count == 0 {
            continue;
        }
        let width = (remaining / count as f64).min(size * limit);
        for (_, index, left, connector) in sites.into_iter().take(count) {
            let width = if modern && matches!(
                left.font.info().family.as_str(),
                "Simplified Arabic" | "Traditional Arabic"
            ) {
                // Keep the extension of a native join close to the font's
                // own tatweel advance. Longer gaps can split a word's text
                // geometry and bridge over a neighboring LTR number.
                let tatweel = left.font.to_em(connector.advance as i32).at(left.size);
                width.min(tatweel * 6.0)
            } else {
                width
            };
            if let Some(outline) = stretch_outline(left, connector, width) {
                // Insertion indices include trimmed glyphs at the visual left.
                insertions.push((index + text.glyphs.kept.start, width, outline));
                remaining -= width;
            }
        }
    }
    insertions.sort_by_key(|insertion| insertion.0);
    let space_fraction = used_space_fraction(budget, remaining);
    Plan {
        space_fraction,
        omit_trimmed_spaces: modern && !insertions.is_empty(),
        insertions: insertions.into(),
    }
}

fn used_space_fraction(budget: Abs, remaining: Abs) -> f64 {
    ((budget - remaining) / budget).clamp(0.0, 1.0)
}

fn word_kashida_priority(logical_first: char, logical_second: char) -> u8 {
    // MS Typography / Uniscribe kashida priority order (higher is preferred):
    // 1. After Seen/Sheen/Sad/Dad (horizontal baseline stroke)
    // 2. Before final Teh Marbuta/Heh/Dal/Thal/Reh/Zain/Waw/Alef Maksura/Yeh
    // 3. After Tah/Zah/Ain/Ghain/Feh/Qaf/Kaf/Lam/Meem
    // 4. General joining pair
    if matches!(logical_first, '\u{0633}' | '\u{0634}' | '\u{0635}' | '\u{0636}') {
        5
    } else if matches!(
        logical_second,
        '\u{0629}' | '\u{0647}' | '\u{062F}' | '\u{0630}' | '\u{0631}' | '\u{0632}'
    ) {
        4
    } else if matches!(
        logical_first,
        '\u{0637}' | '\u{0638}' | '\u{0639}' | '\u{063A}' | '\u{0641}' | '\u{0642}' | '\u{0643}' | '\u{0644}' | '\u{0645}'
    ) {
        3
    } else if matches!(logical_second, '\u{0649}' | '\u{064A}' | '\u{06CC}' | '\u{0648}') {
        2
    } else {
        1
    }
}

fn may_join(logical_first: JoiningType, logical_second: JoiningType) -> bool {
    matches!(
        logical_first,
        JoiningType::DualJoining | JoiningType::LeftJoining
    ) && matches!(
        logical_second,
        JoiningType::DualJoining | JoiningType::RightJoining
    )
}

struct Connector {
    glyph: GlyphId,
    advance: f64,
    metric_delta: Em,
}

fn confirm_site(
    text: &ShapedText,
    left: &ShapedGlyph,
    right: &ShapedGlyph,
    features: &[Feature],
    language: &rustybuzz::Language,
) -> Option<Connector> {
    if left.font != right.font
        || left.safe_to_break
        || left.y_offset != Em::zero()
        || right.y_offset != Em::zero()
        || right.range.end != left.range.start
        || left.range.len() != left.c.len_utf8()
        || right.range.len() != right.c.len_utf8()
    {
        return None;
    }
    let font = &left.font;
    let tatweel = font.ttf().glyph_index(TATWEEL)?;
    let bounds = font.ttf().glyph_bounding_box(tatweel)?;
    if bounds.x_min > 0 {
        return None;
    }
    let start = right.range.start.checked_sub(text.base)?;
    let end = left.range.end.checked_sub(text.base)?;

    let mut input = [0u8; 16];
    let mut len = 0usize;
    for ch in [right.c, TATWEEL, left.c] {
        len += ch.encode_utf8(&mut input[len..]).len();
    }
    let input = std::str::from_utf8(&input[..len]).ok()?;
    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(input);
    buffer.set_pre_context(text.text.get(..start)?);
    buffer.set_post_context(text.text.get(end..)?);
    buffer.set_direction(Direction::RightToLeft);
    buffer.set_script(rustybuzz::script::ARABIC);
    buffer.set_language(language.clone());
    buffer.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);
    let shape_plan = create_shape_plan(
        font,
        Direction::RightToLeft,
        rustybuzz::script::ARABIC,
        Some(language),
        features,
    );
    let shaped = rustybuzz::shape_with_plan(font.rusty(), &shape_plan, buffer);
    let [a, join, b] = shaped.glyph_infos() else {
        return None;
    };
    let [apos, jpos, bpos] = shaped.glyph_positions() else {
        return None;
    };
    let metric_delta = left.x_advance - font.to_em(apos.x_advance);
    if a.glyph_id != u32::from(left.glyph_id)
        || b.glyph_id != u32::from(right.glyph_id)
        || join.glyph_id != u32::from(tatweel.0)
        || join.cluster as usize != right.c.len_utf8()
        || jpos.x_advance <= 0 || jpos.x_offset != 0 || jpos.y_offset != 0
        || (font.to_em(apos.x_offset) - left.x_offset).abs() > Em::new(0.01)
        || (font.to_em(bpos.x_offset) - right.x_offset).abs() > Em::new(0.01)
        || apos.y_offset != 0 || bpos.y_offset != 0
        // A substituted font can use advance metrics from a different face.
        // `stretch_outline` anchors the tatweel to the native joint by `-delta`
        // as long as `width + delta > 0`, so allow metric-matched Open faces
        // whose advances differ moderately from the substitute's native width.
        || metric_delta < Em::new(-0.18) || metric_delta > Em::new(0.25)
    {
        return None;
    }
    if i32::from(bounds.x_max) < jpos.x_advance {
        return None;
    }
    Some(Connector {
        glyph: tatweel,
        advance: f64::from(jpos.x_advance),
        metric_delta,
    })
}

fn stretch_outline(left: &ShapedGlyph, connector: Connector, width: Abs) -> Option<Curve> {
    let delta = connector.metric_delta.at(left.size);
    let span = width + delta;
    if span <= Abs::zero() {
        return None;
    }
    let mut path = GlyphOutline {
        curve: Curve::new(),
        cursor: Point::zero(),
        x: span / connector.advance,
        y: -left.size / f64::from(left.font.ttf().units_per_em()),
    };
    left.font.ttf().outline_glyph(connector.glyph, &mut path)?;
    // Anchor the outline to the verified native joint while still giving the
    // line exactly the amount of space transferred from the existing gaps.
    path.curve.translate(Point::new(-delta, Abs::zero()));
    (!path.curve.is_empty()).then_some(path.curve)
}

struct GlyphOutline {
    curve: Curve,
    cursor: Point,
    x: Abs,
    y: Abs,
}

impl GlyphOutline {
    fn point(&self, x: f32, y: f32) -> Point {
        Point::new(self.x * f64::from(x), self.y * f64::from(y))
    }
}

impl OutlineBuilder for GlyphOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.cursor = self.point(x, y);
        self.curve.move_(self.cursor);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.cursor = self.point(x, y);
        self.curve.line(self.cursor);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let control = self.point(x1, y1);
        let to = self.point(x, y);
        let first = self.cursor + (control - self.cursor) * (2.0 / 3.0);
        let second = to + (control - to) * (2.0 / 3.0);
        self.curve.cubic(first, second, to);
        self.cursor = to;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let first = self.point(x1, y1);
        let second = self.point(x2, y2);
        self.cursor = self.point(x, y);
        self.curve.cubic(first, second, self.cursor);
    }

    fn close(&mut self) {
        self.curve.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_joining_pairs_are_candidates_for_extension() {
        let eligible = |first, second| may_join(JOINING_TYPE.get(first), JOINING_TYPE.get(second));
        assert!(eligible('ب', 'س'));
        assert!(eligible('ب', 'ا'));
        assert!(!eligible('ا', 'ب'));
        assert!(!eligible('ب', 'ء'));
        assert!(!eligible('ب', '\u{200c}'));
        assert!(!eligible('ب', ' '));
    }

    #[test]
    fn kashida_redistributes_only_the_inserted_width() {
        let budget = Abs::pt(12.0);
        let first = Abs::pt(4.0);
        let second = Abs::pt(2.0);
        assert_eq!(used_space_fraction(budget, budget - first - second), 0.5);
        assert_eq!(used_space_fraction(budget, budget), 0.0);
        assert_eq!(used_space_fraction(budget, Abs::zero()), 1.0);
    }

    #[test]
    fn kashida_priority_prefers_seen_and_final_connectors() {
        assert!(word_kashida_priority('س', 'ي') > word_kashida_priority('ي', 'د'));
        assert!(word_kashida_priority('ي', 'د') > word_kashida_priority('ل', 'ب'));
        assert!(word_kashida_priority('ل', 'ب') > word_kashida_priority('ب', 'ي'));
        assert!(word_kashida_priority('ب', 'ي') > word_kashida_priority('ب', 'ن'));
    }
}
