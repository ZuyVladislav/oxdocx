use std::borrow::Cow;
use std::fmt::{self, Debug, Formatter};
use std::ops::Deref;
use std::sync::Arc;

use az::SaturatingAs;
use comemo::Tracked;
use rustybuzz::{BufferFlags, Feature, ShapePlan, UnicodeBuffer};
use ttf_parser::{LazyArray16, Tag};
use ttf_parser::gsub::SubstitutionSubtable;
use typst_library::World;
use typst_library::engine::Engine;
use typst_library::foundations::{Regex, Smart, StyleChain};
use typst_library::layout::{Abs, Dir, Em, Frame, FrameItem, Point, Rel, Size};
use typst_library::model::{JustificationLimits, ParElem};
use typst_library::text::{
    BottomEdge, BottomEdgeMetric, FontFamily, FontInstance, FontStyle, FontVariant,
    FontVariations, Glyph, Lang, Region, ShiftSettings, TextEdgeBounds, TextElem, TextItem,
    TopEdge, TopEdgeMetric, families, features, is_default_ignorable, language, variant,
};
use typst_library::visualize::{Geometry, Paint};
use typst_utils::SliceExt;
use unicode_bidi::{BidiInfo, Level as BidiLevel};
use unicode_script::{Script, UnicodeScript};

use super::{Item, Range, SpanMapper, decorate};
use crate::modifiers::FrameModifyText;

#[path = "rtl_kashida.rs"]
pub(super) mod rtl_kashida;

const SHY: char = '\u{ad}';
const SHY_STR: &str = "\u{ad}";
const HYPHEN: char = '-';
const HYPHEN_STR: &str = "-";
const CALT: Tag = Tag::from_bytes(b"calt");
const RCLT: Tag = Tag::from_bytes(b"rclt");

/// The result of shaping text.
///
/// This type contains owned or borrowed shaped text runs, which can be
/// measured, used to reshape substrings more quickly and converted into a
/// frame.
#[derive(Clone)]
pub struct ShapedText<'a> {
    /// The start of the text in the full text.
    pub base: usize,
    /// The text that was shaped.
    pub text: &'a str,
    /// The text direction.
    pub dir: Dir,
    /// The text language.
    pub lang: Lang,
    /// The text region.
    pub region: Option<Region>,
    /// The text's style properties.
    pub styles: StyleChain<'a>,
    /// The font variant.
    pub variant: FontVariant,
    /// The shaped glyphs.
    pub glyphs: Glyphs<'a>,
}

/// A copy-on-write collection of glyphs.
///
/// At the edges of the collection, there can be _trimmed_ glyphs for end-of-line
/// whitespace that should not affect layout, but should be emitted into the PDF
/// to keep things accessible.
///
/// These glyphs are not visible when deref-ing the `Glyphs` to a slice as they
/// should be ignored in almost all circumstances. They are only visible when
/// explicitly accessing [`all`](Self::all) glyphs.
#[derive(Clone)]
pub struct Glyphs<'a> {
    /// All glyphs, including the trimmed ones.
    inner: Cow<'a, [ShapedGlyph]>,
    /// The range of untrimmed glyphs.
    kept: Range,
}

impl<'a> Glyphs<'a> {
    /// Create a borrowed glyph collection from an existing slice.
    ///
    /// This happens after reshaping.
    pub fn from_slice(glyphs: &'a [ShapedGlyph]) -> Self {
        Self {
            inner: Cow::Borrowed(glyphs),
            kept: 0..glyphs.len(),
        }
    }

    /// Create an owned glyph collection from an vector.
    ///
    /// This happens after initial shaping.
    pub fn from_vec(glyphs: Vec<ShapedGlyph>) -> Self {
        let len = glyphs.len();
        Self { inner: Cow::Owned(glyphs), kept: 0..len }
    }

    /// Clone the internal glyph data to make it modifiable. Should be avoided
    /// if possible on potentially borrowed glyphs as it can be expensive
    /// (benchmarks have shown ~10% slowdown on a text-heavy document if no
    /// borrowing is used).
    pub fn to_mut(&mut self) -> &mut [ShapedGlyph] {
        &mut self.inner.to_mut()[self.kept.clone()]
    }

    /// Trims glyphs that satisfy the given condition from the start and end.
    ///
    /// Those glyphs will not be visible during normal operation anymore, only
    /// through [`all`](Self::all).
    pub fn trim(&mut self, f: impl FnMut(&ShapedGlyph) -> bool + Copy) {
        let (start, end) = self.inner.split_prefix_suffix(f);
        self.kept = start..end;
    }

    /// Accesses all glyphs, not just the untrimmed ones.
    pub fn all(&self) -> &[ShapedGlyph] {
        self.inner.as_ref()
    }

    /// Whether this contains neither kept nor trimmed glyphs.
    #[allow(dead_code)]
    pub fn is_fully_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl<'a> Deref for Glyphs<'a> {
    type Target = [ShapedGlyph];

    /// Returns only the kept (untrimmed) glyphs.
    fn deref(&self) -> &Self::Target {
        &self.inner[self.kept.clone()]
    }
}

/// A single glyph resulting from shaping.
#[derive(Debug, Clone)]
pub struct ShapedGlyph {
    /// The font the glyph is contained in.
    pub font: FontInstance,
    /// The glyph's index in the font.
    pub glyph_id: u16,
    /// The advance width of the glyph.
    pub x_advance: Em,
    /// The horizontal offset of the glyph.
    pub x_offset: Em,
    /// The vertical offset of the glyph.
    pub y_offset: Em,
    /// The font size for the glyph.
    pub size: Abs,
    /// The adjustability of the glyph.
    pub adjustability: Adjustability,
    /// The byte range of this glyph's cluster in the full inline layout. A
    /// cluster is a sequence of one or multiple glyphs that cannot be separated
    /// and must always be treated as a union.
    ///
    /// The range values of the glyphs in a [`ShapedText`] should not overlap
    /// with each other, and they should be monotonically increasing (for
    /// left-to-right or top-to-bottom text) or monotonically decreasing (for
    /// right-to-left or bottom-to-top text).
    pub range: Range,
    /// Whether splitting the shaping result before this glyph would yield the
    /// same results as shaping the parts to both sides of `text_index`
    /// separately.
    pub safe_to_break: bool,
    /// The first char in this glyph's cluster.
    pub c: char,
    /// Whether this glyph is justifiable for CJK scripts.
    pub is_justifiable: bool,
    /// The script of the glyph.
    pub script: Script,
}

#[derive(Debug, Default, Clone)]
pub struct Adjustability {
    /// The left and right stretchability
    pub stretchability: (Em, Em),
    /// The left and right shrinkability
    pub shrinkability: (Em, Em),
}

impl ShapedGlyph {
    /// Whether the glyph is a space.
    pub fn is_space(&self) -> bool {
        is_space(self.c)
    }

    /// Whether the glyph is justifiable.
    pub fn is_justifiable(&self) -> bool {
        // GB style is not relevant here.
        self.is_justifiable
    }

    /// Whether the glyph is part of Chinese or Japanese script (i.e. CJ, not CJK).
    pub fn is_cj_script(&self) -> bool {
        is_cj_script(self.c, self.script)
    }

    pub fn is_cjk_punctuation(&self) -> bool {
        self.is_cjk_left_aligned_punctuation(CjkPunctStyle::Gb)
            || self.is_cjk_right_aligned_punctuation()
            || self.is_cjk_center_aligned_punctuation(CjkPunctStyle::Gb)
    }

    /// See <https://www.w3.org/TR/clreq/#punctuation_width_adjustment>
    pub fn is_cjk_left_aligned_punctuation(&self, style: CjkPunctStyle) -> bool {
        is_cjk_left_aligned_punctuation(
            self.c,
            self.x_advance,
            self.stretchability(),
            style,
        )
    }

    /// See <https://www.w3.org/TR/clreq/#punctuation_width_adjustment>
    pub fn is_cjk_right_aligned_punctuation(&self) -> bool {
        is_cjk_right_aligned_punctuation(self.c, self.x_advance, self.stretchability())
    }

    /// See <https://www.w3.org/TR/clreq/#punctuation_width_adjustment>
    pub fn is_cjk_center_aligned_punctuation(&self, style: CjkPunctStyle) -> bool {
        is_cjk_center_aligned_punctuation(self.c, style)
    }

    /// Whether the glyph takes western-side CJK automatic spacing.
    pub fn takes_western_autospace(&self, tracked_boundary: bool) -> bool {
        is_western_autospace_char(self.c, tracked_boundary)
    }

    /// The amount by which the glyph's advance width is allowed to be shrunk or
    /// stretched to improve justification.
    pub fn base_adjustability(
        &self,
        style: CjkPunctStyle,
        limits: &JustificationLimits,
        font_size: Abs,
        stretchable: bool,
    ) -> Adjustability {
        let width = self.x_advance;
        let eff_size = if self.size > Abs::zero() { self.size } else { font_size };

        // Do not ever shrink away more than three quarters of the glyph. As the
        // width approaches zero, justification gets increasingly expensive and
        // if negative it may not terminate.
        let limited = |v: Em| v.min(width * 0.75);

        if self.is_space() {
            // To a space, both the spacing and tracking limits apply, just like
            // `text.tracking` and `text.spacing` both apply to spaces.
            let max = limits.spacing().max + limits.tracking().max;
            let min = limits.spacing().min + limits.tracking().min;
            Adjustability {
                stretchability: (
                    Em::zero(),
                    (max - Rel::one())
                        .map(|length| Em::from_length(length, eff_size))
                        .relative_to(width)
                        .max(Em::zero()),
                ),
                shrinkability: (
                    Em::zero(),
                    limited(
                        (Rel::one() - min)
                            .map(|length| Em::from_length(length, eff_size))
                            .relative_to(width),
                    ),
                ),
            }
        } else if self.is_cjk_left_aligned_punctuation(style) {
            Adjustability {
                stretchability: (Em::zero(), Em::zero()),
                shrinkability: (Em::zero(), width / 2.0),
            }
        } else if self.is_cjk_right_aligned_punctuation() {
            Adjustability {
                stretchability: (Em::zero(), Em::zero()),
                shrinkability: (width / 2.0, Em::zero()),
            }
        } else if self.is_cjk_center_aligned_punctuation(style) {
            Adjustability {
                stretchability: (Em::zero(), Em::zero()),
                shrinkability: cjk_center_punct_shrinkability(self.c, width),
            }
        } else if stretchable {
            Adjustability {
                stretchability: (
                    Em::zero(),
                    Em::from_length(limits.tracking().max, eff_size).max(Em::zero()),
                ),
                shrinkability: (
                    Em::zero(),
                    limited(Em::from_length(-limits.tracking().min, eff_size)),
                ),
            }
        } else {
            Adjustability::default()
        }
    }

    /// The stretchability of the character.
    pub fn stretchability(&self) -> (Em, Em) {
        self.adjustability.stretchability
    }

    /// The shrinkability of the character.
    pub fn shrinkability(&self) -> (Em, Em) {
        self.adjustability.shrinkability
    }

    /// Shrink the width of glyph on the left side.
    pub fn shrink_left(&mut self, amount: Em) {
        self.x_offset -= amount;
        self.x_advance -= amount;
        self.adjustability.shrinkability.0 -= amount;
    }

    /// Shrink the width of glyph on the right side.
    pub fn shrink_right(&mut self, amount: Em) {
        self.x_advance -= amount;
        self.adjustability.shrinkability.1 -= amount;
    }
}

impl<'a> ShapedText<'a> {
    /// Build the shaped text's frame.
    ///
    /// The `justification` defines how much extra advance width each
    /// [justifiable glyph](ShapedGlyph::is_justifiable) will get.
    pub fn build(
        &self,
        engine: &Engine,
        spans: &SpanMapper,
        justification_ratio: f64,
        extra_justification: Abs,
        punctuation_only: bool,
        distribution: (Abs, &[(usize, usize)]),
    ) -> Frame {
        let (top, bottom) = self.measure(engine);
        let size = Size::new(self.width(), top + bottom);

        let mut offset = Abs::zero();
        let mut frame = Frame::soft(size);
        frame.set_baseline(top);

        let size = self.styles.resolve(TextElem::size);
        let shift = self.styles.resolve(TextElem::baseline);
        let decos = self.styles.get_cloned(TextElem::deco);
        let fill = self.styles.get_ref(TextElem::fill);
        let stroke = self.styles.resolve(TextElem::stroke);
        let span_offset = self.styles.get(TextElem::span_offset);
        let mut kashida = if matches!(fill, Paint::Solid(_)) && stroke.is_none() {
            rtl_kashida::plan(self, engine, justification_ratio, extra_justification)
        } else {
            rtl_kashida::Plan::default()
        };

        // Keep the base letter and its vertically positioned marks in the
        // same text item so the exporter can map their shared cluster once.
        // Decorations still use the baseline of each glyph group.
        let group_rtl_marks = self.dir == Dir::RTL && decos.is_empty();
        let (character_gap, gaps) = distribution;
        let mut gaps = gaps.iter().map(|&(_, index)| self.glyphs.kept.start + index).peekable();
        let mut i = 0;
        for ((font, y_offset, glyph_size), group) in self
            .glyphs
            .all()
            .group_by_key(|g| {
                let offset = if group_rtl_marks && g.size > Abs::zero() {
                    Em::zero()
                } else {
                    g.y_offset
                };
                (g.font.clone(), offset, g.size)
            })
        {
            let mut range = group[0].range.clone();
            for glyph in group {
                range.start = range.start.min(glyph.range.start);
                range.end = range.end.max(glyph.range.end);
            }

            let pos = Point::new(offset, top + shift - y_offset.at(size));
            let mut group_width = Abs::zero();
            let glyphs: Vec<Glyph> = group
                .iter()
                .filter_map(|shaped: &ShapedGlyph| {
                    // Whether the glyph is _not_ trimmed end-of-line
                    // whitespace. Trimmed whitespace has its advance width and
                    // offset zeroed out and is not taken into account for
                    // justification.
                    let kept = self.glyphs.kept.contains(&i);
                    if kashida.omit_trimmed_spaces
                        && i < self.glyphs.kept.start
                        && shaped.is_space()
                    {
                        // This trimmed line-end space has no ink or advance.
                        // A PDF text extractor can attach it to the first
                        // logical word across the entire elongated RTL line.
                        i += 1;
                        return None;
                    }

                    let (x_advance, x_offset) = if kept {
                        let adjustability_left = if justification_ratio < 0.0 {
                            if !punctuation_only || shaped.is_cjk_punctuation() {
                                shaped.shrinkability().0
                            } else {
                                Em::zero()
                            }
                        } else {
                            shaped.stretchability().0
                        };
                        let adjustability_right = if justification_ratio < 0.0 {
                            if !punctuation_only || shaped.is_cjk_punctuation() {
                                shaped.shrinkability().1
                            } else {
                                Em::zero()
                            }
                        } else {
                            shaped.stretchability().1
                        };

                        let justification_left = adjustability_left * justification_ratio;
                        let mut justification_right =
                            adjustability_right * justification_ratio;
                        if shaped.is_justifiable() {
                            justification_right +=
                                Em::from_abs(extra_justification, glyph_size)
                        }

                        if matches!(shaped.c, ' ' | '\u{00A0}') {
                            justification_right *= 1.0 - kashida.space_fraction;
                        }
                        if gaps.next_if_eq(&i).is_some() {
                            justification_right += Em::from_abs(character_gap, glyph_size);
                        }

                        let mut advance = shaped.x_advance + justification_left + justification_right;
                        frame.size_mut().x += justification_left.at(glyph_size)
                            + justification_right.at(glyph_size);
                        if kashida.space_fraction > 0.0 {
                            if let Some((width, outline)) = kashida.take(i) {
                                let origin = Point::new(
                                    pos.x + group_width + advance.at(glyph_size),
                                    top + shift - shaped.y_offset.at(size),
                                );
                                let shape = Geometry::Curve(outline).filled(fill.clone());
                                frame.push(origin, FrameItem::Shape(shape, typst_syntax::Span::detached()));
                                frame.size_mut().x += width;
                                advance += Em::from_abs(width, glyph_size);
                            }
                            group_width += advance.at(glyph_size);
                        }

                        (advance, shaped.x_offset + justification_left)
                    } else {
                        (Em::zero(), Em::zero())
                    };
                    i += 1;

                    // We may not be able to reach the offset completely if
                    // it exceeds u16, but better to have a roughly correct
                    // span offset than nothing.
                    let mut span = spans.span_at(shaped.range.start);
                    span.1 = span.1.saturating_add(span_offset.saturating_as());

                    // |<---- a Glyph ---->|
                    // -->|ShapedGlyph|<--
                    // +---+-----------+---+
                    // | | *********| |
                    // | | * | |
                    // | | * ****| |
                    // | | * *| |
                    // | | *********| |
                    // +---+--+--------+---+
                    // A B C D
                    // Note A, B, D could be positive, zero, or negative.
                    // A: justification_left
                    // B: ShapedGlyph's x_offset
                    // (though a small part of the glyph may go inside B)
                    // B+C: ShapedGlyph's x_advance
                    // D: justification_right
                    // A+B: Glyph's x_offset
                    // A+B+C+D: Glyph's x_advance
                    Some(Glyph {
                        id: shaped.glyph_id,
                        x_advance,
                        x_offset,
                        y_advance: Em::zero(),
                        y_offset: if group_rtl_marks && glyph_size > Abs::zero() {
                            Em::from_abs(shaped.y_offset.at(size), glyph_size)
                        } else {
                            Em::zero()
                        },
                        range: (shaped.range.start - range.start).saturating_as()
                            ..(shaped.range.end - range.start).saturating_as(),
                        span,
                    })
                })
                .collect();
            if glyphs.is_empty() {
                continue;
            }

            let item = TextItem {
                font,
                size: glyph_size,
                lang: self.lang,
                region: self.region,
                fill: fill.clone(),
                stroke: stroke.clone().map(|s| s.unwrap_or_default()),
                text: self.text[range.start - self.base..range.end - self.base].into(),
                glyphs,
            };

            let width = item.width();
            if decos.is_empty() {
                frame.push(pos, FrameItem::Text(item));
            } else {
                // Apply line decorations.
                frame.push(pos, FrameItem::Text(item.clone()));
                for deco in &decos {
                    decorate(&mut frame, deco, &item, width, shift, pos);
                }
            }

            offset += width;
        }

        frame.modify_text(self.styles);
        frame
    }

