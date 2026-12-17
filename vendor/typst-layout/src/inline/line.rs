use std::fmt::{self, Debug, Formatter};
use std::ops::{Deref, DerefMut};

use typst_library::engine::Engine;
use typst_library::introspection::{SplitLocator, Tag, TagFlags};
use typst_library::layout::{Abs, Dir, Em, Fr, Frame, FrameItem, Point};
use typst_library::model::ParLineMarker;
use typst_library::text::{Lang, TextElem, families, is_default_ignorable, variant};
use typst_utils::Numeric;

use super::*;
use crate::inline::linebreak::Trim;
use crate::inline::shaping::Adjustability;
use crate::modifiers::layout_and_modify;

const SHY: char = '\u{ad}';
const HYPHEN: char = '-';
const EN_DASH: char = '–';
const EM_DASH: char = '—';
const LINE_SEPARATOR: char = '\u{2028}'; // We use LS to distinguish justified breaks.

/// A layouted line, consisting of a sequence of layouted inline items that are
/// mostly borrowed from the preparation phase. This type enables you to measure
/// the size of a line in a range before committing to building the line's
/// frame.
///
/// At most two inline items must be created individually for this line: The
/// first and last one since they may be broken apart by the start or end of the
/// line, respectively. But even those can partially reuse previous results when
/// the break index is safe-to-break per rustybuzz.
pub struct Line<'a> {
    /// The items the line is made of.
    pub items: Items<'a>,
    /// The exact natural width of the line.
    pub width: Abs,
    /// Width that can be recovered from automatic East Asian spacing.
    pub word_autospace_shrinkability: Abs,
    /// Whether the line should be justified.
    pub justify: bool,
    /// Whether the line ends with a hyphen or dash, either naturally or through
    /// hyphenation.
    pub dash: Option<Dash>,
}

impl Line<'_> {
    /// Create an empty line.
    pub fn empty() -> Self {
        Self {
            items: Items::new(),
            width: Abs::zero(),
            word_autospace_shrinkability: Abs::zero(),
            justify: false,
            dash: None,
        }
    }

    /// How many glyphs are in the text where we can insert additional
    /// space when encountering underfull lines.
    pub fn justifiables(&self) -> usize {
        let mut count = 0;
        for shaped in self.items.iter().filter_map(Item::text) {
            count += shaped.justifiables();
        }

        // CJK character at line end should not be adjusted.
        if self
            .items
            .trailing_text()
            .map(|s| s.cjk_justifiable_at_last())
            .unwrap_or(false)
        {
            count -= 1;
        }

        count
    }

    /// How much the line can stretch.
    pub fn stretchability(&self) -> Abs {
        self.items
            .iter()
            .filter_map(Item::text)
            .map(|s| s.stretchability())
            .sum()
    }

    /// How much the line can shrink.
    pub fn shrinkability(&self) -> Abs {
        self.items
            .iter()
            .filter_map(Item::text)
            .map(|s| s.shrinkability())
            .sum()
    }

    /// How much the line's East Asian punctuation can shrink.
    pub fn punctuation_shrinkability(&self) -> Abs {
        self.items.iter().filter_map(Item::text)
            .map(|s| s.punctuation_shrinkability()).sum()
    }

    /// Whether the line has items with negative width.
    pub fn has_negative_width_items(&self) -> bool {
        self.items.iter().any(|item| match item {
            Item::Absolute(amount, _) => *amount < Abs::zero(),
            Item::Frame(frame) => frame.width() < Abs::zero(),
            _ => false,
        })
    }

    /// The sum of fractions in the line.
    pub fn fr(&self) -> Fr {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Fractional(fr, _) => Some(*fr),
                _ => None,
            })
            .sum()
    }
}

/// A dash at the end of a line.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Dash {
    /// A soft hyphen added to break a word.
    Soft,
    /// A regular hyphen, present in a compound word, e.g. beija-flor.
    Hard,
    /// Another kind of dash. Only relevant for cost computation.
    Other,
}

/// Create a line which spans the given range.
pub fn line<'a>(
    engine: &Engine,
    p: &'a Preparation,
    range: Range,
    breakpoint: Breakpoint,
    pred: Option<&Line<'a>>,
) -> Line<'a> {
    // The line's full text.
    let full = &p.text[range.clone()];

    // Whether the line is justified.
    let justify = full.ends_with(LINE_SEPARATOR)
        || (p.config.justify && breakpoint != Breakpoint::Mandatory);

    // Process dashes.
    let dash = if breakpoint.is_hyphen() || full.ends_with(SHY) {
        Some(Dash::Soft)
    } else if full.ends_with(HYPHEN) {
        Some(Dash::Hard)
    } else if full.ends_with([EN_DASH, EM_DASH]) {
        Some(Dash::Other)
    } else {
        None
    };

    // Trim the line at the end, if necessary for this breakpoint.
    let trim = breakpoint.trim(range.start, full);
    let trimmed_range = range.start..trim.layout;

    // Collect the items for the line.
    let mut items = Items::new();

    // Add a hyphen at the line start, if a previous dash should be repeated.
    if let Some(pred) = pred
        && pred.dash == Some(Dash::Hard)
        && let Some(base) = pred.items.trailing_text()
        && should_repeat_hyphen(base.lang, full)
        && let Some(hyphen) =
            ShapedText::hyphen(engine, p.config.fallback, base, trim.shaping, false)
    {
        items.push(Item::Text(hyphen), LogicalIndex::START_HYPHEN);
    }

    collect_items(&mut items, engine, p, range, &trim);

    // Add a hyphen at the line end, if we ended on a soft hyphen.
    if dash == Some(Dash::Soft)
        && let Some(base) = items.trailing_text()
        && let Some(hyphen) =
            ShapedText::hyphen(engine, p.config.fallback, base, trim.shaping, true)
    {
        items.push(Item::Text(hyphen), LogicalIndex::END_HYPHEN);
    }

    // Ensure that there is no weak spacing at the start and end of the line.
    trim_weak_spacing(&mut items);

    // Restore inter-run / inter-script tracking lost at ShapedText item boundaries
    // (e.g. Han <-> Hiragana/Katakana transitions under docGrid charSpace or w:spacing).
    restore_inter_item_tracking(&mut items);

    // Deal with CJ characters at line boundaries.
    // Use the trimmed range for robust boundary checks.
    adjust_cj_at_line_boundaries(p, trimmed_range, &mut items);

    // Drop trailing tracking before adding automatic spacing. An autospace
    // on the left of the last glyph is still inside the line.
    adjust_glyph_stretch_at_line_end(p, &mut items);
    let word_autospace_shrinkability =
        if !p.config.cjk_latin_spacing && full.chars().any(is_of_cj_script) {
            apply_word_east_asian_spacing(&mut items)
        } else {
            Abs::zero()
        };

    // Compute the line's width.
    let width = items.iter().map(Item::natural_width).sum();

    Line { items, width, word_autospace_shrinkability, justify, dash }
}

/// Collects / reshapes all items for the line with the given `range`.
///
/// The `trim` defines an end position to which text items are trimmed. For
/// example, the `range` may span "hello\n", but the `trim` specifies that the
/// linebreak is trimmed.
///
/// We do not factor the `trim` directly into the `range` because we still want
/// to keep non-text items after the trim (e.g. tags).
fn collect_items<'a>(
    items: &mut Items<'a>,
    engine: &Engine,
    p: &'a Preparation,
    range: Range,
    trim: &Trim,
) {
    let mut fallback = None;

    // Collect the items for each consecutively ordered run.
    reorder(p, range.clone(), |subrange, rtl| {
        let from = items.len();
        collect_range(engine, p, subrange, trim, items, &mut fallback);
        if rtl {
            items.reorder(from);
        }
    });

    // Add fallback text to expand the line height, if necessary.
    if !items.iter().any(|item| matches!(item, Item::Text(_)))
        && let Some((idx, fallback)) = fallback
    {
        items.push(fallback, idx);
    }
}

/// Trims weak spacing from the start and end of the line.
fn trim_weak_spacing(items: &mut Items) {
    // Trim weak spacing at the start of the line.
    let prefix = items
        .iter()
        .take_while(|item| matches!(item, Item::Absolute(_, true)))
        .count();
    if prefix > 0 {
        items.drain(..prefix);
    }

    // Trim weak spacing at the end of the line.
    while matches!(items.iter().next_back(), Some(Item::Absolute(_, true))) {
        items.pop();
    }
}

/// Calls `f` for the BiDi-reordered ranges of a line.
fn reorder<F>(p: &Preparation, range: Range, mut f: F)
where
    F: FnMut(Range, bool),
{
    // If there is nothing bidirectional going on, skip reordering.
    let Some(bidi) = &p.bidi else {
        f(range, p.config.dir == Dir::RTL);
        return;
    };

    // The bidi crate panics for empty lines.
    if range.is_empty() {
        f(range, p.config.dir == Dir::RTL);
        return;
    }

    // Find the paragraph that contains the line.
    let para = bidi
        .paragraphs
        .iter()
        .find(|para| para.range.contains(&range.start))
        .unwrap();

    // Compute the reordered ranges in visual order (left to right).
    let (levels, runs) = bidi.visual_runs(para, range.clone());

    // Call `f` for each run.
    for run in runs {
        let rtl = levels[run.start].is_rtl();
        f(run, rtl)
    }
}

/// Collects / reshapes all items for the given `subrange` with continuous
/// direction.
fn collect_range<'a>(
    engine: &Engine,
    p: &'a Preparation,
    range: Range,
    trim: &Trim,
    items: &mut Items<'a>,
    fallback: &mut Option<(LogicalIndex, ItemEntry<'a>)>,
) {
    for (i, (subrange, item)) in p.slice(range.clone()) {
        let idx = LogicalIndex::from_item_index(i);

        // All non-text items are just kept, they can't be split.
        let Item::Text(shaped) = item else {
            items.push(item, idx);
            continue;
        };

        // The intersection range of the item, the subrange, and the line's
        // trimming.
        let sliced = range.start.max(subrange.start)
            ..range.end.min(subrange.end).min(trim.shaping);

        // Whether the item is split by the line.
        let split = subrange.start < sliced.start || sliced.end < subrange.end;

        let kashida_control_only = p.config.dir == Dir::RTL
            && !sliced.is_empty()
            && p.text[sliced.clone()].chars().all(is_default_ignorable)
            && matches!(super::shaping::rtl_kashida::level(shaped), Some(2..=3));
        if sliced.is_empty() || kashida_control_only {
            // A standalone directional control participates in reordering, but
            // only supplies a strut when there is no visible text on the line.
            // When there is no text, still keep this as a fallback item, which
            // we can use to force a non-zero line-height when the line doesn't
            // contain any other text.
            *fallback = Some((idx, ItemEntry::from(Item::Text(shaped.empty()))));
            continue;
        }

        let mut item: ItemEntry = if split {
            // When the item is split in half, reshape it.
            let reshaped = shaped.reshape(engine, sliced, p.config.compress_cjk_punctuation);
            Item::Text(reshaped).into()
        } else {
            // When the item is fully contained, just keep it.
            item.into()
        };

        // Trim end-of-line whitespace glyphs.
        if trim.layout < range.end {
            let shaped = item.text_mut().unwrap();
            // Make sure not to trim glyphs that have overlapping ranges, for
            // example due to zero width spaces included in the cluster.
            // Otherwise these glyphs would protrude into the margin.
            shaped.glyphs.trim(|glyph| glyph.range.start >= trim.layout);
        }

        items.push(item, idx);
    }
}