    /// Computes the width of a run of glyphs relative to the font size,
    /// accounting for their individual scaling factors and other font metrics.
    pub fn width(&self) -> Abs {
        self.glyphs.iter().map(|g| g.x_advance.at(g.size)).sum()
    }

    /// Measure the top and bottom extent of this text.
    pub fn measure(&self, engine: &Engine) -> (Abs, Abs) {
        let mut top = Abs::zero();
        let mut bottom = Abs::zero();

        let size = self.styles.resolve(TextElem::size);
        let top_edge = self.styles.get(TextElem::top_edge);
        let bottom_edge = self.styles.get(TextElem::bottom_edge);

        let req_family = families(self.styles).next().map(|f| f.as_str());
        let is_bold = self.variant.weight.to_number() >= 600;
        let is_italic = self.variant.style != FontStyle::Normal;

        let segoe_sym_edges = |actual: &str, ch: Option<char>| -> Option<(Abs, Abs)> {
            if !matches!(
                (top_edge, bottom_edge),
                (
                    TopEdge::Metric(TopEdgeMetric::Ascender),
                    BottomEdge::Metric(BottomEdgeMetric::Descender),
                )
            ) {
                return None;
            }
            let is_segoe_sym = actual.eq_ignore_ascii_case("Segoe UI Symbol")
                || actual.eq_ignore_ascii_case("DejaVu OpenSegoeSym")
                || req_family.is_some_and(|req| req.eq_ignore_ascii_case("Segoe UI Symbol"));
            if !is_segoe_sym {
                return None;
            }
            if actual.eq_ignore_ascii_case("Segoe UI Symbol")
                && matches!(ch, Some('\u{2700}'..='\u{27BF}'))
            {
                return None;
            }
            let (ascender, descender) = segoe_symbol_line_edges(ch);
            Some((ascender.at(size), descender.at(size)))
        };

        // Expand top and bottom by reading the font's vertical metrics.
        let mut expand = |font: &FontInstance, bounds: TextEdgeBounds, ch: Option<char>, is_tofu: bool| {
            let actual_fam = if is_tofu { "" } else { font.info().family.as_str() };
            let (t, b) = segoe_sym_edges(actual_fam, ch)
                .or_else(|| {
                    req_family.and_then(|req| {
                        super::rtl_metrics::edges(
                            req, actual_fam, is_bold, is_italic, ch, top_edge, bottom_edge, size,
                        )
                        .or_else(|| {
                            super::metric_match::lookup_text_edges(
                                req,
                                actual_fam,
                                is_bold,
                                is_italic,
                                ch,
                                top_edge,
                                bottom_edge,
                                size,
                            )
                        })
                    })
                })
                .unwrap_or_else(|| font.edges(top_edge, bottom_edge, size, bounds));
            top.set_max(t);
            bottom.set_max(b);
        };

        if self.glyphs.is_empty() {
            // Если строка состоит только из обрезанных в конце пробелов (напр. 20 ведущих
            // пробелов кода в узкой колонке, перед переносом следующего токена),
            // в MS Word такая строка занимает полную высоту своего шрифта, а не 0pt.
            if let Some(first) = self.glyphs.all().first() {
                expand(&first.font, TextEdgeBounds::Zero, Some(first.c), first.glyph_id == 0);
            } else {
                // When there are no glyphs at all, use the vertical metrics of the
                // first available font.
                let world = engine.world;
                let variations = self.styles.get_cloned(TextElem::variations);
                if let Some(font) = families(self.styles).find_map(|family| {
                    world
                        .book()
                        .select(family.as_str(), self.variant)
                        .and_then(|id| world.font(id))
                        .map(|font| font.instantiate(self.variant, size, &variations))
                }) {
                    expand(&font, TextEdgeBounds::Zero, None, false);
                }
            }
        } else {
            let mut matched_req = false;
            let mut any_mm_edges = false;
            for g in self.glyphs.iter() {
                let is_tofu = g.glyph_id == 0;
                let actual_fam = if is_tofu { "" } else { g.font.info().family.as_str() };
                if req_family.is_some_and(|req| req.eq_ignore_ascii_case(actual_fam)) {
                    matched_req = true;
                }
                let mm = segoe_sym_edges(actual_fam, Some(g.c)).or_else(|| {
                    req_family.and_then(|req| {
                        super::rtl_metrics::edges(
                            req, actual_fam, is_bold, is_italic, Some(g.c), top_edge, bottom_edge,
                            size,
                        )
                    })
                }).or_else(|| {
                    // For CJK tofu glyphs (Open 53 without CJK faces), consult any
                    // requested CJK family in the style chain at the original `size`
                    // (avoiding Malgun Gothic 1.33em fallback or scaled .notdef drift).
                    if is_tofu
                        && matches!(
                            g.script,
                            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul
                        )
                    {
                        if let Some(cjk_edges) = families(self.styles).find_map(|fam| {
                            super::metric_match::lookup_text_edges(
                                fam.as_str(),
                                "",
                                is_bold,
                                is_italic,
                                Some(g.c),
                                top_edge,
                                bottom_edge,
                                size,
                            )
                        }) {
                            return Some(cjk_edges);
                        }
                    }
                    req_family.and_then(|req| {
                        super::metric_match::lookup_text_edges(
                            req,
                            actual_fam,
                            is_bold,
                            is_italic,
                            Some(g.c),
                            top_edge,
                            bottom_edge,
                            size,
                        )
                    })
                });
                if mm.is_some() {
                    any_mm_edges = true;
                }
                let (t, b) = mm.unwrap_or_else(|| {
                    // When a missing symbol (e.g. U+2217 '∗', U+2225 '∥', U+27E8 '⟨', U+2610 '☐')
                    // falls back to Libertinus Serif or DejaVu Serif/Sans, keep the requested
                    // primary font's vertical edges so taller fallback ascenders do not inflate
                    // line height.
                    let clamp_fallback = actual_fam.eq_ignore_ascii_case("Libertinus Serif")
                        || ((actual_fam.eq_ignore_ascii_case("DejaVu Serif")
                            || actual_fam.eq_ignore_ascii_case("DejaVu Sans"))
                            && super::metric_match::is_dejavu_fallback_symbol(g.c));
                    if clamp_fallback
                        && let Some(req) = req_family
                        && !req.eq_ignore_ascii_case(actual_fam)
                    {
                        if let Some(id) = engine.world.book().select(req, self.variant)
                            && let Some(req_font) = engine.world.font(id)
                        {
                            let variations = self.styles.get_cloned(TextElem::variations);
                            let inst = req_font.instantiate(self.variant, size, &variations);
                            inst.edges(top_edge, bottom_edge, size, TextEdgeBounds::Zero)
                        } else if let Some(edges) = super::metric_match::lookup_text_edges(
                            req,
                            actual_fam,
                            is_bold,
                            is_italic,
                            None,
                            top_edge,
                            bottom_edge,
                            size,
                        ) {
                            edges
                        } else {
                            g.font.edges(top_edge, bottom_edge, size, TextEdgeBounds::Glyph(g.glyph_id))
                        }
                    } else {
                        g.font.edges(top_edge, bottom_edge, size, TextEdgeBounds::Glyph(g.glyph_id))
                    }
                });
                top.set_max(t);
                bottom.set_max(b);
            }
            // In MS Word, a neutral/symbol fallback glyph (e.g. a bullet '●' falling back
            // from an embedded font such as IBM Plex Sans to Arial) never shrinks the line
            // box below the primary available font's vertical metrics. Do not widen runs
            // containing another script (such as CJK ideographs under Latin Century/TNR
            // with docGrid), which Word measures with their eastAsia/script face.
            let neutral_fallback_only = self
                .glyphs
                .iter()
                .all(|g| matches!(g.script, Script::Common | Script::Unknown));
            if !matched_req && !any_mm_edges && neutral_fallback_only {
                if let Some(req) = req_family {
                    let world = engine.world;
                    if let Some(id) = world.book().select(req, self.variant)
                        && let Some(font) = world.font(id)
                    {
                        let variations = self.styles.get_cloned(TextElem::variations);
                        let inst = font.instantiate(self.variant, size, &variations);
                        let (t, b) = inst.edges(top_edge, bottom_edge, size, TextEdgeBounds::Zero);
                        top.set_max(t);
                        bottom.set_max(b);
                    }
                }
            }
        }

        (top, bottom)
    }

    /// How many glyphs are in the text where we can insert additional
    /// space when encountering underfull lines.
    pub fn justifiables(&self) -> usize {
        self.glyphs.iter().filter(|g| g.is_justifiable()).count()
    }

    /// Whether the last glyph is a CJK character which should not be justified
    /// on line end.
    pub fn cjk_justifiable_at_last(&self) -> bool {
        self.glyphs
            .last()
            .map(|g| g.is_cj_script() || g.is_cjk_punctuation())
            .unwrap_or(false)
    }

    /// The stretchability of the text.
    pub fn stretchability(&self) -> Abs {
        self.glyphs
            .iter()
            .map(|g| (g.stretchability().0 + g.stretchability().1).at(g.size))
            .sum()
    }

    /// The shrinkability of the text
    pub fn shrinkability(&self) -> Abs {
        self.glyphs
            .iter()
            .map(|g| (g.shrinkability().0 + g.shrinkability().1).at(g.size))
            .sum()
    }

    /// The available width reduction of fullwidth punctuation alone.
    pub fn punctuation_shrinkability(&self) -> Abs {
        self.glyphs.iter().filter(|g| g.is_cjk_punctuation())
            .map(|g| (g.shrinkability().0 + g.shrinkability().1).at(g.size)).sum()
    }

    /// Reshape a range of the shaped text, reusing information from this
    /// shaping process if possible.
    ///
    /// The text `range` is relative to the whole inline layout.
    pub fn reshape(
        &'a self,
        engine: &Engine,
        text_range: Range,
        compress_cjk_punctuation: bool,
    ) -> ShapedText<'a> {
        let text = &self.text[text_range.start - self.base..text_range.end - self.base];
        if let Some(glyphs) = self.slice_safe_to_break(text_range.clone()) {
            #[cfg(debug_assertions)]
            assert_all_glyphs_in_range(glyphs, text, text_range.clone());
            Self {
                base: text_range.start,
                text,
                dir: self.dir,
                lang: self.lang,
                region: self.region,
                styles: self.styles,
                variant: self.variant,
                glyphs: Glyphs::from_slice(glyphs),
            }
        } else {
            shape(
                engine,
                text_range.start,
                text,
                self.styles,
                self.dir,
                self.lang,
                self.region,
                compress_cjk_punctuation,
            )
        }
    }

    /// Derive an empty text run with the same properties as this one.
    pub fn empty(&self) -> Self {
        Self { text: "", glyphs: Glyphs::from_slice(&[]), ..*self }
    }

    /// Creates shaped text containing a hyphen.
    ///
    /// If `soft` is true, the item will map to plain text as a soft hyphen.
    /// Otherwise, it will map to a normal hyphen.
    pub fn hyphen(
        engine: &Engine,
        fallback: bool,
        base: &ShapedText<'a>,
        pos: usize,
        soft: bool,
    ) -> Option<Self> {
        let world = engine.world;
        let book = world.book();
        let fallback_func = if fallback {
            Some(|| book.select_fallback(None, base.variant, "-"))
        } else {
            None
        };
        let mut chain = families(base.styles)
            .filter(|family| family.covers().is_none_or(|c| c.is_match("-")))
            .map(|family| book.select(family.as_str(), base.variant))
            .chain(fallback_func.iter().map(|f| f()))
            .flatten();

        chain.find_map(|id| {
            let size = base.styles.resolve(TextElem::size);
            let variations = base.styles.get_cloned(TextElem::variations);
            let font = world
                .font(id)
                .map(|font| font.instantiate(base.variant, size, &variations))?;
            let ttf = font.ttf();
            let glyph_id = ttf.glyph_index('-')?;
            let req_fam = families(base.styles).next().map(|f| f.as_str());
            let is_bold = base.variant.weight.to_number() >= 600;
            let is_italic = base.variant.style != FontStyle::Normal;
            let x_advance = req_fam
                .and_then(|req| {
                    super::metric_match::lookup_text_advance(
                        req,
                        font.info().family.as_str(),
                        is_bold,
                        is_italic,
                        '-',
                    )
                })
                .unwrap_or_else(|| font.to_em(ttf.glyph_hor_advance(glyph_id).unwrap_or(0)));
            let (c, text) = if soft { (SHY, SHY_STR) } else { (HYPHEN, HYPHEN_STR) };

            Some(ShapedText {
                base: pos,
                text,
                dir: base.dir,
                lang: base.lang,
                region: base.region,
                styles: base.styles,
                variant: base.variant,
                glyphs: Glyphs::from_vec(vec![ShapedGlyph {
                    font,
                    glyph_id: glyph_id.0,
                    x_advance,
                    x_offset: Em::zero(),
                    y_offset: Em::zero(),
                    size,
                    adjustability: Adjustability::default(),
                    range: pos..pos + text.len(),
                    safe_to_break: true,
                    c,
                    is_justifiable: false,
                    script: Script::Common,
                }]),
            })
        })
    }

    /// Find the subslice of glyphs that represent the given text range if both
    /// sides are safe to break.
    fn slice_safe_to_break(&self, text_range: Range) -> Option<&[ShapedGlyph]> {
        let Range { mut start, mut end } = text_range;
        if !self.dir.is_positive() {
            std::mem::swap(&mut start, &mut end);
        }

        let left = self.find_safe_to_break(start)?;
        let right = self.find_safe_to_break(end)?;
        Some(&self.glyphs[left..right])
    }

    /// Find the glyph offset matching the text index that is most towards the
    /// start of the text and safe-to-break.
    fn find_safe_to_break(&self, text_index: usize) -> Option<usize> {
        let ltr = self.dir.is_positive();

        // Handle edge cases.
        let len = self.glyphs.len();
        if text_index == self.base {
            return Some(if ltr { 0 } else { len });
        } else if text_index == self.base + self.text.len() {
            return Some(if ltr { len } else { 0 });
        }

        // Find any glyph with the text index.
        let found = self.glyphs.binary_search_by(|g: &ShapedGlyph| {
            let ordering = g.range.start.cmp(&text_index);
            if ltr { ordering } else { ordering.reverse() }
        });

        let mut idx = match found {
            Ok(idx) => idx,
            Err(idx) => {
                // Handle the special case where we break before a '\n'
                //
                // For example: (assume `a` is a CJK character with three bytes)
                // text: " a \n b "
                // index: 0 1 2 3 4 5
                // text_index: ^
                // glyphs: 0. 1
                //
                // We will get found = Err(1), because '\n' does not have a
                // glyph. But it's safe to break here. Thus the following
                // condition:
                // - glyphs[0].end == text_index == 3
                // - text[3] == '\n'
                return (idx > 0
                    && self.glyphs[idx - 1].range.end == text_index
                    && self.text[text_index - self.base..].starts_with('\n'))
                .then_some(idx);
            }
        };

        // Search for the start-most glyph with the text index. This means
        // we take empty range glyphs at the start and leave those at the end
        // for the next line.
        let dec = if ltr { usize::checked_sub } else { usize::checked_add };
        while let Some(next) = dec(idx, 1) {
            if self.glyphs.get(next).is_none_or(|g| g.range.start != text_index) {
                break;
            }
            idx = next;
        }

        // RTL needs offset one because the left side of the range should be
        // exclusive and the right side inclusive, contrary to the normal
        // behaviour of ranges.
        self.glyphs[idx].safe_to_break.then_some(idx + usize::from(!ltr))
    }
}

impl Debug for ShapedText<'_> {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        self.text.fmt(f)
    }
}

/// Group a range of text by BiDi level and script, shape the runs and generate
/// items for them.
pub fn shape_range<'a>(
    items: &mut Vec<(Range, Item<'a>)>,
    engine: &Engine,
    text: &'a str,
    bidi: &BidiInfo<'a>,
    range: Range,
    styles: StyleChain<'a>,
    compress_cjk_punctuation: bool,
) {
    let script = styles.get(TextElem::script);
    let lang = styles.get(TextElem::lang);
    let region = styles.get(TextElem::region);
    let mut process = |range: Range, level: BidiLevel| {
        let dir = if level.is_ltr() { Dir::LTR } else { Dir::RTL };
        let shaped = shape(
            engine, range.start, &text[range.clone()], styles, dir, lang, region,
            compress_cjk_punctuation,
        );
        items.push((range, Item::Text(shaped)));
    };

    let mut prev_level = BidiLevel::ltr();
    let mut prev_script = Script::Unknown;
    let mut cursor = range.start;

    // Group by embedding level and script. If the text's script is explicitly
    // set (rather than inferred from the glyphs), we keep the script at an
    // unchanging `Script::Unknown` so that only level changes cause breaks.
    for i in range.clone() {
        if !text.is_char_boundary(i) {
            continue;
        }

        let level = bidi.levels[i];
        let curr_script = match script {
            Smart::Auto => {
                text[i..].chars().next().map_or(Script::Unknown, |c| c.script())
            }
            Smart::Custom(_) => Script::Unknown,
        };

        if level != prev_level || !is_compatible(curr_script, prev_script) {
            if cursor < i {
                process(cursor..i, prev_level);
            }
            cursor = i;
            prev_level = level;
            prev_script = curr_script;
        } else if is_generic_script(prev_script) {
            prev_script = curr_script;
        }
    }

    process(cursor..range.end, prev_level);
}

/// Whether this is not a specific script.
fn is_generic_script(script: Script) -> bool {
    matches!(script, Script::Unknown | Script::Common | Script::Inherited)
}

/// Whether these script can be part of the same shape run.
fn is_compatible(a: Script, b: Script) -> bool {
    is_generic_script(a) || is_generic_script(b) || a == b
}

/// Shape text into [`ShapedText`].
#[allow(clippy::too_many_arguments)]
fn shape<'a>(
    engine: &Engine,
    base: usize,
    text: &'a str,
    styles: StyleChain<'a>,
    dir: Dir,
    lang: Lang,
    region: Option<Region>,
    compress_cjk_punctuation: bool,
) -> ShapedText<'a> {
    let size = styles.resolve(TextElem::size);
    let shift_settings = styles.get(TextElem::shift_settings);
    let mut font_features = features(styles);
    font_features.retain(|feature| feature.tag != rtl_kashida::FEATURE);
    let mut ctx = ShapingContext {
        world: engine.world,
        full_text: text,
        full_base: base,
        size,
        glyphs: vec![],
        used: vec![],
        styles,
        variant: variant(styles),
        features: font_features,
        variations: styles.get_cloned(TextElem::variations),
        fallback: styles.get(TextElem::fallback),
        dir,
        shift_settings,
        gdi_cfg: super::gdi_metrics::config_for_world(engine.world),
    };

    if !text.is_empty() {
        shape_segment(&mut ctx, base, text, families(styles));
    }

    track_and_space(&mut ctx);
    calculate_adjustability(&mut ctx, lang, region, compress_cjk_punctuation);

    #[cfg(debug_assertions)]
    assert_all_glyphs_in_range(&ctx.glyphs, text, base..(base + text.len()));
    #[cfg(debug_assertions)]
    assert_glyph_ranges_in_order(&ctx.glyphs, dir);

    ShapedText {
        base,
        text,
        dir,
        lang,
        region,
        styles,
        variant: ctx.variant,
        glyphs: Glyphs::from_vec(ctx.glyphs),
    }
}

/// Holds shaping results and metadata common to all shaped segments.
struct ShapingContext<'a> {
    world: Tracked<'a, dyn World + 'a>,
    full_text: &'a str,
    full_base: usize,
    glyphs: Vec<ShapedGlyph>,
    used: Vec<FontInstance>,
    styles: StyleChain<'a>,
    size: Abs,
    variant: FontVariant,
    features: Vec<rustybuzz::Feature>,
    variations: FontVariations,
    fallback: bool,
    dir: Dir,
    shift_settings: Option<ShiftSettings>,
    gdi_cfg: super::gdi_metrics::WordGdiConfig,
}

pub trait SharedShapingContext<'a> {
    fn world(&self) -> Tracked<'a, dyn World + 'a>;

    /// Font families that have been used with unlimited coverage.
    ///
    /// These font families are considered exhausted and will not be used again,
    /// even if they are declared again (e.g., during fallback after normal selection).
    fn used(&mut self) -> &mut Vec<FontInstance>;

    fn first(&self) -> Option<&FontInstance>;

    fn variant(&self) -> FontVariant;

    fn fallback(&self) -> bool;

    /// The text size (for optical size axis in variable fonts).
    fn size(&self) -> Abs;

    /// Custom font variations from the style chain.
    fn variations(&self) -> &FontVariations;

    /// Full surrounding paragraph text when available, for consistent fallback selection.
    fn paragraph_text(&self) -> Option<&str> {
        None
    }
}

impl<'a> SharedShapingContext<'a> for ShapingContext<'a> {
    fn world(&self) -> Tracked<'a, dyn World + 'a> {
        self.world
    }

    fn used(&mut self) -> &mut Vec<FontInstance> {
        &mut self.used
    }

    fn first(&self) -> Option<&FontInstance> {
        self.used.first()
    }

    fn variant(&self) -> FontVariant {
        self.variant
    }

    fn fallback(&self) -> bool {
        self.fallback
    }

    fn size(&self) -> Abs {
        self.size
    }

    fn variations(&self) -> &FontVariations {
        &self.variations
    }

    fn paragraph_text(&self) -> Option<&str> {
        Some(self.full_text)
    }
}

pub fn get_font_and_covers<'a, C, F>(
    ctx: &mut C,
    text: &str,
    mut families: impl Iterator<Item = &'a FontFamily>,
    mut shape_tofus: F,
) -> Option<(FontInstance, Option<&'a Regex>)>
where
    C: SharedShapingContext<'a>,
    F: FnMut(&mut C, &str, FontInstance),
{
    // Find the next available family.
    let world = ctx.world();
    let book = world.book();
    let mut selection = None;
    let mut covers = None;
    let first_arabic = (ctx.variant().style != FontStyle::Normal)
        .then(|| text.chars().find(|c| c.script() == Script::Arabic))
        .flatten();
    for family in families.by_ref() {
        let mut variant = ctx.variant();
        let mut selected_id = book.select(family.as_str(), variant).or_else(|| {
            let canonical =
                super::east_asian_font::ms_japanese_family(family.as_str())?;
            book.select(&canonical.to_ascii_lowercase(), variant)
        });
        if let (Some(ar_ch), Some(id)) = (first_arabic, selected_id) {
            if book.info(id).is_some_and(|info| !info.coverage.contains(ar_ch as u32)) {
                let upright = FontVariant { style: FontStyle::Normal, ..variant };
                if let Some(uid) = book
                    .select(family.as_str(), upright)
                    .filter(|&uid| book.info(uid).is_some_and(|info| info.coverage.contains(ar_ch as u32)))
                {
                    variant = upright;
                    selected_id = Some(uid);
                }
            }
        }
        // When DejaVu Sans acts as a fallback for an Arabic/Urdu/Quranic run whose
        // text or surrounding paragraph contains Arabic-block characters DejaVu Sans
        // does not cover (e.g. Urdu ہ/ے/۔ or Quranic ٱ/ۡ/ۚ/ٖ), prefer Noto Sans Arabic
        // uniformly across all Arabic-script runs in that paragraph so adjacent words
        // do not alternate between unscaled DejaVu Sans and optically scaled Noto Sans
        // Arabic or split mid-word across faces.
        if ctx.first().is_some()
            && family.as_str().eq_ignore_ascii_case("DejaVu Sans")
            && let Some(dj_id) = selected_id
            && let Some(dj_info) = book.info(dj_id)
            && text.chars().any(super::rtl_metrics::is_arabic_block_char)
        {
            let run_has_uncovered = text.chars().any(|c| {
                super::rtl_metrics::is_arabic_block_char(c)
                    && !dj_info.coverage.contains(c as u32)
            });
            let para_text = ctx.paragraph_text().unwrap_or(text);
            let para_is_urdu_or_quranic = !run_has_uncovered
                && para_text
                    .chars()
                    .filter(|&c| {
                        super::rtl_metrics::is_arabic_block_char(c)
                            && !dj_info.coverage.contains(c as u32)
                    })
                    .take(2)
                    .count()
                    >= 2;
            if run_has_uncovered || para_is_urdu_or_quranic {
                let noto_variant = variant;
                let upright = FontVariant { style: FontStyle::Normal, ..variant };
                let noto_pick = book
                    .select("noto sans arabic", noto_variant)
                    .map(|id| (id, noto_variant))
                    .or_else(|| {
                        (noto_variant.style != FontStyle::Normal)
                            .then(|| {
                                book.select("noto sans arabic", upright)
                                    .map(|id| (id, upright))
                            })
                            .flatten()
                    });
                if let Some((nid, nv)) = noto_pick
                    && let Some(n_info) = book.info(nid)
                    && para_text.chars().any(|c| {
                        super::rtl_metrics::is_arabic_block_char(c)
                            && !dj_info.coverage.contains(c as u32)
                            && n_info.coverage.contains(c as u32)
                    })
                    && text.chars().all(|c| {
                        !super::rtl_metrics::is_arabic_block_char(c)
                            || !dj_info.coverage.contains(c as u32)
                            || n_info.coverage.contains(c as u32)
                    })
                {
                    let cand = world
                        .font(nid)
                        .map(|font| font.instantiate(nv, ctx.size(), ctx.variations()))
                        .filter(|font| !ctx.used().contains(font));
                    if cand.is_some() {
                        selection = cand;
                        covers = family.covers();
                        break;
                    }
                }
            }
        }
        // Typst's `families(styles)` appends bundled `"libertinus serif"` at the tail of
        // the family list when fallback is enabled. Intercept it before Libertinus claims
        // Japanese/CJK punctuation & enclosed numerals (e.g. '‐' U+2010, '※' U+203B,
        // '①'..'⑳' U+2460..U+2473) so Windows resolves them to MS Gothic / MS Mincho.
        if ctx.first().is_some()
            && family.as_str().eq_ignore_ascii_case("libertinus serif")
            && text.chars().any(|c| {
                matches!(
                    c,
                    '\u{2010}'
                        | '\u{203B}'
                        | '\u{2460}'..='\u{2473}'
                        | '\u{3000}'..='\u{303F}'
                        | '\u{3220}'..='\u{32FF}'
                )
            })
        {
            for cjk_fam in ["ms gothic", "ms mincho"] {
                let cand = book
                    .select(cjk_fam, variant)
                    .and_then(|id| world.font(id))
                    .map(|font| font.instantiate(variant, ctx.size(), ctx.variations()))
                    .filter(|font| !ctx.used().contains(font));
                if cand.is_some() {
                    selection = cand;
                    covers = family.covers();
                    break;
                }
            }
            if selection.is_some() {
                break;
            }
        }
        selection = selected_id
            .and_then(|id| world.font(id))
            .map(|font| font.instantiate(variant, ctx.size(), ctx.variations()))
            .filter(|font| !ctx.used().contains(font));
        if selection.is_some() {
            covers = family.covers();
            break;
        }
    }

    // Do font fallback if the families are exhausted and fallback is enabled.
    if selection.is_none() && ctx.fallback() {
        // MS Word on Windows defaults Devanagari fallback in Latin-primary fonts to Mangal.
        // Note: `FontBook::select` indexes family names in lowercase.
        if text.chars().any(|c| ('\u{0900}'..='\u{097F}').contains(&c)) {
            let variant = ctx.variant();
            let size = ctx.size();
            let variations = ctx.variations();
            selection = book
                .select("mangal", variant)
                .and_then(|id| world.font(id))
                .map(|font| font.instantiate(variant, size, variations))
                .filter(|font| !ctx.used().contains(font));
        }
        // MS Word on Windows links Arabic fallback for sans-serif Latin faces
        // (Aptos, Calibri, Segoe UI, ...) and legacy Arabic faces missing Urdu/Farsi
        // codepoints or neutral/bidi punctuation (e.g. U+200F + parens) to Arial rather
        // than Urdu Typesetting (Nastaliq) or Times New Roman.
        let is_legacy_arabic_parent = ctx.first().is_some_and(|f| {
            let fam = f.info().family.as_str();
            fam.eq_ignore_ascii_case("Traditional Arabic")
                || fam.eq_ignore_ascii_case("Simplified Arabic")
                || fam.eq_ignore_ascii_case("Arabic Typesetting")
                || fam.eq_ignore_ascii_case("Sakkal Majalla")
        });
        if selection.is_none()
            && ((text.chars().any(super::rtl_metrics::is_arabic_block_char)
                && (is_legacy_arabic_parent
                    || ctx.first().is_some_and(|f| {
                        super::rtl_metrics::is_sans_arabic_parent(f.info().family.as_str())
                    })))
                || (is_legacy_arabic_parent
                    && text.chars().any(|c| {
                        matches!(c, '\u{200F}' | '(' | ')' | '[' | ']' | '«' | '»')
                    })))
        {
            let variant = ctx.variant();
            let size = ctx.size();
            let variations = ctx.variations();
            selection = book
                .select("arial", variant)
                .and_then(|id| world.font(id))
                .map(|font| font.instantiate(variant, size, variations))
                .filter(|font| !ctx.used().contains(font));
        }
        // MS Word on Windows resolves Japanese/CJK punctuation and enclosed numerals
        // (e.g. '‐' U+2010, '※' U+203B, '①'..'⑳' U+2460..U+2473) to MS Gothic/MS Mincho
        // instead of Typst's bundled Libertinus Serif.
        if selection.is_none()
            && text.chars().any(|c| {
                matches!(
                    c,
                    '\u{2010}'
                        | '\u{203B}'
                        | '\u{2460}'..='\u{2473}'
                        | '\u{3000}'..='\u{303F}'
                        | '\u{3220}'..='\u{32FF}'
                )
            })
        {
            let variant = ctx.variant();
            let size = ctx.size();
            let variations = ctx.variations().clone();
            for cjk_fam in ["ms gothic", "ms mincho"] {
                selection = book
                    .select(cjk_fam, variant)
                    .and_then(|id| world.font(id))
                    .map(|font| font.instantiate(variant, size, &variations))
                    .filter(|font| !ctx.used().contains(font));
                if selection.is_some() {
                    break;
                }
            }
        }
        // Private Use Area codepoints (U+E000..=U+F8FF) are font-specific (e.g. Wingdings 3).
        // Blind fallback across arbitrary OS/user icon fonts (Phosphor, FontAwesome, etc.)
        // produces wrong glyphs and inflated line metrics.
        let pua_only = !text.is_empty()
            && text.chars().any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c))
            && text
                .chars()
                .all(|c| c.is_whitespace() || ('\u{E000}'..='\u{F8FF}').contains(&c));
        if selection.is_none() && !pua_only {
            let first_font = ctx.first().cloned();
            let first = first_font.as_ref().map(|font| font.info());
            let variant = ctx.variant();
            let size = ctx.size();
            let variations = ctx.variations().clone();
            selection = book
                .select_fallback(first, variant, text)
                .and_then(|id| world.font(id))
                .map(|font| font.instantiate(variant, size, &variations))
                .filter(|font| !ctx.used().contains(font));
            // If a multi-codepoint cluster failed because an earlier font covered the
            // base character but missed a combining mark (e.g. Quranic diacritics),
            // `select_fallback(.., text)` may re-pick that already-used font. Retry
            // targeting the first codepoint uncovered by the last used font.
            if selection.is_none()
                && let Some(last_font) = ctx.used().last().cloned()
            {
                let last_cov = &last_font.info().coverage;
                for (idx, ch) in text.char_indices() {
                    if last_cov.contains(ch as u32) {
                        continue;
                    }
                    let slice = &text[idx..idx + ch.len_utf8()];
                    let cand = book
                        .select_fallback(first, variant, slice)
                        .and_then(|id| world.font(id))
                        .map(|font| font.instantiate(variant, size, &variations))
                        .filter(|font| !ctx.used().contains(font));
                    if cand.is_some() {
                        selection = cand;
                        break;
                    }
                    if variant.style != FontStyle::Normal {
                        let upright = FontVariant { style: FontStyle::Normal, ..variant };
                        let cand_up = book
                            .select_fallback(first, upright, slice)
                            .and_then(|id| world.font(id))
                            .map(|font| font.instantiate(upright, size, &variations))
                            .filter(|font| !ctx.used().contains(font));
                        if cand_up.is_some() {
                            selection = cand_up;
                            break;
                        }
                    }
                }
            }
        }
    }

    // Extract the font id or shape notdef glyphs if we couldn't find any font.
    let Some(font) = selection else {
        if let Some(font) = ctx.used().first().cloned() {
            shape_tofus(ctx, text, font);
        }
        return None;
    };

    // This font has been exhausted and will not be used again.
    if covers.is_none() {
        ctx.used().push(font.clone());
    }

    Some((font, covers))
}