/// Restore `TextElem::tracking` on the last glyph of a `ShapedText` item when
/// another text item in the same writing direction immediately follows on the
/// same line (e.g. script splits between Han, Hiragana, Katakana, and fullwidth
/// symbols, or split runs with identical tracking).
fn restore_inter_item_tracking(items: &mut Items) {
    let len = items.0.len();
    for idx in 0..len {
        let Some((tracking_a, dir_a)) = items.0[idx].1.text().and_then(|shaped| {
            let tr = shaped.styles.resolve(TextElem::tracking);
            (tr != Abs::zero()).then_some((tr, shaped.dir))
        }) else {
            continue;
        };

        // Find the immediately following non-tag item on the same line.
        let mut next_text = None;
        for (_, entry) in &items.0[(idx + 1)..len] {
            match &**entry {
                Item::Tag(_) => continue,
                Item::Text(next) => {
                    next_text = Some((next.styles.resolve(TextElem::tracking), next.dir));
                    break;
                }
                _ => break,
            }
        }
        let Some((_tracking_b, dir_b)) = next_text else {
            continue;
        };
        if dir_a != dir_b {
            continue;
        }
        let should_apply = items.0[idx].1.text().is_some_and(|shaped| {
            let Some(last) = shaped.glyphs.last() else {
                return false;
            };
            if last.size <= Abs::zero()
                || matches!(last.c, '\n' | '\r' | '\u{200b}' | '\u{2060}' | '\u{feff}')
            {
                false
            } else {
                last.is_cj_script() || last.is_cjk_punctuation() || last.c == '\u{3000}'
            }
        });
        if should_apply
            && let Some(shaped) = items.0[idx].1.text_mut()
            && let Some(last) = shaped.glyphs.to_mut().last_mut()
        {
            last.x_advance += Em::from_abs(tracking_a, last.size);
        }
    }
}

/// Apply the Word paragraph's two autospace switches after shaping the line.
fn apply_word_east_asian_spacing(items: &mut Items) -> Abs {
    let Some(mask) = items.iter().filter_map(Item::text).find_map(|text| {
        text.styles.get_cloned(TextElem::features).0.iter().find_map(|(tag, value)| {
            (&tag.to_bytes() == b"DCAS").then_some(*value)
        })
    }) else {
        return Abs::zero();
    };
    if mask == 0 {
        return Abs::zero();
    }

    let enabled = |glyph: &ShapedGlyph, tracked_boundary| {
        if glyph.c.is_ascii_digit() {
            mask & 2 != 0
        } else {
            mask & 1 != 0 && glyph.takes_western_autospace(tracked_boundary)
        }
    };
    let quarter_em = |glyph: &ShapedGlyph, size: Abs| {
        Em::from_abs(size * 0.25, glyph.size)
    };
    let mut shrinkability = Abs::zero();
    let mut previous: Option<(&mut ShapedGlyph, _, Abs, bool)> = None;
    for (_, entry) in &mut items.0 {
        if matches!(&**entry, Item::Tag(_)) {
            continue;
        }
        let Some(text) = entry.text_mut() else {
            previous = None;
            continue;
        };
        let size = text.styles.resolve(TextElem::size);
        let tracked = text.styles.resolve(TextElem::tracking) != Abs::zero();
        let shift = text.styles.get_ref(TextElem::shift_settings).map(|value| value.kind);
        for glyph in text.glyphs.to_mut() {
            if let Some((prior, prior_shift, prior_size, prior_tracked)) = previous
                && prior_shift == shift
                && prior.range.end == glyph.range.start
            {
                let tracked_boundary = tracked || prior_tracked;
                if glyph.is_cj_script()
                    && glyph.size > Abs::zero()
                    && enabled(prior, tracked_boundary)
                {
                    let gap = quarter_em(glyph, size);
                    glyph.x_advance += gap;
                    glyph.x_offset += gap;
                    glyph.adjustability.shrinkability.0 += gap / 2.0;
                    shrinkability += (gap / 2.0).at(glyph.size);
                    prior.is_justifiable = true;
                } else if prior.is_cj_script()
                    && prior.size > Abs::zero()
                    && enabled(glyph, tracked_boundary)
                {
                    let gap = quarter_em(prior, prior_size);
                    prior.x_advance += gap;
                    prior.adjustability.shrinkability.1 += gap / 2.0;
                    shrinkability += (gap / 2.0).at(prior.size);
                }
            }
            previous = Some((glyph, shift, size, tracked));
        }
    }
    shrinkability
}