/// Shape text with font fallback using the `families` iterator.
fn shape_segment<'a>(
    ctx: &mut ShapingContext<'a>,
    base: usize,
    text: &str,
    mut families: impl Iterator<Item = &'a FontFamily> + Clone,
) {
    // Don't try shaping newlines, tabs, or default ignorables.
    if text
        .chars()
        .all(|c| c == '\n' || c == '\t' || is_default_ignorable(c))
    {
        return;
    }

    let Some((font, covers)) =
        get_font_and_covers(ctx, text, families.by_ref(), |ctx, text, font| {
            shape_tofus(ctx, base, text, &font);
        })
    else {
        return;
    };

    let req_fam_first = typst_library::text::families(ctx.styles)
        .next()
        .map(|f| f.as_str());
    let actual_fam_str = font.info().family.as_str();
    let map_symbol_pua = req_fam_first.is_some_and(|req| {
        req.eq_ignore_ascii_case("Symbol") && !actual_fam_str.eq_ignore_ascii_case("Symbol")
    }) && text.chars().any(|c| ('\u{F020}'..='\u{F0FE}').contains(&c));

    let map_nb_hyphen = text.contains('\u{2011}')
        && !font.info().coverage.contains('\u{2011}' as u32)
        && font.info().coverage.contains('-' as u32);
    let arabic_times_substitute = req_fam_first
        .is_some_and(|name| name.eq_ignore_ascii_case("Times New Roman"))
        && matches!(actual_fam_str, "DejaVu Sans" | "Noto Sans Arabic");
    let minimal_arabic_times = arabic_times_substitute
        && actual_fam_str == "DejaVu Sans"
        && ctx.world().book().select("noto sans arabic", ctx.variant()).is_none()
        && text.chars().any(super::rtl_metrics::is_arabic_block_char);

    // Fill the buffer with our text.
    let mut buffer = UnicodeBuffer::new();
    if map_symbol_pua || map_nb_hyphen || minimal_arabic_times {
        for (idx, c) in text.char_indices() {
            let mapped = if map_symbol_pua {
                super::metric_match::symbol_pua_to_unicode(c).unwrap_or(c)
            } else {
                c
            };
            let mapped = if map_nb_hyphen && mapped == '\u{2011}' {
                '-'
            } else if minimal_arabic_times && !font.info().coverage.contains(mapped as u32) {
                match mapped {
                    // Preserve both joining behavior and the original source cluster.
                    '\u{0671}' => '\u{0627}',
                    ch if super::rtl_metrics::is_rtl_combining_mark(ch) => '\u{034f}',
                    _ => mapped,
                }
            } else {
                mapped
            };
            buffer.add(mapped, idx as u32);
        }
    } else {
        buffer.push_str(text);
    }
    buffer.set_language(language(ctx.styles));
    if let Some(script) = ctx.styles.get(TextElem::script).custom().and_then(|script| {
        rustybuzz::Script::from_iso15924_tag(Tag::from_bytes(script.as_bytes()))
    }) {
        buffer.set_script(script)
    }
    buffer.set_direction(match ctx.dir {
        Dir::LTR => rustybuzz::Direction::LeftToRight,
        Dir::RTL => rustybuzz::Direction::RightToLeft,
        _ => unimplemented!("vertical text layout"),
    });
    buffer.guess_segment_properties();

    // By default, Harfbuzz will create zero-width space glyphs for default
    // ignorables. This is probably useful for GUI apps that want noticeable
    // effects on the cursor for those, but for us it's not useful and hurts
    // text extraction.
    buffer.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);

    let (script_shift, script_compensation, scale, shift_feature) = ctx
        .shift_settings
        .map_or((Em::zero(), Em::zero(), Em::one(), None), |mut settings| {
            // When rendering with a metric-matched substitute (e.g. Liberation Serif for
            // Times New Roman), do not activate substitute-only OpenType `subs`/`sups`
            // glyphs that change size/advance and bypass metric matching.
            if settings.typographic
                && req_fam_first
                    .is_some_and(|req| !req.eq_ignore_ascii_case(actual_fam_str))
            {
                settings.typographic = false;
            }
            // DejaVu OS/2 ySuperscriptYSize/ySubscriptYSize is 0.70em vs 0.65em in
            // Windows Arabic/Latin MS faces (Simplified/Traditional Arabic, TNR, Arial).
            if settings.size.is_auto()
                && actual_fam_str.starts_with("DejaVu")
                && req_fam_first
                    .is_some_and(|req| !req.eq_ignore_ascii_case(actual_fam_str))
            {
                settings.size = Smart::Custom(Em::new(0.65));
            }
            determine_shift(text, &font, settings)
        });

    let has_shift_feature = shift_feature.is_some();
    if let Some(feat) = shift_feature {
        // Temporarily push the feature.
        ctx.features.push(feat)
    }

    // Prepare the shape plan. This plan depends on direction, script, language,
    // and features, but is independent from the text and can thus be memoized.
    let plan = create_shape_plan(
        &font,
        buffer.direction(),
        buffer.script(),
        buffer.language().as_ref(),
        &ctx.features,
    );

    if has_shift_feature {
        ctx.features.pop();
    }

    // Shape!
    let buffer = rustybuzz::shape_with_plan(font.rusty(), &plan, buffer);
    let infos = buffer.glyph_infos();
    let pos = buffer.glyph_positions();
    let ltr = ctx.dir.is_positive();

    // Whether the character at the given offset is covered by the coverage.
    let is_covered = |offset| {
        let end = text[offset..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| offset + i)
            .unwrap_or(text.len());
        let scalar = &text[offset..end];
        covers.is_none_or(|cov| cov.is_match(scalar))
            && !(arabic_times_substitute && matches!(scalar, "\u{fd5e}" | "\u{fd5f}"))
    };

    let rtl_profile = typst_library::text::families(ctx.styles).next().and_then(|family| {
        super::rtl_metrics::profile(family.as_str(), font.info().family.as_str())
    });
    let align_traditional_ink = rtl_profile == Some(1)
        && ctx.size >= Abs::pt(16.0)
        && !ctx.styles.get_cloned(TextElem::features).0.iter().any(|(tag, value)| {
            Tag::from_bytes(&tag.to_bytes()) == rtl_kashida::FEATURE && *value > 0
        });
    let grid_arabic_ink = !ltr && req_fam_first.is_some_and(|requested| {
        (requested.eq_ignore_ascii_case("Times New Roman")
            || requested.eq_ignore_ascii_case("Arial"))
            && (requested.eq_ignore_ascii_case(actual_fam_str)
                || matches!(actual_fam_str, "Noto Sans Arabic" | "DejaVu Sans"))
    });
    let grid_cjk_ink = is_chinese_device_face(actual_fam_str)
        || (actual_fam_str == "Noto Sans SC"
            && req_fam_first.is_some_and(is_chinese_device_face));
    let grid_calibri_ink = req_fam_first
        .is_some_and(|requested| is_calibri_device_face(requested, actual_fam_str));
    let ink_grid_scale = if !has_shift_feature && scale == Em::one()
        && (grid_arabic_ink || grid_cjk_ink || grid_calibri_ink)
    {
        device_ink_scale(ctx.size)
    } else {
        1.0
    };
    let use_open_arabic_kern = !ltr && matches!(rtl_profile, Some(0..=3)) && !has_shift_feature
        && matches!(
            font.info().family.as_str(),
            "DejaVu Sans"
                | "DejaVu OpenTradArabic"
                | "DejaVu OpenSimpArabic"
                | "DejaVu OpenArabTypeset"
                | "DejaVu OpenSakkalMajalla"
                | "Noto Sans Arabic"
                | "Noto Naskh Arabic"
                | "Amiri"
        )
        && !typst_library::text::families(ctx.styles)
            .any(|family| family.as_str().eq_ignore_ascii_case("Times New Roman"));
    let kern_enabled = |features: &[Feature], cluster: u32| {
        let kern = Tag::from_bytes(b"kern");
        features.iter().rev()
            .find(|f| f.tag == kern && f.start <= cluster && cluster < f.end)
            .is_none_or(|f| f.value != 0)
    };
    // Collect the shaped glyphs, doing fallback and shaping parts again with
    // the next font if necessary.
    let mut pending_lam_advance = None;
    let mut i = 0;
    while i < infos.len() {
        let info = &infos[i];
        let cluster = info.cluster as usize;

        // Add the glyph to the shaped output.
        if info.glyph_id != 0 && is_covered(cluster) {
            // Assume we have the following sequence of (glyph_id, cluster):
            // [(120, 0), (80, 0), (3, 3), (755, 4), (69, 4), (424, 13),
            // (63, 13), (193, 25), (80, 25), (3, 31)
            //
            // We then want the sequence of (glyph_id, text_range) to look as follows:
            // [(120, 0..3), (80, 0..3), (3, 3..4), (755, 4..13), (69, 4..13),
            // (424, 13..25), (63, 13..25), (193, 25..31), (80, 25..31), (3, 31..x)]
            //
            // Each glyph in the same cluster should be assigned the full text
            // range. This is necessary because only this way krilla can
            // properly assign `ActualText` attributes in complex shaping
            // scenarios.

            // The start of the glyph's text range.
            let start = base + cluster;

            // Determine the end of the glyph's text range.
            let mut k = i;
            let step: isize = if ltr { 1 } else { -1 };
            let end = loop {
                // If we've reached the end of the glyphs, the `end` of the
                // range should be the end of the full text.
                let Some((next, next_info)) = k
                    .checked_add_signed(step)
                    .and_then(|n| infos.get(n).map(|info| (n, info)))
                else {
                    break base + text.len();
                };

                // If the cluster advances monotonically, we've reached the end.
                // Non-monotonic reordered clusters can point to an earlier byte
                // offset; skipping them preserves a valid `start..end` slice.
                if next_info.cluster > info.cluster {
                    break base + next_info.cluster as usize;
                }

                k = next;
            };

            let c = text[cluster..].chars().next().unwrap();
            let cluster_end = end.saturating_sub(base).clamp(cluster, text.len());
            let opt_char = text
                .get(cluster..cluster_end)
                .and_then(|slice| {
                    slice.chars().find(|&ch| {
                        !matches!(
                            ch,
                            '\u{200B}'
                                | '\u{200C}'
                                | '\u{200D}'
                                | '\u{200E}'
                                | '\u{200F}'
                                | '\u{2060}'
                                | '\u{FEFF}'
                        )
                    })
                })
                .unwrap_or(c);
            let script = c.script();
            let base_glyph_size = scale.at(ctx.size);
            let opt_scale = req_fam_first
                .and_then(|req| {
                    super::rtl_metrics::optical_scale(
                        rtl_profile,
                        req,
                        actual_fam_str,
                        opt_char,
                        !ltr,
                    )
                })
                .unwrap_or(1.0);
            let opt_scale = if grid_calibri_ink
                || (grid_arabic_ink && super::rtl_metrics::is_arabic_block_char(opt_char))
                || (grid_cjk_ink && !opt_char.is_whitespace())
            {
                opt_scale * ink_grid_scale
            } else {
                opt_scale
            };
            let glyph_size = base_glyph_size * opt_scale;
            let mut x_advance = font.to_em(pos[i].x_advance);
            if pos[i].x_advance > 0 && !has_shift_feature {
                if let Some(req_fam) =
                    typst_library::text::families(ctx.styles).next().map(|f| f.as_str())
                {
                    let actual_fam = font.info().family.as_str();
                    if !req_fam.eq_ignore_ascii_case(actual_fam) {
                        let is_bold = ctx.variant.weight.to_number() >= 600;
                        let is_italic = ctx.variant.style != FontStyle::Normal;
                        let cluster_bytes = end.saturating_sub(start);
                        let is_ignorable = |ch: char| {
                            matches!(
                                ch,
                                '\u{00AD}'
                                    | '\u{200B}'
                                    | '\u{200C}'
                                    | '\u{200D}'
                                    | '\u{2060}'
                                    | '\u{FEFF}'
                            )
                        };
                        let slice = text.get(cluster..cluster + cluster_bytes).unwrap_or("");
                        let is_single_base = cluster_bytes == c.len_utf8()
                            || slice.get(c.len_utf8()..).is_some_and(|rest| {
                                rest.chars().all(|ch| {
                                    is_ignorable(ch) || ('\u{0300}'..='\u{036F}').contains(&ch)
                                })
                            });
                        let lookup_ch = if map_symbol_pua {
                            super::metric_match::symbol_pua_to_unicode(c).unwrap_or(c)
                        } else {
                            c
                        };
                        let is_single_glyph_cluster = if ltr {
                            k == i && (i == 0 || infos[i - 1].cluster != info.cluster)
                        } else {
                            k == i && infos.get(i + 1).is_none_or(|n| n.cluster != info.cluster)
                        };
                        let mm_opt = if is_single_base
                            && font
                                .ttf()
                                .glyph_index(lookup_ch)
                                .map(|g| g.0 as u32)
                                == Some(info.glyph_id)
                        {
                            lookup_devanagari_or_text_advance(
                                req_fam, actual_fam, is_bold, is_italic, c,
                            )
                        } else if is_single_glyph_cluster && cluster_bytes > c.len_utf8() {
                            // Один GSUB-глиф (лигатура вроде fi/fl/ti) на многосимвольный кластер:
                            // суммируем эталонные ширины всех видимых символов кластера.
                            let mut sum = Em::zero();
                            let mut all_ok = true;
                            let mut any_vis = false;
                            for ch in slice.chars() {
                                if is_ignorable(ch) {
                                    continue;
                                }
                                any_vis = true;
                                if let Some(a) = lookup_devanagari_or_text_advance(
                                    req_fam, actual_fam, is_bold, is_italic, ch,
                                ) {
                                    sum += a;
                                } else {
                                    all_ok = false;
                                    break;
                                }
                            }
                            if all_ok && any_vis { Some(sum) } else { None }
                        } else if !is_single_glyph_cluster
                            && matches!(c, '\u{0900}'..='\u{097F}')
                            && !actual_fam.eq_ignore_ascii_case("Mangal")
                            && !actual_fam.contains("Devanagari")
                            && !req_fam.eq_ignore_ascii_case("Nirmala UI")
                        {
                            // Multi-glyph Devanagari cluster in a non-Devanagari fallback face
                            // (e.g. NewCMMath shaping consonant + matra into 2 glyphs with the
                            // same cluster): scale each glyph proportionally so the cluster's
                            // total advance matches Mangal without double-counting the base.
                            let mut target_sum = Em::zero();
                            let mut all_ok = true;
                            let mut any_vis = false;
                            for ch in slice.chars() {
                                if is_ignorable(ch) {
                                    continue;
                                }
                                any_vis = true;
                                if let Some(a) = lookup_devanagari_or_text_advance(
                                    req_fam, actual_fam, is_bold, is_italic, ch,
                                ) {
                                    target_sum += a;
                                } else {
                                    all_ok = false;
                                    break;
                                }
                            }
                            if all_ok && any_vis {
                                let mut cl_start = i;
                                while cl_start > 0
                                    && infos[cl_start - 1].cluster == info.cluster
                                {
                                    cl_start -= 1;
                                }
                                let mut cl_end = i;
                                while cl_end + 1 < infos.len()
                                    && infos[cl_end + 1].cluster == info.cluster
                                {
                                    cl_end += 1;
                                }
                                let native_sum: i64 = (cl_start..=cl_end)
                                    .map(|j| i64::from(pos[j].x_advance.max(0)))
                                    .sum();
                                if native_sum > 0 {
                                    Some(Em::new(
                                        target_sum.get()
                                            * (f64::from(pos[i].x_advance.max(0))
                                                / native_sum as f64),
                                    ))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let rtl_advance = rtl_profile.and_then(|profile| {
                            if let Some((lam_start, advance)) = pending_lam_advance
                                && lam_start == cluster
                            {
                                pending_lam_advance = None;
                                return Some(advance);
                            }
                            // Keep both pieces of a decomposed lam-alef in
                            // their native relative positions. Set the total
                            // width at the end of the visual pair.
                            if !ltr && matches!(c, '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}')
                                && let Some((lam_start, '\u{0644}')) = text[..cluster]
                                    .char_indices().rev().find(|&(_, c)| {
                                        profile != 8 || !super::rtl_metrics::is_rtl_combining_mark(c)
                                    })
                                && let Some(lam) = infos[i + 1..].iter().zip(&pos[i + 1..])
                                    .take_while(|(g, _)| g.cluster as usize >= lam_start)
                                    .find(|(g, p)| g.cluster as usize == lam_start && p.x_advance > 0)
                                    .map(|(g, _)| g)
                                && lam.glyph_id != 0
                                && is_covered(lam_start)
                                && let Some((lam_advance, alef_advance)) =
                                    super::rtl_metrics::decomposed_lam_alef(
                                        profile, &font, is_bold, &text[..lam_start], c,
                                        ttf_parser::GlyphId(lam.glyph_id as u16),
                                        ttf_parser::GlyphId(info.glyph_id as u16),
                                    )
                            {
                                pending_lam_advance = Some((lam_start, lam_advance));
                                return Some(alef_advance);
                            }
                            let rel_start = start.saturating_sub(ctx.full_base);
                            let rel_end = end.saturating_sub(ctx.full_base).min(ctx.full_text.len());
                            let (ctx_text, ctx_range) = if rel_start <= rel_end
                                && ctx.full_text.is_char_boundary(rel_start)
                                && ctx.full_text.is_char_boundary(rel_end)
                            {
                                (ctx.full_text, rel_start..rel_end)
                            } else {
                                (text, cluster..cluster_end)
                            };
                            super::rtl_metrics::advance(
                                profile, &font, is_bold, ctx_text, ctx_range,
                                ttf_parser::GlyphId(info.glyph_id as u16),
                            )
                        });
                        if let Some(mm_adv) = rtl_advance.or(mm_opt) {
                            let raw_hmtx = font
                                .ttf()
                                .glyph_hor_advance(ttf_parser::GlyphId(info.glyph_id as u16))
                                .unwrap_or(0) as i32;
                            let gpos_delta = if raw_hmtx > 0 && pos[i].x_advance != raw_hmtx {
                                font.to_em(pos[i].x_advance - raw_hmtx)
                            } else {
                                Em::zero()
                            };
                            let source_kern = use_open_arabic_kern.then(|| {
                                if rtl_advance.is_none() {
                                    return None;
                                }
                                // Ensure current cluster has only this advancing glyph (allowing
                                // zero-advance diacritic marks such as shadda/tanwin in the cluster).
                                if (k..i).any(|j| pos[j].x_advance > 0) {
                                    return None;
                                }
                                let mut r = i + 1;
                                while infos.get(r).is_some_and(|g| g.cluster == info.cluster) {
                                    if pos[r].x_advance > 0 {
                                        return None;
                                    }
                                    r += 1;
                                }
                                // Next logical cluster lies visually immediately to the left of `k`.
                                let next_right = k.checked_sub(1)?;
                                let next_cluster = infos[next_right].cluster as usize;
                                if next_cluster != end - base {
                                    return None;
                                }
                                let mut next_adv_index = None;
                                let mut next_left = next_right;
                                loop {
                                    if pos[next_left].x_advance > 0 {
                                        if next_adv_index.is_some() {
                                            return None;
                                        }
                                        next_adv_index = Some(next_left);
                                    }
                                    match next_left.checked_sub(1) {
                                        Some(prev) if infos[prev].cluster as usize == next_cluster => {
                                            next_left = prev;
                                        }
                                        _ => break,
                                    }
                                }
                                let next_index = next_adv_index?;
                                let next = &infos[next_index];
                                let after = next_left
                                    .checked_sub(1)
                                    .map(|j| infos[j].cluster as usize)
                                    .unwrap_or(text.len());
                                // Arabic GSUB ligatures (e.g. في, يح, لخ, لم, مح) and contextual
                                // pair positioning in Word apply regardless of Latin `w:kern`.
                                if next_cluster >= after
                                    || next.glyph_id == 0
                                    || !is_covered(next_cluster)
                                {
                                    return None;
                                }
                                super::rtl_metrics::arabic_kern_advance(
                                    rtl_profile?, &font, is_bold, text, cluster, next_cluster, after,
                                    ttf_parser::GlyphId(info.glyph_id as u16),
                                    ttf_parser::GlyphId(next.glyph_id as u16),
                                ).filter(|delta| mm_adv + *delta >= Em::new(-0.15))
                            }).flatten().or_else(|| {
                                if !ltr || rtl_advance.is_some() || k != i {
                                    return None;
                                }
                                let next = infos.get(i + 1)?;
                                let next_cluster = next.cluster as usize;
                                if next_cluster != end - base
                                    || next.glyph_id == 0
                                    || !is_covered(next_cluster)
                                    || !kern_enabled(&ctx.features, info.cluster)
                                    || !kern_enabled(&ctx.features, next.cluster)
                                {
                                    return None;
                                }
                                let next_c = text[next_cluster..].chars().next()?;
                                super::metric_match::lookup_text_kern(
                                    req_fam, actual_fam, is_bold, is_italic, c, next_c,
                                )
                            });
                            x_advance = mm_adv + source_kern.unwrap_or(gpos_delta);
                        }
                    }
                }
            }
            let mut rtl_align_shift = Em::zero();
            if !ltr && pos[i].x_advance > 0 && matches!(rtl_profile, Some(1..=3)) {
                let native_adv_base = Em::new(font.to_em(pos[i].x_advance).get() * opt_scale);
                let overflow = native_adv_base - x_advance;
                if overflow > Em::new(0.01) {
                    // When an open Arabic substitute glyph (e.g. DejaVu Sans) is wider
                    // than the target calligraphic MS Arabic advance slot (Traditional
                    // Arabic, Arabic Typesetting, Sakkal Majalla — especially under
                    // negative ligature/kerning deltas like في or و+ك), shift the glyph
                    // left so its right edge stays inside its slot instead of protruding
                    // into the preceding word/run and triggering horizontal overlaps.
                    let has_left_neighbor = infos
                        .get(k.wrapping_sub(1))
                        .filter(|_| k > 0)
                        .is_some_and(|prev| {
                            text.get(prev.cluster as usize..)
                                .and_then(|s| s.chars().next())
                                .is_some_and(|ch| !ch.is_whitespace())
                        });
                    let factor = if has_left_neighbor { 1.0 } else { 0.5 };
                    rtl_align_shift = Em::new(-overflow.get() * factor);
                }
            }
            let font_y_shift = req_fam_first
                .map(|req| {
                    super::rtl_metrics::optical_y_shift(
                        rtl_profile,
                        req,
                        actual_fam_str,
                        opt_char,
                        align_traditional_ink,
                    ) + cjk_substitute_y_shift(req, actual_fam_str, script) * scale.get()
                })
                .unwrap_or(Em::zero());
            if let Some(gdi_adv) = super::gdi_metrics::lookup_advance_with_cfg(
                ctx.gdi_cfg,
                &font,
                base_glyph_size,
                info.glyph_id as u16,
                pos[i].x_advance,
            ) {
                x_advance = gdi_adv;
            }
            let rtl_shift_glyph = Em::new(rtl_align_shift.get() / opt_scale);
            if rtl_shift_glyph != Em::zero() {
                // Keep preceding zero-advance marks in the same cluster aligned with the base glyph.
                for prev in ctx.glyphs.iter_mut().rev() {
                    if prev.range == (start..end) && prev.x_advance == Em::zero() {
                        prev.x_offset += rtl_shift_glyph;
                    } else {
                        break;
                    }
                }
            }
            let (x_offset, y_offset) = if opt_scale != 1.0 {
                x_advance = Em::new(x_advance.get() / opt_scale);
                (
                    font.to_em(pos[i].x_offset)
                        + Em::new(script_compensation.get() / opt_scale)
                        + rtl_shift_glyph,
                    Em::new(font.to_em(pos[i].y_offset).get() * opt_scale)
                        + script_shift
                        + font_y_shift,
                )
            } else {
                (
                    font.to_em(pos[i].x_offset) + script_compensation + rtl_shift_glyph,
                    font.to_em(pos[i].y_offset) + script_shift + font_y_shift,
                )
            };
            ctx.glyphs.push(ShapedGlyph {
                font: font.clone(),
                glyph_id: info.glyph_id as u16,
                // TODO: Don't ignore y_advance.
                x_advance,
                x_offset,
                y_offset,
                size: glyph_size,
                adjustability: Adjustability::default(),
                range: start..end,
                safe_to_break: !info.unsafe_to_break(),
                c,
                is_justifiable: is_justifiable(
                    c,
                    script,
                    x_advance,
                    Adjustability::default().stretchability,
                ),
                script,
            });
        } else {
            // First, search for the end of the tofu sequence.
            let k = i;
            while infos.get(i + 1).is_some_and(|info| {
                info.glyph_id == 0 || !is_covered(info.cluster as usize)
            }) {
                i += 1;
            }

            // Then, determine the start and end text index for the tofu
            // sequence.
            //
            // Examples:
            // Everything is shown in visual order. Tofus are written as "_".
            // We want to find out that the tofus span the text `2..6`.
            // Note that the clusters are longer than 1 char.
            //
            // Left-to-right:
            // Text: h a l i h a l l o
            // Glyphs: A _ _ C E
            // Clusters: 0 2 4 6 8
            // k=1 i=2
            //
            // Right-to-left:
            // Text: O L L A H I L A H
            // Glyphs: E C _ _ A
            // Clusters: 8 6 4 2 0
            // k=2 i=3
            let start = infos[if ltr { k } else { i }].cluster as usize;
            let end = if ltr { i.checked_add(1) } else { k.checked_sub(1) }
                .and_then(|last| infos.get(last))
                .map_or(text.len(), |info| info.cluster as usize);

            // Trim half-baked cluster.
            let remove = base + start..base + end;
            while ctx.glyphs.last().is_some_and(|g| remove.contains(&g.range.start)) {
                ctx.glyphs.pop();
            }

            // Recursively shape the tofu sequence with the next family.
            shape_segment(ctx, base + start, &text[start..end], families.clone());
        }

        i += 1;
    }

    ctx.used.pop();
}

/// Returns a `(script_shift, script_compensation, scale, feature)` quadruplet
/// describing how to produce scripts.
///
/// Those values determine how the rendered text should be transformed to
/// display sub-/super-scripts. If the OpenType feature can be used, the
/// rendered text should not be transformed in any way, and so those values are
/// neutral (`(0, 0, 1, None)`). If scripts should be synthesized, those values
/// determine how to transform the rendered text to display scripts as expected.
fn determine_shift(
    text: &str,
    font: &FontInstance,
    settings: ShiftSettings,
) -> (Em, Em, Em, Option<Feature>) {
    settings
        .typographic
        .then(|| {
            // If typographic scripts are enabled (i.e., we want to use the
            // OpenType feature instead of synthesizing if possible), we add
            // "subs"/"sups" to the feature list if supported by the font.
            // In case of a problem, we just early exit
            let gsub = font.rusty().tables().gsub?;
            let lookups = gsub.features.find(settings.kind.feature())?.lookup_indices;
            text.chars()
                .all(|c| {
                    let Some(i) = font.rusty().glyph_index(c) else { return false };
                    lookups
                        .into_iter()
                        .flat_map(|i| gsub.lookups.get(i))
                        .flat_map(|lookup| {
                            lookup.subtables.into_iter::<SubstitutionSubtable>()
                        })
                        .any(|subtable| subtable.coverage().contains(i))
                })
                .then(|| {
                    // If we can use the OpenType feature, we can keep the text
                    // as is.
                    (
                        Em::zero(),
                        Em::zero(),
                        Em::one(),
                        Some(Feature::new(settings.kind.feature(), 1, ..)),
                    )
                })
        })
        // Reunite the cases where `typographic` is `false` or where using the
        // OpenType feature would not work.
        .flatten()
        .unwrap_or_else(|| {
            let script_metrics = settings.kind.read_metrics(font.metrics());
            (
                settings.shift.unwrap_or(script_metrics.vertical_offset),
                script_metrics.horizontal_offset,
                settings.size.unwrap_or(script_metrics.height),
                None,
            )
        })
}

// Expand the document's optional ligature mask after script itemization.
// A Latin preference must not suppress the font's Arabic joining behavior.
fn apply_word_ligatures(script: rustybuzz::Script, features: &mut Cow<'_, [Feature]>) {
    const MASK: Tag = Tag::from_bytes(b"DCLT");
    let Some(mask) = features.iter().rev().find(|f| f.tag == MASK).map(|f| f.value) else {
        return;
    };
    let features = features.to_mut();
    features.retain(|f| f.tag != MASK);
    if script != rustybuzz::script::LATIN {
        return;
    }
    for (bit, name) in [b"liga", b"clig", b"hlig", b"dlig"].into_iter().enumerate() {
        let tag = Tag::from_bytes(name);
        if !features.iter().any(|f| f.tag == tag) {
            features.push(Feature::new(tag, (mask >> bit) & 1, ..));
        }
    }
}

#[test]
fn optional_ligatures_apply_only_to_latin_segments() {
    use rustybuzz::script::{ARABIC, LATIN};
    let marker = |mask| Feature::new(Tag::from_bytes(b"DCLT"), mask, ..);
    let mut arabic = Cow::Owned(vec![marker(0)]);
    apply_word_ligatures(ARABIC, &mut arabic);
    assert!(arabic.is_empty());
    let mut latin = Cow::Owned(vec![marker(0), marker(5)]);
    apply_word_ligatures(LATIN, &mut latin);
    assert_eq!(latin.iter().map(|f| f.value).collect::<Vec<_>>(), [1, 0, 1, 0]);
    assert_eq!(latin[0].tag, Tag::from_bytes(b"liga"));
    assert_eq!(latin[2].tag, Tag::from_bytes(b"hlig"));
}

/// Create a shape plan.
#[comemo::memoize]
pub fn create_shape_plan(
    font: &FontInstance,
    direction: rustybuzz::Direction,
    script: rustybuzz::Script,
    language: Option<&rustybuzz::Language>,
    features: &[rustybuzz::Feature],
) -> Arc<ShapePlan> {
    const KERN: Tag = Tag::from_bytes(b"kern");
    let kern_disabled = features
        .iter()
        .rev()
        .find(|feature| feature.tag == KERN)
        .is_some_and(|feature| feature.value == 0);
    let features = if direction == rustybuzz::Direction::RightToLeft
        && script == rustybuzz::script::ARABIC
        && kern_disabled
        && font.rusty().tables().gpos.is_some()
        && matches!(
            font.info().family.as_str(),
            "Traditional Arabic" | "Simplified Arabic" | "Arabic Typesetting" | "Sakkal Majalla"
        )
    {
        // In MS Word (Uniscribe/DirectWrite), Arabic OpenType GPOS pair kerning
        // in Microsoft's Arabic script faces applies independently of Latin `w:kern`.
        Cow::Owned(
            features
                .iter()
                .copied()
                .filter(|feature| !(feature.tag == KERN && feature.value == 0))
                .collect::<Vec<_>>(),
        )
    } else if (direction == rustybuzz::Direction::RightToLeft
        || (direction == rustybuzz::Direction::LeftToRight && script == rustybuzz::script::ARABIC))
        && font.rusty().tables().kern.is_some()
        && kern_disabled
    {
        // Arabic runs can also enter native RTL shaping from an LTR embedding.
        // Rustybuzz 0.20.1 reverses the glyph buffer before visiting a legacy
        // kern subtable. With a globally disabled kern feature, it skips pair
        // kerning without restoring the order, even when GPOS is available.
        // Disable the feature with its range mask instead. The mask covers all
        // cluster offsets, and the shaping plan balances the buffer reversal.
        Cow::Owned(
            features
                .iter()
                .map(|&feature| {
                    if feature.tag == KERN
                        && feature.value == 0
                        && feature.start == 0
                        && feature.end == u32::MAX
                    {
                        Feature::new(KERN, 0, ..u32::MAX as usize)
                    } else {
                        feature
                    }
                })
                .collect::<Vec<_>>(),
        )
    } else {
        Cow::Borrowed(features)
    };

    let mut features = features;
    apply_word_ligatures(script, &mut features);
    if direction == rustybuzz::Direction::RightToLeft
        && script == rustybuzz::script::ARABIC
        && matches!(font.info().family.as_str(), "Simplified Arabic" | "Traditional Arabic")
        && let Some(gsub) = font.rusty().tables().gsub
        && let Some(arabic) = gsub.scripts.find(Tag::from_bytes(b"arab"))
        && let Some(default) = arabic.default_language
    {
        let lookups = |tag| {
            default.feature_indices.into_iter()
                .filter_map(|index| gsub.features.get(index))
                .find(|feature| feature.tag == tag)
                .map(|feature| feature.lookup_indices)
        };
        apply_word_arabic_alternates(lookups(CALT), lookups(RCLT), &mut features);
    }

    Arc::new(rustybuzz::ShapePlan::new(
        font.rusty(),
        direction,
        Some(script),
        language,
        &features,
    ))
}

fn apply_word_arabic_alternates(
    calt: Option<LazyArray16<'_, u16>>,
    rclt: Option<LazyArray16<'_, u16>>,
    features: &mut Cow<'_, [Feature]>,
) {
    if features.iter().any(|feature| matches!(feature.tag, CALT | RCLT)) {
        return;
    }
    let (Some(calt), Some(rclt)) = (calt, rclt) else {
        return;
    };
    if !calt.is_empty() && calt.into_iter().eq(rclt) {
        // The revised Microsoft faces expose the same widened contextual
        // forms through both tags. Keep the compatibility advances by
        // suppressing these automatic alternates without affecting joining,
        // required ligatures or GPOS.
        features.to_mut().extend([Feature::new(CALT, 0, ..), Feature::new(RCLT, 0, ..)]);
    }
}

#[test]
fn word_arabic_alternates_respect_explicit_features_and_legacy_faces() {
    let lookups = Some(LazyArray16::new(&[0, 7]));
    let mut features = Cow::Borrowed(&[][..]);
    apply_word_arabic_alternates(lookups, lookups, &mut features);
    assert_eq!(&*features, &[Feature::new(CALT, 0, ..), Feature::new(RCLT, 0, ..)]);

    let explicit = [Feature::new(CALT, 1, ..)];
    let mut features = Cow::Borrowed(&explicit[..]);
    apply_word_arabic_alternates(lookups, lookups, &mut features);
    assert_eq!(&*features, &explicit);

    let mut features = Cow::Borrowed(&[][..]);
    apply_word_arabic_alternates(lookups, None, &mut features);
    apply_word_arabic_alternates(lookups, Some(LazyArray16::new(&[0, 8])), &mut features);
    assert!(features.is_empty());
}

fn is_chinese_device_face(family: &str) -> bool {
    ["SimSun", "NSimSun", "SimHei"].iter().any(|name| name.eq_ignore_ascii_case(family))
}

fn is_calibri_device_face(requested: &str, actual: &str) -> bool {
    requested.eq_ignore_ascii_case("Calibri")
        && (actual.eq_ignore_ascii_case("Calibri") || actual == "Carlito")
}

#[test]
fn calibri_device_grid_follows_the_authored_face() {
    assert!(is_calibri_device_face("calibri", "Calibri"));
    assert!(is_calibri_device_face("Calibri", "Carlito"));
    assert!(!is_calibri_device_face("Aptos", "Carlito"));
    assert!(!is_calibri_device_face("Calibri", "Arial"));
}

/// Match the device-sized outlines while keeping layout at the authored size.
fn device_ink_scale(size: Abs) -> f64 {
    const DOTS_PER_POINT: f64 = 600.0 / 72.0;
    let dots = size.to_pt() * DOTS_PER_POINT;
    if dots >= 1.0 {
        dots.round() / dots
    } else {
        1.0
    }
}

#[test]
fn device_ink_grid_rounds_font_sizes_in_both_directions() {
    for (authored, device) in [(10.5, 10.56), (13.0, 12.96), (18.0, 18.0), (0.01, 0.01)] {
        let size = Abs::pt(authored);
        assert!(((size * device_ink_scale(size)).to_pt() - device).abs() < 1e-8);
    }
}

/// Center the substitute's Han ink in the authored cell without moving its edges.
fn cjk_substitute_y_shift(requested: &str, actual: &str, script: Script) -> Em {
    if script == Script::Han
        && actual == "Noto Sans SC"
        && ["SimSun", "NSimSun", "SimHei"]
            .iter()
            .any(|profile| requested.eq_ignore_ascii_case(profile))
    {
        // Median difference of the matched outlines' vertical centers.
        Em::new(-0.020)
    } else {
        Em::zero()
    }
}

#[inline]
fn cjk_center_punct_shrinkability(c: char, width: Em) -> (Em, Em) {
    if matches!(c, '\u{30FB}' | '\u{00B7}') {
        // Microsoft Word preserves fullwidth Katakana / CJK middle dots rather
        // than shrinking them by 0.5em during justification or consecutive pairs.
        (Em::zero(), Em::zero())
    } else {
        (width / 4.0, width / 4.0)
    }
}

#[inline]
fn is_zero_width_tofu_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2060}'
            | '\u{FEFF}'
    )
}