/// Add spacing around punctuation marks for CJ glyphs at line boundaries.
///
/// See Requirements for Chinese Text Layout, Section 3.1.6.3 Compression of
/// punctuation marks at line start or line end.
///
/// The `range` should only contain regular texts, with linebreaks trimmed.
fn adjust_cj_at_line_boundaries(p: &Preparation, range: Range, items: &mut Items) {
    let text = &p.text[range];
    let _ = BEGIN_PUNCT_PAT;

    if p.config.cjk_latin_spacing && text.starts_with(is_of_cj_script) {
        adjust_cj_at_line_start(p, items);
    }

    if (p.config.compress_cjk_punctuation && text.ends_with(END_PUNCT_PAT))
        || (p.config.cjk_latin_spacing && text.ends_with(is_of_cj_script))
    {
        adjust_cj_at_line_end(p, items);
    }
}

/// Remove stretchability from the last glyph in the line to avoid trailing
/// space after a glyph due to glyph-level justification.
fn adjust_glyph_stretch_at_line_end(p: &Preparation, items: &mut Items) {
    let glyph_limits = &p.config.justification_limits.tracking();
    if glyph_limits.min.is_zero() && glyph_limits.max.is_zero() {
        return;
    }

    // This is not perfect (ignores clusters and is not particularly fast), but
    // it is good enough for now. The adjustability handling in general needs a
    // cleanup.
    let Some(shaped) = items.trailing_text_mut() else { return };
    let Some(glyph) = shaped.glyphs.to_mut().last_mut() else { return };
    glyph.adjustability = Adjustability::default();
}

/// Add spacing around punctuation marks for CJ glyphs at the line start.
fn adjust_cj_at_line_start(p: &Preparation, items: &mut Items) {
    let Some(shaped) = items.leading_text_mut() else { return };
    let Some(glyph) = shaped.glyphs.first() else { return };

    if p.config.compress_cjk_punctuation && glyph.is_cjk_right_aligned_punctuation() {
        // If the first glyph is a CJK punctuation, we want to
        // shrink it.
        let glyph = shaped.glyphs.to_mut().first_mut().unwrap();
        let shrink = glyph.shrinkability().0;
        glyph.shrink_left(shrink);
    } else if p.config.cjk_latin_spacing
        && glyph.is_cj_script()
        && glyph.x_offset > Em::zero()
        && glyph.adjustability.shrinkability.0 > Em::zero()
    {
        // If the first glyph is a CJK character adjusted by
        // [`add_cjk_latin_spacing`], restore only the added CJK-Latin spacing
        // while preserving any intrinsic centering offset (e.g. scaled CJK
        // `.notdef` boxes whose left shrinkability is zero).
        let glyph = shaped.glyphs.to_mut().first_mut().unwrap();
        let shrink = (glyph.adjustability.shrinkability.0 * 2.0).min(glyph.x_offset);
        glyph.x_advance -= shrink;
        glyph.x_offset -= shrink;
        glyph.adjustability.shrinkability.0 = Em::zero();
    }
}

/// Add spacing around punctuation marks for CJ glyphs at the line end.
fn adjust_cj_at_line_end(p: &Preparation, items: &mut Items) {
    let Some(shaped) = items.trailing_text_mut() else { return };
    let Some(glyph) = shaped.glyphs.last() else { return };

    // Deal with CJK punctuation at line ends.
    let style = cjk_punct_style(shaped.lang, shaped.region);

    if p.config.compress_cjk_punctuation && glyph.is_cjk_left_aligned_punctuation(style) {
        // If the last glyph is a CJK punctuation, we want to
        // shrink it.
        let shrink = glyph.shrinkability().1;
        let punct = shaped.glyphs.to_mut().last_mut().unwrap();
        punct.shrink_right(shrink);
    } else if p.config.cjk_latin_spacing && glyph.is_cj_script() {
        let shaped_size = shaped.styles.resolve(TextElem::size);
        let is_scaled_tofu =
            glyph.glyph_id == 0 && glyph.size > Abs::zero() && glyph.size != shaped_size;
        let full_em = if is_scaled_tofu {
            Em::from_abs(Em::one().at(shaped_size), glyph.size)
        } else {
            Em::one()
        };
        let left_spacing = if is_scaled_tofu {
            (glyph.adjustability.shrinkability.0 * 2.0).min(glyph.x_offset)
        } else {
            glyph.x_offset
        };
        if (glyph.x_advance - left_spacing) > full_em + Em::new(1e-4) {
            // If the last glyph is a CJK character adjusted by
            // [`add_cjk_latin_spacing`], restore the original width.
            let shrink = glyph.x_advance - left_spacing - full_em;
            let glyph = shaped.glyphs.to_mut().last_mut().unwrap();
            glyph.x_advance -= shrink;
            glyph.adjustability.shrinkability.1 = Em::zero();
        }
    }
}

/// Whether a hyphen should be repeated at the start of the line in the given
/// language, when the following text is the given one.
fn should_repeat_hyphen(lang: Lang, following_text: &str) -> bool {
    match lang {
        // - Lower Sorbian: see https://dolnoserbski.de/ortografija/psawidla/K3
        // - Czech: see https://prirucka.ujc.cas.cz/?id=164
        // - Croatian: see http://pravopis.hr/pravilo/spojnica/68/
        // - Polish: see https://www.ortograf.pl/zasady-pisowni/lacznik-zasady-pisowni
        // - Portuguese: see https://www2.senado.leg.br/bdsf/bitstream/handle/id/508145/000997415.pdf (Base XX)
        // - Slovak: see https://www.zones.sk/studentske-prace/gramatika/10620-pravopis-rozdelovanie-slov/
        Lang::LOWER_SORBIAN
        | Lang::CZECH
        | Lang::CROATIAN
        | Lang::POLISH
        | Lang::PORTUGUESE
        | Lang::SLOVAK => true,

        // In Spanish the hyphen is required only if the word next to hyphen is
        // not capitalized. Otherwise, the hyphen must not be repeated.
        //
        // See § 4.1.1.1.2.e on the "Ortografía de la lengua española"
        // https://www.rae.es/ortografía/como-signo-de-división-de-palabras-a-final-de-línea
        Lang::SPANISH => following_text.chars().next().is_some_and(|c| !c.is_uppercase()),

        _ => false,
    }
}

/// Apply the current baseline shift and italic compensation to a frame.
pub fn apply_shift<'a>(
    world: &Tracked<'a, dyn World + 'a>,
    frame: &mut Frame,
    styles: StyleChain,
) {
    let mut baseline = styles.resolve(TextElem::baseline);
    let mut compensation = Abs::zero();
    if let Some(scripts) = styles.get_ref(TextElem::shift_settings) {
        let variant = variant(styles);
        let size = styles.resolve(TextElem::size);
        let variations = styles.get_cloned(TextElem::variations);
        let font_metrics = families(styles)
            .find_map(|family| {
                world
                    .book()
                    .select(family.as_str(), variant)
                    .and_then(|id| world.font(id))
                    .map(|font| font.instantiate(variant, size, &variations))
            })
            .map_or(*scripts.kind.default_metrics(), |f| {
                *scripts.kind.read_metrics(f.metrics())
            });
        baseline -= scripts.shift.unwrap_or(font_metrics.vertical_offset).at(size);
        compensation += font_metrics.horizontal_offset.at(size);
    }
    frame.translate(Point::new(compensation, baseline));
}