fn is_cjk_missing_profiled_family(family: &str) -> bool {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return false;
    }
    if [
        "SimSun", "NSimSun", "SimHei", "Microsoft YaHei", "DengXian", "DengXian Light",
        "KaiTi", "FangSong", "PMingLiU", "MingLiU", "DFKai-SB",
        "MS Gothic", "MS PGothic", "MS UI Gothic", "MS Mincho", "MS PMincho",
        "Yu Gothic", "Yu Gothic UI", "Yu Gothic Light", "Yu Gothic Medium",
        "Yu Mincho", "Meiryo", "Meiryo UI",
        "Malgun Gothic", "Batang", "BatangChe", "Gulim", "Dotum", "Gungsuh",
        "Calibri", "Calibri Light", "Times New Roman", "Times", "Arial", "Arial Narrow",
        "Cambria", "Georgia", "Garamond", "Segoe UI", "Aptos", "Aptos Display", "Aptos Narrow",
        "Aptos Light", "Aptos SemiBold", "Aptos ExtraBold", "Aptos Serif",
        "Carlito", "Caladea", "Liberation Serif", "Liberation Sans", "Liberation Mono",
        "DejaVu Sans", "DejaVu Serif", "Intos", "Intos Display", "Intos Narrow",
    ]
    .iter()
    .any(|name| trimmed.eq_ignore_ascii_case(name))
    {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("hg")
        || low.starts_with("pingfang")
        || low.starts_with("biz ")
        || low.starts_with("hiragino")
        || low.starts_with("heiti")
        || low.starts_with("songti")
        || low.starts_with("stsong")
        || low.starts_with("stheiti")
        || low.starts_with("stkaiti")
        || low.starts_with("stfangsong")
        || low.starts_with("source han")
        || low.starts_with("noto sans jp")
        || low.starts_with("noto sans sc")
        || low.starts_with("noto sans tc")
        || low.starts_with("noto sans kr")
        || low.starts_with("noto serif jp")
        || low.starts_with("noto serif sc")
        || low.starts_with("noto serif tc")
        || low.starts_with("noto serif kr")
        || low.starts_with("noto sans cjk")
        || low.starts_with("noto serif cjk")
        || low.starts_with("ms-")
        || low.starts_with("yu gothic")
        || low.starts_with("yu mincho")
        || low.starts_with("meiryo")
        || low.starts_with("dengxian")
        || low.starts_with("kaiti")
        || low.starts_with("fangsong")
    {
        return true;
    }
    // Any localized CJK family name (containing Han, Hiragana, Katakana, Hangul,
    // or fullwidth ASCII letters such as ＭＳ ゴシック / 游ゴシック / 宋体 / 맑은 고딕).
    trimmed.chars().any(|ch| {
        matches!(
            ch.script(),
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo
        ) || matches!(ch, '\u{FF01}'..='\u{FF5E}')
    })
}