/// Commit to a line and build its frame.
#[allow(clippy::too_many_arguments)]
pub fn commit(
    engine: &mut Engine,
    p: &Preparation,
    line: &Line,
    width: Abs,
    full: Abs,
    wrap_inset: Abs,
    locator: &mut SplitLocator<'_>,
) -> SourceResult<Frame> {
    let (excl_left, excl_right) = crate::flow::exclusions::take_commit_insets();
    let mut remaining =
        width - line.width - p.config.hanging_indent - wrap_inset - excl_left - excl_right;
    let mut offset =
        (if p.config.wrap_right { Abs::zero() } else { wrap_inset }) + excl_left;

    // We always build the line from left to right. In an LTR paragraph, we must
    // thus add the hanging indent to the offset. In an RTL paragraph, the
    // hanging indent arises naturally due to the line width.
    if p.config.dir == Dir::LTR {
        offset += p.config.hanging_indent;
    }

    // Handle hanging punctuation to the left.
    if let Some(text) = line.items.leading_text()
        && let Some(glyph) = text.glyphs.first()
        && !text.dir.is_positive()
        && text.styles.get(TextElem::overhang)
        && (line.items.len() > 1 || text.glyphs.len() > 1)
    {
        let amount = overhang(glyph.c) * glyph.x_advance.at(glyph.size);
        offset -= amount;
        remaining += amount;
    }

    // Handle hanging punctuation to the right:
    // 1) CJK overflowPunct (ECMA-376 §17.3.1.21): hang one trailing CJK closing/end
    //    punctuation mark on overflow (unless CJK punctuation compression alone already
    //    resolves the overflow), including on the last line of a paragraph.
    // 2) Legacy Word 2007 ASCII '.' / ',' hanging under justify + overhang.
    let punct_shrink_covers = p.config.compress_cjk_punctuation
        && remaining < Abs::zero()
        && line.punctuation_shrinkability().fits(-remaining);
    let cjk_ov = if p.config.justify && remaining < Abs::zero() && !punct_shrink_covers {
        super::linebreak::cjk_overflow_punct_overhang(
            line, !line.justify, p.config,
        )
    } else {
        Abs::zero()
    };
    if cjk_ov > Abs::zero() {
        if line.justify {
            remaining += cjk_ov;
        } else {
            remaining = (remaining + cjk_ov).min(Abs::zero());
        }
    } else if line.justify
        && remaining < Abs::zero()
        && let Some(text) = line.items.trailing_text()
        && let Some(glyph) = text.glyphs.last()
        && text.dir.is_positive()
        && text.styles.get(TextElem::overhang)
        && matches!(glyph.c, '.' | ',')
        && (line.items.len() > 1 || text.glyphs.len() > 1)
    {
        let amount = glyph.x_advance.at(glyph.size);
        remaining += amount;
    }

    // Determine how much additional space is needed. The justification_ratio is
    // for the first step justification, extra_justification is for the last
    // step. For more info on multi-step justification, see Procedures for
    // Inter- Character Space Expansion in W3C document Chinese Layout
    // Requirements.
    let fr = line.fr();
    let mut justification_ratio = 0.0;
    let mut extra_justification = Abs::zero();
    let mut character_gaps = Vec::new();
    let mut character_gap = Abs::zero();

    let punctuation_shrinkability = if p.config.compress_cjk_punctuation && remaining < Abs::zero() {
        line.punctuation_shrinkability()
    } else {
        Abs::zero()
    };
    let punctuation_only = punctuation_shrinkability > Abs::zero()
        && punctuation_shrinkability.fits(-remaining);
    let shrinkability = if punctuation_only { punctuation_shrinkability } else { line.shrinkability() };
    let stretchability = line.stretchability();
    if remaining < Abs::zero() && shrinkability > Abs::zero() {
        // Attempt to reduce the length of the line, using shrinkability.
        justification_ratio = (remaining / shrinkability).max(-1.0);
        remaining = (remaining + shrinkability).min(Abs::zero());
    } else if (p.config.distribute_characters || (p.config.thai_distribute && line.justify))
        && fr.is_zero() && remaining > Abs::zero()
    {
        for (item_index, shaped) in line.items.iter().enumerate().filter_map(|(i, item)| {
            item.text().map(|text| (i, text))
        }) {
            for (index, glyph) in shaped.glyphs.iter().enumerate() {
                let next = shaped.glyphs.get(index + 1);
                if glyph.size > Abs::zero()
                    && !is_default_ignorable(glyph.c)
                    && next.is_none_or(|next| next.range != glyph.range)
                {
                    character_gaps.push((item_index, index));
                }
            }
        }
        // The last cluster meets the margin with its natural advance.
        character_gaps.pop();
        if !character_gaps.is_empty() {
            // Give word separators an additional share while preserving
            // the clusters produced by the shaper.
            let words = if p.config.thai_distribute { line.justifiables() } else { 0 };
            character_gap = remaining / (character_gaps.len() + words) as f64;
            if words > 0 {
                extra_justification = character_gap;
            }
            remaining = Abs::zero();
        }
    } else if line.justify && fr.is_zero() {
        // Attempt to increase the length of the line, using stretchability.
        if stretchability > Abs::zero() {
            justification_ratio = (remaining / stretchability).min(1.0);
            remaining = (remaining - stretchability).max(Abs::zero());
        }

        let justifiables = line.justifiables();
        // Kashida alignment preserves the advance of Han glyphs on an
        // East Asian line with no spaces or joining letters to expand.
        let fixed_cjk_pitch = p.config.dir == Dir::LTR
            && !p.config.compress_cjk_punctuation
            && line.items.iter().filter_map(Item::text).all(|text| {
                matches!(super::shaping::rtl_kashida::level(text), Some(1..=3))
                    && text.glyphs.iter().all(|glyph| {
                        glyph.is_cj_script() || glyph.is_cjk_punctuation()
                    })
            });
        if justifiables > 0 && remaining > Abs::zero() && !fixed_cjk_pitch {
            // Underfull line, distribute the extra space.
            extra_justification = remaining / justifiables as f64;
            remaining = Abs::zero();
        }
    }

    let mut top = if p.config.dir == Dir::RTL
        && super::gdi_metrics::config_for_world(engine.world).compat_mode >= 15
        && line.items.iter().all(|item| match item {
            Item::Text(text) => text.glyphs.iter().all(|glyph| {
                glyph.c.is_ascii_digit()
                    || glyph.c.is_whitespace()
                    || is_default_ignorable(glyph.c)
            }),
            Item::Tag(_) | Item::Skip(_) => true,
            _ => false,
        })
    {
        line.items
            .iter()
            .filter_map(Item::text)
            .filter_map(super::shaping::rtl_kashida::numeric_ascent)
            .max()
            .filter(|_| {
                p.text.chars().any(|c| c.is_alphabetic() && super::rtl_metrics::is_arabic_block_char(c))
            })
            .unwrap_or_default()
    } else {
        Abs::zero()
    };
    let mut bottom = Abs::zero();

    // Build the frames and determine the height and baseline.
    let mut frames = vec![];
    let mut character_gaps = character_gaps.as_slice();
    for (item_index, &(idx, ref item)) in line.items.indexed_iter().enumerate() {
        let mut push = |offset: &mut Abs, frame: Frame, idx: LogicalIndex| {
            let width = frame.width();
            top.set_max(frame.baseline());
            bottom.set_max(frame.size().y - frame.baseline());
            frames.push((*offset, frame, idx));
            *offset += width;
        };

        match &**item {
            Item::Absolute(v, _) => {
                offset += *v;
            }
            Item::Fractional(v, elem) => {
                let amount = v.share(fr, remaining);
                if let Some((elem, loc, styles)) = elem {
                    let region = Size::new(amount, full);
                    let mut frame = layout_and_modify(*styles, |styles| {
                        let _pause = crate::flow::exclusions::pause();
                        layout_box(elem, engine, loc.relayout(), styles, region)
                    })?;
                    apply_shift(&engine.world, &mut frame, *styles);
                    push(&mut offset, frame, idx);
                } else {
                    offset += amount;
                }
            }
            Item::Text(shaped) => {
                let end = character_gaps.partition_point(|(owner, _)| *owner == item_index);
                let (gaps, rest) = character_gaps.split_at(end);
                character_gaps = rest;
                let frame = shaped.build(
                    engine,
                    &p.spans,
                    justification_ratio,
                    extra_justification,
                    punctuation_only,
                    (character_gap, gaps),
                );
                push(&mut offset, frame, idx);
            }
            Item::Frame(frame) => {
                push(&mut offset, frame.clone(), idx);
            }
            Item::Tag(tag) => {
                let mut frame = Frame::soft(Size::zero());
                frame.push(Point::zero(), FrameItem::Tag((*tag).clone()));
                frames.push((offset, frame, idx));
            }
            Item::Skip(_) => {}
        }
    }

    // Remaining space is distributed now.
    if !fr.is_zero() {
        remaining = Abs::zero();
    }

    let size = Size::new(width, top + bottom);
    let mut output = Frame::soft(size);
    output.set_baseline(top);

    if let Some(marker) = &p.config.numbering_marker {
        add_par_line_marker(&mut output, marker, engine, locator, top);
    }

    // Ensure that introspectable tag items stay in logical order (so counters,
    // footnote anchors, and queries see elements in document order), while
    // keeping purely visual frames on BiDi/RTL lines in left-to-right visual
    // order so PDF text streams advance monotonically in X instead of jumping
    // right-to-left across runs.
    if !frames.is_sorted_by_key(|(_, _, idx)| *idx) {
        let has_visual_tagged_pair = frames.iter().any(|(_, f, _)| frame_has_pdf_tag(f));
        // Word emits a mixed-direction kashida line in logical run order.
        // Preserve the already placed visual coordinates while keeping the
        // initial RTL text ahead of its following number in the text stream.
        let logical_kashida_order = p.config.dir == Dir::RTL
            && p.bidi.is_some()
            && line.items.iter().filter_map(Item::text).any(|text| {
                matches!(super::shaping::rtl_kashida::level(text), Some(1..=3))
            });
        if has_visual_tagged_pair || logical_kashida_order {
            frames.sort_by_key(|(_, _, idx)| *idx);
        } else {
            let (mut tagged, visual): (Vec<_>, Vec<_>) =
                frames.into_iter().partition(|(_, f, _)| frame_has_tag(f));
            tagged.sort_unstable_by_key(|(_, _, idx)| *idx);
            frames = visual;
            frames.extend(tagged);
        }
    }

    // Construct the line's frame.
    for (offset, frame, _) in frames {
        let x = offset + p.config.align.position(remaining);
        let y = top - frame.baseline();
        output.push_frame(Point::new(x, y), frame);
    }

    Ok(output)
}