fn is_wide_cjk_missing_char(c: char) -> bool {
    use icu_properties::{CodePointMapDataBorrowed, props::EastAsianWidth};
    const WIDTH: CodePointMapDataBorrowed<EastAsianWidth> = CodePointMapDataBorrowed::new();
    let cjk = matches!(
        c.script(),
        Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo
    ) || matches!(
        c,
        '\u{3000}'..='\u{303f}'
            | '\u{3040}'..='\u{30ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{ac00}'..='\u{d7af}'
            | '\u{f900}'..='\u{faff}'
            | '\u{ff01}'..='\u{ff60}'
    );
    cjk && matches!(WIDTH.get(c), EastAsianWidth::Wide | EastAsianWidth::Fullwidth)
}

/// These Chinese and Japanese print families give wide ideographs one em.
/// Match their canonical, localized, and vendor-prefixed names (such as HG*,
/// PingFang*, BIZ*, Hiragino*, and 游*). Preserve the face's own .notdef
/// advance for unprofiled Latin faces and for halfwidth kana.
#[cfg(test)]
fn missing_glyph_advance(family: Option<&str>, c: char, default: Em) -> Em {
    missing_glyph_advance_in_chain(family.into_iter(), c, default)
}

fn missing_glyph_advance_in_chain<'a>(
    mut chain: impl Iterator<Item = &'a str>,
    c: char,
    default: Em,
) -> Em {
    if !is_wide_cjk_missing_char(c) {
        return default;
    }
    if chain.any(is_cjk_missing_profiled_family) {
        Em::one()
    } else {
        default
    }
}

#[cfg(test)]
mod missing_width_tests {
    use super::*;

    #[test]
    fn missing_ideographs_and_wide_punctuation_keep_a_full_em() {
        let narrow = Em::new(0.5);
        for c in ['中', 'あ', '한', '。', '，', '\u{20000}'] {
            assert_eq!(missing_glyph_advance(Some("SimSun"), c, narrow), Em::one());
        }
        assert_eq!(missing_glyph_advance(Some("ＭＳ 明朝"), 'あ', narrow), Em::one());
        for family in ["Yu Mincho", "游明朝"] {
            for c in ['漢', 'あ', '、', '０'] {
                assert_eq!(missing_glyph_advance(Some(family), c, narrow), Em::one());
            }
            for c in ['ｶ', 'A', '7'] {
                assert_eq!(missing_glyph_advance(Some(family), c, narrow), narrow);
            }
        }
        assert_eq!(missing_glyph_advance(Some("宋体"), '中', narrow), Em::one());
        assert_eq!(missing_glyph_advance(Some("Unprofiled Face"), '中', narrow), narrow);
        for c in ['a', 'ｶ', 'α', 'א', '😀'] {
            assert_eq!(missing_glyph_advance(Some("SimSun"), c, narrow), narrow);
        }
        // Vendor-prefixed and localized CJK faces, plus fallback family chains,
        // keep fullwidth 1.0em advances while preserving halfwidth kana.
        for family in [
            "HG丸ｺﾞｼｯｸM-PRO",
            "PingFang-SC-Regular",
            "BIZ UDPゴシック",
            "游ゴシック Light",
            "DengXian Light",
            "Hiragino Kaku Gothic ProN",
        ] {
            assert_eq!(missing_glyph_advance(Some(family), 'の', narrow), Em::one());
            assert_eq!(missing_glyph_advance(Some(family), '漢', narrow), Em::one());
            assert_eq!(missing_glyph_advance(Some(family), 'ｶ', narrow), narrow);
        }
        assert_eq!(
            missing_glyph_advance_in_chain(["CustomLatin", "Carlito"].into_iter(), '漢', narrow),
            Em::one(),
        );
        assert_eq!(
            missing_glyph_advance_in_chain(["CustomLatin", "OtherUnprofiled"].into_iter(), '漢', narrow),
            narrow,
        );
    }

    #[test]
    fn katakana_middle_dot_has_zero_shrinkability_and_zwsp_tofu_is_zero_width() {
        let one = Em::one();
        for style in [CjkPunctStyle::Gb, CjkPunctStyle::Jis, CjkPunctStyle::Cns] {
            for dot in ['\u{30FB}', '\u{00B7}'] {
                assert!(is_cjk_center_aligned_punctuation(dot, style));
                assert_eq!(cjk_center_punct_shrinkability(dot, one), (Em::zero(), Em::zero()));
            }
        }
        assert_eq!(
            cjk_center_punct_shrinkability('，', one),
            (Em::new(0.25), Em::new(0.25)),
        );
        assert!(is_zero_width_tofu_ignorable('\u{200B}'));
        assert!(is_zero_width_tofu_ignorable('\u{FEFF}'));
        assert!(!is_zero_width_tofu_ignorable('中'));
    }
}

/// Shape the text with tofus from the given font.
fn shape_tofus(ctx: &mut ShapingContext, base: usize, text: &str, font: &FontInstance) {
    let default_adv = font.x_advance(0).unwrap_or_default();
    let family_chain: Vec<&str> = families(ctx.styles).map(|f| f.as_str()).collect();
    let is_bold = ctx.variant.weight.to_number() >= 600;
    let is_italic = ctx.variant.style != FontStyle::Normal;
    let notdef_metrics = font.ttf().glyph_bounding_box(ttf_parser::GlyphId(0)).and_then(|bb| {
        let upem = f64::from(font.ttf().units_per_em());
        if upem <= 0.0 {
            return None;
        }
        let w = f64::from(i32::from(bb.x_max) - i32::from(bb.x_min)) / upem;
        let h = f64::from(i32::from(bb.y_max) - i32::from(bb.y_min)) / upem;
        let xmin = f64::from(bb.x_min) / upem;
        let ymid = f64::from(i32::from(bb.y_min) + i32::from(bb.y_max)) * 0.5 / upem;
        (w > 0.05 && w < 0.72 && h > 0.2).then_some((xmin, w, h, ymid))
    });
    let add_glyph = |(cluster, c): (usize, char)| {
        let start = base + cluster;
        let end = start + c.len_utf8();
        let script = c.script();
        // Missing RTL or Devanagari combining marks (e.g. Quranic sukun/small high marks
        // or Devanagari matras/halant/nukta on Open font sets without Mangal) must not
        // advance or paint a visible `.notdef` box over the base letter.
        if super::rtl_metrics::is_rtl_combining_mark(c) || is_devanagari_nonspacing_mark(c)
            || (super::rtl_metrics::is_times_arabic_annotation(c)
                && family_chain.first().is_some_and(|family| family.eq_ignore_ascii_case("Times New Roman")))
        {
            return;
        }
        let is_zero_width_ignorable = is_zero_width_tofu_ignorable(c);
        let rel_start = start.saturating_sub(ctx.full_base);
        let rel_end = end.saturating_sub(ctx.full_base).min(ctx.full_text.len());
        let (rtl_ctx_text, rtl_ctx_range) = if rel_start <= rel_end
            && ctx.full_text.is_char_boundary(rel_start)
            && ctx.full_text.is_char_boundary(rel_end)
        {
            (ctx.full_text, rel_start..rel_end)
        } else {
            (text, cluster..cluster + c.len_utf8())
        };
        let raw_advance = if is_zero_width_ignorable {
            Em::zero()
        } else if is_devanagari_spacing_matra(c) {
            // Standalone Mangal advance tables include a ~0.70em dotted circle (U+25CC)
            // before isolated spacing matras (ा/ि/ी/ो/ौ/ः); in real words the matra
            // attaches to the preceding consonant and contributes ~0.26em (3.6pt at 14pt).
            Em::new(0.26)
        } else {
            family_chain
                .first()
                .and_then(|req| {
                    super::rtl_metrics::tofu_advance(
                        req,
                        is_bold,
                        rtl_ctx_text,
                        rtl_ctx_range.clone(),
                        c,
                    )
                })
                .or_else(|| {
                    family_chain.iter().find_map(|req| {
                        super::metric_match::lookup_text_advance(req, "", is_bold, is_italic, c)
                    })
                })
                .or_else(|| {
                    matches!(c, '\u{0900}'..='\u{097F}')
                        .then(|| {
                            super::metric_match::lookup_text_advance("Mangal", "", is_bold, false, c)
                        })
                        .flatten()
                })
                .unwrap_or_else(|| {
                    missing_glyph_advance_in_chain(family_chain.iter().copied(), c, default_adv)
                })
        };
        // When a narrow Latin `.notdef` box represents a missing fullwidth CJK
        // ideograph/kana/hangul (e.g. Open 53 without CJK faces), center it
        // horizontally and vertically inside the 1.0em CJK cell at the authored
        // font size so PDF glyph bounds and ink envelopes align without inflating
        // box height.
        let is_cjk_letter = matches!(
            script,
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul
        );
        let (x_advance, x_offset, y_offset, size) = if is_cjk_letter && raw_advance >= Em::new(0.9) {
            if let Some((xmin, w, h, ymid)) = notdef_metrics {
                let scale = (0.82 / h).clamp(1.0, 1.25);
                let eff_adv = Em::new(raw_advance.get() / scale);
                let x_off = Em::new(((eff_adv.get() - w) * 0.5 - xmin).max(0.0));
                let y_off = Em::new((0.35 / scale - ymid).clamp(-0.12, 0.12));
                (eff_adv, x_off, y_off, ctx.size * scale)
            } else {
                (raw_advance, Em::zero(), Em::zero(), ctx.size)
            }
        } else {
            (raw_advance, Em::zero(), Em::zero(), ctx.size)
        };
        ctx.glyphs.push(ShapedGlyph {
            font: font.clone(),
            glyph_id: 0,
            x_advance,
            x_offset,
            y_offset,
            size,
            adjustability: Adjustability::default(),
            range: start..end,
            safe_to_break: true,
            c,
            is_justifiable: is_justifiable(
                c,
                script,
                x_advance,
                Adjustability::default().stretchability,
            ),
            script,
        });
    };
    if ctx.dir.is_positive() {
        text.char_indices().for_each(add_glyph);
    } else {
        text.char_indices().rev().for_each(add_glyph);
    }
}

/// Apply tracking and spacing to the shaped glyphs.
fn track_and_space(ctx: &mut ShapingContext) {
    let tracking_abs = ctx.styles.resolve(TextElem::tracking);
    let spacing_rel = ctx.styles.resolve(TextElem::spacing);

    let req_fam = families(ctx.styles).next().map(|f| f.as_str());
    let is_bold = ctx.variant.weight.to_number() >= 600;
    let is_italic = ctx.variant.style != FontStyle::Normal;
    let mut glyphs = ctx.glyphs.iter_mut().peekable();
    while let Some(glyph) = glyphs.next() {
        let eff_size = if glyph.size > Abs::zero() { glyph.size } else { ctx.size };
        // Make non-breaking space same width as normal space.
        if glyph.c == '\u{00A0}' {
            let mm_matched = req_fam.is_some_and(|req| {
                let actual = glyph.font.info().family.as_str();
                super::metric_match::is_text_advance_matched(
                    req,
                    actual,
                    is_bold,
                    is_italic,
                    '\u{00A0}',
                ) || super::rtl_metrics::has_advance(req, actual, is_bold, '\u{00A0}')
            });
            if !mm_matched {
                glyph.x_advance -= nbsp_delta(&glyph.font).unwrap_or_default();
            }
        }

        if glyph.is_space() {
            let spacing = spacing_rel.map(|abs| Em::from_abs(abs, eff_size));
            glyph.x_advance = spacing.relative_to(glyph.x_advance);
        }

        if tracking_abs != Abs::zero()
            && glyphs
                .peek()
                .is_some_and(|next| glyph.range.start != next.range.start)
        {
            glyph.x_advance += Em::from_abs(tracking_abs, eff_size);
        }
    }
}

/// Calculate stretchability and shrinkability of each glyph,
/// and CJK punctuation adjustments according to Chinese Layout Requirements.
fn calculate_adjustability(
    ctx: &mut ShapingContext,
    lang: Lang,
    region: Option<Region>,
    compress_cjk_punctuation: bool,
) {
    let style = cjk_punct_style(lang, region);
    let limits = ctx.styles.get(ParElem::justification_limits);
    // Pair kerning changes the natural width before line fitting. The run
    // can request it even when line-level punctuation compression is off.
    let adjust_pairs = compress_cjk_punctuation || ctx.styles.get(TextElem::kerning);
    let font_size = ctx.size;
    let requested = families(ctx.styles).next().map(|family| family.as_str());
    let bold = ctx.variant.weight.to_number() >= 600;
    let italic = ctx.variant.style != FontStyle::Normal;

    let arabic_kashida_level = if ctx.dir == Dir::RTL
        && ctx.glyphs.iter().any(|g| g.script == Script::Arabic)
    {
        ctx.styles
            .get_cloned(TextElem::features)
            .0
            .iter()
            .find_map(|(tag, val)| {
                (Tag::from_bytes(&tag.to_bytes()) == rtl_kashida::FEATURE && *val > 0)
                    .then_some(*val)
            })
    } else {
        None
    };

    let mut glyphs = ctx.glyphs.iter_mut().peekable();
    while let Some(glyph) = glyphs.next() {
        // Do not apply adjustability to a glyph if there is another one in the
        // same cluster.
        let stretchable =
            glyphs.peek().is_none_or(|next| glyph.range.start != next.range.start);

        glyph.adjustability =
            glyph.base_adjustability(style, &limits, font_size, stretchable);
        if glyph.is_cjk_punctuation() {
            // OOXML character spacing control compresses full-width
            // punctuation. A proportional face can already supply a shorter
            // advance, including when its metrics drive a substitute face.
            let full_width = adjust_pairs && {
                let ttf = glyph.font.ttf();
                let matched = requested.and_then(|family| {
                    super::metric_match::lookup_text_advance(
                        family, &glyph.font.info().family, bold, italic, glyph.c,
                    )
                });
                matched.map_or_else(
                    || ttf.glyph_hor_advance(ttf_parser::GlyphId(glyph.glyph_id))
                        .is_none_or(|advance| advance >= ttf.units_per_em()),
                    |advance| advance >= Em::one(),
                )
            };
            if !full_width {
                glyph.adjustability.shrinkability = (Em::zero(), Em::zero());
            }
        }
        // Word Line Services (2013+) compresses inter-word spaces aggressively
        // (down to ~75%) in ordinary `jc="both"` prose, but under OOXML Arabic
        // kashida justification (`lowKashida`/`mediumKashida`/`highKashida`)
        // applies a gentler space compression floor (~85%) so extra words are
        // not packed past Word's line break. Non-Arabic scripts (e.g. Hebrew
        // paragraphs inheriting a template kashida flag) never extend via
        // kashida and keep standard `both` compression.
        if let Some(kashida_level) = arabic_kashida_level
            && glyph.is_space()
        {
            // Keep non-breaking spaces fixed under Arabic kashida justification
            // to match Word Line Services, while gently clamping ordinary space shrink.
            if glyph.c == '\u{00A0}' {
                glyph.adjustability.shrinkability.1 = Em::zero();
            } else {
                glyph.adjustability.shrinkability.1 = clamp_arabic_kashida_space_shrink(
                    glyph.x_advance,
                    glyph.adjustability.shrinkability.1,
                    kashida_level,
                );
            }
        }
    }

    if !adjust_pairs {
        return;
    }
    let mut glyphs = ctx.glyphs.iter_mut().peekable();
    let mut previous_pair_compressed = false;
    while let Some(glyph) = glyphs.next() {
        let continues_chain = std::mem::take(&mut previous_pair_compressed);
        // CNS style needs not further adjustment.
        if glyph.is_cjk_punctuation() && matches!(style, CjkPunctStyle::Cns) {
            continue;
        }

        // Now we apply consecutive punctuation adjustment, specified in Chinese Layout.
        // Requirements, section 3.1.6.1 Punctuation Adjustment Space, and Japanese Layout
        // Requirements, section 3.1 Line Composition Rules for Punctuation Marks.
        // Do not collapse consecutive middle dots (U+30FB / U+00B7), which Word keeps at
        // full width in leader/separator sequences.
        let Some(next) = glyphs.peek_mut() else { continue };
        let adjacent_middle_dots = matches!(glyph.c, '\u{30FB}' | '\u{00B7}')
            && matches!(next.c, '\u{30FB}' | '\u{00B7}');
        if !adjacent_middle_dots
            && glyph.is_cjk_punctuation()
            && next.is_cjk_punctuation()
            && let Some((right, left)) = cjk_punctuation_pair_reduction(
                glyph.x_advance,
                glyph.shrinkability().1,
                next.shrinkability().0,
            )
        {
            glyph.shrink_right(right);
            next.shrink_left(left);
            previous_pair_compressed = true;
            if continues_chain {
                // In a punctuation chain the middle mark already shares a
                // compressed boundary. Preserve the half-cell reduction at
                // the following boundary during additional line fitting.
                glyph.adjustability.shrinkability.1 = Em::zero();
                next.adjustability.shrinkability.0 = Em::zero();
            }
        }
    }
    if !compress_cjk_punctuation {
        for glyph in ctx.glyphs.iter_mut().filter(|g| g.is_cjk_punctuation()) {
            glyph.adjustability.shrinkability = (Em::zero(), Em::zero());
        }
    }
}

/// Remove half a cell at an eligible punctuation boundary.
fn cjk_punctuation_pair_reduction(width: Em, right: Em, left: Em) -> Option<(Em, Em)> {
    let reduction = width / 2.0;
    (right + left >= reduction).then(|| {
        let right = right.min(reduction);
        (right, reduction - right)
    })
}