fn frame_has_tag(frame: &Frame) -> bool {
    frame.items().any(|(_, item)| match item {
        FrameItem::Tag(_) => true,
        FrameItem::Group(group) => frame_has_tag(&group.frame),
        _ => false,
    })
}

fn frame_has_pdf_tag(frame: &Frame) -> bool {
    frame.items().any(|(_, item)| match item {
        FrameItem::Tag(Tag::Start(_, flags) | Tag::End(_, _, flags)) => flags.tagged,
        FrameItem::Group(group) => frame_has_pdf_tag(&group.frame),
        _ => false,
    })
}

/// Adds a paragraph line marker to a paragraph line's output frame if
/// line numbering is not `None` at this point. Ensures other style properties,
/// namely number margin, number align and number clearance, are stored in the
/// marker as well.
///
/// The `top` parameter is used to ensure the marker, and thus the line's
/// number in the margin, is aligned to the line's baseline.
fn add_par_line_marker(
    output: &mut Frame,
    marker: &Packed<ParLineMarker>,
    engine: &mut Engine,
    locator: &mut SplitLocator,
    top: Abs,
) {
    // Elements in tags must have a location for introspection to work. We do
    // the work here instead of going through all of the realization process
    // just for this, given we don't need to actually place the marker as we
    // manually search for it in the frame later (when building a root flow,
    // where line numbers can be displayed), so we just need it to be in a tag
    // and to be valid (to have a location).
    let mut marker = marker.clone();
    let key = typst_utils::hash128(&marker);
    let loc = locator.next_location(engine, key, marker.span());
    marker.set_location(loc);

    // Create start and end tags through which we can search for this line's
    // marker later. The 'x' coordinate is not important, just the 'y'
    // coordinate, as that's what is used for line numbers. We will place the
    // tags among other subframes in the line such that it is aligned with the
    // line's general baseline. However, the line number will still need to
    // manually adjust its own 'y' position based on its own baseline.
    let pos = Point::with_y(top);
    let flags = TagFlags { introspectable: false, tagged: false };
    output.push(pos, FrameItem::Tag(Tag::Start(marker.pack(), flags)));
    output.push(pos, FrameItem::Tag(Tag::End(loc, key, flags)));
}

/// How much a character should hang into the end margin.
///
/// For more discussion, see:
/// <https://recoveringphysicist.com/21/>
fn overhang(c: char) -> f64 {
    match c {
        // Dashes.
        '–' | '—' => 0.2,
        '-' | '\u{ad}' => 0.55,

        // Punctuation.
        '.' | ',' => 0.8,
        ':' | ';' => 0.3,

        // Arabic
        '\u{60C}' | '\u{6D4}' => 0.4,

        _ => 0.0,
    }
}

/// A collection of owned or borrowed inline items.
pub struct Items<'a>(Vec<(LogicalIndex, ItemEntry<'a>)>);

impl<'a> Items<'a> {
    /// Create empty items.
    pub fn new() -> Self {
        Self(vec![])
    }