#[cfg(test)]
mod cjk_punctuation_pair_tests {
    use super::*;

    #[test]
    fn half_cell_reduction_uses_the_preceding_bearing_first() {
        let half = Em::new(0.5);
        let zero = Em::zero();

        assert_eq!(cjk_punctuation_pair_reduction(Em::one(), half, half), Some((half, zero)));
        assert_eq!(cjk_punctuation_pair_reduction(Em::one(), zero, half), Some((zero, half)));
    }

    #[test]
    fn half_cell_reduction_requires_enough_space_between_the_glyphs() {
        let quarter = Em::new(0.25);

        assert_eq!(cjk_punctuation_pair_reduction(Em::one(), quarter, Em::zero()), None);
        assert_eq!(
            cjk_punctuation_pair_reduction(Em::one(), quarter, quarter),
            Some((quarter, quarter)),
        );
    }
}

/// Difference between non-breaking and normal space.
fn nbsp_delta(font: &FontInstance) -> Option<Em> {
    let space = font.ttf().glyph_index(' ')?.0;
    let nbsp = font.ttf().glyph_index('\u{00A0}')?.0;
    Some(font.x_advance(nbsp)? - font.x_advance(space)?)
}

/// Asserts that glyph ranges refer to valid UTF-8 slices within the shaped text.
#[cfg(debug_assertions)]
fn assert_all_glyphs_in_range(glyphs: &[ShapedGlyph], text: &str, range: Range) {
    for glyph in glyphs {
        let start = glyph.range.start.checked_sub(range.start);
        let end = glyph.range.end.checked_sub(range.start);
        assert!(
            start.zip(end).is_some_and(|(start, end)| text.get(start..end).is_some()),
            "invalid glyph range {:?} in {text:?} at {range:?}",
            glyph.range
        );
    }
}

/// Asserts that the ranges of `glyphs` is in the proper order according to
/// `dir`.
///
/// This asserts instead of returning a bool in order to provide a more
/// informative message when the invariant is violated.
#[cfg(debug_assertions)]
fn assert_glyph_ranges_in_order(glyphs: &[ShapedGlyph], dir: Dir) {
    if glyphs.is_empty() {
        return;
    }

    // Iterator::is_sorted and friends are unstable as of Rust 1.70.0
    for i in 0..(glyphs.len() - 1) {
        let a = &glyphs[i];
        let b = &glyphs[i + 1];
        let ord = a.range.start.cmp(&b.range.start);
        let ord = if dir.is_positive() { ord } else { ord.reverse() };
        if ord == std::cmp::Ordering::Greater {
            panic!(
                "glyph ranges should be monotonically {}, \
                 but found glyphs out of order:\n\n\
                 first: {a:#?}\nsecond: {b:#?}",
                if dir.is_positive() { "increasing" } else { "decreasing" },
            );
        }
    }
}

// The CJK punctuation that can appear at the beginning or end of a line.
pub const BEGIN_PUNCT_PAT: &[char] =
    &['“', '‘', '《', '〈', '（', '『', '「', '【', '〖', '〔', '［', '｛'];
pub const END_PUNCT_PAT: &[char] = &[
    '”', '’', '，', '．', '。', '、', '：', '；', '》', '〉', '）', '』', '」', '】',
    '〗', '〕', '］', '｝', '？', '！',
];

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CjkPunctStyle {
    /// Standard GB/T 15834-2011, used mostly in mainland China.
    Gb,
    /// Standard by Taiwan Ministry of Education, used in Taiwan and Hong Kong.
    Cns,
    /// Standard JIS X 4051, used in Japan.
    Jis,
}

pub fn cjk_punct_style(lang: Lang, region: Option<Region>) -> CjkPunctStyle {
    match (lang, region.as_ref().map(Region::as_str)) {
        (Lang::CHINESE, Some("TW" | "HK")) => CjkPunctStyle::Cns,
        (Lang::JAPANESE, _) => CjkPunctStyle::Jis,
        // zh-CN, zh-SG, zh-MY use GB-style punctuation,
        _ => CjkPunctStyle::Gb,
    }
}

/// Segoe UI Symbol dingbats use the face's typographic edges, including when
/// an OpenType fallback supplies the glyph. Other symbols keep Word's expanded
/// line box for mixed text and symbols such as ballot boxes.
fn segoe_symbol_line_edges(c: Option<char>) -> (Em, Em) {
    let (ascender, descender) = if matches!(c, Some('\u{2700}'..='\u{27BF}')) {
        (1491.0, 431.0)
    } else {
        (1780.0, 511.0)
    };
    (Em::new(ascender / 2048.0), Em::new(descender / 2048.0))
}

#[cfg(test)]
#[test]
fn segoe_dingbats_use_typographic_edges_instead_of_expanded_symbol_edges() {
    assert_eq!(
        segoe_symbol_line_edges(Some('\u{2713}')),
        (Em::new(1491.0 / 2048.0), Em::new(431.0 / 2048.0))
    );
    assert_eq!(
        segoe_symbol_line_edges(Some('\u{2610}')),
        (Em::new(1780.0 / 2048.0), Em::new(511.0 / 2048.0))
    );
}

/// Whether the glyph is a space.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\u{00A0}' | '　')
}

/// Fullwidth Latin forms already occupy an East Asian character cell at their
/// natural pitch. Preserve spacing at tracked boundaries, which can carry the
/// document grid's character-pitch adjustment.
fn is_western_autospace_char(c: char, tracked_boundary: bool) -> bool {
    (tracked_boundary || !matches!(c, 'Ａ'..='Ｚ' | 'ａ'..='ｚ'))
        && (matches!(c.script(), Script::Latin | Script::Greek | Script::Cyrillic)
            || matches!(c, '#' | '$' | '%' | '&')
            || c.is_ascii_digit())
}

#[cfg(test)]
mod cjk_autospace_tests {
    use super::*;

    #[test]
    fn fullwidth_latin_and_digits_do_not_take_cjk_autospacing() {
        for c in ['Ａ', 'Ｎ', 'Ｚ', 'ａ', 'ｚ', '０', '９'] {
            assert!(!is_western_autospace_char(c, false), "{c}");
        }
    }

    #[test]
    fn narrow_latin_and_digits_take_cjk_autospacing() {
        for c in ['A', 'n', '4', 'é'] {
            assert!(is_western_autospace_char(c, false), "{c}");
        }
    }

    #[test]
    fn tracked_fullwidth_latin_keeps_existing_autospacing() {
        assert!(is_western_autospace_char('Ａ', true));
        assert!(is_western_autospace_char('ｚ', true));
        assert!(!is_western_autospace_char('０', true));
    }
}

/// Whether the glyph is part of Chinese or Japanese script (i.e. CJ, not CJK).
pub fn is_of_cj_script(c: char) -> bool {
    is_cj_script(c, c.script())
}

/// Whether the glyph is part of Chinese or Japanese script (i.e. CJ, not CJK).
/// The function is dedicated to typesetting Chinese or Japanese, which do not
/// have spaces between words, so K is not checked here.
fn is_cj_script(c: char, script: Script) -> bool {
    use Script::*;
    // U+30FC: Katakana-Hiragana Prolonged Sound Mark
    matches!(script, Hiragana | Katakana | Han) || c == '\u{30FC}'
}

/// See <https://www.w3.org/TR/clreq/#punctuation_width_adjustment>
fn is_cjk_left_aligned_punctuation(
    c: char,
    x_advance: Em,
    stretchability: (Em, Em),
    style: CjkPunctStyle,
) -> bool {
    use CjkPunctStyle::*;

    // CJK quotation marks shares codepoints with latin quotation marks.
    // But only the CJK ones have full width.
    if matches!(c, '”' | '’') && x_advance + stretchability.1 == Em::one() {
        return true;
    }

    if matches!(style, Gb | Jis) && matches!(c, '，' | '。' | '．' | '、' | '：' | '；')
    {
        return true;
    }

    if matches!(style, Gb) && matches!(c, '？' | '！') {
        // In GB style, exclamations and question marks are also left aligned
        // and can be adjusted. Note that they are not adjustable in other
        // styles.
        return true;
    }

    // See appendix A.3 https://www.w3.org/TR/clreq/#tables_of_chinese_punctuation_marks
    matches!(c, '》' | '）' | '』' | '」' | '】' | '〗' | '〕' | '〉' | '］' | '｝')
}

/// See <https://www.w3.org/TR/clreq/#punctuation_width_adjustment>
fn is_cjk_right_aligned_punctuation(
    c: char,
    x_advance: Em,
    stretchability: (Em, Em),
) -> bool {
    // CJK quotation marks shares codepoints with latin quotation marks.
    // But only the CJK ones have full width.
    if matches!(c, '“' | '‘') && x_advance + stretchability.0 == Em::one() {
        return true;
    }
    // See appendix A.3 https://www.w3.org/TR/clreq/#tables_of_chinese_punctuation_marks
    matches!(c, '《' | '（' | '『' | '「' | '【' | '〖' | '〔' | '〈' | '［' | '｛')
}

/// See <https://www.w3.org/TR/clreq/#punctuation_width_adjustment>
fn is_cjk_center_aligned_punctuation(c: char, style: CjkPunctStyle) -> bool {
    if matches!(style, CjkPunctStyle::Cns)
        && matches!(c, '，' | '。' | '．' | '、' | '：' | '；')
    {
        return true;
    }

    // U+30FB: Katakana Middle Dot
    // U+00B7: Middle Dot
    matches!(c, '\u{30FB}' | '\u{00B7}')
}

/// Whether the glyph is justifiable.
///
/// Quotations in latin script and CJK are unfortunately the same codepoint
/// (U+2018, U+2019, U+201C, U+201D), but quotations in Chinese must be
/// fullwidth. This heuristics can therefore fail for monospace latin fonts.
/// However, since monospace fonts are usually not justified this edge case
/// should be rare enough.
fn is_justifiable(
    c: char,
    script: Script,
    x_advance: Em,
    stretchability: (Em, Em),
) -> bool {
    // punctuation style is not relevant here.
    let style = CjkPunctStyle::Gb;
    is_space(c)
        || is_cj_script(c, script)
        || is_cjk_left_aligned_punctuation(c, x_advance, stretchability, style)
        || is_cjk_right_aligned_punctuation(c, x_advance, stretchability)
        || is_cjk_center_aligned_punctuation(c, style)
}

/// Look up reference advance for a single character, clamping Devanagari
/// combining marks and spacing matras when rendered via a non-Devanagari
/// fallback face (e.g. NewCMMath on Open font sets) so standalone Mangal
/// dotted-circle widths (~0.96em) do not inflate syllables in tables.
fn lookup_devanagari_or_text_advance(
    req_fam: &str,
    actual_fam: &str,
    is_bold: bool,
    is_italic: bool,
    ch: char,
) -> Option<Em> {
    if matches!(ch, '\u{0900}'..='\u{097F}')
        && !actual_fam.eq_ignore_ascii_case("Mangal")
        && !actual_fam.contains("Devanagari")
        && !req_fam.eq_ignore_ascii_case("Nirmala UI")
    {
        if is_devanagari_nonspacing_mark(ch) {
            return Some(Em::zero());
        }
        if is_devanagari_spacing_matra(ch) {
            return Some(Em::new(0.26));
        }
        return super::metric_match::lookup_text_advance(req_fam, actual_fam, is_bold, is_italic, ch)
            .or_else(|| {
                super::metric_match::lookup_text_advance("Mangal", actual_fam, is_bold, false, ch)
            });
    }
    super::metric_match::lookup_text_advance(req_fam, actual_fam, is_bold, is_italic, ch)
}

/// Nonspacing Devanagari marks (candrabindu, anusvara, nukta, below/above
/// vowel signs, halant, Vedic accents) that carry zero advance in Mangal.
#[inline]
fn is_devanagari_nonspacing_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0900..=0x0902
            | 0x093A
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0962..=0x0963
    )
}

/// Spacing Devanagari dependent vowel signs (matras) and visarga whose shaped
/// advance in Mangal is ~0.26em without the isolated dotted-circle placeholder.
#[inline]
fn is_devanagari_spacing_matra(c: char) -> bool {
    matches!(
        c as u32,
        0x0903 | 0x093B | 0x093E..=0x0940 | 0x0949..=0x094C | 0x094E..=0x094F
    )
}

/// Cap inter-word space shrinkability under OOXML Arabic kashida justification
/// (`lowKashida`/`mediumKashida`/`highKashida`).
///
/// Word Line Services (2013+) compresses inter-word spaces aggressively (~75%)
/// in ordinary `jc="both"` prose, whereas under kashida justification it limits
/// space compression: `lowKashida` (level 1) allows up to 16% compression (84%
/// floor) while `mediumKashida`/`highKashida` (levels 2–3) cap at 15% (85%
/// floor), preserving zero or tighter caps unchanged.
fn clamp_arabic_kashida_space_shrink(
    space_advance: Em,
    current_shrink: Em,
    kashida_level: u32,
) -> Em {
    let max_ratio = if kashida_level <= 1 { 0.16 } else { 0.15 };
    let max_kashida_shrink = (space_advance * max_ratio).max(Em::zero());
    current_shrink.min(max_kashida_shrink)
}

#[cfg(test)]
mod kashida_adjustability_tests {
    use super::*;

    #[test]
    fn arabic_kashida_caps_aggressive_space_shrink_by_level() {
        let adv = Em::new(0.32);
        // lowKashida (level 1): 25% shrink is clamped to 16% (84% min space).
        let low = clamp_arabic_kashida_space_shrink(adv, adv * 0.25, 1);
        assert!((low.get() - (adv * 0.16).get()).abs() < 1e-9);
        // mediumKashida / highKashida (levels 2-3): clamped to 15% (85% floor).
        let med = clamp_arabic_kashida_space_shrink(adv, adv * 0.25, 2);
        assert!((med.get() - (adv * 0.15).get()).abs() < 1e-9);
        // Zero shrink (100% min space, e.g. legacy compat <= 14) stays zero.
        assert_eq!(clamp_arabic_kashida_space_shrink(adv, Em::zero(), 1), Em::zero());
        // Already gentler shrink (e.g. 10%) is preserved unchanged.
        let gentle = adv * 0.10;
        assert_eq!(clamp_arabic_kashida_space_shrink(adv, gentle, 1), gentle);
    }

    #[test]
    fn devanagari_fallback_clamps_matra_and_combining_mark_advances() {
        // Combining marks (halant, nukta, anusvara, below/above vowel signs) carry zero advance.
        for ch in ['\u{0902}', '\u{093C}', '\u{0941}', '\u{0947}', '\u{094D}'] {
            assert!(is_devanagari_nonspacing_mark(ch));
            assert_eq!(
                lookup_devanagari_or_text_advance(
                    "Mangal",
                    "New Computer Modern Math",
                    false,
                    false,
                    ch
                ),
                Some(Em::zero())
            );
        }
        // Spacing matras use ~0.26em instead of Mangal's isolated dotted-circle width (~0.96em).
        for ch in ['\u{093E}', '\u{093F}', '\u{0940}', '\u{094B}', '\u{094C}'] {
            assert!(is_devanagari_spacing_matra(ch));
            assert_eq!(
                lookup_devanagari_or_text_advance(
                    "Mangal",
                    "New Computer Modern Math",
                    false,
                    false,
                    ch
                ),
                Some(Em::new(0.26))
            );
        }
        // Native Mangal keeps its own shaping without fallback clamping.
        assert_eq!(
            lookup_devanagari_or_text_advance("Mangal", "Mangal", false, false, '\u{094B}'),
            None
        );
    }
}