    /// Push a new item.
    pub fn push(&mut self, entry: impl Into<ItemEntry<'a>>, idx: LogicalIndex) {
        self.0.push((idx, entry.into()));
    }

    /// Iterate over the items.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Item<'a>> {
        self.0.iter().map(|(_, item)| &**item)
    }

    /// Iterate over the items with the indices that define their logical order.
    /// See the docs above `logical_item_idx` for more details.
    ///
    /// Note that this is different from `.iter().enumerate()` which would
    /// provide the indices in visual order!
    pub fn indexed_iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = &(LogicalIndex, ItemEntry<'a>)> {
        self.0.iter()
    }

    /// Access the first item (skipping tags), if it is text.
    pub fn leading_text(&self) -> Option<&ShapedText<'a>> {
        self.0.iter().find(|(_, item)| !item.is_tag())?.1.text()
    }

    /// Access the first item (skipping tags) mutably, if it is text.
    pub fn leading_text_mut(&mut self) -> Option<&mut ShapedText<'a>> {
        self.0.iter_mut().find(|(_, item)| !item.is_tag())?.1.text_mut()
    }

    /// Access the last item (skipping tags), if it is text.
    pub fn trailing_text(&self) -> Option<&ShapedText<'a>> {
        self.0.iter().rev().find(|(_, item)| !item.is_tag())?.1.text()
    }

    /// Access the last item (skipping tags) mutably, if it is text.
    pub fn trailing_text_mut(&mut self) -> Option<&mut ShapedText<'a>> {
        self.0.iter_mut().rev().find(|(_, item)| !item.is_tag())?.1.text_mut()
    }

    /// Reorder the items starting at the given index to RTL.
    pub fn reorder(&mut self, from: usize) {
        self.0[from..].reverse()
    }
}

impl<'a> Deref for Items<'a> {
    type Target = Vec<(LogicalIndex, ItemEntry<'a>)>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Items<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Debug for Items<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(&self.0).finish()
    }
}

/// We use indices to remember the logical (as opposed to visual) order of
/// items. During line building, the items are stored in visual (BiDi-reordered)
/// order. When committing to a line and building its frame, we sort by logical
/// index.
///
/// - Special layout-generated items have custom indices that ensure correct
///   ordering w.r.t. to each other and normal elements, listed below.
/// - Normal items have their position in `p.items` plus the number of special
///   reserved prefix indices.
///
/// Logical indices must be unique within a line because we use an unstable
/// sort.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub struct LogicalIndex(usize);

impl LogicalIndex {
    const START_HYPHEN: Self = Self(0);
    const END_HYPHEN: Self = Self(usize::MAX);

    /// Create a logical index from the index of an item in the [`p.items`](Preparation::items).
    const fn from_item_index(i: usize) -> Self {
        // This won't overflow because the `idx` comes from a vector which is
        // limited to `isize::MAX` elements.
        Self(i + 1)
    }
}

/// A reference to or a boxed item.
///
/// This is conceptually similar to a [`Cow<'a, Item<'a>>`][std::borrow::Cow],
/// but we box owned items since an [`Item`] is much bigger than
/// a box.
pub enum ItemEntry<'a> {
    Ref(&'a Item<'a>),
    Box(Box<Item<'a>>),
}

impl<'a> ItemEntry<'a> {
    fn text_mut(&mut self) -> Option<&mut ShapedText<'a>> {
        match self {
            Self::Ref(item) => {
                let text = item.text()?;
                *self = Self::Box(Box::new(Item::Text(text.clone())));
                match self {
                    Self::Box(item) => item.text_mut(),
                    _ => unreachable!(),
                }
            }
            Self::Box(item) => item.text_mut(),
        }
    }
}

impl<'a> Deref for ItemEntry<'a> {
    type Target = Item<'a>;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Ref(item) => item,
            Self::Box(item) => item,
        }
    }
}

impl Debug for ItemEntry<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<'a> From<&'a Item<'a>> for ItemEntry<'a> {
    fn from(item: &'a Item<'a>) -> Self {
        Self::Ref(item)
    }
}

impl<'a> From<Item<'a>> for ItemEntry<'a> {
    fn from(item: Item<'a>) -> Self {
        Self::Box(Box::new(item))
    }
}

#[cfg(test)]
mod bidi_frame_order_tests {
    use super::*;
    use typst_library::introspection::Location;

    #[test]
    fn frame_tag_predicates_distinguish_visual_introspectable_and_pdf_tags() {
        let visual = Frame::soft(Size::new(Abs::pt(20.0), Abs::pt(10.0)));
        assert!(!frame_has_tag(&visual));
        assert!(!frame_has_pdf_tag(&visual));

        let mut introspectable = Frame::soft(Size::zero());
        introspectable.push(
            Point::zero(),
            FrameItem::Tag(Tag::End(
                Location::new(1),
                1,
                TagFlags { introspectable: true, tagged: false },
            )),
        );
        assert!(frame_has_tag(&introspectable));
        assert!(!frame_has_pdf_tag(&introspectable));

        let mut pdf_tagged = Frame::soft(Size::zero());
        pdf_tagged.push(
            Point::zero(),
            FrameItem::Tag(Tag::End(
                Location::new(2),
                2,
                TagFlags { introspectable: true, tagged: true },
            )),
        );
        assert!(frame_has_tag(&pdf_tagged));
        assert!(frame_has_pdf_tag(&pdf_tagged));
    }
}
